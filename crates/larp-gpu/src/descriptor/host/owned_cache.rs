//! Runtime caches belong to the descriptor heap that supplied their slots.
//! Reusing its address must not revive either cache.
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Default)]
pub(crate) struct OwnedCache<P> {
    arena: OnceLock<u32>,
    arena_init: Mutex<()>,
    passes: OnceLock<Arc<Mutex<P>>>,
}

impl<P> OwnedCache<P> {
    pub(crate) fn arena(&self) -> Option<u32> {
        self.arena.get().copied()
    }

    /// Publish only after the descriptor is written. Failure leaves it
    /// uninitialised so returning a dynamic slot allows the next bind to retry.
    pub(crate) fn try_arena(&self, make: impl FnOnce() -> Option<u32>) -> Option<u32> {
        if let Some(slot) = self.arena() {
            return Some(slot);
        }
        let _writer = self.arena_init.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = self.arena() {
            return Some(slot);
        }
        let slot = make()?;
        Some(*self.arena.get_or_init(|| slot))
    }
}

impl<P: Default> OwnedCache<P> {
    /// A pass may need to record its capacity hint after submitting its
    /// work unlocked. Hold the original cache, not a pointer to its owner.
    pub(crate) fn passes(&self) -> Arc<Mutex<P>> {
        Arc::clone(self.passes.get_or_init(Default::default))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    #[test]
    fn recreated_at_the_same_address_has_no_inherited_slots_or_work() {
        let mut cache = OwnedCache::<Vec<Arc<u32>>>::default();
        let address = std::ptr::from_ref(&cache);
        let calls = AtomicU32::new(0);
        for generation in 0..512 {
            assert_eq!(address, std::ptr::from_ref(&cache));
            assert_eq!(cache.arena(), None);
            let pass = cache.passes();
            assert!(pass.lock().unwrap().is_empty());
            assert_eq!(cache.try_arena(|| None), None); // temporarily full
            let slot = generation % 17;
            let make = || { calls.fetch_add(1, Relaxed); Some(slot) };
            assert_eq!(cache.try_arena(make), Some(slot));
            assert_eq!(cache.try_arena(|| panic!("rewrote a live descriptor")), Some(slot));
            let held = Arc::new(generation);
            let weak = Arc::downgrade(&held);
            pass.lock().unwrap().push(held);
            cache = Default::default();
            // A pass finishing after destruction writes only to its own cache.
            pass.lock().unwrap().push(Arc::new(u32::MAX));
            assert!(cache.passes().lock().unwrap().is_empty());
            assert!(weak.upgrade().is_some());
            drop(pass);
            assert!(weak.upgrade().is_none());
        }
        assert_eq!(calls.load(Relaxed), 512);
    }

    #[test]
    fn concurrent_first_binds_see_one_fully_published_descriptor() {
        let cache = OwnedCache::<()>::default();
        let writes = AtomicU32::new(0);
        let start = std::sync::Barrier::new(16);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..250 {
                        assert_eq!(cache.try_arena(|| {
                            std::thread::yield_now();
                            writes.fetch_add(1, Relaxed);
                            Some(u32::MAX)
                        }), Some(u32::MAX));
                        assert_eq!(writes.load(Relaxed), 1);
                    }
                });
            }
        });
    }
}
