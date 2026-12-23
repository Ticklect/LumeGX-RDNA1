//! How much of the process's own allocator is in use: every block counted on
//! its way there, by the thread that asks.
//!
//! Each thread counts in a line of its own ([`Line`]), which no other thread
//! writes: an allocation costs a few plain loads and stores and no locked
//! instruction. Threads past [`OWNED`] share the last line and add to it
//! atomically. A block freed by another thread than made it is taken from
//! that thread's line, so a line alone says nothing (it may have wrapped
//! below zero); the sum of them all does ([`tally`]). Nothing here allocates.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// From this size on a block is one of the big ones.
pub const BIG: usize = 1 << 20;

/// Lines written by one thread each.
const OWNED: usize = 1023;

/// One thread's counts.
#[repr(align(64))]
struct Line {
    /// Blocks asked for (a block grown or shrunk is one more).
    asks: AtomicU64,
    /// Bytes asked for and not freed, wrapping.
    live: AtomicU64,
    /// Of the blocks asked for, those of [`BIG`] bytes and more, and their
    /// bytes.
    big: AtomicU64,
    big_bytes: AtomicU64,
}

static LINES: [Line; OWNED + 1] = [const {
    Line { asks: AtomicU64::new(0), live: AtomicU64::new(0), big: AtomicU64::new(0), big_bytes: AtomicU64::new(0) }
}; OWNED + 1];
/// Lines given out.
static GIVEN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The thread's line. (Without a destructor: a thread's last blocks are
    /// freed after those have run.)
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[inline]
fn add(to: &AtomicU64, n: u64, shared: bool) {
    if shared {
        to.fetch_add(n, Relaxed);
    } else {
        to.store(to.load(Relaxed).wrapping_add(n), Relaxed);
    }
}

#[cold]
#[inline(never)]
fn first() -> usize {
    let at = GIVEN.fetch_add(1, Relaxed).min(OWNED);
    MINE.set(at);
    at
}

/// `made` bytes asked for (`None`: a block only freed) and `freed` bytes
/// freed.
#[inline]
fn count(made: Option<usize>, freed: usize) {
    let mut at = MINE.get();
    if at > OWNED {
        at = first();
    }
    let (line, shared) = (&LINES[at], at == OWNED);
    add(&line.live, (made.unwrap_or(0) as u64).wrapping_sub(freed as u64), shared);
    if let Some(size) = made {
        add(&line.asks, 1, shared);
        if size >= BIG {
            add(&line.big, 1, shared);
            add(&line.big_bytes, size as u64, shared);
        }
    }
}

/// The counts of all threads since the start.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Tally {
    /// Blocks asked for.
    pub asks: u64,
    /// Bytes asked for and not freed.
    pub live: u64,
    /// Blocks of [`BIG`] bytes and more asked for, and their bytes.
    pub big: u64,
    pub big_bytes: u64,
}

/// The sum over the threads. Taken while they count: a block handed from one
/// to another meanwhile may be missing or counted twice.
pub fn tally() -> Tally {
    let mut sum = Tally::default();
    for line in &LINES[..=GIVEN.load(Relaxed).min(OWNED)] {
        sum.asks += line.asks.load(Relaxed);
        sum.live = sum.live.wrapping_add(line.live.load(Relaxed));
        sum.big += line.big.load(Relaxed);
        sum.big_bytes += line.big_bytes.load(Relaxed);
    }
    sum.live = (sum.live as i64).max(0) as u64;
    sum
}

/// `A`, with each block counted ([`tally`]).
pub struct Tallied<A>(pub A);

// SAFETY: every call goes to the inner allocator unchanged; only counters
// are kept beside it.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Tallied<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { self.0.alloc(layout) };
        if !at.is_null() {
            count(Some(layout.size()), 0);
        }
        at
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { self.0.alloc_zeroed(layout) };
        if !at.is_null() {
            count(Some(layout.size()), 0);
        }
        at
    }

    #[inline]
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        count(None, layout.size());
        // SAFETY: the caller's contract, passed on.
        unsafe { self.0.dealloc(at, layout) };
    }

    #[inline]
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let moved = unsafe { self.0.realloc(at, layout, size) };
        if !moved.is_null() {
            count(Some(size), layout.size());
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::System;

    /// A block of `layout`.
    fn block(layout: Layout) -> usize {
        // SAFETY: a plain block of some size.
        unsafe { Tallied(System).alloc_zeroed(layout) as usize }
    }

    /// Blocks made on one thread and freed on another, with more threads than
    /// lines. (The one test that counts: the library's own tests do not go
    /// through [`Tallied`].)
    #[test]
    fn blocks_are_counted_whichever_thread_frees_them() {
        let small = Layout::from_size_align(100, 8).unwrap();
        let grown = Layout::from_size_align(BIG, 8).unwrap();
        let kept = block(small);
        let n = 600;
        for _ in 0..n {
            let at = std::thread::spawn(move || block(small)).join().unwrap();
            let end = std::thread::spawn(move || {
                // SAFETY: the block just made, freed once with the layout it has.
                unsafe {
                    let at = Tallied(System).realloc(at as *mut u8, small, BIG);
                    Tallied(System).dealloc(at, grown);
                }
            });
            end.join().unwrap();
        }
        assert!(GIVEN.load(Relaxed) > OWNED, "the last line is shared");
        assert_eq!(tally(), Tally { asks: 1 + 2 * n, live: 100, big: n, big_bytes: n * BIG as u64 });
        // SAFETY: as above.
        unsafe { Tallied(System).dealloc(kept as *mut u8, small) };
        assert_eq!(tally().live, 0);
    }
}
