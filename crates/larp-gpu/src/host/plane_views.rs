//! The slots of the views the depth planes' pass reads its twins through
//! (`super::record_plane_pass`). A slot is the pass's from the command that
//! writes its view until the list that names it has run or is reset
//! without running: the list holds the slot's lease (`HostList::hold`) and
//! gives it back when it lets go of what it holds.
//!
//! Slots are handed out as a ring: slot after slot in one heap of
//! [`CHUNK`], round and round, whatever a list still names; a slot still
//! leased when the ring comes round to it is counted. The most slots
//! leased at once is kept too, for the report.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

/// Views in the pass's heap: the ring.
pub(super) const CHUNK: u32 = 256;

/// The pass's slots.
#[derive(Default)]
pub(super) struct Slots {
    of: Arc<Counts>,
}

struct Counts {
    /// The ring: views written, so the next slot.
    turned: AtomicU32,
    /// Leases out per slot of the ring.
    ring: [AtomicU32; CHUNK as usize],
    /// Leases out now, and the most at once.
    out: AtomicU32,
    most: AtomicU32,
    /// The ring: views written into a slot still leased.
    rewritten: AtomicU64,
}

impl Default for Counts {
    fn default() -> Self {
        Self {
            turned: AtomicU32::new(0),
            ring: [const { AtomicU32::new(0) }; CHUNK as usize],
            out: AtomicU32::new(0),
            most: AtomicU32::new(0),
            rewritten: AtomicU64::new(0),
        }
    }
}

/// A slot, the pass's until this is dropped.
pub(super) struct Lease {
    slot: u32,
    of: Arc<Counts>,
}

impl Lease {
    /// Its slot: its place in the heap.
    pub(super) fn slot(&self) -> u32 {
        self.slot
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.of.out.fetch_sub(1, Relaxed);
        self.of.ring[self.slot as usize].fetch_sub(1, Relaxed);
    }
}

impl Slots {
    /// A slot for one view: the ring's next.
    pub(super) fn take(&self) -> Lease {
        let c = &self.of;
        let out = c.out.fetch_add(1, Relaxed) + 1;
        c.most.fetch_max(out, Relaxed);
        let slot = c.turned.fetch_add(1, Relaxed) % CHUNK;
        if c.ring[slot as usize].fetch_add(1, Relaxed) > 0 {
            c.rewritten.fetch_add(1, Relaxed);
        }
        Lease { slot, of: c.clone() }
    }

    /// The most slots leased at once, and the ring's views written into a
    /// slot still leased, since the start.
    pub(super) fn counts(&self) -> (u32, u64) {
        (self.of.most.load(Relaxed), self.of.rewritten.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Lists as the leases they hold; every slot leased now, by owner.
    struct World {
        slots: Slots,
        lists: Vec<Vec<Lease>>,
        /// Views written into a slot another lease out still names.
        clashes: usize,
        views: usize,
    }

    impl World {
        fn new(lists: usize) -> Self {
            Self { slots: Slots::default(), lists: (0..lists).map(|_| Vec::new()).collect(), clashes: 0, views: 0 }
        }

        fn out(&self) -> HashMap<u32, usize> {
            let mut out = HashMap::new();
            for lease in self.lists.iter().flatten() {
                *out.entry(lease.slot()).or_insert(0) += 1;
            }
            out
        }

        /// List `list` records a pass over `views` subresources.
        fn pass(&mut self, list: usize, views: usize) {
            for _ in 0..views {
                let lease = self.slots.take();
                if self.out().contains_key(&lease.slot()) {
                    self.clashes += 1;
                }
                self.views += 1;
                self.lists[list].push(lease);
            }
        }

        /// List `list` is reset (run or not): its leases go.
        fn reset(&mut self, list: usize) {
            self.lists[list].clear();
        }

        /// Hold one list out, cross the ring on another, reset a list
        /// never submitted, retire the rest newest first.
        fn script(&mut self) {
            self.pass(0, 6);
            for _ in 0..50 {
                self.pass(1, 6);
            }
            self.pass(2, 12);
            self.reset(2);
            self.pass(3, 6 * 8);
            for list in (0..4).rev() {
                self.reset(list);
            }
        }
    }

    #[test]
    fn the_ring_counts_the_views_it_writes_into_a_slot_still_leased() {
        // List 0's views are rewritten once list 1 goes round.
        let mut ring = World::new(4);
        ring.script();
        assert_eq!(ring.views, 6 + 300 + 12 + 48);
        assert!(ring.clashes > 0, "the ring must come round onto a slot still leased");
        let (most, rewritten) = ring.slots.counts();
        assert_eq!(most, 6 + 300 + 48);
        assert_eq!(rewritten as usize, ring.clashes);
        // Every lease given back: none out, and the ring's next slot is free again.
        assert_eq!(ring.slots.of.out.load(Relaxed), 0);
        assert!(ring.slots.of.ring.iter().all(|n| n.load(Relaxed) == 0));
    }
}
