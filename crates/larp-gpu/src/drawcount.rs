//! Draws, dispatches and drops counted on each host list and added to the
//! totals (`crate::draw`) when it closes. Counted straight into the totals,
//! every command of every recording thread wrote the same line of memory.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::draw::{DISPATCHED, DRAWN, DROPPED};

/// A list's counts since it last closed, on a line of memory of their own.
/// One thread records a list at a time, so a count is a plain read and write.
#[derive(Default)]
#[repr(align(64))]
pub(crate) struct Counts([AtomicU64; 3]);

impl Counts {
    #[inline]
    fn one(&self, k: usize) {
        self.0[k].store(self.0[k].load(Relaxed) + 1, Relaxed);
    }

    /// A draw or mesh dispatch run on the host.
    #[inline]
    pub(crate) fn drew(&self) {
        self.one(0);
    }

    #[inline]
    pub(crate) fn dispatched(&self) {
        self.one(1);
    }

    /// A command recorded but not run on the host.
    #[inline]
    pub(crate) fn dropped(&self) {
        self.one(2);
    }

    /// Adds the counts to the totals and starts again from none: at the
    /// list's close, so a presented frame's lists are all in the totals.
    /// Whether it drew or dispatched.
    pub(crate) fn settle(&self) -> bool {
        let works = self.0[0].load(Relaxed) + self.0[1].load(Relaxed) != 0;
        self.settle_in([&DRAWN, &DISPATCHED, &DROPPED]);
        works
    }

    fn settle_in(&self, totals: [&AtomicU64; 3]) {
        for (count, total) in self.0.iter().zip(totals) {
            let n = count.swap(0, Relaxed);
            if n != 0 {
                total.fetch_add(n, Relaxed);
            }
        }
    }
}

impl Drop for Counts {
    /// What a list never closed had counted.
    fn drop(&mut self) {
        self.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_reaches_the_totals_once() {
        let totals = [const { AtomicU64::new(0) }; 3];
        let each = || [&totals[0], &totals[1], &totals[2]];
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let list = Counts::default();
                    for _ in 0..10 {
                        (0..100).for_each(|_| list.drew());
                        (0..30).for_each(|_| list.dispatched());
                        list.dropped();
                        list.settle_in(each());
                        // Nothing new: nothing added.
                        list.settle_in(each());
                    }
                });
            }
        });
        assert_eq!(totals.each_ref().map(|t| t.load(Relaxed)), [4000, 1200, 40]);
    }
}
