//! A bounded-work recovery ledger. The texture retry queue bounds I/O, not the
//! number of live descriptor slots: losing a slot there would leave it null.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};

pub(super) enum Status { Waiting, Ready, Stale }

pub(super) struct RetryMirrors<G> {
    slots: BTreeMap<u64, (u64, G)>,
    addresses: BTreeMap<u64, BTreeSet<u64>>,
    cursor: u64,
}

impl<G> Default for RetryMirrors<G> {
    fn default() -> Self {
        Self { slots: BTreeMap::new(), addresses: BTreeMap::new(), cursor: 0 }
    }
}

impl<G> RetryMirrors<G> {
    pub(super) fn is_empty(&self) -> bool { self.slots.is_empty() }

    pub(super) fn note(&mut self, slot: u64, address: u64, generation: G) {
        self.forget(slot);
        self.slots.insert(slot, (address, generation));
        self.addresses.entry(address).or_default().insert(slot);
    }

    pub(super) fn forget(&mut self, slot: u64) {
        if let Some((address, _)) = self.slots.remove(&slot)
            && let Some(slots) = self.addresses.get_mut(&address)
        {
            slots.remove(&slot);
            if slots.is_empty() {
                self.addresses.remove(&address);
            }
        }
    }

    pub(super) fn release(&mut self, start: u64, end: u64) {
        while let Some(address) = self.addresses.range(start..end).next().map(|(&a, _)| a) {
            for slot in self.addresses.remove(&address).unwrap_or_default() {
                self.slots.remove(&slot);
            }
        }
    }

    /// One note per currently unresolved slot, not per retry. Rotate the
    /// cursor so a permanently waiting slot cannot starve later ones.
    pub(super) fn poll(&mut self, budget: usize, mut status: impl FnMut(u64, &G) -> Status) -> Vec<u64> {
        let keys: Vec<_> = self.slots.range((Excluded(self.cursor), Unbounded))
            .chain(self.slots.range(..=self.cursor)).take(budget).map(|(&k, _)| k).collect();
        let mut ready = Vec::new();
        for slot in keys {
            self.cursor = slot;
            let Some((address, generation)) = self.slots.get(&slot) else { continue };
            match status(*address, generation) {
                Status::Waiting => continue,
                Status::Ready => ready.push(slot),
                Status::Stale => {}
            }
            self.forget(slot);
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_4097_null_descriptors_recover_without_another_write() {
        let mut r = RetryMirrors::<u32>::default();
        for h in 0..4097 { r.note(h, 77, 1); }
        let mut ready = BTreeSet::new();
        while !r.is_empty() {
            let batch = r.poll(256, |a, g| { assert_eq!((a, *g), (77, 1)); Status::Ready });
            assert!(!batch.is_empty() && batch.len() <= 256);
            for h in batch { assert!(ready.insert(h)); }
        }
        assert_eq!(ready.into_iter().collect::<Vec<_>>(), (0..4097).collect::<Vec<_>>());
        assert!(r.addresses.is_empty());
    }

    #[test]
    fn recycled_address_or_handle_never_cancels_a_new_generations_note() {
        let mut r = RetryMirrors::default();
        r.note(3, 70, 1); r.note(4, 70, 1); r.note(3, 70, 2);
        r.note(5, 71, 1); r.note(6, 71, 1); r.note(5, 72, 2);
        r.release(71, 72); // removes 6, never removes reused handle 5
        let mut ready = Vec::new();
        for _ in 0..5 {
            ready.extend(r.poll(1, |a, g| match (a, *g) {
                (70, 1) => Status::Stale,
                (70, 2) => Status::Waiting,
                (72, 2) => Status::Ready,
                _ => panic!("released generation survived"),
            }));
        }
        assert_eq!(ready, [5]);
        assert_eq!(r.poll(64, |_, _| Status::Ready), [3]);
        assert!(r.is_empty());
    }
}
