//! Tables whose lists of host view slots are published once, where the title writes the
//! table, and named by a bind with an offset alone (`LARP_TABLE_DIRECT`, on; `0` turns it off).
//!
//! A translated stage reads a table's list out of the raw buffer `t<SLOT_TABLES>` at the offset
//! its user-data dword gives (`larp_shader::emit`): any buffer of words and an offset is the
//! whole contract. Without this every bind builds the list again, entry by entry, into its
//! command list's scratch memory (`crate::draw`'s `stand`, `list_entry`).
//!
//! **Where the words are made.** A transient table is filled whole by the title in one call
//! (`crate::tablefill::filled`), which the title's thread only notes, as before. At the first
//! bind of that fill, where the bind is recorded (a thread of the layer's with
//! `LARP_LIST_THIN`, the title's without), one pass over the layout's entries reads each record
//! the fill copied, which stands until the list is submitted, and gives its word with one look
//! and no lock ([`facts`]); every later bind of the fill names that span:
//! - bytes and constants of the fed heap: their place in the heap view, which stands for the
//!   run;
//! - a view a table entry keeps (`crate::descriptor::stage`): the staged slot its entry's word
//!   holds, which the entry number in the record leads to. Whether the slot stays that view
//!   is the order of lists' (`stage::Live`): every way a slot a look gave stops being that
//!   view moves `stage::moved` first, and its slot is given back only once no list live
//!   before that is live. The pass reads the count before it looks; a bind takes the words
//!   once its list is live and the count is still the one read ([`Pub::moved`]), else the
//!   table is published again there. So a word a list names stands for that list's life with
//!   nothing held per entry, as a built list's does;
//! - the null slot where the layout names a slot with no view.
//!
//! What has no such word, or one that is the list's own (constants read through a view of
//! the list's, a view not staged yet, a view staging refused), is an exception
//! ([`Parts::exceptions`]): a transient table's are resolved with the builder's own resolver
//! for the list whose bind publishes it, before the span is written, so the span is whole for
//! that list ([`Completion`]); any other list, and a persistent table's every list, resolves
//! them for itself and reads a copy of the span with those words in place, in memory of its
//! own. A view of per-frame
//! memory or of placed memory is looked at again once the list is live ([`Parts::verify`]).
//! A persistent table is published the same way at the first bind after a write into it or a
//! move of the count (`crate::tablefill::writes`), once, for every list: a span is never
//! written again ([`crate::tablespans`]), a changed table gets a fresh one.
//!
//! **What a list still does.** The words carry no right to skip a list's work for what an
//! entry reads: the entries whose views need it ([`Parts::needs`]) are owed at the list's
//! first read and go through the builder's `read_entry` as a standing list's owed entries do,
//! its bits and counts included ([`Duties`]); the fed heap's copy is asked for as a build
//! asks it.
//!
//! **Storage.** One buffer the card reads, in pages ([`crate::tablespans`]), with one raw view
//! in each view heap that a stage reads every table of its bind through: the lists a bind
//! still builds lie there too (`crate::draw`'s `place`), so nothing is copied into one chunk.
//! It is upload memory where the host has no card memory mapped for it. A page goes back once
//! its writer, every published table and every command list that named one of its spans let
//! go: a list at its reset or release, after its submissions finished ([`Holds`]). A span
//! whose page was freed since is refused. With no page free a bind builds its list as before.
//!
//! Counted by bind and printed with the frame-rate line: tables bound so, tables built as
//! before by why, exceptions resolved, spans published again, words published, pages in use.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::descriptor::View;
use crate::tablefill::{self, Described};
use crate::tablespans::{Span, Spans, Writer};

/// 2 until asked for; 0 off, 1 on.
static ON: AtomicU8 = AtomicU8::new(2);

/// Whether tables' lists are published and bound by offset (`LARP_TABLE_DIRECT`, on unless `0`). Off in
/// diagnostics builds, whose checks read the lists a bind builds.
#[inline]
pub(crate) fn on() -> bool {
    match ON.load(Relaxed) {
        2 => {
            let on = !cfg!(feature = "diagnostics") && crate::perf_flags::speed_on("LARP_TABLE_DIRECT");
            ON.store(u8::from(on), Relaxed);
            if on {
                tracing::info!("descriptor tables: lists published where the title writes them, bound by offset (LARP_TABLE_DIRECT)");
            }
            on
        }
        on => on == 1,
    }
}

/// Words in a page, pages in the buffer: 8 KiB pages, 16 MiB. The most in use
/// at once in any recorded session were 1,277 (it was 8,192 pages). A bind that finds no
/// page free loses nothing but its published list: it builds the list in its
/// command list's scratch memory, and pages come back as lists are reset
/// (`Spans::room`, `crate::draw`'s `place`). Said once.
const PAGE_WORDS: u32 = 2048;
const PAGES: u32 = 2048;

struct Arena {
    spans: Spans,
    buffer: ID3D12Resource,
    /// The buffer's raw view in each host view heap, by the heap: its slot (taken while the heap stands).
    views: Mutex<Vec<(usize, u32)>>,
}

// SAFETY: a D3D12 resource (free-threaded) and its mapping, written as `Spans` says.
unsafe impl Send for Arena {}
// SAFETY: as above.
unsafe impl Sync for Arena {}

static ARENA: OnceLock<Option<&'static Arena>> = OnceLock::new();

/// The buffer, made at the first ask once the host is there; none if it cannot be made.
fn arena() -> Option<&'static Arena> {
    if let Some(a) = ARENA.get() {
        return *a;
    }
    crate::host::host()?;
    *ARENA.get_or_init(|| {
        let bytes = u64::from(PAGES) * u64::from(PAGE_WORDS) * 4;
        let Some((buffer, data)) = crate::host::arena_buffer(bytes) else {
            tracing::warn!("descriptor tables: no buffer for published lists, every bind builds its lists (LARP_TABLE_DIRECT)");
            return None;
        };
        // SAFETY: the buffer's mapping, `bytes` long, lives with the buffer, which the arena
        // holds for the run; nothing else writes it.
        let spans = unsafe { Spans::new(data.cast(), PAGES, PAGE_WORDS) };
        Some(&*Box::leak(Box::new(Arena { spans, buffer, views: Mutex::default() })))
    })
}

/// The pages, for the holds of [`Pub`] and [`Holds`].
fn spans() -> Option<&'static Spans> {
    arena().map(|a| &a.spans)
}

/// The slot of the buffer's raw view in host view heap `host`, made at its first ask: what a
/// stage reads its tables' lists through. None without the buffer or a free slot.
pub(crate) fn view_in(host: &crate::descriptor::host::HostHeap) -> Option<u32> {
    let a = arena()?;
    let key = std::ptr::from_ref(host) as usize;
    let mut views = a.views.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, slot)) = views.iter().find(|v| v.0 == key) {
        return Some(slot);
    }
    // (Never given back: the view stands while the heap does, [`heap_ended`].)
    let slot = host.dynamic(1)?;
    host.raw_at(slot, &a.buffer, 0, u64::from(PAGES) * u64::from(PAGE_WORDS) * 4);
    views.push((key, slot));
    Some(slot)
}

/// The host heap at address `heap` ends, its views with it: the next heap may
/// lie at the same address, and would have been given a slot with no such view.
pub(crate) fn heap_ended(heap: usize) {
    if let Some(Some(a)) = ARENA.get() {
        a.views.lock().unwrap_or_else(|e| e.into_inner()).retain(|v| v.0 != heap);
    }
}

/// Whether a view in the host heap at address `heap` is noted.
#[cfg(test)]
pub(crate) fn has_view_in(heap: usize) -> bool {
    arena().is_some_and(|a| a.views.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|v| v.0 == heap))
}

/// The `len` words at `offset` of a span held now (a slow read: for what is rare).
pub(crate) fn words_from(offset: u32, len: usize) -> &'static [u32] {
    spans().map_or(&[], |s| s.words_from(offset, len as u32))
}

/// A writer's page given back when its owner goes (a thread, a draw state).
#[derive(Default)]
pub(crate) struct OwnWriter(pub(crate) Writer);

impl Drop for OwnWriter {
    fn drop(&mut self) {
        if let Some(s) = spans() {
            s.close(&mut self.0);
        }
    }
}

impl OwnWriter {
    /// Room for `n` words, as `Spans::room`.
    pub(crate) fn room(&mut self, n: usize) -> Option<(Span, *mut u32)> {
        spans()?.room(&mut self.0, n)
    }

    pub(crate) fn publish(&mut self, words: &[u32]) -> Option<Span> {
        spans()?.publish(&mut self.0, words)
    }
}

/// A hold of `span` for one more reader; false if its page was freed since.
pub(crate) fn hold(span: &Span) -> bool {
    spans().is_some_and(|s| s.hold(span))
}

/// The pages a command list's draws read published lists in, held until the list's
/// submissions finished, or it is reset or released (`HostList::clear`), or dropped.
#[derive(Default)]
pub(crate) struct Holds(Mutex<Vec<u32>>);

impl Holds {
    /// A hold the caller took (`hold`) is the list's from now on.
    pub(crate) fn add(&self, page: u32) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(page);
    }

    /// Every hold given back.
    pub(crate) fn release_all(&self) {
        self.release_to(spans());
    }

    /// Every hold given back to `spans` (the buffer's).
    fn release_to(&self, spans: Option<&Spans>) {
        let pages = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        if pages.is_empty() {
            return;
        }
        if let Some(s) = spans {
            for page in pages {
                s.release(page);
            }
        }
    }

    /// The holds now.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl Drop for Holds {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// What an entry's record gives at publication ([`resolve`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resolved {
    /// A word no list has work for.
    Word(u32),
    /// A staged view's slot whose view needs a list's work at a read.
    Need(u32),
    /// A slot looked at again once the list is live, then as [`Resolved::Need`].
    Verify(u32),
    /// The place of bytes or constants of the fed heap, which the list asks the copy for.
    Fed { word: u32, at: u64, len: u32, bytes: bool },
    /// Resolved by each list for itself.
    Exception,
}

/// What a record is, as one look finds it ([`facts`]), for [`resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Facts {
    /// No view: the null slot.
    Nothing,
    /// Bytes of the fed heap, and their place in the heap view if it shows them.
    Bytes { at: u64, len: u32, place: Option<u32> },
    /// A staged slot: of a view of per-frame memory carried in the record (`carried`), of a
    /// table entry's view (`entry`, else of placed memory or a mip handle).
    Staged { index: u32, carried: bool, entry: bool },
    /// A view with no staged slot now.
    NotStaged,
    /// Constants, and their place in the heap view if the fed heap shows them there.
    Constants { address: u64, size: u32, place: Option<u32> },
    /// Any other view.
    Other,
}

/// The word an entry gets from `facts`, as the builder's resolver
/// gives it (`crate::draw`'s `list_entry`, `bytes_of`, `table_constants`): `null` is the
/// heap's null slot.
pub(crate) fn resolve(facts: Facts, null: u32) -> Resolved {
    use larp_shader::emit::{BYTES_IN_HEAP, CONSTANTS_IN_HEAP};
    match facts {
        Facts::Nothing => Resolved::Word(null),
        Facts::Bytes { at, len, place: Some(units) } => Resolved::Fed { word: BYTES_IN_HEAP | units, at, len, bytes: true },
        Facts::Staged { index, carried, entry, .. } if carried || !entry => Resolved::Verify(index),
        Facts::Staged { index, .. } => Resolved::Need(index),
        Facts::Constants { address, size, place: Some(units) } if address != 0 && size != 0 => {
            Resolved::Fed { word: CONSTANTS_IN_HEAP | units, at: address, len: size, bytes: false }
        }
        Facts::Bytes { place: None, .. } | Facts::NotStaged | Facts::Constants { .. } | Facts::Other => Resolved::Exception,
    }
}

/// What a list needs to know of a published span beside its words.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Parts {
    /// Entries (as `crate::tablefill::entries` gives them) whose staged view needs a list's
    /// work at a read, with their words, by entry index.
    pub(crate) needs: Vec<(u32, u32)>,
    /// Entries whose slot is looked at again once a list is live, with their words.
    pub(crate) verify: Vec<(u32, u32)>,
    /// Entries each list resolves itself.
    pub(crate) exceptions: Vec<u32>,
    /// By entry index, a bit each: words that name bytes of the fed heap by their place.
    pub(crate) bytes: Vec<u64>,
    /// The fed heap's bytes the entries read (address, length, bytes or constants): asked of
    /// its copy by each list as a build asks (with `LARP_FED_ONCE` the first alone).
    pub(crate) fed: Vec<(u64, u32, bool)>,
}

impl Parts {
    fn clear(&mut self) {
        self.needs.clear();
        self.verify.clear();
        self.exceptions.clear();
        self.bytes.clear();
        self.fed.clear();
    }
}

/// Lays out a table's list: `words` the null slot past the entries, each entry of
/// `entries` below `in_heap` resolved by `of`, the rest in `parts`. One pass, nothing looked
/// up twice. `len`: the list's length (the table's size, at least 1).
pub(crate) fn lay(
    entries: &[u32],
    len: usize,
    in_heap: u32,
    null: u32,
    fed_once: bool,
    words: &mut Vec<u32>,
    parts: &mut Parts,
    mut of: impl FnMut(u32) -> Resolved,
) {
    words.clear();
    words.resize(len, null);
    parts.clear();
    parts.bytes.resize(len.div_ceil(64), 0);
    for &e in entries {
        let k = e & tablefill::INDEX;
        if k >= in_heap || k as usize >= len {
            continue;
        }
        let at = k as usize;
        match of(e) {
            Resolved::Word(w) => words[at] = w,
            Resolved::Need(w) => {
                words[at] = w;
                parts.needs.push((e, w));
            }
            Resolved::Verify(w) => {
                words[at] = w;
                parts.verify.push((e, w));
            }
            Resolved::Fed { word, at: address, len, bytes } => {
                words[at] = word;
                if bytes {
                    parts.bytes[at / 64] |= 1 << (at % 64);
                }
                if !fed_once || parts.fed.is_empty() {
                    parts.fed.push((address, len, bytes));
                }
            }
            Resolved::Exception => parts.exceptions.push(e),
        }
    }
    parts.needs.sort_unstable_by_key(|&(e, _)| e & tablefill::INDEX);
}

/// A published list ([`publish`]): its span, held while this is, and what a list needs of it.
pub(crate) struct Pub {
    pub(crate) span: Span,
    /// Never another's: what a list's [`Duties`] stand under.
    pub(crate) id: u64,
    /// The title's view heap (its pointer) and the table's address.
    pub(crate) heap: usize,
    pub(crate) table: u64,
    /// A transient table's layout (0 persistent).
    pub(crate) layout: u64,
    /// `stage::moved` read before the pass looked at any slot.
    pub(crate) moved: u64,
    /// A persistent table's count of writes before the pass read its records (0 transient).
    pub(crate) writes: u64,
    pub(crate) parts: Parts,
    /// The words, kept where a list may need a copy of its own (exceptions, entries looked at
    /// again).
    pub(crate) words: Option<Box<[u32]>>,
    /// With `LARP_ACCESS_GROUPS`, a persistent table's: its entries with a list's work
    /// (`crate::access`), shared by every list. None with no such entry; a transient table's
    /// are a list-local group, found by its members at the bind ([`bind`]).
    pub(crate) group: Option<Arc<crate::access::AccessGroup>>,
    /// A transient table's exceptions resolved at its publication, by the list whose bind
    /// published it, their words in the span ([`Completion`]): (entry, word, owed, read code).
    pub(crate) completed: Box<[Completed]>,
    /// What they were resolved under: the host list, live serial, part, view heap (a
    /// [`Duties`] key without the published list), and the counts then. Another list resolves
    /// them for itself.
    pub(crate) completed_at: Option<((u64, u64, u64, usize), (u64, u64, u64))>,
    /// A persistent table's: by entry index, the 32-byte record each entry with a list's work
    /// (members, entries looked at again, exceptions) was resolved from. A bind's work for an
    /// entry reads that record, so a copy into the table that begins after the list was
    /// selected cannot pair this list's words with another view's work.
    pub(crate) records: Box<[(u32, [u64; 4])]>,
    /// The views of a persistent table's entries, kept from being let go as idle.
    _pins: Vec<crate::descriptor::stage::Pin>,
    spans: &'static Spans,
}

impl Pub {
    /// The record entry `k` was resolved from, if this list kept it (a persistent table's).
    pub(crate) fn record(&self, k: u32) -> Option<&[u64; 4]> {
        self.records.binary_search_by_key(&k, |r| r.0).ok().map(|at| &self.records[at].1)
    }

    /// Whether this persistent table's list is current under the table's change mark `mark`
    /// (`crate::tablefill::mark`), the count of moved slots `moved`, at `table` of heap `heap`:
    /// the mark is the one it was read under and no copy into the table is under way.
    pub(crate) fn current(&self, mark: (u64, bool), moved: u64, table: u64, heap: usize) -> bool {
        mark == (self.writes, false) && self.moved == moved && self.table == table && self.heap == heap
    }
}

impl Drop for Pub {
    fn drop(&mut self) {
        self.spans.release(self.span.page());
    }
}

static IDS: AtomicU64 = AtomicU64::new(1);

/// Pages of `page_words` words for a test, in memory of their own for the run.
#[cfg(test)]
pub(crate) fn test_spans(pages: u32, page_words: u32) -> &'static Spans {
    let memory: &'static mut [u32] = Box::leak(vec![0u32; (pages * page_words) as usize].into_boxed_slice());
    // SAFETY: memory of the run's, written by the pages' writers alone.
    Box::leak(Box::new(unsafe { Spans::new(memory.as_mut_ptr(), pages, page_words) }))
}

/// `words` published by `w` as a list with `parts`, for a test, as [`publish`] holds it.
#[cfg(test)]
pub(crate) fn test_pub(spans: &'static Spans, w: &mut Writer, words: &[u32], parts: Parts) -> Option<Pub> {
    let span = spans.publish(w, words)?;
    spans.hold(&span).then(|| Pub {
        span,
        id: IDS.fetch_add(1, Relaxed),
        heap: 0,
        table: 0,
        layout: 0,
        moved: 0,
        writes: 0,
        parts,
        words: Some(words.into()),
        group: None,
        completed: Box::default(),
        completed_at: None,
        records: Box::default(),
        _pins: Vec::new(),
        spans,
    })
}

thread_local! {
    /// The calling thread's page, and the vectors a pass fills and empties again.
    static WRITER: RefCell<OwnWriter> = RefCell::default();
    static PASS: RefCell<(Vec<u32>, Vec<u32>, Parts)> = RefCell::default();
}

/// Why a table is not published, or a bind builds its list as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Why {
    /// No published list for the table.
    NoList,
    /// No layout, or not a table of the staged view heap.
    NoLayout,
    /// No page or buffer room.
    Room,
    /// The stage moves halves through an entry (a twin of its own).
    Halves,
    /// The stage's program takes an entry named by its bytes' place as a slot alone.
    SlotAlone,
    /// The stage names or selects an entry past the table's size.
    Reach,
    /// An exception needs a single slot and none is free.
    Single,
    /// A persistent table written while its list was read ([`coherent`]).
    Written,
}

const WHYS: usize = Why::Written as usize + 1;
const WHY: [&str; WHYS] = [
    "no published list",
    "no layout or another heap",
    "no room",
    "halves moved through an entry",
    "bytes a program takes as a slot",
    "an entry past the table's size",
    "no single slot for an exception",
    "a table written while it was read",
];

/// An exception resolved at publication ([`Pub::completed`]): entry, word, owed, read code.
pub(crate) type Completed = (u32, u32, bool, u8);

/// A transient table's exceptions resolved where its fill's first bind publishes it, on the
/// list's thread with the list live, before the span exists: the span is then whole for that
/// list and no list copies it for them. `fits`: whether that bind takes the list (its length
/// and the entries named by their bytes' place; else nothing is resolved, as the bind is built
/// as before). `resolve`: the builder's resolver for the binding list (`crate::draw`'s
/// `list_entry`, as [`Work::resolve`]). `at`: what the resolution stands under
/// ([`Pub::completed_at`]).
pub(crate) struct Completion<'a> {
    pub(crate) fits: &'a dyn Fn(usize, &[u64]) -> bool,
    pub(crate) resolve: &'a mut dyn FnMut(u32) -> Option<(u32, bool, u8)>,
    pub(crate) at: ((u64, u64, u64, usize), (u64, u64, u64)),
}

/// `exceptions` resolved by `resolve` into `words`, each at its entry's index; `words`
/// untouched and none if any is not resolved.
pub(crate) fn complete(
    exceptions: &[u32],
    words: &mut [u32],
    mut resolve: impl FnMut(u32) -> Option<(u32, bool, u8)>,
) -> Option<Box<[Completed]>> {
    let mut done = Vec::with_capacity(exceptions.len());
    for &e in exceptions {
        let (word, owed, code) = resolve(e)?;
        done.push((e, word, owed, code));
    }
    for &(e, word, _, _) in &done {
        if let Some(at) = words.get_mut((e & tablefill::INDEX) as usize) {
            *at = word;
        }
    }
    Some(done.into())
}

/// The list of the table at `table` of view heap `heap`, as `described` lays it out, published
/// now on the calling thread: transient, `writes` 0; persistent, the table's count of writes
/// read before. `whole`: read each record whole under the device's writes (a persistent
/// table's, which other threads copy into). `completion`: a transient table's exceptions
/// resolved before the span is written ([`Completion`]).
pub(crate) fn publish(
    described: Described,
    table: u64,
    heap: &crate::descriptor::Heap,
    writes: u64,
    whole: bool,
    completion: Option<Completion<'_>>,
) -> Result<Arc<Pub>, Why> {
    let host = heap.host().ok_or(Why::NoLayout)?;
    if !crate::descriptor::stage::region_in(&host.heap) {
        return Err(Why::NoLayout);
    }
    let spans = spans().ok_or(Why::Room)?;
    // (Before any slot is looked at: [`Pub::moved`].)
    let moved = crate::descriptor::stage::moved();
    let persistent = matches!(described, Described::Persistent(_));
    PASS.with_borrow_mut(|(entries, words, parts)| {
        entries.clear();
        let count = tablefill::entries(described, entries).ok_or(Why::NoLayout)?;
        let in_heap = u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX);
        let null = host.title_null();
        let frame = crate::descriptor::stage::use_frame();
        let mut pins = Vec::new();
        // A persistent table's records of the entries with a list's work, as read now: what a
        // bind's work for them reads, never the table's bytes then (a copy may have begun
        // since, `Pub::records`). A transient table is not written after its fill: its binds
        // read its records in place.
        let mut records = Vec::new();
        lay(entries, count.max(1) as usize, in_heap, null, crate::fedonce::on(), words, parts, |e| {
            let k = e & tablefill::INDEX;
            let handle = table + u64::from(k) * 32;
            let record = if whole {
                crate::descriptor::whole_record(handle)
            } else {
                // SAFETY: an entry of the table in the view heap, 32 bytes, which the calling
                // thread has just filled.
                unsafe { (handle as *const [u64; 4]).read_unaligned() }
            };
            let facts = facts(&record, handle, host, frame, persistent.then_some(&mut pins));
            let resolved = resolve(facts, null);
            if persistent && matches!(resolved, Resolved::Need(_) | Resolved::Verify(_) | Resolved::Exception) {
                records.push((k, record));
            }
            resolved
        });
        records.sort_unstable_by_key(|r| r.0);
        records.dedup_by_key(|r| r.0);
        // A transient table's exceptions resolved now, for the list that binds it, before
        // the span exists: never written after, so whole before anything names it.
        let (mut completed, mut completed_at) = (Box::default(), None);
        if let Some(c) = completion
            && !persistent
            && !parts.exceptions.is_empty()
            && (c.fits)(words.len(), &parts.bytes)
            && let Some(done) = complete(&parts.exceptions, words, c.resolve)
        {
            add(C::Completed, 1);
            add(C::AtPublication, done.len() as u64);
            (completed, completed_at) = (done, Some(c.at));
        }
        let span = WRITER.with_borrow_mut(|w| w.publish(words)).ok_or(Why::Room)?;
        // (The list's own hold; the writer may move on.)
        if !spans.hold(&span) {
            return Err(Why::Room);
        }
        add(C::Published, 1);
        let keep = !parts.exceptions.is_empty() || !parts.verify.is_empty();
        let group = group_for(parts, persistent, crate::access::groups());
        Ok(Arc::new(Pub {
            span,
            id: IDS.fetch_add(1, Relaxed),
            heap: std::ptr::from_ref(heap) as usize,
            table,
            layout: match described {
                Described::Transient(layout) => layout,
                _ => 0,
            },
            moved,
            writes,
            parts: std::mem::take(parts),
            words: keep.then(|| words.as_slice().into()),
            group,
            completed,
            completed_at,
            records: records.into(),
            _pins: pins,
            spans,
        }))
    })
}

/// What one look finds of `record` (at `handle`): no lock, no making. A table entry's staged
/// view is noted used this frame, as a list that names it does; with `pins`, kept from being
/// let go as idle as long as the list.
fn facts(
    record: &[u64; 4],
    handle: u64,
    host: &crate::descriptor::host::HostHeap,
    frame: u64,
    pins: Option<&mut Vec<crate::descriptor::stage::Pin>>,
) -> Facts {
    use crate::descriptor::stage;
    match crate::descriptor::staged_of(record) {
        Some(r) => {
            if let Some((at, len)) = stage::carried_bytes(&r) {
                let place = host.heap_view(at, len).filter(|_| crate::heapfeed::copy_holding(at, u64::from(len)).is_some());
                return Facts::Bytes { at, len, place };
            }
            let Some(q) = stage::quick(&r) else {
                return Facts::NotStaged;
            };
            if !q.carried {
                if let Some(used) = stage::use_of(&r) {
                    used.touch(frame);
                }
                if let Some(pins) = pins
                    && let Some(pin) = stage::pin(&r)
                {
                    pins.push(pin);
                }
            }
            Facts::Staged { index: q.index, carried: q.carried, entry: crate::descriptor::of_entry(&r) }
        }
        None => match crate::descriptor::view(handle) {
            None => Facts::Nothing,
            Some(View::Constant(address, size)) => {
                let place = (address != 0 && size != 0 && crate::heapfeed::holds(address, u64::from(size)))
                    .then(|| host.heap_view(address, size))
                    .flatten()
                    .filter(|_| crate::heapfeed::copy_holding(address, u64::from(size)).is_some());
                Facts::Constants { address, size, place }
            }
            Some(_) => Facts::Other,
        },
    }
}

/// The published lists of persistent tables, by the table's index: the last published.
static PERSISTENT: Mutex<Vec<Option<Arc<Pub>>>> = Mutex::new(Vec::new());

/// The list of persistent table `i` at `table` as it stands under the count `moved` (read by a
/// live list): the one published, or one published now on the calling thread, the thread of
/// the first bind after a write (a write only moves the table's count, `copy_simple`).
///
/// Coherent: the table's change mark (`crate::tablefill::mark`) is read before its records and
/// again after; a list read while a copy into the table was under way or whose count moved is
/// neither installed nor bound ([`coherent`]): read once more, then this bind's table is built
/// as before ([`Why::Written`]). The lock is held only to look up and to install, never
/// across the pass: a title thread's copy into a table takes no lock of a publisher's and
/// waits for nothing (the exclusion is the mark's: `crate::tablefill::writing`, held by
/// `crate::descriptor::copy_simple` from before its byte copy to after its count moves).
pub(crate) fn persistent(i: u32, table: u64, heap: &crate::descriptor::Heap, moved: u64) -> Result<Arc<Pub>, Why> {
    let key = std::ptr::from_ref(heap) as usize;
    {
        let all = PERSISTENT.lock().unwrap_or_else(|e| e.into_inner());
        // (The mark whole: a copy under way is no current list's, [`Pub::current`].)
        if let Some(Some(p)) = all.get(i as usize)
            && p.current(tablefill::mark(i), moved, table, key)
        {
            return Ok(p.clone());
        }
    }
    let p = coherent(|| tablefill::mark(i), |writes| publish(Described::Persistent(i), table, heap, writes, true, None))?;
    add(C::Republished, 1);
    let mut all = PERSISTENT.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() <= i as usize {
        all.resize_with(i as usize + 1, || None);
    }
    // (Another thread's, published under a later count meanwhile, stays.)
    if all[i as usize].as_ref().is_none_or(|q| q.writes <= p.writes) {
        all[i as usize] = Some(p.clone());
    }
    Ok(p)
}

/// `pass` run with the table's count as `mark` gives it before, its result taken only if the
/// mark after is that count with no copy under way, and none was before: tried twice, then
/// [`Why::Written`] (counted torn each time).
pub(crate) fn coherent<R>(mark: impl Fn() -> (u64, bool), mut pass: impl FnMut(u64) -> Result<R, Why>) -> Result<R, Why> {
    for _ in 0..2 {
        let (writes, busy) = mark();
        if !busy {
            let r = pass(writes)?;
            if mark() == (writes, false) {
                return Ok(r);
            }
        }
        add(C::Torn, 1);
    }
    Err(Why::Written)
}

/// A list's work for the entries of a published list ([`Pub`]) it reads, as a standing
/// built list keeps it: owed until done, and owed again when a count it lasted until moves.
#[derive(Default)]
pub(crate) struct Duties {
    /// What it stands under: the published list, the host list, the state's live serial and
    /// part, the view heap.
    pub(crate) key: (u64, u64, u64, u64, usize),
    /// Where the list reads the table's words: in words from the buffer's start.
    pub(crate) offset: u32,
    /// The counts of bits emptied and of locks opened the work stands under.
    pub(crate) counts: (u64, u64, u64),
    /// Entries with work, by index: (entry, word), sorted.
    pub(crate) entries: Vec<(u32, u32)>,
    owed: Vec<u64>,
    /// Done, lasting until bits are emptied; until a lock opens.
    until_counts: Vec<u64>,
    until_opening: Vec<u64>,
    /// With groups, a transient table's: its entries' list-local group in the state
    /// (`crate::access::Groups::local`), found at the first bind.
    local: Option<crate::access::Local>,
    /// Exceptions resolved for this list with their work done, at publication under the counts
    /// the list is begun under or by the list's begin: (entry index, read code). The group asked
    /// at the first bind (list-local or shared) takes them as done for a read (never for an
    /// unordered use), so the first bind does not read them again. Not an entry looked at
    /// again and found moved: it is read as before.
    seed: Vec<(u32, u8)>,
}

/// How long work done stands ([`Duties::done`]), as `crate::draw`'s `Lasts`.
pub(crate) const UNTIL_COUNTS: u8 = 0;
pub(crate) const UNTIL_OPENING: u8 = 1;
pub(crate) const FOR_THE_LIST: u8 = 2;

impl Duties {
    /// Anew under `key` for a list of `len` words, under `counts`, with `entries` owed.
    pub(crate) fn begin(&mut self, key: (u64, u64, u64, u64, usize), len: usize, counts: (u64, u64, u64), entries: &[(u32, u32)]) {
        self.key = key;
        self.counts = counts;
        self.local = None;
        self.seed.clear();
        let n = len.div_ceil(64);
        for v in [&mut self.owed, &mut self.until_counts, &mut self.until_opening] {
            v.clear();
            v.resize(n, 0);
        }
        self.entries.clear();
        self.entries.extend_from_slice(entries);
        for &(e, _) in entries {
            let k = (e & tablefill::INDEX) as usize;
            self.owed[k / 64] |= 1 << (k % 64);
        }
    }

    /// Entry `e` with word `word`, owed or not; how long its work stands if not.
    pub(crate) fn add(&mut self, e: u32, word: u32, owed: bool, lasts: u8) {
        let k = e & tablefill::INDEX;
        match self.entries.binary_search_by_key(&k, |&(e, _)| e & tablefill::INDEX) {
            Ok(at) => self.entries[at] = (e, word),
            Err(at) => self.entries.insert(at, (e, word)),
        }
        if owed {
            self.owe(k);
        } else {
            self.done(k, lasts);
        }
    }

    fn owe(&mut self, k: u32) {
        let k = k as usize;
        if let Some(w) = self.owed.get_mut(k / 64) {
            *w |= 1 << (k % 64);
        }
    }

    /// Entry `k`'s work is done, standing as `lasts` says.
    pub(crate) fn done(&mut self, k: u32, lasts: u8) {
        let (at, bit) = (k as usize / 64, 1u64 << (k % 64));
        let Some(w) = self.owed.get_mut(at) else { return };
        *w &= !bit;
        self.until_counts[at] &= !bit;
        self.until_opening[at] &= !bit;
        match lasts {
            UNTIL_COUNTS => self.until_counts[at] |= bit,
            UNTIL_OPENING => self.until_opening[at] |= bit,
            _ => {}
        }
    }

    /// The counts now: work that lasted until one that moved is owed again.
    pub(crate) fn counts_now(&mut self, counts: (u64, u64, u64)) {
        if counts == self.counts {
            return;
        }
        let emptied = (counts.0, counts.1) != (self.counts.0, self.counts.1);
        let opened = counts.2 != self.counts.2;
        for at in 0..self.owed.len() {
            if emptied {
                self.owed[at] |= std::mem::take(&mut self.until_counts[at]);
            }
            if opened {
                self.owed[at] |= std::mem::take(&mut self.until_opening[at]);
            }
        }
        self.counts = counts;
    }

    /// The owed entries a stage reads, those it names (`bits`) and those it selects (`picks`,
    /// sorted), each once with its word, into `out`.
    pub(crate) fn todo(&self, bits: &[u64], picks: &[u32], out: &mut Vec<(u32, u32)>) {
        out.clear();
        let mut take = |k: u32| {
            if let Ok(at) = self.entries.binary_search_by_key(&k, |&(e, _)| e & tablefill::INDEX) {
                out.push(self.entries[at]);
            }
        };
        for (at, &w) in self.owed.iter().enumerate() {
            let mut both = w & bits.get(at).copied().unwrap_or(0);
            while both != 0 {
                take(at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in picks {
            let (at, bit) = (k as usize / 64, 1u64 << (k % 64));
            let named = bits.get(at).is_some_and(|w| w & bit != 0);
            if !named && self.owed.get(at).is_some_and(|w| w & bit != 0) {
                take(k);
            }
        }
    }

    /// Entry `k` with work, and its word.
    pub(crate) fn entry(&self, k: u32) -> Option<&(u32, u32)> {
        self.entries.binary_search_by_key(&k, |&(e, _)| e & tablefill::INDEX).ok().map(|at| &self.entries[at])
    }

    /// Whether anything is owed at all.
    pub(crate) fn owes(&self) -> bool {
        self.owed.iter().any(|&w| w != 0)
    }
}

/// Whether a stage that reads `bits` and `picks` (sorted) of a table, and takes the entries
/// `alone` (or every entry, `every`) as slots alone, reads an entry named by its bytes' place
/// so (`bytes`): its list must be built with views made for those.
pub(crate) fn slot_alone(bytes: &[u64], alone: &[u64], every: bool, bits: &[u64], picks: &[u32]) -> bool {
    let named = bytes.iter().enumerate().any(|(at, &b)| {
        let alone = if every { !0 } else { alone.get(at).copied().unwrap_or(0) };
        b & alone & bits.get(at).copied().unwrap_or(0) != 0
    });
    named
        || picks.iter().any(|&k| {
            let (at, bit) = (k as usize / 64, 1u64 << (k % 64));
            bytes.get(at).is_some_and(|b| b & bit != 0) && (every || alone.get(at).is_some_and(|a| a & bit != 0))
        })
}

/// The access group of a list's entries with a list's work: those whose staged view needs
/// it, those looked at again, the exceptions (unordered where the layout names them so).
fn group_of(parts: &Parts) -> Arc<crate::access::AccessGroup> {
    use crate::access::{AccessGroup, GroupEntry};
    let entry = |e: u32| GroupEntry {
        slot: e & tablefill::INDEX,
        unordered: e >> tablefill::CLASS_SHIFT & 3 == tablefill::UAV,
        member: true,
    };
    let entries: Vec<GroupEntry> = parts
        .needs
        .iter()
        .chain(&parts.verify)
        .map(|&(e, _)| entry(e))
        .chain(parts.exceptions.iter().map(|&e| entry(e)))
        .collect();
    AccessGroup::of(&entries)
}

/// A published list's shared access group, with groups on (`groups`): a persistent table's
/// with any entry with a list's work. None for a table with no such entry (nothing made,
/// nothing to do at a bind) and for a transient table's (a list-local group, [`bind`]).
pub(crate) fn group_for(parts: &Parts, persistent: bool, groups: bool) -> Option<Arc<crate::access::AccessGroup>> {
    if !groups {
        return None;
    }
    if parts.needs.is_empty() && parts.verify.is_empty() && parts.exceptions.is_empty() {
        add(C::NoGroup, 1);
        return None;
    }
    if !persistent {
        return None;
    }
    add(C::GroupsMade, 1);
    Some(group_of(parts))
}

/// Whether entry `e`'s layout names an unordered access view.
fn unordered_entry(e: u32) -> bool {
    e >> tablefill::CLASS_SHIFT & 3 == tablefill::UAV
}

/// What a direct bind asks of its list and state ([`bind`]): the builder's own resolvers and
/// the list's records, behind this so the order of the work can be checked offline.
pub(crate) trait Work {
    /// The host list holds `span`'s page from now on.
    fn hold(&mut self, span: &Span) -> bool;
    /// The fed heap's copy asked for `len` bytes at `at` (bytes or constants).
    fn fed(&mut self, at: u64, len: u32, bytes: bool);
    /// Whether entry `entry`'s slot is `word` still, looked at once the list is live: none if
    /// not, else whether its view needs a list's work at a use (`crate::descriptor::stage`'s
    /// `settled` ones need none while the list names them). `record`:
    /// the record the list was made from, where it kept it ([`Pub::record`]; else read in
    /// place, a transient table's).
    fn verify(&mut self, entry: u32, word: u32, record: Option<&[u64; 4]>) -> Option<bool>;
    /// Entry `entry` resolved for the list (`list_entry`, read now or not): its word, whether
    /// its work is owed, how long the work done stands ([`UNTIL_COUNTS`]...).
    fn resolve(&mut self, entry: u32, read: bool, record: Option<&[u64; 4]>) -> Option<(u32, bool, u8)>;
    /// `words` written into memory of the list's own: their offset.
    fn copy(&mut self, words: &[u32]) -> Option<u32>;
    /// Entry `entry`'s owed work done for the list (`read_entry`): how long it stands, none if
    /// for no later bind. As [`lasts`] codes: 0 buffers, 1 opening, 2 the list, 3 textures.
    fn read(&mut self, entry: u32, word: u32, record: Option<&[u64; 4]>) -> Option<u8>;
    /// With groups: [`crate::access::Groups::ask`] and `mark` of the state's records.
    fn groups(&self) -> bool;
    fn ask(&mut self, group: &crate::access::AccessGroup, reads: &[u64], writes: &[u64], picks: &[u32], todo: &mut Vec<u64>) -> u32;
    fn mark(&mut self, group: &crate::access::AccessGroup, k: u32, used: crate::access::Use, stands: crate::access::Stands);
    /// A list-local group: [`crate::access::Groups::local`], `ask_local` and `mark_local` of
    /// the state's records.
    fn local(&mut self, members: &[crate::access::LocalMember], scope: [u64; 2]) -> (crate::access::Local, bool);
    fn ask_local(&mut self, group: crate::access::Local, reads: &[u64], writes: &[u64], picks: &[u32], todo: &mut Vec<u64>) -> Option<u32>;
    fn mark_local(&mut self, group: crate::access::Local, k: u32, used: crate::access::Use, stands: crate::access::Stands);
    /// [`crate::access::Groups::seed`] and `seed_local` of the state's records.
    fn seed(&mut self, group: &crate::access::AccessGroup, k: u32, stands: crate::access::Stands);
    fn seed_local(&mut self, group: crate::access::Local, k: u32, stands: crate::access::Stands);
}

/// Read codes ([`Work::read`]) as [`Duties`] keeps them.
pub(crate) const READ_TEXTURES: u8 = 3;

/// How long a read code stands, in `crate::access`'s terms.
fn stands_of(code: u8) -> crate::access::Stands {
    use crate::access::Stands;
    match code {
        UNTIL_OPENING => Stands::Opening,
        FOR_THE_LIST => Stands::List,
        READ_TEXTURES => Stands::Textures,
        _ => Stands::Buffers,
    }
}

/// What a stage reads of a table at a bind: entries named (`bits`), written (`writes`: named as
/// unordered access views), selected beside them (`picks`, sorted).
#[derive(Clone, Copy)]
pub(crate) struct Reading<'a> {
    pub(crate) bits: &'a [u64],
    pub(crate) writes: &'a [u64],
    pub(crate) picks: &'a [u32],
}

impl Reading<'_> {
    fn has(&self, k: u32) -> bool {
        self.bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) || self.picks.binary_search(&k).is_ok()
    }
}

/// A direct bind of published list `p` for the list `key` names, under `counts` (bits emptied,
/// locks opened): where the list reads the words (words from the buffer's start). At the list's
/// first bind of `p`: its hold, the fed heap's asks, the entries looked at again, the
/// exceptions resolved into a copy of its own. At every bind: with an access group, one ask
/// and the work it returns, marked as it stands; else the owed work of [`Duties`]. Nothing per
/// entry at a later bind with nothing owed.
pub(crate) fn bind<W: Work>(
    w: &mut W,
    p: &Pub,
    d: &mut Duties,
    key: (u64, u64, u64, u64, usize),
    counts: (u64, u64, u64),
    reading: Reading<'_>,
    scratch: &mut Scratch,
) -> Result<u32, Why> {
    if d.key != key {
        let begun = begin(w, p, d, key, counts, reading, scratch);
        if begun.is_err() {
            d.key = Default::default();
        }
        begun?;
    }
    let groups = w.groups();
    match p.group.as_ref().filter(|_| groups) {
        Some(group) => {
            // (Only right after the list's begin, in this bind: the exceptions it resolved.)
            for &(k, code) in &d.seed {
                w.seed(group, k, stands_of(code));
            }
            d.seed.clear();
            let n = w.ask(group, reading.bits, reading.writes, reading.picks, &mut scratch.bits);
            asked(w, p, d, reading, scratch, n, |k| group.unordered(k), |w, k, used, s| w.mark(group, k, used, s));
        }
        // A transient table's members: its list-local group, found by the members as this
        // list binds them (entry, word), made at the first bind or again if another set took
        // its place.
        None if groups && !d.entries.is_empty() => {
            let mut n = d.local.and_then(|h| w.ask_local(h, reading.bits, reading.writes, reading.picks, &mut scratch.bits));
            if n.is_none() {
                let members = &mut scratch.members;
                members.clear();
                members.extend(d.entries.iter().map(|&(e, word)| crate::access::LocalMember {
                    slot: e & tablefill::INDEX,
                    unordered: unordered_entry(e),
                    tag: u64::from(e) << 32 | u64::from(word),
                }));
                let (h, found) = w.local(members, [key.4 as u64, key.3]);
                add(if found { C::LocalHit } else { C::LocalMiss }, 1);
                d.local = Some(h);
                // (Only right after the list's begin, in this bind: what it resolved at
                // publication, under the counts it was resolved under.)
                for &(k, code) in &d.seed {
                    w.seed_local(h, k, stands_of(code));
                }
                d.seed.clear();
                n = w.ask_local(h, reading.bits, reading.writes, reading.picks, &mut scratch.bits);
            }
            if let Some(h) = d.local {
                let unordered = |k: u32| d.entry(k).is_some_and(|&(e, _)| unordered_entry(e));
                asked(w, p, d, reading, scratch, n.unwrap_or(0), unordered, |w, k, used, s| w.mark_local(h, k, used, s));
            }
        }
        _ => {
            d.counts_now(counts);
            if d.owes() {
                let mut todo = std::mem::take(&mut scratch.todo);
                d.todo(reading.bits, reading.picks, &mut todo);
                for &(e, word) in &todo {
                    if let Some(code) = w.read(e, word, p.record(e & tablefill::INDEX)) {
                        d.done(e & tablefill::INDEX, if code == READ_TEXTURES { UNTIL_COUNTS } else { code });
                    }
                }
                add(C::Worked, todo.len() as u64);
                scratch.todo = todo;
            }
        }
    }
    add(C::Direct, 1);
    Ok(d.offset)
}

/// The work a group's ask returned (`n` members, as bits in `scratch.bits`): each member's
/// read through the builder, marked as it stands (`unordered`: the member's layout names an
/// unordered view).
#[allow(clippy::too_many_arguments)]
fn asked<W: Work>(
    w: &mut W,
    p: &Pub,
    d: &Duties,
    reading: Reading<'_>,
    scratch: &mut Scratch,
    n: u32,
    unordered: impl Fn(u32) -> bool,
    mut mark: impl FnMut(&mut W, u32, crate::access::Use, crate::access::Stands),
) {
    if n == 0 {
        add(C::AsksIdle, 1);
        return;
    }
    add(C::AsksWork, 1);
    add(C::Members, u64::from(n));
    let mut todo = std::mem::take(&mut scratch.bits);
    for (at, &word) in todo.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let k = at as u32 * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            let Some(&(e, word)) = d.entry(k) else { continue };
            let written = reading.writes.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
            let used = if written && unordered(k) { crate::access::Use::Unordered } else { crate::access::Use::Read };
            match w.read(e, word, p.record(k)) {
                Some(code) => mark(w, k, used, stands_of(code)),
                None => add(C::EveryBind, 1),
            }
        }
    }
    todo.clear();
    scratch.bits = todo;
}

/// The vectors a bind fills and empties again.
#[derive(Default)]
pub(crate) struct Scratch {
    bits: Vec<u64>,
    todo: Vec<(u32, u32)>,
    words: Vec<u32>,
    own: Vec<u32>,
    members: Vec<crate::access::LocalMember>,
}

/// [`bind`]'s first bind of `p` in the list.
fn begin<W: Work>(
    w: &mut W,
    p: &Pub,
    d: &mut Duties,
    key: (u64, u64, u64, u64, usize),
    counts: (u64, u64, u64),
    reading: Reading<'_>,
    scratch: &mut Scratch,
) -> Result<(), Why> {
    let len = p.span.len as usize;
    if !w.hold(&p.span) {
        return Err(Why::Room);
    }
    for &(at, len, bytes) in &p.parts.fed {
        w.fed(at, len, bytes);
    }
    d.begin(key, len, counts, &p.parts.needs);
    d.offset = p.span.offset;
    let own = &mut scratch.own;
    own.clear();
    // Exceptions resolved at publication for this list: their words are in the span, their
    // work as it was then (owed again if a count moved since); another list's are its own.
    match p.completed_at {
        Some((at, then)) if at == (key.1, key.2, key.3, key.4) => {
            for &(e, word, owed, code) in &p.completed {
                let owed = owed || then != counts;
                d.add(e, word, owed, if code == READ_TEXTURES { UNTIL_COUNTS } else { code });
                if !owed {
                    d.seed.push((e & tablefill::INDEX, code));
                }
            }
        }
        _ => own.extend_from_slice(&p.parts.exceptions),
    }
    // (The exceptions come first in `own`, the entries found moved after them.)
    let exceptions = own.len();
    for &(e, word) in &p.parts.verify {
        add(C::Verified, 1);
        match w.verify(e, word, p.record(e & tablefill::INDEX)) {
            // (A shared group has every entry looked at again as its member: marked once.)
            Some(false) if p.group.is_none() => add(C::Settled, 1),
            Some(_) => d.add(e, word, true, UNTIL_COUNTS),
            None => {
                add(C::VerifyMoved, 1);
                own.push(e);
            }
        }
    }
    if own.is_empty() {
        return Ok(());
    }
    let base = p.words.as_deref().ok_or(Why::NoList)?;
    let words = &mut scratch.words;
    words.clear();
    words.extend_from_slice(base);
    for (i, &e) in own.iter().enumerate() {
        let k = e & tablefill::INDEX;
        let (word, owed, lasts) = w.resolve(e, reading.has(k), p.record(k)).ok_or(Why::Single)?;
        if let Some(at) = words.get_mut(k as usize) {
            *at = word;
        }
        d.add(e, word, owed, if lasts == READ_TEXTURES { UNTIL_COUNTS } else { lasts });
        if !owed && i < exceptions {
            d.seed.push((k, lasts));
        }
    }
    add(C::Exceptions, own.len() as u64);
    d.offset = w.copy(words).ok_or(Why::Room)?;
    add(C::Copies, 1);
    Ok(())
}

/// What is counted ([`report`]).
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum C {
    /// Binds of a table read through its published list, and of them those whose list's
    /// work was owed and done (entries).
    Direct,
    Worked,
    /// Exceptions resolved by a list, and the copies of a span made for them.
    Exceptions,
    Copies,
    /// Entries looked at again once live, and those found moved (resolved as exceptions).
    Verified,
    VerifyMoved,
    /// Of them those whose view needs no list's work: no member, asked about at no bind.
    Settled,
    /// Lists published, published again (a transient one found moved at a later bind, a
    /// persistent one written or moved).
    Published,
    Republished,
    /// Persistent lists read while their table was written, not taken ([`coherent`]).
    Torn,
    /// Access groups' asks with nothing to do, with work; members worked; of them those whose
    /// work stands for no later bind (left to every bind: unordered textures and the like).
    AsksIdle,
    AsksWork,
    Members,
    EveryBind,
    /// Shared access groups made (persistent tables'), lists published with no entry with
    /// a list's work (no group), list-local groups found and made at a first bind.
    GroupsMade,
    NoGroup,
    LocalHit,
    LocalMiss,
    /// Transient spans completed at publication, and the exceptions resolved there.
    Completed,
    AtPublication,
    /// Binds of a table built as before, by why ([`Why`]).
    Fell,
}

const COUNTS: usize = C::Fell as usize + WHYS;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

thread_local! {
    static LOCAL: ([Cell<u64>; COUNTS], Cell<u32>) = const { ([const { Cell::new(0) }; COUNTS], Cell::new(0)) };
}

/// What the calling thread counted of `c` since its counts last went to the totals.
#[cfg(test)]
pub(crate) fn local(c: C) -> u64 {
    LOCAL.with(|(counts, _)| counts[c as usize].get())
}

/// The switch, for a test.
#[cfg(test)]
pub(crate) fn set_on(on: bool) {
    ON.store(u8::from(on), Relaxed);
}

/// Counted by the calling thread, into the totals every 256 adds.
#[inline]
pub(crate) fn add(c: C, by: u64) {
    add_at(c as usize, by);
}

/// A bind built as before, for `why`.
#[inline]
pub(crate) fn fell(why: Why) {
    add_at(C::Fell as usize + why as usize, 1);
}

fn add_at(at: usize, by: u64) {
    LOCAL.with(|(counts, adds)| {
        counts[at].set(counts[at].get() + by);
        adds.set(adds.get() + 1);
        if adds.get() >= 256 {
            adds.set(0);
            for (total, mine) in TOTAL.iter().zip(counts) {
                let v = mine.replace(0);
                if v != 0 {
                    total.fetch_add(v, Relaxed);
                }
            }
        }
    });
}

/// With the frame-rate line: the counts since the last report, a frame (each thread's last
/// adds, under 256, come in a later report).
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let per = |at: usize| TOTAL[at].swap(0, Relaxed) as f64 / frames.max(1.0);
    let [
        direct,
        worked,
        exceptions,
        copies,
        verified,
        verify_moved,
        settled,
        published,
        republished,
        torn,
        idle,
        asks,
        members,
        every,
        made,
        no_group,
        local_hit,
        local_miss,
        completed,
        at_publication,
    ] = std::array::from_fn(per);
    let fell: Vec<String> = (0..WHYS).map(|w| format!("{} {:.0}", WHY[w], per(C::Fell as usize + w))).collect();
    let (in_use, peak, words, refused) = spans().map_or((0, 0, 0, 0), Spans::counts);
    tracing::info!(
        "descriptor tables bound by offset (LARP_TABLE_DIRECT), per frame: {direct:.0} binds ({worked:.0} entries' list \
         work done), built as before {}; exceptions resolved {exceptions:.0} ({copies:.0} copies of a list); looked at \
         again {verified:.0} ({verify_moved:.1} moved, {settled:.0} with nothing for a list to do); lists published {published:.0}, again {republished:.0} ({torn:.1} read while written); \
         access groups asked {idle:.0} with nothing to do, {asks:.0} with work ({members:.0} members worked, {every:.0} \
         of them left to every bind); access groups made (shared) {made:.0}, transient groups found in the list \
         {local_hit:.0}, made in the list {local_miss:.0}, lists published with no group {no_group:.0}; spans completed \
         at publication {completed:.0} ({at_publication:.0} exceptions resolved there), private copies per list \
         {copies:.0}; words published {:.0}; pages in use {in_use} of {PAGES} (most {peak}); publishes refused {:.1}",
        fell.join(", "),
        words as f64 / frames.max(1.0),
        refused as f64 / frames.max(1.0),
    );
    if let Some([compared, different]) = crate::descriptor::stage::settled_checked() {
        tracing::info!(
            "descriptor tables, uses with nothing for a list to do (LARP_TABLE_SETTLED=check), per frame: {:.0} compared; \
             {different} found an object with no change told (must be 0)",
            compared as f64 / frames.max(1.0),
        );
    }
}

#[cfg(test)]
mod tests;
