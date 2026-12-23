//! Storage for tables' lists of host view slots that a bind names by offset alone: words
//! published once, in memory the card reads, and never written again while anything may read
//! them.
//!
//! A stage reads its tables' lists out of one raw buffer view by a byte offset per table
//! (`larp_shader::emit::SLOT_TABLES`). Lists built into a command list's own scratch memory are
//! written again for every list that binds the table. A span here is written by whoever
//! produces the table's words and then only named: by any list, on any thread, for as long as
//! it is held.
//!
//! The words lie in one range of memory cut into pages. A writer ([`Writer`], one per producing
//! thread) fills its open page from the front and never goes back: a span is whole before its
//! handle exists, and no word of it changes afterwards. A page is held by its writer while it is
//! open, by each published table that keeps a span in it and by each command list that named one
//! of its spans ([`Spans::hold`], until the list's submissions have finished or it is reset).
//! When the last hold goes the page is free, and its generation moves: a handle to a span of the
//! page as it was is refused from then on ([`Spans::hold`] says so), whatever lies at its place
//! now. Nothing waits: with no free page [`Spans::publish`] gives none and the caller builds the
//! table's list as before.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};

/// A published list: where its words lie (in words from the range's start), how many, and the
/// page and generation they were written under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) offset: u32,
    pub(crate) len: u32,
    page: u32,
    generation: u32,
}

impl Span {
    /// The page a hold of the span is a hold of ([`Spans::release`]).
    pub(crate) fn page(&self) -> u32 {
        self.page
    }
}

struct Page {
    /// Holds: the writer's while it is open, the published tables', the lists'. 0: free.
    holds: AtomicU32,
    /// Moved each time the page is freed.
    generation: AtomicU32,
}

/// A producing thread's open page and how much of it is written.
#[derive(Default)]
pub(crate) struct Writer {
    page: Option<u32>,
    used: u32,
}

pub(crate) struct Spans {
    base: *mut u32,
    page_words: u32,
    pages: Box<[Page]>,
    free: Mutex<Vec<u32>>,
    /// Pages in use now and at most, words published, and publishes refused for want of a page.
    in_use: AtomicU32,
    peak: AtomicU32,
    published: AtomicU64,
    refused: AtomicU64,
    /// That no page was free was said.
    full: std::sync::Once,
}

// SAFETY: the words of a page are written by its one writer before a span's handle exists and
// only read afterwards.
unsafe impl Send for Spans {}
// SAFETY: as above.
unsafe impl Sync for Spans {}

impl Spans {
    /// Over `pages` pages of `page_words` words each at `base`, which outlives it.
    ///
    /// # Safety
    /// `base` is valid for writes of `pages * page_words` words for the life of the value, and
    /// nothing else writes there.
    pub(crate) unsafe fn new(base: *mut u32, pages: u32, page_words: u32) -> Spans {
        Spans {
            base,
            page_words,
            pages: (0..pages).map(|_| Page { holds: AtomicU32::new(0), generation: AtomicU32::new(1) }).collect(),
            // (Handed out from the lowest: the range's front stays warm.)
            free: Mutex::new((0..pages).rev().collect()),
            in_use: AtomicU32::new(0),
            peak: AtomicU32::new(0),
            published: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            full: std::sync::Once::new(),
        }
    }

    /// `words` written as a span of `w`'s page, whole before this returns. None for a list
    /// longer than a page, or with no page free (counted): the caller's own path builds it.
    /// The span is not held: its publisher holds it next ([`Spans::hold`]), before `w` writes
    /// again.
    pub(crate) fn publish(&self, w: &mut Writer, words: &[u32]) -> Option<Span> {
        let (span, at) = self.room(w, words.len())?;
        // SAFETY: `len` words of the writer's own page past what it has written, within the
        // range ([`Spans::new`]); no handle to them exists yet.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), at, words.len()) };
        Some(span)
    }

    /// Room for `n` words as a span of `w`'s page, as [`Spans::publish`] gives one, and where
    /// they lie: the caller writes all `n` before it names the span to anything, and never
    /// after. None as for [`Spans::publish`].
    pub(crate) fn room(&self, w: &mut Writer, n: usize) -> Option<(Span, *mut u32)> {
        let len = u32::try_from(n).ok().filter(|&n| n != 0 && n <= self.page_words)?;
        if w.page.is_none_or(|_| w.used + len > self.page_words) {
            self.close(w);
            let Some(page) = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
                self.refused.fetch_add(1, Relaxed);
                self.full.call_once(|| {
                    tracing::warn!(
                        pages = self.pages.len(),
                        "descriptor tables: no page free for published lists: binds build theirs in scratch memory until \
                         pages come back (said once; counted with the frame-rate line)"
                    );
                });
                return None;
            };
            // (The writer's hold: free pages have none, so nothing else holds or reads it.)
            self.pages[page as usize].holds.store(1, Relaxed);
            let now = self.in_use.fetch_add(1, Relaxed) + 1;
            self.peak.fetch_max(now, Relaxed);
            (w.page, w.used) = (Some(page), 0);
        }
        let page = w.page?;
        let offset = page * self.page_words + w.used;
        w.used += len;
        self.published.fetch_add(u64::from(len), Relaxed);
        // SAFETY: within the range ([`Spans::new`]), past what the writer has written.
        let at = unsafe { self.base.add(offset as usize) };
        Some((Span { offset, len, page, generation: self.pages[page as usize].generation.load(Acquire) }, at))
    }

    /// The words of a span held now, as they were written. (The memory may be the card's or
    /// combined for writes: a slow read, for what is rare.)
    pub(crate) fn words(&self, span: &Span) -> &[u32] {
        self.words_from(span.offset, span.len)
    }

    /// [`Spans::words`] of the span `len` words long at `offset`, which the caller holds;
    /// empty past the range.
    pub(crate) fn words_from(&self, offset: u32, len: u32) -> &[u32] {
        if u64::from(offset) + u64::from(len) > self.pages.len() as u64 * u64::from(self.page_words) {
            return &[];
        }
        // SAFETY: within the range; a span's words, whole since before its handle existed.
        unsafe { std::slice::from_raw_parts(self.base.add(offset as usize), len as usize) }
    }

    /// The longest span a page takes.
    pub(crate) fn page_words(&self) -> u32 {
        self.page_words
    }

    /// The writer writes no more into its page (a thread that ends, a page that is full).
    pub(crate) fn close(&self, w: &mut Writer) {
        if let Some(page) = w.page.take() {
            self.release(page);
        }
        w.used = 0;
    }

    /// A hold of `span`'s page for one more reader, if the span is still the one published:
    /// false for a span of a page freed since (its words may be another list's now).
    pub(crate) fn hold(&self, span: &Span) -> bool {
        let Some(page) = self.pages.get(span.page as usize) else {
            return false;
        };
        let mut holds = page.holds.load(Acquire);
        loop {
            // (A page with no hold is free or about to be: not taken back.)
            if holds == 0 || page.generation.load(Acquire) != span.generation {
                return false;
            }
            match page.holds.compare_exchange_weak(holds, holds + 1, AcqRel, Acquire) {
                // The generation moves only at 0 holds, and this hold was added to more.
                Ok(_) => return true,
                Err(now) => holds = now,
            }
        }
    }

    /// A hold of `page` given back ([`Span::page`]); the last frees the page.
    pub(crate) fn release(&self, page: u32) {
        let Some(p) = self.pages.get(page as usize) else {
            return;
        };
        if p.holds.fetch_sub(1, AcqRel) == 1 {
            // (Before it is handed out again: a stale span is refused from here on.)
            p.generation.fetch_add(1, AcqRel);
            self.in_use.fetch_sub(1, Relaxed);
            self.free.lock().unwrap_or_else(|e| e.into_inner()).push(page);
        }
    }

    /// Pages in use now and at most so far, words published and publishes refused since the
    /// last call.
    pub(crate) fn counts(&self) -> (u32, u32, u64, u64) {
        (self.in_use.load(Relaxed), self.peak.load(Relaxed), self.published.swap(0, Relaxed), self.refused.swap(0, Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::{Spans, Writer};

    fn spans(pages: u32, page_words: u32) -> (Spans, Vec<u32>) {
        let mut memory = vec![0u32; (pages * page_words) as usize];
        // SAFETY: the vector outlives the value in each test and is not touched otherwise.
        (unsafe { Spans::new(memory.as_mut_ptr(), pages, page_words) }, memory)
    }

    #[test]
    fn a_span_is_whole_when_published_and_lies_where_its_offset_says() {
        let (s, memory) = spans(4, 16);
        let mut w = Writer::default();
        let a = s.publish(&mut w, &[1, 2, 3]).unwrap();
        let b = s.publish(&mut w, &[4, 5]).unwrap();
        assert_eq!((a.offset, a.len, b.offset, b.len), (0, 3, 3, 2));
        assert_eq!(s.words(&a), [1, 2, 3]);
        assert_eq!(&memory[..5], [1, 2, 3, 4, 5]);
        // A list that does not fit what is left of the page begins the next page (the first
        // stays its reader's); one longer than a page, or empty, is the caller's to build.
        assert!(s.hold(&a));
        let c = s.publish(&mut w, &[7; 12]).unwrap();
        assert_eq!(c.offset, 16);
        assert_eq!(s.words(&a), [1, 2, 3]);
        assert!(s.publish(&mut w, &[0; 17]).is_none());
        assert!(s.publish(&mut w, &[]).is_none());
        assert_eq!(s.counts().0, 2);
        // With no reader left the first page is free again; the writer's page is not.
        s.release(a.page());
        assert_eq!(s.counts().0, 1);
    }

    #[test]
    fn a_held_page_is_not_written_again_until_its_last_reader_lets_go() {
        let (s, _memory) = spans(2, 4);
        let mut w = Writer::default();
        let a = s.publish(&mut w, &[1, 2, 3, 4]).unwrap();
        // A published table and a command list hold it.
        assert!(s.hold(&a) && s.hold(&a));
        // The writer moves on to the second page, then finds none free.
        let b = s.publish(&mut w, &[5, 6, 7, 8]).unwrap();
        assert!(s.hold(&b));
        assert!(s.publish(&mut w, &[9]).is_none());
        assert_eq!(s.counts().3, 1);
        assert_eq!(s.words(&a), [1, 2, 3, 4]);
        // The table is replaced; the list still runs: its words stand.
        s.release(a.page());
        assert!(s.publish(&mut w, &[9]).is_none());
        assert_eq!(s.words(&a), [1, 2, 3, 4]);
        // The list's submissions finish (or it is reset, cancelled): the page is written anew.
        s.release(a.page());
        let c = s.publish(&mut w, &[9]).unwrap();
        assert_eq!(c.page(), a.page());
        assert_eq!(s.words(&c), [9]);
    }

    #[test]
    fn a_span_of_a_page_freed_since_is_refused_whatever_lies_there_now() {
        let (s, _memory) = spans(1, 4);
        let mut w = Writer::default();
        let old = s.publish(&mut w, &[1, 2]).unwrap();
        assert!(s.hold(&old));
        s.close(&mut w);
        s.release(old.page());
        // Free: not taken back, even before anything is written there.
        assert!(!s.hold(&old));
        // The same words at the same place, published again: another span.
        let new = s.publish(&mut w, &[1, 2]).unwrap();
        assert_eq!((new.offset, new.len), (old.offset, old.len));
        assert_ne!(new, old);
        assert!(!s.hold(&old));
        assert!(s.hold(&new));
    }

    #[test]
    fn holds_and_releases_from_many_threads_free_a_page_exactly_once() {
        let (s, _memory) = spans(2, 8);
        let mut w = Writer::default();
        let a = s.publish(&mut w, &[1; 8]).unwrap();
        assert!(s.hold(&a));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..20_000 {
                        if s.hold(&a) {
                            assert_eq!(s.words(&a), [1; 8]);
                            s.release(a.page());
                        }
                    }
                });
            }
        });
        // The writer's hold and the first reader's are left.
        s.close(&mut w);
        assert_eq!(s.counts().0, 1);
        s.release(a.page());
        assert_eq!(s.counts().0, 0);
        assert!(!s.hold(&a));
        assert_eq!(s.free.lock().unwrap().len(), 2);
    }
}
