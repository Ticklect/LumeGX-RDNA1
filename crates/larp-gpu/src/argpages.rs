//! What a written-down call points to, copied into pages of its list's own (`crate::thin`,
//! `LARP_LIST_THIN_PAGES`).
//!
//! A call written down keeps copies of what its arguments point to (root constants, viewports,
//! barrier groups, targets), as the caller may let go of them at its return
//! (`crate::argcopy::own_all`). Copied one allocation each, the title's thread allocates
//! some thousands of small blocks a frame and the pool's threads free them after recording: a
//! cross-thread allocate and free per copied range. Here they are copied into the list's
//! [`Pages`] instead, in order, 16-byte aligned: a page is never moved or freed while the
//! stream that points into it exists, and the pages go with the stream to the thread that
//! records it and come back for the list's next recording, emptied (the ops' vector does the
//! same, `crate::thin::OnList::kept`). Nothing is allocated once a list's pages have grown to
//! its recordings' size.
//!
//! Bounds: a list keeps at most [`KEEP`] pages between recordings; a copy larger than a page
//! has a block of its own for its recording.

/// A page's size in 16-byte units (8 KiB).
pub(crate) const PAGE_UNITS: usize = 512;
/// The most pages a list keeps between recordings (32 KiB).
pub(crate) const KEEP: usize = 4;

/// The bytes all lists' pages and large blocks hold, and the most since the last report.
static HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn held_add(bytes: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let now = HELD.fetch_add(bytes, Relaxed) + bytes;
    PEAK.fetch_max(now, Relaxed);
}

fn held_sub(bytes: usize) {
    HELD.fetch_sub(bytes, std::sync::atomic::Ordering::Relaxed);
}

/// The most bytes all lists' pages held since the last call, which starts the next span at
/// what they hold now.
pub(crate) fn peak_taken() -> usize {
    use std::sync::atomic::Ordering::Relaxed;
    PEAK.swap(HELD.load(Relaxed), Relaxed)
}

/// A page, by its address: made and freed here, written only in units not handed out yet.
struct Page(*mut [u128; PAGE_UNITS]);

impl Page {
    fn new() -> Page {
        held_add(PAGE_UNITS * 16);
        Page(Box::into_raw(Box::new([0; PAGE_UNITS])))
    }

    /// The address of unit `unit`.
    fn at(&self, unit: usize) -> *mut u8 {
        // SAFETY: `unit` is at most a page's units (the end), inside the page's one allocation.
        unsafe { self.0.cast::<u128>().add(unit) }.cast()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: made by `Page::new`, freed once.
        drop(unsafe { Box::from_raw(self.0) });
        held_sub(PAGE_UNITS * 16);
    }
}

/// The pages of one recording: those filled, the one being filled and how far, and the
/// blocks of copies too large for a page.
#[derive(Default)]
pub(crate) struct Pages {
    pages: Vec<Page>,
    /// Index of the page being filled in `pages`, and the units used of it.
    at: usize,
    used: usize,
    large: Vec<Box<[u128]>>,
}

impl Drop for Pages {
    fn drop(&mut self) {
        // (Its pages count themselves off as they drop.)
        held_sub(self.large.iter().map(|b| b.len() * 16).sum());
    }
}

// SAFETY: plain memory, handed whole from the recording thread to the one that records the
// stream and back (`crate::thin`).
unsafe impl Send for Pages {}

impl Pages {
    /// Room for `bytes` bytes, 16-byte aligned, that stays where it is until [`Pages::reset`]
    /// or the drop.
    pub(crate) fn room(&mut self, bytes: usize) -> *mut u8 {
        let units = bytes.div_ceil(16).max(1);
        if units > PAGE_UNITS {
            let mut block = vec![0u128; units].into_boxed_slice();
            held_add(units * 16);
            let at = block.as_mut_ptr().cast::<u8>();
            self.large.push(block);
            return at;
        }
        if self.pages.is_empty() || self.used + units > PAGE_UNITS {
            if !self.pages.is_empty() {
                self.at += 1;
            }
            self.used = 0;
            if self.at == self.pages.len() {
                self.pages.push(Page::new());
            }
        }
        // (`used + units` units lie in the page.)
        let at = self.pages[self.at].at(self.used);
        self.used += units;
        at
    }

    /// A copy of the `bytes` bytes at `from`: its address.
    ///
    /// # Safety
    /// `from` is readable for `bytes` bytes.
    pub(crate) unsafe fn copy(&mut self, from: *const u8, bytes: usize) -> u64 {
        let to = self.room(bytes);
        // SAFETY: the caller's; `to` has room for `bytes`.
        unsafe { std::ptr::copy_nonoverlapping(from, to, bytes) };
        to as u64
    }

    /// Empty for the next recording: nothing that pointed into it is used again. Keeps up to
    /// [`KEEP`] pages and no large block.
    pub(crate) fn reset(&mut self) {
        self.pages.truncate(KEEP);
        held_sub(self.large.iter().map(|b| b.len() * 16).sum());
        self.large.clear();
        (self.at, self.used) = (0, 0);
    }

    /// Whether it holds no page at all (a list's first recording, or pages not given back yet).
    pub(crate) fn is_bare(&self) -> bool {
        self.pages.is_empty() && self.large.is_empty()
    }

    /// The pages it holds, and the bytes of its large blocks.
    #[cfg(test)]
    pub(crate) fn held(&self) -> (usize, usize) {
        (self.pages.len(), self.large.iter().map(|b| b.len() * 16).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_are_aligned_in_order_and_stay_where_they_are_as_pages_are_added() {
        let mut p = Pages::default();
        let mut made = Vec::new();
        for n in 0..2000usize {
            let bytes = 1 + n % 100;
            let src: Vec<u8> = (0..bytes).map(|i| (i + n) as u8).collect();
            // SAFETY: `src` holds `bytes` bytes.
            let at = unsafe { p.copy(src.as_ptr(), bytes) };
            assert_eq!(at % 16, 0);
            made.push((at, src));
        }
        assert!(p.held().0 > 1, "more than one page");
        for (at, src) in &made {
            // SAFETY: room the pages still hold.
            let got = unsafe { std::slice::from_raw_parts(*at as *const u8, src.len()) };
            assert_eq!(got, &src[..]);
        }
    }

    #[test]
    fn a_copy_larger_than_a_page_has_its_own_block_for_one_recording() {
        let mut p = Pages::default();
        let src = vec![7u8; PAGE_UNITS * 16 + 1];
        // SAFETY: as above.
        let at = unsafe { p.copy(src.as_ptr(), src.len()) };
        // SAFETY: as above.
        assert!(unsafe { std::slice::from_raw_parts(at as *const u8, src.len()) }.iter().all(|&b| b == 7));
        assert_eq!(p.held().1, (PAGE_UNITS + 1) * 16);
        p.reset();
        assert_eq!(p.held().1, 0);
    }

    #[test]
    fn a_reset_reuses_the_pages_and_keeps_at_most_keep() {
        let mut p = Pages::default();
        let first = p.room(16) as usize;
        for _ in 0..(KEEP + 3) * PAGE_UNITS {
            p.room(16);
        }
        assert!(p.held().0 > KEEP);
        p.reset();
        assert_eq!(p.held().0, KEEP);
        // The next recording starts on the same first page: nothing allocated.
        assert_eq!(p.room(16) as usize, first);
        let mut fresh = Pages::default();
        assert!(fresh.is_bare());
        fresh.room(1);
        assert!(!fresh.is_bare());
    }

    #[test]
    fn a_copy_that_does_not_fit_the_page_left_goes_to_the_next() {
        let mut p = Pages::default();
        p.room((PAGE_UNITS - 1) * 16);
        let next = p.room(32) as usize;
        assert_eq!(p.held().0, 2);
        // A unit was left on the first page: the next one-unit copy is on the second.
        let after = p.room(16) as usize;
        assert_eq!(after, next + 32);
    }
}
