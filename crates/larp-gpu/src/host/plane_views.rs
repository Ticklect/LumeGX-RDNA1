//! The slots of the views the depth planes' pass reads its twins through
//! (`super::record_plane_pass`). A slot is the pass's from the command that
//! writes its view until the list that names it has run or is reset
//! without running: the list holds the slot's lease (`HostList::hold`) and
//! gives it back when it lets go of what it holds.
//!
//! Slots are handed out from a free list and are never reissued while
//! leased: a slot a list still names keeps its view until that list is
//! done with it. When every slot made so far is leased, the next slot is
//! a new one past them, in a further heap of [`CHUNK`] the caller makes
//! (`super::PlanePass::lease`); slot `s` is in heap `s / CHUNK` at place
//! `s % CHUNK` in it. The heaps are kept for the run, so their number is
//! the most slots ever leased at once, rounded up to a heap: a heap is
//! [`CHUNK`] descriptors, and the pass takes a handful of slots a frame.
//! (This was a ring of one heap, handed out round and round whatever a
//! list still named: past [`CHUNK`] leases out, a view was rewritten
//! under a list that had not run yet, and that list then read another
//! twin's view.) The most slots leased at once is kept for the report.

use std::sync::{Arc, Mutex};

/// Views in each of the pass's heaps.
pub(super) const CHUNK: u32 = 256;

/// The pass's slots.
#[derive(Default)]
pub(super) struct Slots {
    of: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    /// Slots given back, to hand out again.
    free: Vec<u32>,
    /// Slots made so far: the next new slot.
    made: u32,
    /// Leases out now, and the most at once.
    out: u32,
    most: u32,
}

/// A slot, the pass's until this is dropped.
pub(super) struct Lease {
    slot: u32,
    of: Arc<Mutex<Inner>>,
}

impl Lease {
    /// Its slot: heap `slot / CHUNK`, place `slot % CHUNK` in it.
    pub(super) fn slot(&self) -> u32 {
        self.slot
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut inner = self.of.lock().unwrap_or_else(|e| e.into_inner());
        inner.out -= 1;
        inner.free.push(self.slot);
    }
}

impl Slots {
    /// A slot for one view: one given back, or a new one past those made
    /// so far. Never a slot still leased.
    pub(super) fn take(&self) -> Lease {
        let mut inner = self.of.lock().unwrap_or_else(|e| e.into_inner());
        let slot = match inner.free.pop() {
            Some(slot) => slot,
            None => {
                let slot = inner.made;
                inner.made += 1;
                slot
            }
        };
        inner.out += 1;
        inner.most = inner.most.max(inner.out);
        Lease {
            slot,
            of: self.of.clone(),
        }
    }

    /// The most slots leased at once, and the heaps of [`CHUNK`] they
    /// took, since the start.
    pub(super) fn counts(&self) -> (u32, u32) {
        let inner = self.of.lock().unwrap_or_else(|e| e.into_inner());
        (inner.most, inner.made.div_ceil(CHUNK))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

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
            Self {
                slots: Slots::default(),
                lists: (0..lists).map(|_| Vec::new()).collect(),
                clashes: 0,
                views: 0,
            }
        }

        fn out(&self) -> HashSet<u32> {
            self.lists
                .iter()
                .flatten()
                .map(|lease| lease.slot())
                .collect()
        }

        /// List `list` records a pass over `views` subresources.
        fn pass(&mut self, list: usize, views: usize) {
            for _ in 0..views {
                let lease = self.slots.take();
                if self.out().contains(&lease.slot()) {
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

        /// Hold one list out, cross a heap's worth on another, reset a
        /// list never submitted, retire the rest newest first.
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
    fn a_slot_still_leased_is_never_handed_out_again() {
        // List 0 is held out while list 1 takes more than a heap's worth:
        // its views are not rewritten, the slots grow into a second heap.
        let mut world = World::new(4);
        world.script();
        assert_eq!(world.views, 6 + 300 + 12 + 48);
        assert_eq!(world.clashes, 0, "a slot still leased was handed out again");
        let (most, heaps) = world.slots.counts();
        assert_eq!(most, 6 + 300 + 48);
        assert_eq!(heaps, 2, "354 slots at once take two heaps of {CHUNK}");
        // Every lease given back: none out, and the next slot reuses one
        // of them rather than making a new one.
        assert_eq!(world.slots.of.lock().unwrap().out, 0);
        let lease = world.slots.take();
        assert!(lease.slot() < most, "a given-back slot is reused");
        assert_eq!(world.slots.counts(), (most, heaps));
    }

    #[test]
    fn held_slots_stay_distinct_past_a_heap_and_freed_ones_are_reused() {
        let slots = Slots::default();
        let mut held: Vec<Lease> = (0..1000).map(|_| slots.take()).collect();
        let distinct: HashSet<u32> = held.iter().map(|lease| lease.slot()).collect();
        assert_eq!(distinct.len(), 1000);
        assert_eq!(slots.counts(), (1000, 4));
        // Give every other one back and take as many again: the new ones
        // are the given-back slots, never one still held.
        let still_held: HashSet<u32> = held
            .iter()
            .skip(1)
            .step_by(2)
            .map(|lease| lease.slot())
            .collect();
        held.retain(|lease| still_held.contains(&lease.slot()));
        let retaken: Vec<Lease> = (0..500).map(|_| slots.take()).collect();
        assert!(
            retaken
                .iter()
                .all(|lease| !still_held.contains(&lease.slot()))
        );
        assert_eq!(slots.counts(), (1000, 4), "no new slot was made");
    }
}
