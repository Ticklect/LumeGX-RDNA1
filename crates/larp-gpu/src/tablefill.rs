//! Descriptor tables as the title describes them: what a table bound by
//! address holds, told where the title makes it.
//!
//! The title's unit is the fill. A flush that needs a table allocates it in
//! the context's transient page, fills it whole in one call
//! (`descriptor_table_fill`, `cctx_descriptor_table_fill_impl`: the table's
//! address and its layout) and binds it in the same call, on the same
//! thread. Nothing writes the table after the fill, and a table bound again
//! with no fill is the same table: the title forgets its cached tables at
//! every list begin and kick.
//! The front end detours both fill functions; after the
//! title's own fill each leaves a note for its thread ([`filled`]), which
//! the bind call of that very address takes ([`noted`]).
//!
//! The persistent tables of the title's global blocks are bound by address
//! with no fill before the bind. Each is a table object made once at the
//! title's init with its address and its layout (the same layout type), and
//! the objects stand in one array of the title's, read here once the title
//! has made them ([`persistent`]). Their entries are written only through
//! the device's `CopyDescriptorsSimple` (`crate::descriptor::copy_simple`),
//! which tells each write here ([`written`]): a table's count of writes is
//! what a list built from it stands under.
//!
//! A bind call's address is so described in one of two ways or not at all
//! ([`Described`]); the lists made from a description are `crate::draw`'s
//! (`State::table_lists`), which drops a draw that reads a table nothing
//! described: there is no derivation from title memory to fall back on.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

/// What describes a table bound by address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Described {
    /// Nothing: not the table of the thread's last fill, not a persistent
    /// table.
    #[default]
    None,
    /// The table of a fill, with the layout the fill was given (title data,
    /// `rage_desc_table_layout`).
    Transient(u64),
    /// Persistent table `i` of the title's array.
    Persistent(u32),
}

/// An entry's class in a layout: its run of words (shader resource views,
/// unordered access views, constant buffer views), in the order the title
/// lays them out. An entry of [`entries`] is its index in the table with
/// the class at [`CLASS_SHIFT`].
pub(crate) const SRV: u32 = 0;
pub(crate) const UAV: u32 = 1;
pub(crate) const CBV: u32 = 2;
pub(crate) const CLASS_SHIFT: u32 = 16;
/// The entry's index in the table.
pub(crate) const INDEX: u32 = 0xFFFF;

thread_local! {
    /// The thread's last fill no bind has taken: the table's address and
    /// its layout (0: none).
    static NOTE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// The title has filled the table at `table` (its CPU address, which is the
/// address its bind passes: the layer's heaps have one address for the CPU
/// and the GPU) whole, as `layout` lays it out. Called by the front end's
/// detour of each fill function after the function returned, on the thread
/// that filled; a fill with no bind after it (a table of no slots on a
/// compute flush) leaves a note the next fill replaces.
///
/// The transient fill reads the shader resource views' words by the count
/// at +11 and the unordered access views' by +13; the persistent tables'
/// writer adds +10 and +12 to those runs. A transient layout with either
/// set would be read in the wrong words by the title's own fill: counted,
/// and the first said.
pub fn filled(table: u64, layout: u64) {
    crate::thin::filled(table, layout);
    add(N::Fills, 1);
    if layout != 0 {
        // SAFETY: the layout the title's fill has just read, title data.
        let [a, b] = unsafe { [((layout + 10) as *const u8).read(), ((layout + 12) as *const u8).read()] };
        if a | b != 0 {
            add(N::OddLayouts, 1);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    layout = format_args!("{layout:#x}"),
                    "descriptor tables: a transient table's layout has bytes +10 or +12 set, which its fill does not read \
                     (said once; counted)"
                )
            });
        }
    }
    NOTE.set((table, layout));
}

/// A fill the calling thread noted when it made a call now recorded by this thread
/// (`crate::thin`): the note alone, the fill was counted at the call.
pub(crate) fn note(table: u64, layout: u64) {
    NOTE.set((table, layout));
}

/// The calling thread's note as it stands ([`note`] puts it back), for `crate::thin`'s tests.
#[cfg(test)]
pub(crate) fn note_now() -> (u64, u64) {
    NOTE.get()
}

/// The thread has recorded a stream of another thread's calls: no note of those is left for
/// the next stream.
pub(crate) fn forget_note() {
    NOTE.set((0, 0));
}

/// The layout of the calling thread's last fill, if it filled the table at
/// `table`, which the thread binds now: the note is taken. A table with a
/// note is a table just filled, whatever was bound at its address before.
pub(crate) fn noted(table: u64) -> Option<u64> {
    let (at, layout) = NOTE.get();
    (at == table && layout != 0).then(|| {
        NOTE.set((0, 0));
        crate::thin::fill_taken();
        layout
    })
}

/// What describes `table`, bound with no fill of the calling thread's
/// before it: the persistent table at that address, else nothing.
pub(crate) fn unfilled(table: u64) -> Described {
    persistent().and_then(|p| p.at(table)).map_or(Described::None, Described::Persistent)
}

/// The size in slots of the table `described` describes, with its entries
/// put into `out` (each its index in the table, its class at
/// [`CLASS_SHIFT`]), read from its layout now. None for no description or
/// no layout. An entry at or past the table's size is left out (said once).
pub(crate) fn entries(described: Described, out: &mut Vec<u32>) -> Option<u32> {
    let (layout, persistent) = layout_of(described)?;
    Some(parse_entries(layout, persistent, out))
}

fn layout_of(described: Described) -> Option<(u64, bool)> {
    let (layout, persistent) = match described {
        Described::None => return None,
        Described::Transient(layout) => (layout, false),
        Described::Persistent(i) => (*persistent()?.layouts.get(i as usize)?, true),
    };
    (layout != 0).then_some((layout, persistent))
}

/// Share parsed entries, never cached title bytes. Title objects may be freed
/// or rebuilt at the same address while a recording thread's cache survives.
/// Compare the full parsed layout before handing out a previously shared slice.
pub(crate) fn entries_cached(described: Described) -> Option<(u32, Arc<[u32]>)> {
    let (layout, persistent) = layout_of(described)?;
    if layout_scratch_on() && layout_cache_on() {
        return Some(scratch_entries(layout, persistent));
    }
    let mut parsed = Vec::new();
    let count = parse_entries(layout, persistent, &mut parsed);
    if layout_cache_on() {
        return Some((count, LAYOUTS.with_borrow_mut(|cache| intern_layout(cache, layout, persistent, count, parsed))));
    }
    LAYOUT_MISSES.fetch_add(1, Relaxed);
    Some((count, parsed.into()))
}

type CachedLayout = (u64, bool, u32, Arc<[u32]>);

fn intern_layout(cache: &mut Vec<CachedLayout>, layout: u64, persistent: bool, count: u32, parsed: Vec<u32>) -> Arc<[u32]> {
    if let Some(entry) = cache.iter_mut().find(|entry| entry.0 == layout && entry.1 == persistent) {
        if entry.2 == count && entry.3.as_ref() == parsed.as_slice() {
            LAYOUT_HITS.fetch_add(1, Relaxed);
            return entry.3.clone();
        }
        LAYOUT_MISSES.fetch_add(1, Relaxed);
        entry.2 = count;
        entry.3 = parsed.into();
        return entry.3.clone();
    }
    LAYOUT_MISSES.fetch_add(1, Relaxed);
    if cache.len() >= 128 {
        cache.clear();
    }
    let entries: Arc<[u32]> = parsed.into();
    cache.push((layout, persistent, count, entries.clone()));
    entries
}

#[cfg(test)]
mod recycled_layout_tests {
    use super::*;
    #[test]
    fn object_address_reuse_cannot_return_old_descriptor_bindings() {
        let mut cache = vec![];
        let old = intern_layout(&mut cache, 32, false, 4, vec![0, 2]);
        assert!(Arc::ptr_eq(&old, &intern_layout(&mut cache, 32, false, 4, vec![0, 2])));
        let new = intern_layout(&mut cache, 32, false, 4, vec![1, 3]);
        assert_eq!(old.as_ref(), &[0, 2]);
        assert_eq!(new.as_ref(), &[1, 3]);
        assert!(!Arc::ptr_eq(&new, &intern_layout(&mut cache, 32, false, 9, vec![1, 3])));
    }
}

thread_local! {
    /// Layouts this thread has parsed: (layout, persistent, slot count, entries).
    static LAYOUTS: RefCell<Vec<CachedLayout>> = const { RefCell::new(Vec::new()) };
}

/// Laboratory A/B: off unless explicitly set to 1. Do not log in this
/// once-only initializer; descriptor parsing may itself enter a log subscriber.
fn layout_scratch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_TABLE_LAYOUT_SCRATCH").is_ok_and(|v| v.trim() == "1"))
}

fn scratch_entries(layout: u64, persistent: bool) -> (u32, Arc<[u32]>) {
    // Parse outside the cache borrow: the parser can log a warning, and a
    // subscriber may re-enter here. Each active parse owns its scratch.
    let mut parsed = SCRATCH_LAYOUTS.with_borrow_mut(|cache| std::mem::take(&mut cache.scratch));
    parsed.clear();
    let count = parse_entries(layout, persistent, &mut parsed);
    let entries = SCRATCH_LAYOUTS.with_borrow_mut(|cache| {
        let entries = intern_scratch_layout(&mut cache.by_address, layout, persistent, count, &parsed);
        // Keep only the larger of two completed parses' buffers on reentry.
        // The wire header bounds a layout to 5 * u8::MAX entries.
        if parsed.capacity() > cache.scratch.capacity() {
            cache.scratch = parsed;
        }
        entries
    });
    (count, entries)
}

type ByAddress = crate::host::FastMap<(u64, bool), (u32, Arc<[u32]>)>;

#[derive(Default)]
struct LayoutCache {
    by_address: ByAddress,
    scratch: Vec<u32>,
}

/// An address is only a lookup hint: check count and every projected word.
/// A shared result never borrows scratch and is valid past reuse/eviction.
fn intern_scratch_layout(by: &mut ByAddress, layout: u64, persistent: bool, count: u32, parsed: &[u32]) -> Arc<[u32]> {
    let key = (layout, persistent);
    if let Some((old_count, entries)) = by.get_mut(&key) {
        if *old_count == count && entries.as_ref() == parsed {
            LAYOUT_HITS.fetch_add(1, Relaxed);
        } else {
            LAYOUT_MISSES.fetch_add(1, Relaxed);
            *old_count = count;
            *entries = Arc::from(parsed);
        }
        return entries.clone();
    }
    LAYOUT_MISSES.fetch_add(1, Relaxed);
    if by.len() >= 128 {
        by.clear();
    }
    let entries: Arc<[u32]> = Arc::from(parsed);
    by.insert(key, (count, entries.clone()));
    entries
}

#[cfg(test)]
mod scratch_layout_tests {
    use super::*;
    #[test]
    fn object_address_reuse_cannot_return_old_descriptor_bindings() {
        let mut cache = ByAddress::default();
        let old = intern_scratch_layout(&mut cache, 32, false, 4, &[0, 2]);
        assert!(Arc::ptr_eq(&old, &intern_scratch_layout(&mut cache, 32, false, 4, &[0, 2])));
        let new = intern_scratch_layout(&mut cache, 32, false, 4, &[1, 3]);
        assert_eq!(old.as_ref(), &[0, 2]);
        assert_eq!(new.as_ref(), &[1, 3]);
        assert!(!Arc::ptr_eq(&new, &intern_scratch_layout(&mut cache, 32, false, 9, &[1, 3])));
    }
    #[test]
    fn scratch_is_not_shared_and_rollover_preserves_old_published_layouts() {
        let mut cache = ByAddress::default();
        let mut scratch = vec![0, 2];
        let old = intern_scratch_layout(&mut cache, 32, false, 4, &scratch);
        assert!(!Arc::ptr_eq(&old, &intern_scratch_layout(&mut cache, 32, true, 4, &scratch)));
        scratch[1] = 2 | UAV << CLASS_SHIFT;
        let changed = intern_scratch_layout(&mut cache, 32, false, 4, &scratch);
        for address in 100..300 {
            intern_scratch_layout(&mut cache, address, true, 0, &[]);
            assert!(cache.len() <= 128);
        }
        scratch.clear();
        assert_eq!(old.as_ref(), &[0, 2]);
        assert_eq!(changed.as_ref(), &[0, 2 | UAV << CLASS_SHIFT]);
    }
}

thread_local! {
    static SCRATCH_LAYOUTS: RefCell<LayoutCache> = RefCell::new(LayoutCache::default());
}

static LAYOUT_HITS: AtomicU64 = AtomicU64::new(0);
static LAYOUT_MISSES: AtomicU64 = AtomicU64::new(0);

/// Layout cache hits and misses since the last call (the descriptor tables report).
pub(crate) fn layout_cache_counts() -> (u64, u64) {
    (LAYOUT_HITS.swap(0, Relaxed), LAYOUT_MISSES.swap(0, Relaxed))
}

fn layout_cache_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::perf_flags::speed_on("LARP_TABLE_LAYOUT_CACHE"))
}

/// A layout's entries parsed into `out`, its slot count: the runs as the
/// title's code that fills such a table reads them.
fn parse_entries(layout: u64, persistent: bool, out: &mut Vec<u32>) -> u32 {
    let byte = |at: u64| -> u32 {
        // SAFETY: a layout the title's fill or table object names, title
        // data that lives as long as the program or the object using it.
        u32::from(unsafe { ((layout + at) as *const u8).read() })
    };
    // SAFETY: as above, its slot count.
    let count = u32::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
    let runs = if persistent {
        [
            (SRV, byte(10) + byte(11)),
            (UAV, byte(12) + byte(13)),
            (CBV, byte(15)),
        ]
    } else {
        [(SRV, byte(11)), (UAV, byte(13)), (CBV, byte(15))]
    };
    let mut at = layout + 24;
    out.reserve(runs.iter().map(|r| r.1 as usize).sum());
    for (class, n) in runs {
        for _ in 0..n {
            // SAFETY: as above, the layout's words.
            let word = unsafe { (at as *const u32).read_unaligned() };
            at += 4;
            let k = word >> 16 & 0x3FF;
            if k >= count {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        layout = format_args!("{layout:#x}"),
                        k,
                        count,
                        "descriptor tables: a layout names an entry past the table's size; left out (said once)"
                    )
                });
                continue;
            }
            out.push(k | class << CLASS_SHIFT);
        }
    }
    count
}

/// The front end's place of the title's array of persistent table objects
/// ([`persistent_tables`]): the array's address, its count, the address of
/// the byte that says they are made, and in an object the offsets of the
/// layout pointer and of the table's address.
static OBJECTS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

/// Where the title keeps its persistent tables: `count` pointers from
/// `array` to table objects, each with its layout pointer at `layout_at`
/// (the low two bits the table's root index) and its table's address at
/// `table_at`; an object is null for a block that has no layout. The title
/// makes them all in one call at its init and then sets the byte at `made`:
/// the array is read once that byte is set. Called by the front end before
/// the title runs.
pub fn persistent_tables(array: usize, count: usize, made: usize, layout_at: usize, table_at: usize) {
    for (slot, value) in OBJECTS.iter().zip([array, count, made, layout_at, table_at]) {
        slot.store(value, Relaxed);
    }
}

/// One persistent table.
struct Table {
    start: u64,
    end: u64,
    index: u32,
}

/// The persistent tables, by address, and by its index in the title's
/// array each one's layout (0: no table there) and count of writes.
struct Persistent {
    tables: Vec<Table>,
    layouts: Box<[u64]>,
    writes: Box<[AtomicU64]>,
    /// With `crate::tabledirect`: the device's copies into each table under way ([`writing`]).
    busy: Box<[std::sync::atomic::AtomicU32]>,
    /// The first table's start and the last one's end.
    low: u64,
    high: u64,
}

impl Persistent {
    /// The index of the table that begins at `table`.
    fn at(&self, table: u64) -> Option<u32> {
        let i = self.tables.partition_point(|t| t.start < table);
        self.tables.get(i).filter(|t| t.start == table).map(|t| t.index)
    }
}

static PERSISTENT: OnceLock<Persistent> = OnceLock::new();

/// The persistent tables, read from the title's array once the title has
/// made its objects; none before (or without the front end's place of it).
fn persistent() -> Option<&'static Persistent> {
    if let Some(p) = PERSISTENT.get() {
        return Some(p);
    }
    let [array, count, made, layout_at, table_at] = OBJECTS.each_ref().map(|a| a.load(Relaxed));
    // SAFETY: a byte of the title's image, which the front end placed.
    if array == 0 || count == 0 || made == 0 || unsafe { (made as *const u8).read_volatile() } == 0 {
        return None;
    }
    let mut tables = Vec::with_capacity(count);
    let mut layouts = vec![0u64; count].into_boxed_slice();
    for i in 0..count {
        // SAFETY: the title's array of `count` pointers, in its image.
        let object = unsafe { ((array + 8 * i) as *const usize).read_volatile() };
        if object == 0 {
            continue;
        }
        // SAFETY: a table object the title made, which lives until its
        // shutdown.
        let (layout, start) = unsafe {
            (((object + layout_at) as *const u64).read() & !3, ((object + table_at) as *const u64).read())
        };
        if layout == 0 || start == 0 {
            continue;
        }
        // SAFETY: the object's layout, title data.
        let slots = u64::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
        layouts[i] = layout;
        tables.push(Table { start, end: start + 32 * slots, index: i as u32 });
    }
    tables.sort_by_key(|t| t.start);
    let (low, high) = (tables.first().map_or(0, |t| t.start), tables.iter().map(|t| t.end).max().unwrap_or(0));
    let writes = (0..count).map(|_| AtomicU64::new(0)).collect();
    let busy = (0..count).map(|_| std::sync::atomic::AtomicU32::new(0)).collect();
    let p = PERSISTENT.get_or_init(|| Persistent { tables, layouts, writes, busy, low, high });
    tracing::debug!(
        tables = p.tables.len(),
        "descriptor tables: the persistent ones read from the title's table objects, {:#x} to {:#x}",
        p.low,
        p.high
    );
    Some(p)
}

/// The count of writes into persistent table `i` so far.
pub(crate) fn writes(i: u32) -> u64 {
    PERSISTENT.get().and_then(|p| p.writes.get(i as usize)).map_or(0, |w| w.load(Relaxed))
}

/// The device wrote the view descriptors `[dst, dst + len)` (bytes): each
/// persistent table it meets has its count of writes moved.
pub(crate) fn written(dst: u64, len: u64) {
    meeting(dst, len, |p, i| {
        p.writes[i].fetch_add(1, SeqCst);
    });
}

/// Calls `f` with each persistent table `[dst, dst + len)` meets.
fn meeting(dst: u64, len: u64, mut f: impl FnMut(&Persistent, usize)) {
    let Some(p) = PERSISTENT.get() else {
        return;
    };
    let end = dst + len;
    if end <= p.low || dst >= p.high {
        return;
    }
    // Tables are disjoint: from the last that begins at or before `dst`.
    let from = p.tables.partition_point(|t| t.start <= dst).saturating_sub(1);
    for t in p.tables[from..].iter().take_while(|t| t.start < end) {
        if t.end > dst {
            f(p, t.index as usize);
        }
    }
}

/// A copy of the device's into `[dst, dst + len)` under way, from this call to the guard's
/// drop, which comes after [`written`] (`crate::descriptor::copy_simple`): a publisher that
/// reads a table while one is under way, or whose table's count moved while it read, does
/// not take what it read as the table's ([`mark`]). One add and one subtract per table met;
/// nothing waits.
pub(crate) fn writing(dst: u64, len: u64) -> Writing {
    meeting(dst, len, |p, i| {
        p.busy[i].fetch_add(1, SeqCst);
    });
    Writing { dst, len }
}

/// [`writing`]'s guard.
pub(crate) struct Writing {
    dst: u64,
    len: u64,
}

impl Drop for Writing {
    fn drop(&mut self) {
        meeting(self.dst, self.len, |p, i| {
            p.busy[i].fetch_sub(1, SeqCst);
        });
    }
}

/// Persistent table `i`'s change mark: its count of writes, and whether a copy into it is
/// under way ([`writing`]). A reader that finds the same count and none under way before and
/// after it read the table's records read them as no write changed them.
pub(crate) fn mark(i: u32) -> (u64, bool) {
    PERSISTENT.get().map_or((0, false), |p| {
        let i = i as usize;
        let busy = p.busy.get(i).is_some_and(|b| b.load(SeqCst) != 0);
        (p.writes.get(i).map_or(0, |w| w.load(SeqCst)), busy)
    })
}

/// What is counted of tables' lists, since the start.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    /// Fills noted ([`filled`]).
    Fills,
    /// Lists built, of transient and of persistent tables, and the entries
    /// in them.
    BuiltTransient,
    BuiltPersistent,
    Entries,
    /// Of those entries, the ones named by their bytes' place in the heap
    /// view (`crate::draw`'s `bytes_word`); and the views made of such
    /// bytes at a bind, for a stage whose program takes the entry's word as
    /// a slot alone, and those of them for a program that takes every entry
    /// of the table so (a replacement shader, a table reached at a place
    /// the code computes).
    Bytes,
    /// Of those entries in built lists, the ones whose bytes begin 4, 8
    /// or 12 bytes into a 16-byte unit of the heap view and are named by
    /// their place all the same (`LARP_HEAP_BYTES_PLACE`): before, such
    /// an entry had no place word. A slot-alone stage still makes a view
    /// of it (`ByteViews`), so this is entries named, not binds saved.
    BytesSubPlace,
    ByteViews,
    ByteViewsEvery,
    /// Binds that found their table's list standing with nothing owed by
    /// the entries their stage reads, and of them those with no entry of
    /// the list owed (no entry read).
    Found,
    Skipped,
    /// Binds that made entries their stage reads readable, and those
    /// entries.
    Worked,
    WorkedEntries,
    /// Standing lists whose entries were taken again (a record's staged
    /// slot may have moved), whose entries' work became owed again (the
    /// host list's bits of buffer views or of texture views emptied), and
    /// whose entries of buffer objects' copies' work did (a write lock on
    /// an object opened).
    Retaken,
    Emptied,
    Opened,
    /// Lists copied forward into the scratch chunk a bind reads.
    Copied,
    /// Transient lists built from the list of the fill before at their
    /// root slot (`crate::draw`'s `State::stand`): those lists, the entries
    /// they carried from it, and the lists that kept its place (no word
    /// changed).
    Carries,
    Carried,
    CarriesInPlace,
    /// Persistent tables' lists (`crate::draw`'s `SharedList`, `LARP_TABLE_SHARED`): those
    /// published for other recordings after a build, with the entries of them another list may
    /// take as they are; the lists built from a published one, the entries they took from it and
    /// those they found themselves.
    Published,
    PublishedTaken,
    Adopted,
    AdoptedEntries,
    AdoptedAnew,
    /// Revisions (`crate::draw`'s `table_revision`, `LARP_TABLE_REVISION`): lists built that
    /// took words from a revision published under other counts, the entries taken and those
    /// found anew; transient lists published as their layout's revision; `check`: entries whose
    /// word a revision would give, compared with the word found, and those that differ.
    Revised,
    RevisedTaken,
    RevisedAnew,
    Donated,
    RevisedChecked,
    RevisedDiffer,
    /// Diagnostics builds' check: carried entries
    /// whose word was found again as a build finds it, and those found
    /// another.
    #[cfg(feature = "diagnostics")]
    CarryCompared,
    #[cfg(feature = "diagnostics")]
    CarryDifferent,
    /// Of the carried words a build finds another for, not counted
    /// different: a slot of a set of views of per-frame memory that ended
    /// (the list's word shows the same view until the list ends).
    #[cfg(feature = "diagnostics")]
    CarrySetEnded,
    /// Root arguments at a bind (`crate::draw`'s `Sent`): tables, views and
    /// blocks of constants sent to the host list, and those not sent as the
    /// list had them.
    RootTables,
    RootTablesSame,
    RootViews,
    RootViewsSame,
    RootConstants,
    RootConstantsSame,
    /// Blocks of root constants sent as their changed span alone
    /// (`LARP_ROOT_SPAN`), and the dwords at their ends not sent.
    RootConstantsSpan,
    RootConstantsSpanDwords,
    /// Words of lists copied into a bind's scratch chunk
    /// (`crate::draw`'s chunk unification), and words of a list a copy did
    /// not carry as the stage reads no entry there (`LARP_LIST_TRIM`): the
    /// heap-bytes economics of a bind, in words.
    ListWordsCopied,
    ListWordsTrimmed,
    /// Draws and dispatches dropped for a table nothing described.
    Dropped,
    /// Fills whose layout has +10 or +12 set.
    OddLayouts,
}

const COUNTS: usize = N::OddLayouts as usize + 1;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// A thread's counts not yet in [`TOTAL`], and how many were added since
/// they last went there.
struct Local {
    counts: [Cell<u64>; COUNTS],
    adds: Cell<u32>,
}

thread_local! {
    static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; COUNTS], adds: Cell::new(0) } };
}

/// A thread's counts go to the total after this many additions.
const TOGETHER: u32 = 256;

/// Counts `by` of `n`. The recording threads count at every bind of every
/// table, so each counts for itself and adds to the total [`TOGETHER`] at a
/// time (a report is short of what its threads still hold: under that many
/// additions each); and only where a report is printed (a diagnostics
/// build, or with the card's time). What is rare and says a premise is
/// wrong is counted at once, always.
pub(crate) fn add(n: N, by: u64) {
    if matches!(n, N::Dropped | N::OddLayouts) {
        TOTAL[n as usize].fetch_add(by, Relaxed);
        return;
    }
    if !(cfg!(feature = "diagnostics") || crate::cardzones::times() || crate::drawcalls::on()) {
        return;
    }
    LOCAL.with(|l| {
        let c = &l.counts[n as usize];
        c.set(c.get() + by);
        l.adds.set(l.adds.get() + 1);
        if l.adds.get() == TOGETHER {
            l.adds.set(0);
            for (total, mine) in TOTAL.iter().zip(&l.counts) {
                match mine.replace(0) {
                    0 => {}
                    v => {
                        total.fetch_add(v, Relaxed);
                    }
                }
            }
        }
    });
}

/// The counts since the last call with `seen`, per frame.
fn since(seen: &Mutex<[u64; COUNTS]>, frames: f64) -> [f64; COUNTS] {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    std::array::from_fn(|i| {
        let now = TOTAL[i].load(Relaxed);
        let n = now.wrapping_sub(seen[i]);
        seen[i] = now;
        n as f64 / frames
    })
}

/// The counts as a report's text.
fn text(v: &[f64; COUNTS]) -> String {
    let at = |n: N| v[n as usize];
    format!(
        "{:.0} fills noted; lists built {:.0} of transient tables, {:.0} of persistent ones ({:.0} entries, {:.0} of \
         them views named by their bytes' place in the heap view, {:.0} of those beginning 4, 8 or 12 bytes into a unit; {:.1} views made of such bytes for a stage whose program \
         takes the entry as a slot alone, {:.1} of them for a program that takes every entry of the table so); binds of a standing list: {:.0} with nothing owed by the entries their stage reads ({:.0} of them with no entry of the \
         list owed: none read), {:.0} that made {:.0} entries readable; {:.0} standing lists taken again (a staged slot \
         may have moved), {:.0} with their entries' work owed again (bits emptied), {:.0} with their buffer objects' \
         entries' work owed again (a write lock on an object opened); {:.1} lists copied forward into a bind's scratch \
         chunk; {:.1} draws or dispatches dropped for a table nothing described; {:.1} fills whose layout has +10 or +12 \
         set; {:.0} transient lists built from the list of the fill before at their root slot, {:.0} entries carried \
         from it, {:.0} of those lists in its place (no word changed); persistent lists published {:.1} ({:.0} entries \
         of them for another list to take), built from a published one {:.0} ({:.0} entries taken, {:.0} found); built \
         from a revision under other counts {:.0} ({:.0} entries taken, {:.0} found), transient lists published as \
         their layout's revision {:.0}, revision words compared {:.0} ({:.0} other than found); root \
         arguments at a bind, sent and not sent as \
         the host list had them: tables {:.0} and {:.0}, views {:.0} and {:.0}, blocks of constants {:.0} and {:.0} ({:.0} sent as their changed span alone, {:.0} end dwords not sent); \
         list words copied into a bind's chunk {:.0}, words a trimmed copy left behind {:.0}{}",
        at(N::Fills),
        at(N::BuiltTransient),
        at(N::BuiltPersistent),
        at(N::Entries),
        at(N::Bytes),
        at(N::BytesSubPlace),
        at(N::ByteViews),
        at(N::ByteViewsEvery),
        at(N::Found),
        at(N::Skipped),
        at(N::Worked),
        at(N::WorkedEntries),
        at(N::Retaken),
        at(N::Emptied),
        at(N::Opened),
        at(N::Copied),
        at(N::Dropped),
        at(N::OddLayouts),
        at(N::Carries),
        at(N::Carried),
        at(N::CarriesInPlace),
        at(N::Published),
        at(N::PublishedTaken),
        at(N::Adopted),
        at(N::AdoptedEntries),
        at(N::AdoptedAnew),
        at(N::Revised),
        at(N::RevisedTaken),
        at(N::RevisedAnew),
        at(N::Donated),
        at(N::RevisedChecked),
        at(N::RevisedDiffer),
        at(N::RootTables),
        at(N::RootTablesSame),
        at(N::RootViews),
        at(N::RootViewsSame),
        at(N::RootConstants),
        at(N::RootConstantsSame),
        at(N::RootConstantsSpan),
        at(N::RootConstantsSpanDwords),
        at(N::ListWordsCopied),
        at(N::ListWordsTrimmed),
        carry_check_text(v),
    )
}

/// The check's counts, for [`text`].
fn carry_check_text(_v: &[f64; COUNTS]) -> String {
    #[cfg(feature = "diagnostics")]
    return format!(
        "; check: {:.0} carried words compared with the word a build finds, {:.3} different, {:.3} more a slot of \
         an ended set of views of per-frame memory",
        _v[N::CarryCompared as usize],
        _v[N::CarryDifferent as usize],
        _v[N::CarrySetEnded as usize],
    );
    #[cfg(not(feature = "diagnostics"))]
    String::new()
}

/// The diagnostics report's line (`crate::descriptor::host::drawstat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::debug!("  descriptor tables from the title's fills per frame: {}", text(&since(&SEEN, frames)));
}

/// Behind the report of the card's time (`LARP_CARD_TIMES`): the counts
/// since the last report, `frames` being the frames of that time.
pub(crate) fn report(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::info!(
        "descriptor tables from the title's fills (LARP_CARD_TIMES), per frame over {frames:.0} frames: {}",
        text(&since(&SEEN, frames))
    );
}
