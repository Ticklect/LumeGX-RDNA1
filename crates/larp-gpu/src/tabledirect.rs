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
//!
//! **Moved-epoch narrowing (PR-5).** `stage::moved` is global: one staged slot ending
//! anywhere used to make every published list stale and the next bind of each republished
//! it whole (layout parse, lay, records, group, pins, span), although only 16-51 of ~20k
//! re-verified entries a frame had actually moved. A list whose table writes (persistent)
//! or fill (transient) are unchanged is now revalidated against its own dependencies
//! ([`revalidate`]): the entries whose word stands in the span with a list's work owed
//! ([`Parts::needs`], a table entry's staged slot) must still answer with that slot.
//! Entries looked at again and exceptions need no such check for a list that begins on
//! the list: its begin re-verifies / re-resolves them into its own copy, as before; a
//! list that had already begun on it is begun again, so its words and owed work are
//! exactly what a republication would have given it. Fed-heap places stand for the run
//! and null/other words follow from the unchanged records. On success only the list's
//! moved count is refreshed in place: span, parts, records, pins and access group are
//! reused and no word changes. Republication is the default; enable narrowing with
//! `LARP_TABLE_MOVED_NARROW=1` only for testing;
//! `LARP_TABLE_VERIFY_MOVED=1` re-lays the table at every successful revalidation and
//! asserts every word outside an exception slot is identical to the published span.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::{Acquire, Relaxed}};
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

/// Words in a page: 8 KiB pages. Pages in the buffer by the card's budget
/// ([`crate::cardmem::table_arena_pages`], `LARP_TABLE_ARENA_PAGES`): 8,192 (64 MiB) on a large
/// card, 4,096 (32 MiB) under a 9 GiB budget, 2,048 (16 MiB) under 4.5 GiB. The logged peak on
/// a 6 GB card was 810 pages of the flat 8,192, and with no page free a bind builds its list as
/// before, so a smaller arena cannot change the picture.
const PAGE_WORDS: u32 = 2048;

fn pages() -> u32 {
    let asked = std::env::var("LARP_TABLE_ARENA_PAGES").ok().and_then(|v| v.trim().parse::<u64>().ok());
    crate::cardmem::table_arena_pages(crate::cardmem::start_budget(), asked)
}

struct Arena {
    spans: Spans,
    pages: u32,
    buffer: ID3D12Resource,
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
        let pages = pages();
        let bytes = u64::from(pages) * u64::from(PAGE_WORDS) * 4;
        let Some((buffer, data)) = crate::host::arena_buffer(bytes) else {
            tracing::warn!("descriptor tables: no buffer for published lists, every bind builds its lists (LARP_TABLE_DIRECT)");
            return None;
        };
        // SAFETY: the buffer's mapping, `bytes` long, lives with the buffer, which the arena
        // holds for the run; nothing else writes it.
        let spans = unsafe { Spans::new(data.cast(), pages, PAGE_WORDS) };
        tracing::info!(
            pages,
            mib = bytes >> 20,
            budget_mib = crate::cardmem::start_budget() >> 20,
            "descriptor tables: buffer for published lists made (LARP_TABLE_ARENA_PAGES)"
        );
        Some(&*Box::leak(Box::new(Arena { spans, pages, buffer })))
    })
}

/// The pages, for the holds of [`Pub`] and [`Holds`].
fn spans() -> Option<&'static Spans> {
    arena().map(|a| &a.spans)
}

/// The slot of the buffer's raw view in host view heap `host`, made at its first ask: what a
/// stage reads its tables' lists through. None without the buffer or a free slot.
pub(crate) fn view_in(host: &crate::descriptor::host::HostHeap) -> Option<u32> {
    if let Some(slot) = host.owned_cache.arena() {
        return Some(slot);
    }
    // Global arena allocation must not hold this heap's writer lock.
    let a = arena()?;
    host.owned_cache.try_arena(|| {
        let slot = host.dynamic(1)?;
        host.raw_at(slot, &a.buffer, 0, u64::from(a.pages) * u64::from(PAGE_WORDS) * 4);
        Some(slot)
    })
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
    // Layout runs usually arrive in entry order; only sort when they do not.
    if !parts.needs.is_sorted_by_key(|&(e, _)| e & tablefill::INDEX) {
        parts.needs.sort_unstable_by_key(|&(e, _)| e & tablefill::INDEX);
    }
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
    /// `stage::moved` read before the pass looked at any slot, refreshed in place by
    /// [`revalidate`] when the list's own entries are found unmoved under a later count.
    moved: AtomicU64,
    /// Immutable: the epoch of any exception words baked into the published span.
    published_epoch: u64,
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
    /// The moved count this list stands under.
    pub(crate) fn moved(&self) -> u64 {
        self.moved.load(Acquire)
    }

    /// The record entry `k` was resolved from, if this list kept it (a persistent table's).
    pub(crate) fn record(&self, k: u32) -> Option<&[u64; 4]> {
        self.records.binary_search_by_key(&k, |r| r.0).ok().map(|at| &self.records[at].1)
    }

    /// Whether this persistent table's list is current under the table's change mark `mark`
    /// (`crate::tablefill::mark`), the count of moved slots `moved`, at `table` of heap `heap`:
    /// the mark is the one it was read under and no copy into the table is under way.
    pub(crate) fn current(&self, mark: (u64, bool), moved: u64, table: u64, heap: usize) -> bool {
        mark == (self.writes, false) && self.moved() == moved && self.table == table && self.heap == heap
    }
}

impl Drop for Pub {
    fn drop(&mut self) {
        self.spans.release(self.span.page());
        // The parts' vectors go back to this thread's pool for a later publish
        // (`take_pooled_parts`): a republication otherwise allocates all five again.
        let mut parts = std::mem::take(&mut self.parts);
        parts.clear();
        let bytes = parts.needs.capacity() * size_of::<(u32, u32)>()
            + parts.verify.capacity() * size_of::<(u32, u32)>()
            + parts.exceptions.capacity() * size_of::<u32>()
            + parts.bytes.capacity() * size_of::<u64>()
            + parts.fed.capacity() * size_of::<(u64, u32, bool)>();
        if bytes <= 256 << 10 {
            let _ = PARTS_POOL.try_with(|pool| {
                let mut pool = pool.borrow_mut();
                if pool.len() < 16 {
                    pool.push(parts);
                }
            });
        }
    }
}

thread_local! {
    /// Emptied [`Parts`] of lists dropped on this thread, for [`publish`] to refill.
    static PARTS_POOL: RefCell<Vec<Parts>> = const { RefCell::new(Vec::new()) };
}

/// A pooled [`Parts`] with its vectors' room kept, or a fresh one.
fn take_pooled_parts() -> Parts {
    PARTS_POOL.try_with(|pool| pool.borrow_mut().pop()).ok().flatten().unwrap_or_default()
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
        moved: AtomicU64::new(0),
        published_epoch: 0,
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
    static PASS: RefCell<(Vec<u32>, Parts)> = RefCell::default();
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

/// Why a list is published now, for the report: what made the previous list (if any)
/// not current. `Moved` alone is the share [`revalidate`] exists to remove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PublishReason {
    /// A persistent table with no list published yet.
    First,
    /// Its writes count moved, the moved count did not.
    Writes,
    /// The moved count moved, its writes did not (revalidation failed or is off).
    Moved,
    /// Both counts moved.
    WritesMoved,
    /// A transient fill's first bind.
    TransientFirst,
    /// A transient fill bound again after the moved count moved.
    TransientMoved,
    /// Another table, heap or layout than the previous list's.
    Other,
}

impl PublishReason {
    fn counter(self) -> C {
        match self {
            PublishReason::First => C::ReasonFirst,
            PublishReason::Writes => C::ReasonWrites,
            PublishReason::Moved => C::ReasonMoved,
            PublishReason::WritesMoved => C::ReasonWritesMoved,
            PublishReason::TransientFirst => C::ReasonTransientFirst,
            PublishReason::TransientMoved => C::ReasonTransientMoved,
            PublishReason::Other => C::ReasonOther,
        }
    }
}

/// Experimental: the conservative default republishes on a moved epoch.
fn narrow_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_opt_in(&ON, "LARP_TABLE_MOVED_NARROW", "descriptor table moved-epoch narrowing")
}

/// Whether every successful [`revalidate`] is checked by re-laying the table and
/// asserting the published words (`LARP_TABLE_VERIFY_MOVED=1`, off: it costs a lay).
fn verify_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_TABLE_VERIFY_MOVED").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("descriptor tables: verifying revalidated lists word by word (LARP_TABLE_VERIFY_MOVED=1)");
        }
        on
    })
}

/// A bind that had begun on a revalidated list is begun again (`crate::draw`'s direct
/// bind), so its verify/exception words and owed work match a republication's.
pub(crate) fn note_rebegin() {
    add(C::RevalRebegin, 1);
}

/// The list of the table at `table` of view heap `heap`, as `described` lays it out, published
/// now on the calling thread: transient, `writes` 0; persistent, the table's count of writes
/// read before. `whole`: read each record whole under the device's writes (a persistent
/// table's, which other threads copy into). `completion`: a transient table's exceptions
/// resolved before the span is written ([`Completion`]). `reason` and `previous` (the list
/// it replaces, if any) are counted, with how many of its words changed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn publish(
    described: Described,
    table: u64,
    heap: &crate::descriptor::Heap,
    writes: u64,
    whole: bool,
    completion: Option<Completion<'_>>,
    reason: PublishReason,
    previous: Option<&Pub>,
) -> Result<Arc<Pub>, Why> {
    let host = heap.host().ok_or(Why::NoLayout)?;
    if !crate::descriptor::stage::region_in(&host.heap) {
        return Err(Why::NoLayout);
    }
    let spans = spans().ok_or(Why::Room)?;
    // (Before any slot is looked at: [`Pub::moved`].)
    let moved = crate::descriptor::stage::moved();
    let persistent = matches!(described, Described::Persistent(_));
    let layout = match described {
        Described::Transient(layout) => layout,
        _ => 0,
    };
    PASS.with_borrow_mut(|(words, parts)| {
        let (count, entries) = tablefill::entries_cached(described).ok_or(Why::NoLayout)?;
        if parts.needs.capacity() == 0
            && parts.verify.capacity() == 0
            && parts.exceptions.capacity() == 0
        {
            *parts = take_pooled_parts();
        }
        let in_heap =
            u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX);
        let null = host.title_null();
        let frame = crate::descriptor::stage::use_frame();
        let mut pins = Vec::new();
        // A persistent table's records of the entries with a list's work, as read now: what a
        // bind's work for them reads, never the table's bytes then (a copy may have begun
        // since, `Pub::records`). A transient table is not written after its fill: its binds
        // read its records in place.
        let mut records = Vec::new();
        // Entries laid by class, and exceptions by why (the report's split).
        let mut laid = [0u64; 8];
        lay(
            &entries,
            count.max(1) as usize,
            in_heap,
            null,
            crate::fedonce::on(),
            words,
            parts,
            |e| {
                let k = e & tablefill::INDEX;
                let handle = table + u64::from(k) * 32;
                let record = if whole {
                    crate::descriptor::whole_record(handle)
                } else {
                    // SAFETY: an entry of the table in the view heap, 32 bytes, which the calling
                    // thread has just filled.
                    unsafe { (handle as *const [u64; 4]).read_unaligned() }
                };
                let facts = facts(
                    &record,
                    handle,
                    host,
                    frame,
                    persistent.then_some(&mut pins),
                );
                let resolved = resolve(facts, null);
                laid[match resolved {
                    Resolved::Need(_) => 0,
                    Resolved::Verify(_) => 1,
                    Resolved::Fed { .. } => 2,
                    Resolved::Word(_) => 3,
                    Resolved::Exception => match facts {
                        Facts::NotStaged => 4,
                        Facts::Bytes { .. } => 5,
                        Facts::Constants { .. } => 6,
                        _ => 7,
                    },
                }] += 1;
                if persistent
                    && matches!(
                        resolved,
                        Resolved::Need(_) | Resolved::Verify(_) | Resolved::Exception
                    )
                {
                    records.push((k, record));
                }
                resolved
            },
        );
        add(C::EntriesLaid, entries.len() as u64);
        for (counter, n) in [
            C::NeedsLaid,
            C::VerifyLaid,
            C::FedLaid,
            C::NullLaid,
            C::ExcNotStaged,
            C::ExcBytes,
            C::ExcConstants,
            C::ExcOther,
        ]
        .into_iter()
        .zip(laid)
        {
            if n != 0 {
                add(counter, n);
            }
        }
        if !records.is_sorted_by_key(|r| r.0) {
            records.sort_unstable_by_key(|r| r.0);
        }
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
        let span = WRITER
            .with_borrow_mut(|w| w.publish(words))
            .ok_or(Why::Room)?;
        // (The list's own hold; the writer may move on.)
        if !spans.hold(&span) {
            return Err(Why::Room);
        }
        add(C::Published, 1);
        add(reason.counter(), 1);
        // Release publish attribution (G5-01), mirrored from the one
        // classification site: `reason` as computed by the caller
        // (pr5's PublishReason; diag.rs notes the taxonomy shift vs
        // pr1-on-base). Entries/exceptions are read here, in the
        // closure where they exist, and only for a publish that
        // succeeded, so the six reasons sum to Published.
        larp_core::diag::add(
            match reason {
                PublishReason::First => larp_core::diag::C::PubFirst,
                PublishReason::Writes => larp_core::diag::C::PubMemberChanged,
                PublishReason::Moved => larp_core::diag::C::PubMovedOnly,
                PublishReason::WritesMoved => larp_core::diag::C::PubBoth,
                PublishReason::TransientFirst | PublishReason::TransientMoved => {
                    larp_core::diag::C::PubTransient
                }
                PublishReason::Other => larp_core::diag::C::PubOther,
            },
            1,
        );
        larp_core::diag::add(larp_core::diag::C::PubEntries, entries.len() as u64);
        larp_core::diag::add(larp_core::diag::C::PubExceptions, parts.exceptions.len() as u64);
        if !parts.exceptions.is_empty() {
            larp_core::diag::add(larp_core::diag::C::PubWithExceptions, 1);
        }
        // How many words this list changed from the one it replaces (same table, heap
        // and layout, same length): the unchanged share is what narrowing saves.
        if let Some(previous) = previous
            && previous.table == table
            && previous.heap == std::ptr::from_ref(heap) as usize
            && previous.layout == layout
            && previous.span.len as usize == words.len()
        {
            let old = previous
                .words
                .as_deref()
                .unwrap_or_else(|| words_from(previous.span.offset, words.len()));
            if old.len() == words.len() {
                let changed = old.iter().zip(words.iter()).filter(|(a, b)| a != b).count() as u64;
                add(C::WordsCompared, 1);
                add(C::WordsChanged, changed);
                add(C::WordsUnchanged, words.len() as u64 - changed);
            }
        }
        let keep = !parts.exceptions.is_empty() || !parts.verify.is_empty();
        let group = group_for(parts, persistent, crate::access::groups());
        Ok(Arc::new(Pub {
            span,
            id: IDS.fetch_add(1, Relaxed),
            heap: std::ptr::from_ref(heap) as usize,
            table,
            layout,
            moved: AtomicU64::new(moved),
            published_epoch: moved,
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

/// Whether every need still answers with its published word: `word_of` gives an
/// entry's staged slot now, if it answers at all. An unrelated entry moving is
/// not asked about; a member that moved (another slot, or none) refuses.
fn needs_stand(needs: &[(u32, u32)], mut word_of: impl FnMut(u32) -> Option<u32>) -> bool {
    needs.iter().all(|&(e, word)| word_of(e) == Some(word))
}

/// Words that differ between a published span and a fresh lay: those at an
/// exception slot (the beginning list resolves them either way), and the first
/// elsewhere (entry, published, fresh), which must not exist.
fn word_diffs(old: &[u32], new: &[u32], exception: &[bool]) -> (u64, Option<(usize, u32, u32)>) {
    let mut diffs = 0u64;
    let mut first = None;
    for (at, (a, b)) in old.iter().zip(new.iter()).enumerate() {
        if a != b {
            if exception.get(at).copied().unwrap_or(false) {
                diffs += 1;
            } else if first.is_none() {
                first = Some((at, *a, *b));
            }
        }
    }
    (diffs, first)
}

/// Same epoch can only bypass rechecking the *same* table/heap/layout.
fn revalidation_fast_path(published: (u64, usize, u64), requested: (u64, usize, u64),
                          published_epoch: u64, requested_epoch: u64) -> Option<bool> {
    if published != requested {
        Some(false)
    } else if published_epoch == requested_epoch {
        Some(true)
    } else {
        None // same identity, but dependency validation still required
    }
}

#[test]
fn shared_epoch_does_not_establish_publication_identity() {
    let p = (0x1000, 5, 0);
    for different in [(0x2000, 5, 0), (0x1000, 6, 0), (0x1000, 5, 1)] {
        assert_eq!(revalidation_fast_path(p, different, 17, 17), Some(false));
        assert_eq!(revalidation_fast_path(p, different, 17, 18), Some(false));
    }
    assert_eq!(revalidation_fast_path(p, p, 17, 17), Some(true));
    assert_eq!(revalidation_fast_path(p, p, 17, 18), None);
}

/// Whether published list `p` of the table at `table` in `heap`, described as
/// `described`, still stands under the moved count `moved` a live list read before
/// looking at any slot, although it was published (or last revalidated) under another:
/// its own dependencies are checked instead of the global epoch, and on success its
/// moved count is refreshed in place. The caller has already established that what
/// the words were laid from is unchanged: a persistent table's writes mark is the
/// one `p` was read under with no copy under way, or a transient fill (never written
/// after its fill) at the same table and layout.
///
/// Only [`Parts::needs`] can make the span's words stale: a table entry's staged slot,
/// which must still answer for the record `p` was made from (a persistent table's kept
/// record, never the table's bytes a copy may have begun on) with the published word.
/// Every way such a view ends clears or replaces its entry before moving the count
/// (`crate::descriptor::stage`), so a slot that still answers is that view; and the
/// calling list is live already, so a view that ends after the check keeps its slot
/// until the list ends (the order of lists). Entries looked at again and exceptions
/// are the beginning list's own work (its begin re-verifies / re-resolves them, and a
/// list that had begun on `p` is begun again by the caller), fed-heap places stand
/// for the run, and null/other words follow from the unchanged records.
pub(crate) fn revalidate(
    p: &Pub,
    described: Described,
    table: u64,
    heap: &crate::descriptor::Heap,
    moved: u64,
) -> bool {
    let layout = match described {
        Described::Transient(layout) => layout,
        Described::Persistent(_) => 0,
        Described::None => return false,
    };
    if let Some(reuse) = revalidation_fast_path(
        (p.table, p.heap, p.layout), (table, std::ptr::from_ref(heap) as usize, layout), p.moved(), moved,
    ) {
        return reuse;
    }
    if !narrow_on() {
        return false;
    }
    let Some(host) = heap.host() else {
        return false;
    };
    add(C::RevalTried, 1);
    let frame = crate::descriptor::stage::use_frame();
    let stands = needs_stand(&p.parts.needs, |e| {
        let k = e & tablefill::INDEX;
        let record = p
            .record(k)
            .copied()
            .unwrap_or_else(|| crate::descriptor::whole_record(table + u64::from(k) * 32));
        crate::descriptor::staged_of(&record)
            .and_then(|r| {
                if let Some(used) = crate::descriptor::stage::use_of(&r) {
                    used.touch(frame);
                }
                crate::descriptor::stage::quick(&r)
            })
            .filter(|q| !q.carried)
            .map(|q| q.index)
    });
    if !stands {
        add(C::RevalNeedMoved, 1);
        return false;
    }
    // Looked-at-again entries found moved are counted, not refused: the beginning
    // list resolves them as exceptions, exactly as after a republication.
    let mut verify_moved = 0u64;
    for &(e, word) in &p.parts.verify {
        let k = e & tablefill::INDEX;
        let record = p
            .record(k)
            .copied()
            .unwrap_or_else(|| crate::descriptor::whole_record(table + u64::from(k) * 32));
        let stands = crate::descriptor::staged_of(&record)
            .and_then(|r| {
                if let Some(used) = crate::descriptor::stage::use_of(&r) {
                    used.touch(frame);
                }
                crate::descriptor::stage::quick(&r)
            })
            .is_some_and(|q| q.index == word);
        verify_moved += u64::from(!stands);
    }
    if verify_on() {
        verify_words(p, described, table, heap, host);
    }
    // Another thread may have refreshed it further meanwhile; never go back.
    p.moved.fetch_max(moved, Relaxed);
    add(C::RevalOk, 1);
    add(C::RevalChecked, p.parts.needs.len() as u64);
    add(C::RevalWords, u64::from(p.span.len));
    add(C::RevalVerify, p.parts.verify.len() as u64);
    add(C::RevalVerifyMoved, verify_moved);
    add(C::RevalExceptions, p.parts.exceptions.len() as u64);
    true
}

/// `LARP_TABLE_VERIFY_MOVED=1`: the table re-laid now must give the published span's
/// words at every entry that is not an exception in either lay (an exception's span
/// word is the null slot or a completion; the beginning list resolves it, so the
/// bound word is the resolver's either way). A moved count that moves during the
/// re-lay races the check and is counted, not asserted.
fn verify_words(
    p: &Pub,
    described: Described,
    table: u64,
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
) {
    let before = crate::descriptor::stage::moved();
    // A copy into a persistent table beginning meanwhile races the re-lay's
    // records that the list did not keep, as a move does.
    let mark_ok = |p: &Pub| match described {
        Described::Persistent(i) => tablefill::mark(i) == (p.writes, false),
        _ => true,
    };
    if !mark_ok(p) {
        add(C::VerifyRaced, 1);
        return;
    }
    let Some((count, entries)) = tablefill::entries_cached(described) else {
        return;
    };
    PASS.with_borrow_mut(|(words, parts)| {
        let in_heap = u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX);
        let null = host.title_null();
        let frame = crate::descriptor::stage::use_frame();
        lay(&entries, count.max(1) as usize, in_heap, null, crate::fedonce::on(), words, parts, |e| {
            let k = e & tablefill::INDEX;
            let handle = table + u64::from(k) * 32;
            // A persistent table's kept record where it has one, as a bind reads;
            // else the table's record whole (its writes mark is unchanged).
            let record = p.record(k).copied().unwrap_or_else(|| crate::descriptor::whole_record(handle));
            resolve(facts(&record, handle, host, frame, None), null)
        });
        let old = words_from(p.span.offset, p.span.len as usize);
        if old.len() != words.len() {
            if crate::descriptor::stage::moved() == before && mark_ok(p) {
                panic!(
                    "descriptor tables: revalidated list of table {table:#x} has {} words, a fresh lay {}",
                    old.len(),
                    words.len()
                );
            }
            add(C::VerifyRaced, 1);
            return;
        }
        let mut exception = vec![false; words.len()];
        for &e in p.parts.exceptions.iter().chain(&parts.exceptions) {
            if let Some(at) = exception.get_mut((e & tablefill::INDEX) as usize) {
                *at = true;
            }
        }
        // Entries looked at again that moved become exceptions in the fresh lay;
        // their span word is likewise the beginning list's to resolve.
        for &(e, _) in &p.parts.verify {
            if parts.exceptions.contains(&e)
                && let Some(at) = exception.get_mut((e & tablefill::INDEX) as usize)
            {
                *at = true;
            }
        }
        let (diffs, first) = word_diffs(old, words, &exception);
        if crate::descriptor::stage::moved() != before || !mark_ok(p) {
            add(C::VerifyRaced, 1);
            return;
        }
        assert!(
            first.is_none(),
            "descriptor tables: revalidated list of table {table:#x} differs from a fresh lay at {:?} (published, fresh)",
            first
        );
        // Every need the published list owes is still a need with the same word.
        for &(e, word) in &p.parts.needs {
            assert!(
                parts.needs.binary_search_by_key(&(e & tablefill::INDEX), |&(e, _)| e & tablefill::INDEX)
                    .is_ok_and(|at| parts.needs[at].1 == word),
                "descriptor tables: revalidated list of table {table:#x} need {e:#x} word {word} not in a fresh lay"
            );
        }
        add(C::VerifyOk, 1);
        add(C::VerifyExceptionDiffs, diffs);
    });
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
                let place = host.heap_place(at, len).filter(|_| crate::heapfeed::copy_holding(at, u64::from(len)).is_some());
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
/// live list): the one published (revalidated in place if only the moved count moved,
/// [`revalidate`]; `tried` is a list the caller already revalidated and found moved), or one
/// published now on the calling thread, the thread of the first bind after a write (a write
/// only moves the table's count, `copy_simple`).
///
/// Coherent: the table's change mark (`crate::tablefill::mark`) is read before its records and
/// again after; a list read while a copy into the table was under way or whose count moved is
/// neither installed nor bound ([`coherent`]): read once more, then this bind's table is built
/// as before ([`Why::Written`]). The lock is held only to look up and to install, never
/// across the pass: a title thread's copy into a table takes no lock of a publisher's and
/// waits for nothing (the exclusion is the mark's: `crate::tablefill::writing`, held by
/// `crate::descriptor::copy_simple` from before its byte copy to after its count moves).
pub(crate) fn persistent(
    i: u32,
    table: u64,
    heap: &crate::descriptor::Heap,
    moved: u64,
    tried: Option<u64>,
) -> Result<Arc<Pub>, Why> {
    let key = std::ptr::from_ref(heap) as usize;
    let old = {
        let all = PERSISTENT.lock().unwrap_or_else(|e| e.into_inner());
        all.get(i as usize).cloned().flatten()
    };
    if let Some(p) = &old {
        // (The mark whole: a copy under way is no current list's, [`Pub::current`].)
        let mark = tablefill::mark(i);
        if p.current(mark, moved, table, key) {
            return Ok(p.clone());
        }
        // Moved-only staleness: revalidate the published list against its own
        // entries instead of republishing it (`revalidate`), unless the caller
        // already tried this very list and it failed.
        if mark == (p.writes, false)
            && tried != Some(p.id)
            && revalidate(p, Described::Persistent(i), table, heap, moved)
        {
            return Ok(p.clone());
        }
    }
    let reason = match &old {
        None => PublishReason::First,
        Some(p) if p.table != table || p.heap != key => PublishReason::Other,
        Some(p) => match (p.writes != tablefill::mark(i).0, p.moved() != moved) {
            (true, true) => PublishReason::WritesMoved,
            (true, false) => PublishReason::Writes,
            (false, true) => PublishReason::Moved,
            (false, false) => PublishReason::Other,
        },
    };
    let p = coherent(
        || tablefill::mark(i),
        |writes| {
            publish(
                Described::Persistent(i),
                table,
                heap,
                writes,
                true,
                None,
                reason,
                old.as_deref(),
            )
        },
    )?;
    add(C::Republished, 1);
    let mut all = PERSISTENT.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() <= i as usize {
        all.resize_with(i as usize + 1, || None);
    }
    // Another thread's list, published or revalidated meanwhile and current now,
    // stands: this bind takes it and the duplicate publish is dropped.
    if let Some(q) = &all[i as usize]
        && q.id != p.id
        && q.current(tablefill::mark(i), moved, table, key)
    {
        return Ok(q.clone());
    }
    // (Another thread's, published under a later count meanwhile, stays.)
    if all[i as usize]
        .as_ref()
        .is_none_or(|q| q.writes <= p.writes)
    {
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
        larp_core::diag::add(larp_core::diag::C::PubTornRetry, 1);
    }
    Err(Why::Written)
}

/// A list's work for the entries of a published list ([`Pub`]) it reads, as a standing
/// built list keeps it: owed until done, and owed again when a count it lasted until moves.
#[derive(Default)]
pub(crate) struct Duties {
    /// Per command-list state, not the shared publication's latest successful check.
    observed_epoch: u64,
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
    /// A different thread can revalidate the same publication without revisiting
    /// this list's cached words. Invalidate the local begin on this list's own
    /// bind snapshot (not a later load of the shared publication epoch).
    pub(crate) fn observe_epoch(&mut self, moved: u64) {
        if self.observed_epoch != moved {
            self.observed_epoch = moved;
            if self.key != Default::default() {
                self.key = Default::default();
                note_rebegin();
            }
        }
    }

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
    /// Whether entry `entry`'s slot is `word` still, looked at once the list is live. `record`:
    /// the record the list was made from, where it kept it ([`Pub::record`]; else read in
    /// place, a transient table's).
    fn verify(&mut self, entry: u32, word: u32, record: Option<&[u64; 4]>) -> bool;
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
        Some((at, then)) if d.observed_epoch == p.published_epoch && at == (key.1, key.2, key.3, key.4) => {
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
        if w.verify(e, word, p.record(e & tablefill::INDEX)) {
            d.add(e, word, true, UNTIL_COUNTS);
        } else {
            add(C::VerifyMoved, 1);
            own.push(e);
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
    /// Lists published by why ([`PublishReason`]): first, writes moved, moved count
    /// moved alone, both, a transient fill's first bind, a transient fill after a
    /// move, another table/heap/layout.
    ReasonFirst,
    ReasonWrites,
    ReasonMoved,
    ReasonWritesMoved,
    ReasonTransientFirst,
    ReasonTransientMoved,
    ReasonOther,
    /// Republishes compared with the list they replaced, and their words changed
    /// and unchanged.
    WordsCompared,
    WordsChanged,
    WordsUnchanged,
    /// Entries laid at publication, by class: needs, looked at again, fed-heap
    /// places, null words; exceptions by why: not staged yet, fed bytes with no
    /// place, constants with no place, any other view.
    EntriesLaid,
    NeedsLaid,
    VerifyLaid,
    FedLaid,
    NullLaid,
    ExcNotStaged,
    ExcBytes,
    ExcConstants,
    ExcOther,
    /// Moved-only lists revalidated ([`revalidate`]): tried, kept, refused for a
    /// need that moved; needs checked and span words kept by those kept; lists a
    /// bind had begun on and began again; their looked-at-again entries (and those
    /// found moved, resolved by the beginning list) and exceptions.
    RevalTried,
    RevalOk,
    RevalNeedMoved,
    RevalChecked,
    RevalWords,
    RevalRebegin,
    RevalVerify,
    RevalVerifyMoved,
    RevalExceptions,
    /// `LARP_TABLE_VERIFY_MOVED=1` checks passed, exception-slot words that
    /// differed in them, and checks a move raced.
    VerifyOk,
    VerifyExceptionDiffs,
    VerifyRaced,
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
        reason_first,
        reason_writes,
        reason_moved,
        reason_both,
        reason_transient,
        reason_transient_moved,
        reason_other,
        words_compared,
        words_changed,
        words_unchanged,
        entries_laid,
        needs_laid,
        verify_laid,
        fed_laid,
        null_laid,
        exc_not_staged,
        exc_bytes,
        exc_constants,
        exc_other,
        reval_tried,
        reval_ok,
        reval_refused,
        reval_checked,
        reval_words,
        reval_rebegin,
        reval_verify,
        reval_verify_moved,
        reval_exceptions,
        verify_ok,
        verify_diffs,
        verify_raced,
    ] = std::array::from_fn(per);
    let fell: Vec<String> = (0..WHYS)
        .map(|w| format!("{} {:.0}", WHY[w], per(C::Fell as usize + w)))
        .collect();
    let (in_use, peak, words, refused) = spans().map_or((0, 0, 0, 0), Spans::counts);
    let (layout_hits, layout_misses) = tablefill::layout_cache_counts();
    let unchanged_share = if words_changed + words_unchanged > 0.0 {
        100.0 * words_unchanged / (words_changed + words_unchanged)
    } else {
        0.0
    };
    let pages = arena().map_or(0, |a| a.pages);
    tracing::info!(
        "descriptor tables bound by offset (LARP_TABLE_DIRECT), per frame: {direct:.0} binds ({worked:.0} entries' list \
         work done), built as before {}; exceptions resolved {exceptions:.0} ({copies:.0} copies of a list); looked at \
         again {verified:.0} ({verify_moved:.1} moved); lists published {published:.0}, again {republished:.0} ({torn:.1} read while written), \
         by why {reason_first:.0} first, {reason_writes:.0} writes, {reason_moved:.0} moved alone, {reason_both:.0} writes and moved, \
         {reason_transient:.0} transient first, {reason_transient_moved:.0} transient moved, {reason_other:.0} other; \
         {words_compared:.0} republishes compared, {words_changed:.0} words changed, {words_unchanged:.0} unchanged ({unchanged_share:.1}%); \
         entries laid {entries_laid:.0} ({needs_laid:.0} needs, {verify_laid:.0} looked at again, {fed_laid:.0} fed, {null_laid:.0} null; \
         exceptions {exc_not_staged:.0} not staged, {exc_bytes:.0} fed bytes no place, {exc_constants:.0} constants no place, {exc_other:.0} other); \
         moved-only lists revalidated {reval_ok:.0} of {reval_tried:.0} tried ({reval_refused:.0} refused, a need moved; \
         {reval_checked:.0} needs checked, {reval_words:.0} span words kept, {reval_rebegin:.0} begun again, \
         {reval_verify:.0} looked-at-again entries of which {reval_verify_moved:.1} moved, {reval_exceptions:.0} exceptions); \
         verify-moved checks {verify_ok:.1} passed ({verify_diffs:.1} exception words differed, {verify_raced:.1} raced); \
         layout entries cache {:.0} hits, {:.0} misses; \
         access groups asked {idle:.0} with nothing to do, {asks:.0} with work ({members:.0} members worked, {every:.0} \
         of them left to every bind); access groups made (shared) {made:.0}, transient groups found in the list \
         {local_hit:.0}, made in the list {local_miss:.0}, lists published with no group {no_group:.0}; spans completed \
         at publication {completed:.0} ({at_publication:.0} exceptions resolved there); \
         words published {:.0}; pages in use {in_use} of {pages} (most {peak}); publishes refused {:.1}",
        fell.join(", "),
        layout_hits as f64 / frames.max(1.0),
        layout_misses as f64 / frames.max(1.0),
        words as f64 / frames.max(1.0),
        refused as f64 / frames.max(1.0),
    );
}

#[cfg(test)]
mod tests;
