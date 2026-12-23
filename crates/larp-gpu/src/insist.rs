//! The process's allocator asked again where it has no memory.
//!
//! A block Rust code cannot have ends the process (`handle_alloc_error`): of
//! a vector that grows by a few KB while the page file is about to grow by a
//! gigabyte. So a refused block is asked for again for some seconds first,
//! with the layer's reserve let go for it (`crate::shortmem`). Nothing here
//! allocates or logs, and a block granted at once costs one test.

use std::alloc::{GlobalAlloc, Layout};

/// `A`, with each refused block asked for again. The `larp` binary's global
/// allocator.
pub struct Insisting<A>(pub A);

/// `ask` again while it gives null and there may be memory yet.
#[inline]
fn again(size: usize, mut ask: impl FnMut() -> *mut u8) -> *mut u8 {
    let at = ask();
    if at.is_null() { refused(size, &mut ask, crate::shortmem::block_refused) } else { at }
}

#[cold]
#[inline(never)]
fn refused(size: usize, ask: &mut dyn FnMut() -> *mut u8, wait: impl Fn(usize, u32) -> bool) -> *mut u8 {
    for tries in 0.. {
        if !wait(size, tries) {
            break;
        }
        let at = ask();
        if !at.is_null() {
            return at;
        }
    }
    std::ptr::null_mut()
}

// SAFETY: every block is the inner allocator's; a call it refused gave
// nothing and left the old block as it was, so it may be made again.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Insisting<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        again(layout.size(), || unsafe { self.0.alloc(layout) })
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        again(layout.size(), || unsafe { self.0.alloc_zeroed(layout) })
    }

    #[inline]
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { self.0.dealloc(at, layout) };
    }

    #[inline]
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        again(size, || unsafe { self.0.realloc(at, layout, size) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_block_is_asked_for_until_it_is_there_or_the_time_is_over() {
        let block = 8 as *mut u8;
        let mut asks = 0;
        let mut ask = || {
            asks += 1;
            if asks == 3 { block } else { std::ptr::null_mut() }
        };
        assert_eq!(refused(64, &mut ask, |_, _| true), block);
        assert_eq!(asks, 3);
        let mut asks = 0;
        let mut never = || {
            asks += 1;
            std::ptr::null_mut()
        };
        assert!(refused(64, &mut never, |_, tries| tries < 5).is_null());
        assert_eq!(asks, 5);
    }
}
