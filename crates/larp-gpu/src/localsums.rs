//! Diagnostic counters that many recording threads add to at once, kept per thread and added
//! to the shared ones in batches: a shared counter written per command moves its cache line
//! between processors at every add, which costs the diagnostic build time the clean one does
//! not spend (`LARP_RECORD_TIMES`, `LARP_DRAW_CALLS`).
//!
//! A thread's sums go to the shared counters every [`EVERY`] adds, at a list's close
//! ([`crate::list`]), when the reader's own thread takes them, and when the thread ends. A
//! reader may so miss at most the last [`EVERY`] adds of each other thread, which a later
//! report counts.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Adds a thread keeps before it adds them to the shared counters.
pub(crate) const EVERY: u32 = 64;

/// One thread's part of `N` shared counters.
pub(crate) struct Sums<const N: usize> {
    to: &'static [AtomicU64; N],
    local: [u64; N],
    adds: u32,
}

impl<const N: usize> Sums<N> {
    pub(crate) const fn new(to: &'static [AtomicU64; N]) -> Self {
        Sums { to, local: [0; N], adds: 0 }
    }

    /// Adds `values` at `at`, `at + 1`, ... and counts one add.
    #[inline]
    pub(crate) fn add(&mut self, at: usize, values: &[u64]) {
        for (k, v) in values.iter().enumerate() {
            self.local[at + k] += v;
        }
        self.adds += 1;
        if self.adds >= EVERY {
            self.flush();
        }
    }

    /// The thread's sums to the shared counters.
    pub(crate) fn flush(&mut self) {
        if self.adds == 0 {
            return;
        }
        for (to, v) in self.to.iter().zip(self.local.iter_mut()) {
            if *v != 0 {
                to.fetch_add(std::mem::take(v), Relaxed);
            }
        }
        self.adds = 0;
    }
}

impl<const N: usize> Drop for Sums<N> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// The shared counters taken, zeroed.
pub(crate) fn take<const N: usize>(from: &[AtomicU64; N]) -> [u64; N] {
    std::array::from_fn(|k| from[k].swap(0, Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_reach_the_shared_counters_in_batches_and_at_the_end() {
        static SHARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        let mut sums = Sums::new(&SHARED);
        for _ in 0..EVERY - 1 {
            sums.add(0, &[2, 1]);
        }
        assert_eq!(SHARED[0].load(Relaxed), 0, "kept until the batch is full");
        sums.add(0, &[2, 1]);
        assert_eq!(take(&SHARED), [2 * u64::from(EVERY), u64::from(EVERY)]);
        sums.add(1, &[5]);
        drop(sums);
        assert_eq!(take(&SHARED), [0, 5], "a thread that ends leaves what it kept");
    }

    #[test]
    fn threads_that_end_lose_nothing() {
        static SHARED: [AtomicU64; 1] = [const { AtomicU64::new(0) }];
        thread_local! {
            static MINE: std::cell::RefCell<Sums<1>> = const { std::cell::RefCell::new(Sums::new(&SHARED)) };
        }
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..1_000 {
                        MINE.with(|m| m.borrow_mut().add(0, &[1]));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(take(&SHARED), [8_000]);
    }
}
