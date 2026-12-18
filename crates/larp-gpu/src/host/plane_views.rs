//! The slots of the views the depth planes' pass reads its twins through
//! (`super::record_plane_pass`). A slot is the pass's from the command that
//! writes its view until the list that names it has run or is reset
//! without running: the list holds the slot's lease (`HostList::hold`) and
//! gives it back when it lets go of what it holds.
//!
//! Two ways of handing slots out. The ring (as it always was): slot after
//! slot in one heap of [`CHUNK`], round and round, whatever a list still
//! names; a slot still leased when the ring comes round to it is counted.
//! Held (`LARP_PLANE_VIEWS_HELD=1`): a slot given back is given out again,
//! and with every slot leased the next goes past the first heap, into
//! another heap of [`CHUNK`] made for it, so no leased slot is written.
//! Either way the most slots leased at once is kept, for the report.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Views in a heap of the pass's (the ring is one of them).
pub(super) const CHUNK: u32 = 256;

/// The pass's slots.
#[derive(Default)]
pub(super) struct Slots {
    of: Arc<Counts>,
}

struct Counts {
    /// Held: slots given back, given out again first.
    free: Mutex<Vec<u32>>,
    /// Held: the next slot never given out.
    fresh: AtomicU32,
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
            free: Mutex::default(),
            fresh: AtomicU32::new(0),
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
    held: bool,
    of: Arc<Counts>,
}

impl Lease {
    /// Its slot: heap `slot / CHUNK`, place `slot % CHUNK` in it.
    pub(super) fn slot(&self) -> u32 {
        self.slot
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.of.out.fetch_sub(1, Relaxed);
        if self.held {
            self.of.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.slot);
        } else {
            self.of.ring[self.slot as usize].fetch_sub(1, Relaxed);
        }
    }
}

impl Slots {
    /// A slot for one view: held ([`Lease::slot`] may lie past the first
    /// heap) or the ring's next.
    pub(super) fn take(&self, held: bool) -> Lease {
        let c = &self.of;
        let out = c.out.fetch_add(1, Relaxed) + 1;
        c.most.fetch_max(out, Relaxed);
        let slot = if held {
            let free = c.free.lock().unwrap_or_else(|e| e.into_inner()).pop();
            free.unwrap_or_else(|| c.fresh.fetch_add(1, Relaxed))
        } else {
            let slot = c.turned.fetch_add(1, Relaxed) % CHUNK;
            if c.ring[slot as usize].fetch_add(1, Relaxed) > 0 {
                c.rewritten.fetch_add(1, Relaxed);
            }
            slot
        };
        Lease { slot, held, of: c.clone() }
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
        held: bool,
        lists: Vec<Vec<Lease>>,
        /// Views written into a slot another lease out still names.
        clashes: usize,
        views: usize,
    }

    impl World {
        fn new(held: bool, lists: usize) -> Self {
            Self { slots: Slots::default(), held, lists: (0..lists).map(|_| Vec::new()).collect(), clashes: 0, views: 0 }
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
                let lease = self.slots.take(self.held);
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
    fn the_ring_writes_a_slot_still_leased_and_held_slots_never_do() {
        // The ring: list 0's views are rewritten once list 1 goes round.
        let mut ring = World::new(false, 4);
        ring.script();
        assert_eq!(ring.views, 6 + 300 + 12 + 48);
        assert!(ring.clashes > 0, "the ring must come round onto a slot still leased");
        let (most, rewritten) = ring.slots.counts();
        assert_eq!(most, 6 + 300 + 48);
        assert_eq!(rewritten as usize, ring.clashes);

        // Held: every view has a slot no lease out names, past the first
        // heap while more than a heap's worth are out, and slots given back
        // (the reset list's) are given out again.
        let mut held = World::new(true, 4);
        held.script();
        assert_eq!(held.views, 6 + 300 + 12 + 48);
        assert_eq!(held.clashes, 0);
        let (most, rewritten) = held.slots.counts();
        assert_eq!(most, 6 + 300 + 48);
        assert_eq!(rewritten, 0);
        // List 3 took list 2's 12 slots again before any new one.
        assert_eq!(held.slots.of.fresh.load(Relaxed), 6 + 300 + 48);
        assert_eq!(held.slots.of.out.load(Relaxed), 0);
        assert_eq!(held.slots.of.free.lock().unwrap().len(), 6 + 300 + 48);
        // The last given back (list 0's) comes out first.
        assert!(held.slots.take(true).slot() < 6);
    }
}
