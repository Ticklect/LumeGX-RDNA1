//! Command lists whose calls are written down and recorded into the host list later, on threads
//! of the layer's own (`LARP_LIST_THIN`).
//!
//! On the console a list call writes a few words into the list's memory and returns; here it
//! finds views, makes memory readable and records host commands, and a frame is as long as the
//! busiest of the title's recording threads takes for that. With this a call of a list between
//! its reset and its close only writes its arguments down ([`Op`]), with what they point to that
//! the caller may let go of at its return (`crate::argcopy::own_all`). At the close the
//! stream goes to a pool of threads, which run the list's methods with those arguments in their
//! order: the title's thread is free for its next list meanwhile. A long list does not wait
//! for its close: every [`chunk_calls`] calls the stream so far is sealed and handed over
//! while the title goes on writing, so recording starts during the recording and a submission
//! waits at most for the last chunk of a list, not the whole of it. The chunks of a list are
//! recorded in their order, one at a time (a host list's state is the calls' order); the
//! pool takes the longest waiting stream first, and a submission records the queued streams
//! of its lists, longest first, before it sleeps on one being recorded.
//!
//! **What must be settled first.** Whatever looks at the list's host side sees it as the calls
//! so far left it: a submission ([`settle_all`], which records a stream no thread has begun
//! itself instead of waiting for one), the list's next reset, its release, and every call or
//! hook that is not written down, by `crate::list::host_list` ([`settle`]). Such a call in the
//! middle of a recording records what was written so far on the caller's own thread, and the
//! list goes on being written down after it: right whatever the call, at the price of the time
//! this is meant to save, so the calls that do it are counted ([`report`]).
//!
//! **What does not wait.** The memory a list hands the title is handed out at the call
//! (`allocate_upload`), and the list's state is told of the block in the stream's order; the
//! memory of the recording before goes at the reset call. A table's fill and a root view's size
//! reach a bind through the calling thread (`crate::tablefill`, `crate::rootsize`): the thread
//! keeps the last of each, and the next call written down takes them into its stream ahead of
//! itself, where the thread that records the stream says them again.
//!
//! **What it assumes of the title**, as the console does: memory a call names (a table, constants,
//! vertices, a resource object) is as the call found it until the list has been submitted. Not
//! assumed of target and depth view slots, which a title writes again from one pass to the
//! next: a call that names one takes what lies there with it ([`Op::Views`]). Not guarded
//! against: an object released, or a persistent table written, between a call and its list's
//! submission.
//!
//! - `LARP_LIST_THIN=0|1|auto` (default `auto`): `auto` is on where the thread budget
//!   (`larp_core::recording`) gives a pool, from 16 processors, since the recording needs
//!   processors the title's threads leave free. On a small PC it stays off.
//! - `LARP_LIST_THIN_WORKERS`: the pool's threads (unset, the budget's: half the processors
//!   past eight, one to eight).
//! - `LARP_LIST_THIN_CHUNK`: the calls a stream is sealed at during a recording (unset, 512;
//!   `0`: only at the close, as before).
//! - `LARP_LIST_THIN_SHARE=0|1` (unset: the budget's, on from 16 to 23 processors): a list
//!   of few calls ([`SMALL`]), and any list closed while every thread of the pool has one, is
//!   recorded by the thread that closed it, there and then ([`Room`]): the pool's threads are
//!   kept for the long lists, and no list stands in a queue for a submission to find unrecorded.
//! - `LARP_LIST_THIN_BOOST=0|1` (unset: as above): a pool thread runs above normal priority
//!   while it records, where [`share`] is on, and in any case from when a thread sleeps on
//!   the list it is recording to that list's end.

use std::cell::{Cell, UnsafeCell};
use std::collections::{BinaryHeap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::object::This;
mod ops;
#[cfg(test)]
mod fake;

use ops::{Op, Ops};

fn processors() -> usize {
    crate::threadpol::usable_processors()
}

/// This PC's thread budget (`larp_core::recording`): the pool's size, and
/// whether the lists are shared with the title's threads, where nothing
/// names them. (On 12 processors the two threads a pool would leave for
/// recording the lists were slower than the title's own recording: about
/// 1 ms a frame, so the budget gives it none there.)
fn budget() -> larp_core::recording::ThreadBudget {
    larp_core::recording::thread_budget(processors())
}

/// Whether new title lists are made with the table that writes their calls down (the newer
/// lists' alone).
#[inline]
pub(crate) fn on() -> bool {
    asked() && crate::device::newer()
}

fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = std::env::var("LARP_LIST_THIN").unwrap_or_default();
        match asked.trim() {
            "1" => true,
            "0" | "off" => false,
            _ => budget().thin_workers > 0,
        }
    })
}

/// Whether what calls written down point to is copied into their list's pages
/// (`crate::argpages`, `LARP_LIST_THIN_PAGES`, on; `0`: a block each).
fn paged() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::speed_on("LARP_LIST_THIN_PAGES");
        if on {
            tracing::info!("command lists written down: what their calls point to is copied into pages of the list's own (LARP_LIST_THIN_PAGES)");
        }
        on
    })
}


fn workers() -> usize {
    static WORKERS: OnceLock<usize> = OnceLock::new();
    *WORKERS.get_or_init(workers_asked)
}

fn workers_asked() -> usize {
    std::env::var("LARP_LIST_THIN_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or_else(|| budget().thin_workers)
        .clamp(1, 8)
}

/// The calls a stream is sealed at during a recording (`LARP_LIST_THIN_CHUNK`,
/// unset 512, `0` only at the close): about a third of the long lists a
/// submission used to sleep on whole, so the last chunk it can wait for is
/// bounded by this and the earlier ones are recorded beside the writing.
fn chunk_calls() -> usize {
    static CHUNK: OnceLock<usize> = OnceLock::new();
    *CHUNK.get_or_init(|| parse_chunk(std::env::var("LARP_LIST_THIN_CHUNK").ok().as_deref()))
}

fn parse_chunk(value: Option<&str>) -> usize {
    match value.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(0) => 0,
        Some(n) => n.max(64),
        None => 512,
    }
}

/// A switch that is on or off as asked, else `by_default` (the budget's
/// sharing: a pool of a few threads, on which every list handed over made
/// frames uneven; from 24 processors the pool keeps up).
fn asked_or_shared(value: Result<String, std::env::VarError>, by_default: bool) -> bool {
    match value.as_deref().map(str::trim) {
        Ok("1") => true,
        Ok("0" | "off") => false,
        _ => by_default,
    }
}

/// Whether a short list, or one closed while the pool has no thread free, is its closing
/// thread's to record (`LARP_LIST_THIN_SHARE`).
fn share() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked_or_shared(std::env::var("LARP_LIST_THIN_SHARE"), budget().thin_share);
        if on {
            tracing::info!("command lists: a short one, or one closed while every thread that records them is busy, is recorded by its own thread (LARP_LIST_THIN_SHARE)");
        }
        on
    })
}

/// With [`share`], a list of fewer calls than this is recorded where it is closed: most of a
/// frame's some 200 lists are short, and took the pool's threads from the few long ones.
const SMALL: usize = 256;

/// Whether a pool thread another sleeps on is raised (`LARP_LIST_THIN_BOOST`). The title's
/// recording threads run at highest and its task workers too: on a full machine a pool thread
/// at normal can be left waiting for a processor with a submission waiting for it.
fn boost() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked_or_shared(std::env::var("LARP_LIST_THIN_BOOST"), budget().thin_share);
        if on {
            tracing::info!("command lists: a thread recording one that another thread sleeps on runs above normal priority (LARP_LIST_THIN_BOOST)");
        }
        on
    })
}

/// The jobs handed to the pool and not yet let go of by it.
struct Room(AtomicUsize);

static ROOM: Room = Room(AtomicUsize::new(0));

impl Room {
    /// Takes a place among `threads` for a job, if one is free.
    fn take(&self, threads: usize) -> bool {
        self.0.fetch_update(AcqRel, Relaxed, |n| (n < threads).then_some(n + 1)).is_ok()
    }

    /// A place whether or not one is free.
    fn add(&self) {
        self.0.fetch_add(1, Relaxed);
    }

    fn leave(&self) {
        self.0.fetch_sub(1, Release);
    }

    /// Whether every one of `threads` has a job.
    fn full(&self, threads: usize) -> bool {
        self.0.load(Relaxed) >= threads
    }
}

/// A recording's sealed chunks: every one of them, in order, for a settle
/// to find; those not yet handed to the pool, because an earlier chunk of
/// the list is still being recorded; and whether one is. Chunks of a list
/// are recorded in order, one at a time: the thread that finishes one
/// takes the next held one itself, so no pool thread ever waits on a
/// chunk queued behind it.
#[derive(Default)]
struct Chain {
    jobs: Vec<Arc<Job>>,
    held: VecDeque<Arc<Job>>,
    active: bool,
}

/// What a title list holds for this.
#[derive(Default)]
pub(crate) struct OnList {
    /// Calls are being written down, or a closed stream is not recorded yet: a look at the
    /// list's host side settles first ([`settle`]).
    pending: AtomicBool,
    /// Between a reset and a close written down. The recording thread's.
    recording: AtomicBool,
    /// The recording's way, chosen at its reset: copies into pages ([`paged`]).
    paged: AtomicBool,
    /// The list this is part of, as its reset named it (0: none yet): a
    /// sealed chunk is handed over in its name.
    list: AtomicUsize,
    /// The calls a stream is sealed at in this recording ([`chunk_calls`],
    /// chosen at its reset; 0: only at the close).
    chunk: AtomicUsize,
    /// The calls written down since the reset, or since they were last recorded or sealed. The
    /// recording thread's alone: a list is recorded by one thread at a time.
    ops: UnsafeCell<Ops>,
    /// The recording's sealed chunks, in their order ([`Chain`]).
    chain: Mutex<Chain>,
    /// The last stream's vectors, emptied, for the next: a list's recordings are much of a size.
    kept: Mutex<Ops>,
    /// With [`paged`]: the pages the calls written down since the reset point into (the
    /// recording thread's, as `ops`), and the last stream's, emptied, for the next.
    pages: UnsafeCell<crate::argpages::Pages>,
    kept_pages: Mutex<crate::argpages::Pages>,
    /// The way tests give a recording (paged or not), in place of the switch.
    #[cfg(test)]
    test_mode: Mutex<Option<bool>>,
}

// SAFETY: `ops` is the recording thread's alone (a list is recorded by one thread at a time);
// the pointers in the operations name their own blocks, title memory and title objects.
unsafe impl Sync for OnList {}
// SAFETY: as above.
unsafe impl Send for OnList {}

impl OnList {
    /// Whether a look at the list's host side must settle first.
    #[inline]
    pub(crate) fn pending(&self) -> bool {
        // (Acquire: a thread that finds it settled sees all the recording thread left.)
        self.pending.load(Acquire)
    }

    /// The calls written down so far.
    #[allow(clippy::mut_from_ref)]
    fn ops(&self) -> &mut Ops {
        // SAFETY: the recording thread's own (`OnList::ops`).
        unsafe { &mut *self.ops.get() }
    }

    /// The calling thread's last fill and root view sizes no call took yet, ahead of the next
    /// call written down.
    fn side(&self) {
        if !SIDE.get() {
            return;
        }
        SIDE.set(false);
        let ops = self.ops();
        let (table, layout) = FILL.replace((0, 0));
        if layout != 0 {
            ops.push(Op::Fill { table, layout });
        }
        let frame = crate::frame::current();
        SIZES.with(|sizes| {
            for (k, size) in sizes.iter().enumerate() {
                let (address, size, stored) = size.replace((0, 0, 0));
                // (A bind takes a size stored in its frame or the one before: an older one,
                // of a list whose calls ran at once, is no bind's.)
                if address != 0 && stored + 1 >= frame {
                    ops.push(Op::Sized { compute: k == 1, address, size, });
                }
            }
        });
    }

    fn push(&self, op: Op) {
        self.side();
        self.ops().push(op);
        // Not at the close: that stream is the close's to hand over whole.
        if !matches!(op, Op::One { slot, .. } if usize::from(slot) == CLOSE) {
            self.maybe_seal();
        }
    }

    /// Seals the stream so far and hands it over, where it has reached
    /// this recording's chunk size at a place a chunk may end
    /// ([`sealable`]): recording it starts while the title writes on.
    fn maybe_seal(&self) {
        let chunk = self.chunk.load(Relaxed);
        if chunk == 0 || !self.recording.load(Relaxed) {
            return;
        }
        let ops = self.ops();
        if ops.len() < chunk || !sealable(ops.ops.last()) {
            return;
        }
        seal(self);
    }

    /// A call of the method at `slot` with `args`, which point into `blocks` (or the pages).
    fn push_call(&self, slot: usize, args: &[u64; 7], blocks: Vec<crate::argcopy::Block>) {
        self.side();
        let ops = self.ops();
        ops.keep(blocks);
        ops.push_call(slot, args);
        self.maybe_seal();
    }

    /// The view slots at `handles` (0: none) as they are now, for the next call.
    fn push_views(&self, handles: &[u64]) {
        self.side();
        self.ops().push_views(handles.iter().filter(|&&h| h != 0).map(|&h| (h, crate::descriptor::view_now(h))),);
    }

    fn paged(&self) -> bool {
        self.paged.load(Relaxed)
    }
}

/// The title list's own part (`crate::list::thin_of`), or a test's.
#[inline]
fn on_of<'a>(this: This) -> &'a OnList {
    #[cfg(test)]
    if let Some(on) = fake::of(this) {
        return on;
    }
    crate::list::thin_of(this)
}

/// Whether `this` is a test's list, which has no list of the layer's around it.
#[inline]
fn testing(_this: This) -> bool {
    #[cfg(test)]
    return fake::of(_this).is_some();
    #[cfg(not(test))]
    false
}

/// Whether a recording reset now copies into pages.
fn mode(_on: &OnList) -> bool {
    #[cfg(test)]
    if let Some(m) = *_on.test_mode.lock().unwrap_or_else(|e| e.into_inner()) {
        return m;
    }
    paged()
}

const QUEUED: u8 = 0;
const RUNNING: u8 = 1;
const DONE: u8 = 2;

/// A sealed stream, or one chunk of it, on its way into its host list.
struct Job {
    list: usize,
    /// Its calls: the pool takes the longest waiting stream first, since a
    /// submission sleeps on the longest list, not on the average one.
    calls: usize,
    /// Sealed in this order, the pool's tie-break among streams of a size.
    seq: u64,
    /// The recording's last chunk, whose recording settles the list: an
    /// earlier chunk leaves it pending, as the title is still writing it.
    last: bool,
    ops: UnsafeCell<Ops>,
    /// The pages its operations point into ([`paged`]), for as long as they exist.
    pages: UnsafeCell<crate::argpages::Pages>,
    state: AtomicU8,
    done: Mutex<bool>,
    told: Condvar,
    /// The pool thread recording it, as a handle to set its priority by (0: none, or not a pool
    /// thread), and whether a thread that sleeps on the job raised it: set with `done` locked
    /// and not yet true, so that the pool thread finds it once it has told `done`.
    runner: AtomicUsize,
    raised: AtomicBool,
    /// For the submission trace (`crate::timeline::links`), else `None`.
    trace: Option<Traced>,
}

/// What a traced job keeps of itself, on the timeline clock (`crate::timeline::now`): its
/// number (never reused; the list's generation), its close, when the thread
/// that took it began and finished it and which thread that was ([`BY_POOL`], [`BY_SETTLE`],
/// [`BY_SUBMIT`]), and the host list number it was recorded under (`HostList::id`, which the
/// recording's reset gives).
struct Traced {
    number: u64,
    closed: AtomicU64,
    started: AtomicU64,
    finished: AtomicU64,
    by: AtomicU8,
    host: AtomicU64,
}

/// Who recorded a traced job.
const BY_POOL: u8 = 1;
const BY_SETTLE: u8 = 2;
const BY_SUBMIT: u8 = 3;

/// Who records a job or a chunk on this thread, when it is not the pool.
fn by_here() -> u8 {
    if SUBMITTING.get() { BY_SUBMIT } else { BY_SETTLE }
}

/// What a settle found and did, for the submission trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    /// Recorded before the settle looked.
    Done,
    /// Recorded by the settling thread, from `start` to `end`.
    Helped { start: u64, end: u64 },
    /// Begun by another thread: the settling thread slept from `start` to `end`.
    Waited { start: u64, end: u64 },
}

thread_local! {
    /// Set by a submission's settle (`settle_all` with a trace): the jobs this thread records
    /// itself are said to be the submitting thread's.
    static SUBMITTING: Cell<bool> = const { Cell::new(false) };
}

// SAFETY: `ops` is touched by the one thread that takes the job from `QUEUED` to `RUNNING`; the
// pointers in it name the operations' own blocks, title memory and title objects.
unsafe impl Send for Job {}
// SAFETY: as above.
unsafe impl Sync for Job {}

thread_local! {
    /// The title list whose stream this thread is recording into its host list now (0: none):
    /// its methods' looks at the host side do not settle ([`settle`]).
    static RECORDS: Cell<usize> = const { Cell::new(0) };
    /// The thread's last fill no call took ([`filled`]), its last root view sizes by kind with
    /// the frame they were stored in ([`sized`]), and whether there is any.
    static FILL: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static SIZES: [Cell<(u64, u64, u64)>; 2] = const { [Cell::new((0, 0, 0)), Cell::new((0, 0, 0))] };
    static SIDE: Cell<bool> = const { Cell::new(false) };
}

/// The title filled a table (`crate::tablefill::filled`), by the calling thread: for the bind
/// that follows, if it is written down.
#[inline]
pub(crate) fn filled(table: u64, layout: u64) {
    if on() && RECORDS.get() == 0 {
        note_fill(table, layout);
    }
}

fn note_fill(table: u64, layout: u64) {
    FILL.set((table, layout));
    SIDE.set(true);
}

/// A bind run at once took the thread's last fill (`crate::tablefill::noted`): it is no call
/// written down's.
#[inline]
pub(crate) fn fill_taken() {
    if RECORDS.get() == 0 {
        FILL.set((0, 0));
    }
}

/// Whether this thread is recording a stream of calls written down into its host list.
#[inline]
pub(crate) fn recording_here() -> bool {
    RECORDS.get() != 0
}

/// The title's setter stored a root view's size (`crate::rootsize::learned`), likewise.
#[inline]
pub(crate) fn sized(compute: bool, address: u64, size: u64) {
    if on() && RECORDS.get() == 0 {
        note_size(compute, address, size);
    }
}

fn note_size(compute: bool, address: u64, size: u64) {
    SIZES.with(|s| s[usize::from(compute)].set((address, size, crate::frame::current())));
    SIDE.set(true);
}

type Method = extern "system" fn(This, u64, u64, u64, u64, u64, u64, u64) -> u64;
type ClearDepth = extern "system" fn(This, u64, u32, f32, u32, u32, u64);
type DepthBounds = extern "system" fn(This, f32, f32);
type Reset = extern "system" fn(This, This, This, u32) -> i32;

const CLOSE: usize = 9;
const RESET: usize = 10;
const CLEAR_DEPTH: usize = 51;
const DEPTH_BOUNDS: usize = 70;
const RESET_X: usize = 139;
const UPLOAD: usize = 148;

fn method(slot: usize) -> *const () {
    crate::list::newer_functions()[slot]
}

/// Records `op` (of `ops`) into `this`'s host list: the method it was a call of, on this thread.
fn run(this: This, op: &Op, ops: &Ops) {
    #[cfg(test)]
    if testing(this) {
        return fake::sink(this, op, ops);
    }
    match *op {
        Op::ClearDepth { at } => {
            let w = ops.clear_depth(at);
            // SAFETY: the method of that slot, with the arguments the title gave it.
            let method: ClearDepth = unsafe { std::mem::transmute(method(CLEAR_DEPTH)) };
            method(this, w[0], w[1] as u32, f32::from_bits(w[2] as u32), w[3] as u32, w[4] as u32, w[5],);
        }
        Op::DepthBounds(min, max) => {
            // SAFETY: as above.
            let method: DepthBounds = unsafe { std::mem::transmute(method(DEPTH_BOUNDS)) };
            method(this, min, max);
        }
        Op::Reset { allocator, pipeline, } => crate::list::reset_written(this, allocator as This, pipeline as This),
        Op::Upload { at, size } => crate::list::upload_told(this, at, size),
        Op::Views { .. } => {}
        Op::Fill { table, layout } => crate::tablefill::note(table, layout),
        Op::Sized { compute, address, size, } => crate::rootsize::learned(compute, address, size),
        _ => {
            if let Some((slot, a)) = ops.call_of(op) {
                // SAFETY: the method of that slot, with the arguments the title gave it (those
                // it does not read are 0).
                let method: Method = unsafe { std::mem::transmute(method(slot)) };
                method(this, a[0], a[1], a[2], a[3], a[4], a[5], a[6]);
            }
        }
    }
}

/// Records `ops` into `this`'s host list on this thread, in order.
fn run_all(this: This, ops: &Ops) {
    let before = RECORDS.replace(this as usize);
    let mut views = false;
    for op in &ops.ops {
        if let Op::Views { start, len } = *op {
            crate::descriptor::keep_views(Some(ops.views(start, len)));
            views = true;
            continue;
        }
        run(this, op, ops);
        if std::mem::take(&mut views) {
            crate::descriptor::keep_views(None);
        }
    }
    crate::descriptor::keep_views(None);
    RECORDS.set(before);
}

impl Job {
    fn new(list: usize, ops: Ops, trace: Option<Traced>) -> Job {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        Job {
            list,
            calls: ops.len(),
            seq: SEQ.fetch_add(1, Relaxed),
            last: true,
            ops: UnsafeCell::new(ops),
            pages: UnsafeCell::new(crate::argpages::Pages::default()),
            state: AtomicU8::new(QUEUED),
            done: Mutex::new(false),
            told: Condvar::new(),
            runner: AtomicUsize::new(0),
            raised: AtomicBool::new(false),
            trace,
        }
    }

    /// With the pages its operations point into.
    fn with_pages(self, pages: crate::argpages::Pages) -> Job {
        Job { pages: UnsafeCell::new(pages), ..self }
    }

    /// Records the stream, by the thread that took it from `QUEUED` (`by`: which, for the trace).
    fn run(&self, by: u8) -> Option<Arc<Job>> {
        if let Some(t) = &self.trace {
            t.by.store(by, Relaxed);
            t.started.store(crate::timeline::now(), Relaxed);
        }
        // Told done whatever comes of it: a thread may be waiting.
        struct Tell<'a>(&'a Job);
        impl Drop for Tell<'_> {
            fn drop(&mut self) {
                if let Some(t) = &self.0.trace {
                    // (Before `DONE`: a thread that finds it done finds the time.)
                    t.finished.store(crate::timeline::now(), Relaxed);
                }
                if self.0.list != 0 && self.0.last {
                    on_of(self.0.list as This).pending.store(false, Release);
                }
                self.0.state.store(DONE, Release);
                *self.0.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
                self.0.told.notify_all();
            }
        }
        let _tell = Tell(self);
        // SAFETY: this thread took the job (`Job`).
        let ops = unsafe { &mut *self.ops.get() };
        if self.list != 0 {
            run_all(self.list as This, ops);
            crate::tablefill::forget_note();
        }
        let mut ops = std::mem::take(ops);
        // Room past a bound goes back: one huge list does not pin its
        // vectors' capacity for every recording after it.
        ops.clear_within(64 * 1024);
        // (Emptied after the operations that point into them.)
        // SAFETY: this thread took the job, as above.
        let mut pages = std::mem::take(unsafe { &mut *self.pages.get() });
        pages.reset();
        if self.list != 0 {
            let on = on_of(self.list as This);
            *on.kept.lock().unwrap_or_else(|e| e.into_inner()) = ops;
            if !pages.is_bare() {
                *on.kept_pages.lock().unwrap_or_else(|e| e.into_inner()) = pages;
            }
            if let Some(t) = &self.trace {
                t.host.store(crate::list::host_id_recorded(self.list as This), Relaxed);
            }
        }
        // Finish touching the list before publication. After DONE (or the
        // final pending=false), the title may reset or destroy its list.
        // The last chunk cannot have a successor in this recording.
        if self.last { None } else { next_held(self) }
    }

    /// Returns once the stream is recorded: by this thread if none has begun it. `before_wait`
    /// runs once, if this thread is to sleep, before it takes the job's lock.
    fn settle(self: &Arc<Self>, before_wait: &mut dyn FnMut()) -> Settled {
        if self.state.compare_exchange(QUEUED, RUNNING, AcqRel, Acquire).is_ok() {
            COUNTS[HELPED].fetch_add(1, Relaxed);
            let start = if self.trace.is_some() { crate::timeline::now() } else { 0 };
            run_claimed(self, by_here());
            let end = self.trace.as_ref().map_or(0, |t| t.finished.load(Relaxed));
            return Settled::Helped { start, end };
        }
        if self.state.load(Acquire) == DONE {
            return Settled::Done;
        }
        before_wait();
        let started = std::time::Instant::now();
        let start = if self.trace.is_some() { crate::timeline::now() } else { 0 };
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        if !*done && boost() {
            let runner = self.runner.load(Acquire);
            if runner != 0 && !self.raised.swap(true, Relaxed) {
                COUNTS[RAISED].fetch_add(1, Relaxed);
                crate::threadpol::raise(runner, true);
            }
        }
        while !*done {
            done = self.told.wait(done).unwrap_or_else(|e| e.into_inner());
        }
        drop(done);
        COUNTS[WAITS].fetch_add(1, Relaxed);
        COUNTS[WAITED_US].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        crate::stutter::add(crate::stutter::Work::Lists, started.elapsed().as_micros() as u64,);
        let end = if self.trace.is_some() { crate::timeline::now() } else { 0 };
        Settled::Waited { start, end }
    }

    /// The job's state now, read without a lock (a sample).
    fn state_now(&self) -> u8 {
        self.state.load(Acquire)
    }
}

/// A job in the pool's queue, ordered longest first and, among streams of
/// a size, in the order they were sealed.
struct Queued(Arc<Job>);

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for Queued {}
impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Queued {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .calls
            .cmp(&other.0.calls)
            .then_with(|| other.0.seq.cmp(&self.0.seq))
    }
}

struct Pool {
    queue: Mutex<BinaryHeap<Queued>>,
    told: Condvar,
}

impl Pool {
    fn push(&self, job: Arc<Job>) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push(Queued(job));
        self.told.notify_one();
    }

    fn pop(&self) -> Arc<Job> {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match queue.pop() {
                Some(Queued(job)) => return job,
                None => queue = self.told.wait(queue).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }
}

thread_local! {
    /// This pool thread's handle for a waiter to raise it by (0: not a pool
    /// thread, or no boost).
    static POOL_HANDLE: Cell<usize> = const { Cell::new(0) };
}

/// Records `job`, which this thread has taken from `QUEUED`, and then the
/// held chunks of its list in their order, each as it is reached: a list's
/// chunks are recorded in order by whoever finishes the one before, so
/// they never stand in the pool's queue behind other lists, and no thread
/// waits on a chunk it could be recording.
fn run_claimed(job: &Arc<Job>, by: u8) {
    let mut job = job.clone();
    loop {
        job.runner.store(POOL_HANDLE.get(), Release);
        let next = job.run(by);
        job_row(&job);
        let Some(next) = next else { return };
        if next
            .state
            .compare_exchange(QUEUED, RUNNING, AcqRel, Acquire)
            .is_err()
        {
            // A settle took it first, in order after this one: its thread
            // carries the chain on.
            return;
        }
        COUNTS[POOLED].fetch_add(1, Relaxed);
        job = next;
    }
}

/// The next held chunk of `job`'s list, where `job` was the one being
/// recorded; `None`, and the list is no longer active, where there is
/// none.
fn next_held(job: &Job) -> Option<Arc<Job>> {
    if job.list == 0 {
        return None;
    }
    let on = on_of(job.list as This);
    let mut chain = on.chain.lock().unwrap_or_else(|e| e.into_inner());
    match chain.held.pop_front() {
        Some(next) => Some(next),
        None => {
            chain.active = false;
            None
        }
    }
}

/// Hands `job` to the pool, starting its threads where this is the first
/// stream handed over: a recording whose lists are all recorded where
/// they close starts no pool thread.
fn enqueue(job: Arc<Job>) {
    ROOM.add();
    pool().push(job);
}

/// Puts `job` among its list's chunks; whether the recording had sealed
/// one before it (it is a long list, already being recorded beside the
/// writing).
fn register(on: &OnList, job: &Arc<Job>) -> bool {
    let mut chain = on.chain.lock().unwrap_or_else(|e| e.into_inner());
    let streamed = !chain.jobs.is_empty();
    chain.jobs.push(job.clone());
    streamed
}

/// Hands a registered `job` over: to the pool where no chunk of its list
/// is being recorded, else held for the thread recording that one to take
/// next, in order.
fn dispatch(on: &OnList, job: Arc<Job>) {
    {
        let mut chain = on.chain.lock().unwrap_or_else(|e| e.into_inner());
        if chain.active {
            chain.held.push_back(job);
            return;
        }
        chain.active = true;
    }
    enqueue(job);
}

/// Whether a stream may end after `last`: not after a call's view slots,
/// a table's fill or a root view's size, which the next call takes from
/// the thread that records it. Those stay with the call they belong to,
/// in the chunk after.
fn sealable(last: Option<&Op>) -> bool {
    !matches!(
        last,
        Some(Op::Views { .. } | Op::Fill { .. } | Op::Sized { .. })
    )
}

/// Seals `on`'s stream so far and hands it over ([`OnList::maybe_seal`]):
/// the recording thread goes on writing into vectors and pages of its own
/// again, the last chunk's emptied ones where they have come back.
fn seal(on: &OnList) {
    let ops = std::mem::take(on.ops());
    // SAFETY: the recording thread's own pages (`OnList::pages`).
    let pages = std::mem::take(unsafe { &mut *on.pages.get() });
    let calls = ops.len();
    let mut job = Job::new(on.list.load(Relaxed), ops, trace_now()).with_pages(pages);
    job.last = false;
    let job = Arc::new(job);
    COUNTS[CHUNKS].fetch_add(1, Relaxed);
    COUNTS[CHUNK_OPS].fetch_add(calls as u64, Relaxed);
    COUNTS[OPS].fetch_add(calls as u64, Relaxed);
    register(on, &job);
    dispatch(on, job);
    let now = on.ops();
    if !now.has_room() {
        *now = std::mem::take(&mut *on.kept.lock().unwrap_or_else(|e| e.into_inner()));
    }
    // SAFETY: as above.
    let pages = unsafe { &mut *on.pages.get() };
    if pages.is_bare() {
        *pages = std::mem::take(&mut *on.kept_pages.lock().unwrap_or_else(|e| e.into_inner()));
    }
    pages.reset();
}

/// The threads that record sealed streams, started at the first one
/// handed over.
fn pool() -> &'static Pool {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool: &'static Pool = Box::leak(Box::new(Pool { queue: Mutex::new(BinaryHeap::new()), told: Condvar::new() }));
        tracing::info!(
            processors = processors(),
            workers = workers(),
            chunk_calls = chunk_calls(),
            "command lists: calls are written down and recorded on threads of the layer's, longest first (LARP_LIST_THIN)"
        );
        for n in 0..workers() {
            let made = std::thread::Builder::new().name(format!("larp: records lists {n}")).spawn(move || {
                let own = if boost() { crate::threadpol::own_handle() } else { 0 };
                POOL_HANDLE.set(own);
                loop {
                    let job = pool.pop();
                    // (Not if a thread that needed it has begun it meanwhile.)
                    if job.state.compare_exchange(QUEUED, RUNNING, AcqRel, Acquire).is_ok() {
                        COUNTS[POOLED].fetch_add(1, Relaxed);
                        // With sharing, the pool is kept for the long lists
                        // a submission sleeps on: above normal for the
                        // whole recording, not only once a waiter sleeps.
                        let raised = boost() && share();
                        if raised {
                            crate::threadpol::raise(own, true);
                        }
                        run_claimed(&job, BY_POOL);
                        if raised || job.raised.load(Relaxed) {
                            crate::threadpol::raise(own, false);
                        }
                    }
                    ROOM.leave();
                }
            });
            if let Err(e) = made {
                tracing::warn!(error = %e, "command lists: a thread to record lists could not be started");
            }
        }
        pool
    })
}

/// Before a look at the host side of `this` (`on`: its own), which is pending: its closed stream
/// is recorded, by this thread if no other has begun it; or what was written down so far of a
/// recording under way is recorded by this thread, its own. Nothing for the thread that is
/// recording the list's stream now.
#[cold]
pub(crate) fn settle(this: This, on: &OnList) {
    settle_with(this, on, &mut || {});
}

/// [`settle`], with what came of the closed stream if there was one (`before_wait` as
/// [`Job::settle`]'s) and whether a recording under way was recorded here.
fn settle_with(this: This, on: &OnList, before_wait: &mut dyn FnMut()) -> (Option<Settled>, bool) {
    if RECORDS.get() == this as usize {
        return (None, false);
    }
    // The recording's chunks in their order: each is recorded here where
    // none has begun it, and slept on where one has. `before_wait` runs
    // at the first sleep only, not at every chunk's.
    let jobs: Vec<Arc<Job>> = on.chain.lock().unwrap_or_else(|e| e.into_inner()).jobs.clone();
    let mut settled = None;
    let mut waited = false;
    for job in &jobs {
        let outcome = job.settle(&mut || {
            if !waited {
                waited = true;
                before_wait();
            }
        });
        settled = Some(merge_settled(settled, outcome));
    }
    let mut inline = false;
    // (Whatever became of the stream before: a recording under way has calls of its own.)
    if on.recording.load(Relaxed) {
        // Taken, as recording a call may write another down.
        let mut ops = std::mem::take(on.ops());
        if !ops.is_empty() {
            inline = true;
            COUNTS[INLINE].fetch_add(1, Relaxed);
            COUNTS[INLINE_OPS].fetch_add(ops.len() as u64, Relaxed);
            run_all(this, &ops);
            ops.clear_within(64 * 1024);
        }
        let now = on.ops();
        if now.is_empty() {
            *now = ops;
        }
    }
    (settled, inline)
}

/// Two chunks' settles as the list's: a sleep is what the list cost the
/// settling thread, then work it did itself, then finding it done. The
/// span is the first chunk's start to the last one's end.
fn merge_settled(before: Option<Settled>, next: Settled) -> Settled {
    match (before, next) {
        (None, next) | (Some(Settled::Done), next) => next,
        (Some(before), Settled::Done) => before,
        (Some(Settled::Waited { start, .. }), Settled::Waited { end, .. }) => {
            Settled::Waited { start, end }
        }
        (Some(Settled::Waited { start, end }), Settled::Helped { .. }) => {
            Settled::Waited { start, end }
        }
        (Some(Settled::Helped { start, .. }), Settled::Waited { end, .. }) => {
            Settled::Waited { start, end }
        }
        (Some(Settled::Helped { start, .. }), Settled::Helped { end, .. }) => {
            Settled::Helped { start, end }
        }
    }
}

/// Before a submission of `lists`: each one's stream is recorded. `call`: the submission's
/// number in the trace (`crate::timeline::links`, 0: none), and `entry` its entry on the
/// timeline clock: its rows are then written ([`traced`]).
pub(crate) fn settle_all(lists: &[This], call: u64, entry: u64) {
    if !on() {
        return;
    }
    // (The settle's whole span, from entry to its return. The send after it is
    // [`Submission`]'s.)
    let started = std::time::Instant::now();
    settle_lists(lists, call, entry);
    let done = std::time::Instant::now();
    let settle_us = done.duration_since(started).as_micros() as u64;
    // The settle is done: what follows until the first send is the
    // serial remainder ([`sending`] counts it apart from the settle).
    ENTERED.with(|entered| {
        if let Some((at, settled)) = entered.get() {
            if settled.is_none() {
                entered.set(Some((at, Some(done))));
            }
        }
    });
    COUNTS[SETTLES].fetch_add(1, Relaxed);
    COUNTS[SETTLE_US].fetch_add(settle_us, Relaxed);
    COUNTS[SETTLE_MAX_US].fetch_max(settle_us, Relaxed);
    larp_core::diag::add(larp_core::diag::C::ThinSettles, 1);
    larp_core::diag::add(larp_core::diag::C::ThinSettleUs, settle_us);
    larp_core::diag::max(larp_core::diag::C::ThinSettleMaxUs, settle_us);
}

thread_local! {
    /// The entry of the title's submission this thread is in and when
    /// its settle finished, until its first send.
    static ENTERED: Cell<Option<(std::time::Instant, Option<std::time::Instant>)>> =
        const { Cell::new(None) };
}

/// A title submission, from its entry to its first send to a host queue ([`sending`]):
/// dropped before one, it is counted as held (its lists wait behind
/// another submission's wait and go with a later one).
pub(crate) struct Submission(bool);

/// At the entry of a title submission.
pub(crate) fn submission() -> Submission {
    let on = on();
    if on {
        ENTERED.set(Some((std::time::Instant::now(), None)));
    }
    Submission(on)
}

impl Drop for Submission {
    fn drop(&mut self) {
        if self.0 && ENTERED.take().is_some() {
            COUNTS[HELD].fetch_add(1, Relaxed);
        }
    }
}

/// Before lists go to a host queue: the first send of the title submission this thread is in.
/// (A queue's held parts sent first on its behalf count as its first send: what it waited
/// for went to the card.)
pub(crate) fn sending() {
    if let Some((entered, settled)) = ENTERED.take() {
        let now = std::time::Instant::now();
        let whole = now.duration_since(entered).as_micros() as u64;
        COUNTS[SENT].fetch_add(1, Relaxed);
        COUNTS[SENT_US].fetch_add(whole, Relaxed);
        COUNTS[SENT_MAX_US].fetch_max(whole, Relaxed);
        larp_core::diag::add(larp_core::diag::C::ThinFirstSends, 1);
        larp_core::diag::add(larp_core::diag::C::ThinFirstSendUs, whole);
        larp_core::diag::max(larp_core::diag::C::ThinFirstSendMaxUs, whole);
        // The part after the settle: the queue's cut and detach, the
        // sweep, the submission lock, planning, the asking, the
        // steps and the sends ahead (`crate::critpath` splits it).
        // A send with no settle before it (a held part sent on this
        // submission's behalf) counts the whole span here.
        let after = settled.map_or(whole, |at| now.duration_since(at).as_micros() as u64);
        COUNTS[POST_SETTLE_US].fetch_add(after, Relaxed);
        COUNTS[POST_SETTLE_MAX_US].fetch_max(after, Relaxed);
    }
}

/// [`settle_all`]'s work: each list is settled in order. Before the
/// first of them, where helping is on, the queued streams of all of them
/// are recorded here, longest first: the submitting thread would
/// otherwise sleep on a list being recorded while the longest queued one
/// still stood unbegun, and the frame is gated by that one.
fn settle_lists(lists: &[This], call: u64, entry: u64) {
    if call != 0 {
        let rows = traced(lists, call, entry);
        for row in rows {
            crate::timeline::links::record(|| row);
        }
        return;
    }
    let help = help_first();
    if help {
        help_queued(lists.iter().copied());
    }
    for (i, &this) in lists.iter().enumerate() {
        if this.is_null() {
            continue;
        }
        let on = on_of(this);
        if on.pending() {
            if help {
                settle_with(this, on, &mut || help_queued(lists[i + 1..].iter().copied()));
            } else {
                settle(this, on);
            }
        }
    }
}

/// Whether a submission's thread records its lists' queued streams
/// itself, longest first, before it sleeps on one being recorded
/// (`LARP_SETTLE_HELP`, on; `0` turns it off).
fn help_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::speed_on("LARP_SETTLE_HELP");
        if on {
            tracing::info!("command lists: a submission records its queued lists, longest first, before it waits (LARP_SETTLE_HELP)");
        }
        on
    })
}

/// The first chunk of `on`'s recording not yet recorded, where no thread
/// has begun it: a later chunk is held behind it and is not helped out
/// of order.
fn first_queued(on: &OnList) -> Option<Arc<Job>> {
    let chain = on.chain.lock().unwrap_or_else(|e| e.into_inner());
    match chain.jobs.iter().find(|job| job.state_now() != DONE) {
        Some(job) if job.state_now() == QUEUED => Some(job.clone()),
        _ => None,
    }
}

/// Records, on this thread, the queued streams of `lists` that no thread
/// has begun, longest first.
fn help_queued(lists: impl Iterator<Item = This>) {
    let mut jobs: Vec<Arc<Job>> = lists
        .filter(|this| !this.is_null())
        .filter_map(|this| {
            let on = on_of(this);
            on.pending().then(|| first_queued(on)).flatten()
        })
        .collect();
    jobs.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.seq.cmp(&b.seq)));
    for job in &jobs {
        help(job);
    }
}

/// Records `job` on this thread if no thread has begun it, and the held
/// chunks of its list after it; whether it did.
fn help(job: &Arc<Job>) -> bool {
    if job.state.compare_exchange(QUEUED, RUNNING, AcqRel, Acquire).is_err() {
        return false;
    }
    COUNTS[HELPED].fetch_add(1, Relaxed);
    COUNTS[EARLY].fetch_add(1, Relaxed);
    run_claimed(job, by_here());
    true
}

/// A job's state as a submission found it at its entry (`settle_job` row's `queue`, low bits).
pub(crate) const AT_NONE: u64 = 0;
pub(crate) const AT_QUEUED: u64 = 1;
pub(crate) const AT_RUNNING: u64 = 2;
pub(crate) const AT_DONE: u64 = 3;
/// A recording still under way (not closed) at the submission's entry.
pub(crate) const AT_UNDER_WAY: u64 = 4;
/// What the settle did for a list (`settle_job` row's `card`).
pub(crate) const NOTHING: u64 = 0;
pub(crate) const FOUND_DONE: u64 = 1;
pub(crate) const HELPED_HERE: u64 = 2;
pub(crate) const WAITED: u64 = 3;
pub(crate) const INLINE_HERE: u64 = 4;

/// A required list as the submission found it at its entry.
struct Seen {
    this: This,
    job: Option<Arc<Job>>,
    at: u64,
}

impl Seen {
    fn trace(&self) -> Option<&Traced> {
        self.job.as_ref().and_then(|j| j.trace.as_ref())
    }

    /// Its state now, as [`at_of`]'s (`None`: no job).
    fn state_now(&self) -> Option<u8> {
        self.job.as_ref().map(|j| j.state_now())
    }
}

fn at_of(state: Option<u8>, under_way: bool, pending: bool) -> u64 {
    match state {
        _ if !pending => AT_NONE,
        Some(QUEUED) => AT_QUEUED,
        Some(RUNNING) => AT_RUNNING,
        Some(_) => AT_DONE,
        None if under_way => AT_UNDER_WAY,
        None => AT_NONE,
    }
}

/// The settle of a submission's lists with its trace rows, which the caller records:
/// - `settle_job` for each list: `list` the job's number (0: no job, or one closed untraced),
///   `host` the host list's number it was recorded under, `card` what was done ([`NOTHING`] ..
///   [`INLINE_HERE`]), `queue` its state at entry ([`AT_NONE`] .. [`AT_UNDER_WAY`]) with who
///   recorded it in bits 4.. ([`BY_POOL`], [`BY_SETTLE`], [`BY_SUBMIT`]), data its close, start
///   and finish and this thread's own time on it (helping or asleep), in ns;
/// - `settle_wait` at the first sleep, a sample (states read without locks while others move
///   them): `list` the job slept on, `host`, `card`, `queue` the required lists after it then
///   queued, running and done, data the time, its index, 1 (sampled), the first queued one's job;
/// - `settle`: data entry, settle start, settle end, the last required finish (0: none);
///   `list` the lists, `host` jobs found done, `card` helped, `queue` waits;
/// - `settle_sum`: `list` lists recorded inline, `host` jobs whose trace is missing, data the
///   helped and waited ns (this thread's own, never overlapping), jobs queued and running at
///   entry;
fn traced(lists: &[This], call: u64, entry: u64) -> Vec<crate::timeline::links::Row> {
    let start = crate::timeline::now();
    let seen: Vec<Seen> = lists
        .iter()
        .filter(|l| !l.is_null())
        .map(|&this| {
            let on = on_of(this);
            let pending = on.pending();
            // The recording's last chunk stands for the list in its row;
            // every chunk has a row of its own (`job_row`).
            let job = if pending {
                on.chain.lock().unwrap_or_else(|e| e.into_inner()).jobs.last().cloned()
            } else {
                None
            };
            let mut seen = Seen { this, job, at: 0 };
            seen.at = at_of(seen.state_now(), on.recording.load(Relaxed), pending);
            seen
        })
        .collect();
    let was = SUBMITTING.replace(true);
    let rows = collect(call, entry, start, &seen, |i, s, before_wait| {
        let on = on_of(s.this);
        if on.pending() {
            if help_first() {
                let rest = seen[i + 1..].iter().map(|s| s.this);
                settle_with(s.this, on, &mut || {
                    before_wait();
                    help_queued(rest.clone());
                })
            } else {
                settle_with(s.this, on, before_wait)
            }
        } else {
            // (Pending at entry and recorded since by another thread: found done.)
            (s.state_now().map(|_| Settled::Done), false)
        }
    });
    SUBMITTING.set(was);
    rows
}

/// [`traced`]'s rows, for the lists `seen` at entry, `settle(index, list, before_wait)` settling
/// each in order.
fn collect(
    call: u64,
    entry: u64,
    start: u64,
    seen: &[Seen],
    mut settle: impl FnMut(usize, &Seen, &mut dyn FnMut()) -> (Option<Settled>, bool),
) -> Vec<crate::timeline::links::Row> {
    use crate::timeline::links::Row;
    let mut rows = Vec::with_capacity(seen.len() + 3);
    let mut sum = Sum::default();
    let mut first_wait: Option<Row> = None;
    for (i, s) in seen.iter().enumerate() {
        let rest = &seen[i + 1..];
        let mut before_wait = || {
            if first_wait.is_none() {
                first_wait = Some(wait_sample(call, i, s, rest));
            }
        };
        let (settled, inline) = settle(i, s, &mut before_wait);
        let inline_end = inline.then(crate::timeline::now);
        rows.push(sum.add(call, s, settled, inline_end));
    }
    let end = crate::timeline::now();
    rows.extend(first_wait);
    rows.push(Row {
        event: "settle",
        call,
        list: seen.len() as u64,
        host: sum.done,
        card: sum.helped,
        queue: sum.waits as u32,
        data: [entry, start, end, sum.last],
        ..Default::default()
    });
    rows.push(Row {
        event: "settle_sum",
        call,
        list: sum.inline,
        host: sum.missing,
        data: [sum.helped_ns, sum.waited_ns, sum.queued, sum.running],
        ..Default::default()
    });
    rows
}

/// The required lists after the one slept on, as they stand now (a sample).
fn wait_sample(call: u64, index: usize, slept: &Seen, rest: &[Seen],) -> crate::timeline::links::Row {
    let (mut queued, mut running, mut done, mut first) = (0, 0, 0, 0);
    for s in rest {
        match s.state_now() {
            Some(QUEUED) => {
                queued += 1;
                if first == 0 {
                    first = number(s);
                }
            }
            Some(RUNNING) => running += 1,
            Some(_) => done += 1,
            None => {}
        }
    }
    crate::timeline::links::Row {
        event: "settle_wait",
        call,
        list: number(slept),
        host: queued,
        card: running,
        queue: done,
        data: [crate::timeline::now(), index as u64, 1, first],
    }
}

fn number(s: &Seen) -> u64 {
    s.trace().map_or(0, |t| t.number)
}

/// The sums of a submission's settle ([`traced`]).
#[derive(Default)]
struct Sum {
    done: u64,
    helped: u64,
    waits: u64,
    inline: u64,
    missing: u64,
    helped_ns: u64,
    waited_ns: u64,
    queued: u64,
    running: u64,
    /// The last finish of a required job, or of a recording under way recorded here.
    last: u64,
}

impl Sum {
    fn add(&mut self, call: u64, s: &Seen, settled: Option<Settled>, inline_end: Option<u64>,) -> crate::timeline::links::Row {
        match s.at {
            AT_QUEUED => self.queued += 1,
            AT_RUNNING => self.running += 1,
            _ => {}
        }
        let trace = s.trace();
        if s.job.is_some() && trace.is_none() {
            self.missing += 1;
        }
        let (did, own) = match settled {
            None => (NOTHING, 0),
            Some(Settled::Done) => (FOUND_DONE, 0),
            Some(Settled::Helped { start, end }) => (HELPED_HERE, end.saturating_sub(start)),
            Some(Settled::Waited { start, end }) => (WAITED, end.saturating_sub(start)),
        };
        match did {
            FOUND_DONE => self.done += 1,
            HELPED_HERE => {
                self.helped += 1;
                self.helped_ns += own;
            }
            WAITED => {
                self.waits += 1;
                self.waited_ns += own;
            }
            _ => {}
        }
        let finished = trace.map_or(0, |t| t.finished.load(Relaxed));
        self.last = self.last.max(finished);
        let did = if let Some(at) = inline_end {
            self.inline += 1;
            self.last = self.last.max(at);
            if did == NOTHING { INLINE_HERE } else { did }
        } else {
            did
        };
        let host = match trace {
            Some(t) => t.host.load(Relaxed),
            None => 0,
        };
        crate::timeline::links::Row {
            event: "settle_job",
            call,
            list: trace.map_or(0, |t| t.number),
            host,
            card: did,
            queue: (s.at | u64::from(trace.map_or(0, |t| t.by.load(Relaxed))) << 4) as u32,
            data: [
                trace.map_or(0, |t| t.closed.load(Relaxed)),
                trace.map_or(0, |t| t.started.load(Relaxed)),
                finished,
                own,
            ],
        }
    }
}

/// A traced job's own row, by the thread that recorded it: `list` the host list's number,
/// `host` the job's, `queue` who recorded it, data its close, start and finish.
fn job_row(job: &Job) {
    if let Some(t) = &job.trace {
        crate::timeline::links::record(|| crate::timeline::links::Row {
            event: "job",
            list: t.host.load(Relaxed),
            host: t.number,
            queue: u32::from(t.by.load(Relaxed)),
            data: [t.closed.load(Relaxed), t.started.load(Relaxed), t.finished.load(Relaxed), 0,],
            ..Default::default()
        });
    }
}

/// A trace for a job closed now, while the submission trace is on.
fn trace_now() -> Option<Traced> {
    static NUMBERS: AtomicU64 = AtomicU64::new(1);
    crate::timeline::links::on().then(|| Traced {
        number: NUMBERS.fetch_add(1, Relaxed),
        closed: AtomicU64::new(crate::timeline::now()),
        started: AtomicU64::new(0),
        finished: AtomicU64::new(0),
        by: AtomicU8::new(0),
        host: AtomicU64::new(0),
    })
}

/// Any method without a floating-point argument: written down between a reset and a close
/// written down, else run. The arguments past the method's own are whatever the registers and
/// the caller's stack hold, and are passed on unread.
extern "system" fn written<const SLOT: usize>(this: This, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64,) -> u64 {
    let on = on_of(this);
    if !on.recording.load(Relaxed) {
        // SAFETY: the method of that slot; caller and callee agree on every argument it has.
        let method: Method = unsafe { std::mem::transmute(method(SLOT)) };
        return method(this, a, b, c, d, e, f, g);
    }
    let mut args = [a, b, c, d, e, f, g];
    let blocks = if on.paged() {
        // SAFETY: the recording thread's own pages (`OnList::pages`).
        crate::argcopy::own_into(SLOT, &mut args, unsafe { &mut *on.pages.get() });
        Vec::new()
    } else {
        crate::argcopy::own_all(SLOT, &mut args)
    };
    on.push_call(SLOT, &args, blocks);
    0
}

extern "system" fn written_clear_depth(this: This, handle: u64, flags: u32, depth: f32, stencil: u32, count: u32, rects: u64,) {
    let on = on_of(this);
    if !on.recording.load(Relaxed) {
        // SAFETY: the method of that slot.
        let method: ClearDepth = unsafe { std::mem::transmute(method(CLEAR_DEPTH)) };
        return method(this, handle, flags, depth, stencil, count, rects);
    }
    let (mut rects, mut blocks) = (rects, Vec::new());
    if on.paged() {
        // SAFETY: as in [`written`].
        crate::argcopy::own(&mut rects, count as usize * 16, unsafe { &mut *on.pages.get() });
    } else {
        crate::argcopy::own(&mut rects, count as usize * 16, &mut blocks);
    }
    on.push_views(&[handle]);
    let ops = on.ops();
    ops.keep(blocks);
    ops.push_clear_depth([handle, u64::from(flags), u64::from(depth.to_bits()), u64::from(stencil), u64::from(count), rects,]);
    on.maybe_seal();
}

const TARGETS: usize = 50;
const CLEAR_TARGET: usize = 52;

/// The targets' call `(count, handles, one range, depth)`: its view slots are kept with it.
extern "system" fn written_targets(this: This, count: u64, handles: u64, one_range: u64, depth: u64, e: u64, f: u64, g: u64,) -> u64 {
    let on = on_of(this);
    if on.recording.load(Relaxed) {
        let count = count as u32 as usize;
        let mut slots: Vec<u64> = Vec::with_capacity(count + 1);
        if handles != 0 {
            for i in 0..count {
                // SAFETY: the title passes the first handle of a range of slots (128 bytes a
                // slot, as the method takes them), or `count` handles.
                slots.push(unsafe {
                    if one_range as u32 != 0 { *(handles as *const u64) + 128 * i as u64 } else { *(handles as *const u64).add(i) }
                });
            }
        }
        if depth != 0 {
            // SAFETY: the title passes the depth handle's address.
            slots.push(unsafe { *(depth as *const u64) });
        }
        on.push_views(&slots);
    }
    written::<TARGETS>(this, count, handles, one_range, depth, e, f, g)
}

/// A target's clear `(handle, colour, count, rectangles)`, likewise.
extern "system" fn written_clear_target(this: This, handle: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64,) -> u64 {
    let on = on_of(this);
    if on.recording.load(Relaxed) {
        on.push_views(&[handle]);
    }
    written::<CLEAR_TARGET>(this, handle, b, c, d, e, f, g)
}

extern "system" fn written_depth_bounds(this: This, min: f32, max: f32) {
    let on = on_of(this);
    if !on.recording.load(Relaxed) {
        // SAFETY: the method of that slot.
        let method: DepthBounds = unsafe { std::mem::transmute(method(DEPTH_BOUNDS)) };
        return method(this, min, max);
    }
    on.push(Op::DepthBounds(min, max));
}

/// The list's memory for the title, handed out now; its state is told in the stream's order.
extern "system" fn written_upload(this: This, size: u32, align: u32) -> *mut u8 {
    let on = on_of(this);
    if !on.recording.load(Relaxed) {
        // SAFETY: the method of that slot.
        let method: extern "system" fn(This, u32, u32) -> *mut u8 = unsafe { std::mem::transmute(method(UPLOAD)) };
        return method(this, size, align);
    }
    let at = crate::list::upload_handed(this, size, align);
    if !at.is_null() {
        on.push(Op::Upload { at: at as u64, size: u64::from(size), });
    }
    at
}

/// A reset: the recording before is settled (it was submitted, or is given up), its memory for
/// the title goes, and the calls from here to the close are written down.
extern "system" fn written_reset(this: This, allocator: This, pipeline: This, flags: u32) -> i32 {
    let on = on_of(this);
    if allocator.is_null() {
        // SAFETY: the method of that slot (it has no flags and does not look at them).
        let method: Reset = unsafe { std::mem::transmute(method(RESET)) };
        return method(this, allocator, pipeline, flags);
    }
    if on.pending() {
        settle(this, on);
    }
    // The stream before is recorded: its chunks are no more this list's.
    *on.chain.lock().unwrap_or_else(|e| e.into_inner()) = Chain::default();
    on.list.store(this as usize, Relaxed);
    on.chunk.store(chunk_calls(), Relaxed);
    // The thread records lists, as one that runs a reset itself.
    larp_tracy::title_thread_name("title: records lists");
    crate::threadpol::tag(crate::threadpol::Role::Record);
    if !testing(this) {
        crate::list::uploads_let_go(this);
    }
    on.paged.store(mode(on), Relaxed);
    let ops = on.ops();
    if !ops.has_room() {
        *ops = std::mem::take(&mut *on.kept.lock().unwrap_or_else(|e| e.into_inner()));
    }
    ops.clear_within(64 * 1024);
    // The recording before is settled: nothing points into its pages any more.
    // SAFETY: the recording thread's own pages (`OnList::pages`).
    let pages = unsafe { &mut *on.pages.get() };
    if pages.is_bare() {
        *pages = std::mem::take(&mut *on.kept_pages.lock().unwrap_or_else(|e| e.into_inner()));
    }
    pages.reset();
    on.recording.store(true, Relaxed);
    on.pending.store(true, Release);
    on.push(Op::Reset { allocator: allocator as u64, pipeline: pipeline as u64, });
    0
}

/// A close: the stream's last chunk goes to the pool, or with [`share`]
/// and no thread of it free is recorded here. A list already being
/// recorded in chunks ([`seal`]) is finished here where the pool is
/// full, and otherwise its last chunk follows the earlier ones in order.
/// The pool's threads are started only where a stream is handed over.
extern "system" fn written_close(this: This) -> i32 {
    close(this, share())
}

fn close(this: This, share: bool) -> i32 {
    let on = on_of(this);
    if !on.recording.load(Relaxed) {
        // SAFETY: the method of that slot.
        let method: extern "system" fn(This) -> i32 = unsafe { std::mem::transmute(method(CLOSE)) };
        return method(this);
    }
    on.push(Op::One { slot: CLOSE as u8, a: 0, });
    COUNTS[LISTS].fetch_add(1, Relaxed);
    let ops = std::mem::take(on.ops());
    // SAFETY: the recording thread's own pages (`OnList::pages`): they go with the stream.
    let pages = std::mem::take(unsafe { &mut *on.pages.get() });
    let calls = ops.len();
    COUNTS[OPS].fetch_add(calls as u64, Relaxed);
    let job = Arc::new(Job::new(this as usize, ops, trace_now()).with_pages(pages));
    let streamed = register(on, &job);
    on.recording.store(false, Relaxed);
    if streamed {
        if share && ROOM.full(workers()) {
            // Every pool thread has a list: the rest of this one is
            // recorded here, in order, rather than standing behind them
            // for a submission to sleep on.
            COUNTS[SHARED].fetch_add(1, Relaxed);
            COUNTS[SHARED_OPS].fetch_add(calls as u64, Relaxed);
            settle_with(this, on, &mut || {});
        } else {
            dispatch(on, job);
        }
        return 0;
    }
    if !share {
        enqueue(job);
    } else if calls < SMALL || !ROOM.take(workers()) {
        // (Nobody else has it: a list is submitted after its close returns.)
        if job.state.compare_exchange(QUEUED, RUNNING, AcqRel, Acquire).is_ok() {
            COUNTS[SHARED].fetch_add(1, Relaxed);
            COUNTS[SHARED_OPS].fetch_add(calls as u64, Relaxed);
            run_claimed(&job, BY_SETTLE);
        }
    } else {
        // The place `take` counted is the pool's to let go of.
        pool().push(job);
    }
    0
}

/// `table` (the newer lists') with the methods that write their calls down. A method left as it
/// is settles what was written so far when it looks at the list's host side.
pub(crate) const fn table(mut f: [*const (); 160]) -> [*const (); 160] {
    macro_rules! write {
        ($($slot:literal)*) => { $( f[$slot] = written::<$slot> as *const (); )* };
    }
    write!(12 13 14 15 16 17 19 20 21 22 23 24 25 26 28 29 30 32 35 36 37 38 39 40 41 42 43 44 45 46 47 48
        61 62 71 72 73 74 80 85 86 100 129 131 132 142 146);
    f[TARGETS] = written_targets as *const ();
    f[CLEAR_TARGET] = written_clear_target as *const ();
    f[CLEAR_DEPTH] = written_clear_depth as *const ();
    f[DEPTH_BOUNDS] = written_depth_bounds as *const ();
    f[UPLOAD] = written_upload as *const ();
    f[RESET] = written_reset as *const ();
    f[RESET_X] = written_reset as *const ();
    f[CLOSE] = written_close as *const ();
    f
}

const LISTS: usize = 0;
const OPS: usize = 1;
const POOLED: usize = 2;
const HELPED: usize = 3;
const WAITS: usize = 4;
const WAITED_US: usize = 5;
const INLINE: usize = 6;
const INLINE_OPS: usize = 7;
const EARLY: usize = 8;
const SETTLES: usize = 9;
const SETTLE_US: usize = 10;
const SENT: usize = 11;
const SENT_US: usize = 12;
const HELD: usize = 13;
const SHARED: usize = 14;
const SHARED_OPS: usize = 15;
const RAISED: usize = 16;
const CHUNKS: usize = 17;
const CHUNK_OPS: usize = 18;
const SETTLE_MAX_US: usize = 19;
const POST_SETTLE_US: usize = 20;
const POST_SETTLE_MAX_US: usize = 21;
const SENT_MAX_US: usize = 22;
const COUNTED: usize = 23;
/// Since the last report: lists closed with their calls written down and those calls; streams
/// recorded by the pool and by a thread that needed one; waits for a stream being recorded and
/// their microseconds; recordings under way recorded by their own thread for a call not
/// written down, and the calls so recorded; streams recorded by a submission before it waited
/// ([`help_first`]); title submissions' settles and their microseconds from entry to return
/// (the send not); submissions sent by their own thread and their microseconds from entry to
/// the first send ([`Submission`]), and those held for a later one; streams recorded by the
/// thread that closed them and their calls ([`share`]); pool threads raised ([`boost`]);
/// chunks sealed during a recording and their calls; the longest settle's microseconds
/// (a maximum, not a sum); microseconds from settle return to first send and their
/// longest; the longest entry-to-first-send microseconds (both maxima, not sums).
static COUNTS: [AtomicU64; COUNTED] = [const { AtomicU64::new(0) }; COUNTED];

/// The report's line, while this is on.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let c: [f64; COUNTED] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames.max(1.0));
    // The longest single spans are not per frame: read them back out
    // of the per-frame scaling above.
    let settle_max_ms = c[SETTLE_MAX_US] * frames.max(1.0) / 1e3;
    let post_settle_max = c[POST_SETTLE_MAX_US] * frames.max(1.0) / 1e3;
    let sent_max = c[SENT_MAX_US] * frames.max(1.0) / 1e3;
    tracing::info!(
        "command lists written down (LARP_LIST_THIN), per frame: {:.1} lists of {:.0} calls; recorded by the pool {:.1}, by \
         a thread that needed one {:.1}; {:.1} waits for one being recorded, {:.2} ms; {:.1} recordings recorded by their \
         own thread for a call not written down ({:.0} calls); {:.1} recorded by a submission before it waited; {:.1} \
         submissions' settles, {:.2} ms from entry to return and {:.2} ms at most; {:.1} sent, {:.2} ms from entry to their first send, {:.1} \
         held for a later send ({:.2} ms of it after the settle, longest {:.2} ms; longest entry to first send {:.2} ms); \
         {:.1} recorded at their close ({:.0} calls); {:.1} pool threads raised; {:.1} chunks sealed while \
         writing ({:.0} calls); argument pages held at most {} KiB over all lists",
        c[LISTS],
        c[OPS],
        c[POOLED],
        c[HELPED],
        c[WAITS],
        c[WAITED_US] / 1e3,
        c[INLINE],
        c[INLINE_OPS],
        c[EARLY],
        c[SETTLES],
        c[SETTLE_US] / 1e3,
        settle_max_ms,
        c[SENT],
        c[SENT_US] / 1e3,
        c[HELD],
        c[POST_SETTLE_US] / 1e3,
        post_settle_max,
        sent_max,
        c[SHARED],
        c[SHARED_OPS],
        c[RAISED],
        c[CHUNKS],
        c[CHUNK_OPS],
        crate::argpages::peak_taken() / 1024,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_submission_records_only_queued_jobs_before_it_waits() {
        let queued = Arc::new(Job::new(0, Ops::default(), None));
        let running = Arc::new(Job::new(0, Ops::default(), None));
        running.state.store(RUNNING, Relaxed);
        let done = Arc::new(Job::new(0, Ops::default(), None));
        done.state.store(DONE, Relaxed);
        assert!(help(&queued));
        assert_eq!(queued.state_now(), DONE);
        assert!(*queued.done.lock().unwrap());
        assert!(!help(&queued), "recorded once");
        assert!(!help(&running));
        assert_eq!(running.state_now(), RUNNING, "left to the thread recording it");
        assert!(!help(&done));
    }

    #[test]
    fn lists_are_shared_where_the_pool_is_small() {
        let unset = || Err(std::env::VarError::NotPresent);
        let on: Vec<usize> = [8, 12, 15, 16, 20, 23, 24, 32]
            .into_iter()
            .filter(|&n| asked_or_shared(unset(), larp_core::recording::thread_budget(n).thin_share))
            .collect();
        assert_eq!(on, [16, 20, 23]);
        assert!(asked_or_shared(Ok("1".into()), false));
        assert!(!asked_or_shared(Ok("0".into()), true));
    }

    #[test]
    fn the_pool_takes_the_longest_stream_first() {
        let pool = Pool {
            queue: Mutex::new(BinaryHeap::new()),
            told: Condvar::new(),
        };
        let job = |calls: usize| {
            let mut ops = Ops::default();
            for _ in 0..calls {
                ops.push(Op::DepthBounds(0.0, 1.0));
            }
            Arc::new(Job::new(0, ops, None))
        };
        // A long list closed just before a submission does not stand
        // behind the short ones closed before it; streams of a size keep
        // their order.
        let (short, long, middle, long2) = (job(10), job(1260), job(256), job(1260));
        for job in [&short, &long, &middle, &long2] {
            pool.push(job.clone());
        }
        let taken: Vec<usize> = (0..4).map(|_| pool.pop().calls).collect();
        assert_eq!(taken, [1260, 1260, 256, 10]);
    }

    #[test]
    fn a_chunk_never_ends_before_the_call_its_side_state_belongs_to() {
        assert!(sealable(Some(&Op::DepthBounds(0.0, 1.0))));
        assert!(sealable(None));
        assert!(!sealable(Some(&Op::Views { start: 0, len: 1 })));
        assert!(!sealable(Some(&Op::Fill {
            table: 1,
            layout: 2
        })));
        assert!(!sealable(Some(&Op::Sized {
            compute: false,
            address: 1,
            size: 2
        })));
        assert_eq!(parse_chunk(None), 512);
        assert_eq!(parse_chunk(Some("0")), 0);
        assert_eq!(parse_chunk(Some("8")), 64);
        assert_eq!(parse_chunk(Some("1024")), 1024);
    }

    #[test]
    fn the_pool_has_room_for_a_job_a_thread() {
        let room = Room(AtomicUsize::new(0));
        assert!(room.take(2) && room.take(2));
        assert!(!room.take(2), "every thread has one");
        room.leave();
        assert!(room.take(2));
        // A job handed over whatever the room counts against the next.
        room.add();
        room.leave();
        assert!(!room.take(2));
    }

    /// A pool thread is raised while another sleeps on its job and is back at normal after it.
    #[test]
    fn a_raised_thread_goes_back_to_normal() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        std::thread::spawn(|| {
            // SAFETY: this thread's own pseudo-handle.
            let now = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let own = crate::threadpol::own_handle();
            assert_ne!(own, 0);
            crate::threadpol::raise(own, true);
            assert_eq!(now(), 1);
            crate::threadpol::raise(own, false);
            assert_eq!(now(), 0);
            crate::threadpol::raise(0, true);
            assert_eq!(now(), 0);
        })
        .join()
        .unwrap();
    }

    use crate::timeline::links::Row;

    fn traced_job(number: u64, state: u8) -> Arc<Job> {
        let job = Job::new(
            0,
            Ops::default(),
            Some(Traced {
                number,
                closed: AtomicU64::new(crate::timeline::now()),
                started: AtomicU64::new(0),
                finished: AtomicU64::new(0),
                by: AtomicU8::new(0),
                host: AtomicU64::new(0),
            }),
        );
        job.state.store(state, Release);
        Arc::new(job)
    }

    /// A job recorded by "the pool" now, as a worker's `run` would.
    fn finish(job: &Job) {
        let _ = job.run(BY_POOL);
    }

    fn seen(job: &Arc<Job>) -> Seen {
        Seen { this: std::ptr::null_mut(), job: Some(job.clone()), at: at_of(Some(job.state_now()), false, true), }
    }

    /// The submission's settle as `traced` does it, with the jobs settled directly.
    fn run(seen: &[Seen]) -> (u64, Vec<Row>) {
        let entry = crate::timeline::now();
        let was = SUBMITTING.replace(true);
        let rows = collect(7, entry, entry, seen, |_, s, before_wait| match &s.job {
            Some(job) => (Some(job.settle(before_wait)), false),
            None => (None, false),
        });
        SUBMITTING.set(was);
        (entry, rows)
    }

    fn rows<'a>(rows: &'a [Row], event: &str) -> Vec<&'a Row> {
        rows.iter().filter(|r| r.event == event).collect()
    }

    #[test]
    fn a_stream_is_recorded_once_whoever_asks() {
        let job = Arc::new(Job::new(0, Ops::default(), None));
        job.state.store(RUNNING, Release);
        // Begun by another thread: a settle waits until that thread tells it done.
        let waiter = {
            let job = job.clone();
            std::thread::spawn(move || job.settle(&mut || {}))
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!waiter.is_finished());
        job.state.store(DONE, Release);
        *job.done.lock().unwrap() = true;
        job.told.notify_all();
        assert!(matches!(waiter.join().unwrap(), Settled::Waited { .. }));
        // Done: a later settle returns at once, and takes nothing.
        assert_eq!(job.settle(&mut || {}), Settled::Done);
        assert_eq!(job.state.load(Acquire), DONE);
    }

    #[test]
    fn an_empty_submission_has_its_rows_and_nothing_to_wait_for() {
        let (entry, out) = run(&[]);
        let settle = rows(&out, "settle")[0];
        assert_eq!((settle.list, settle.host, settle.card, settle.queue), (0, 0, 0, 0));
        assert_eq!(settle.data[0], entry);
        assert_eq!(settle.data[3], 0);
        assert!(rows(&out, "settle_job").is_empty() && rows(&out, "settle_wait").is_empty());
        assert_eq!(rows(&out, "settle_sum")[0].data, [0; 4]);
    }

    #[test]
    fn jobs_done_before_entry_leave_no_delay() {
        let a = traced_job(1, QUEUED);
        let b = traced_job(2, QUEUED);
        finish(&a);
        finish(&b);
        let (entry, out) = run(&[seen(&a), seen(&b)]);
        for r in rows(&out, "settle_job") {
            assert_eq!(r.card, FOUND_DONE);
            assert_eq!(r.queue as u64 & 15, AT_DONE);
            assert_eq!(u64::from(r.queue >> 4), u64::from(BY_POOL));
            assert_eq!(r.data[3], 0, "no time of the submitting thread's own");
            assert!(r.data[2] <= entry);
        }
        let settle = rows(&out, "settle")[0];
        assert_eq!((settle.host, settle.card, settle.queue), (2, 0, 0));
        // The last finish is before entry: what remains of it at entry is nothing.
        assert!(settle.data[3] <= entry);
        assert_eq!(rows(&out, "settle_sum")[0].data[..2], [0, 0]);
    }

    #[test]
    fn a_queued_job_is_recorded_by_the_submitting_thread() {
        let a = traced_job(3, QUEUED);
        let (_, out) = run(&[seen(&a)]);
        let r = rows(&out, "settle_job")[0];
        assert_eq!(r.card, HELPED_HERE);
        assert_eq!(r.queue as u64 & 15, AT_QUEUED);
        assert_eq!(u64::from(r.queue >> 4), u64::from(BY_SUBMIT));
        assert_eq!(r.list, 3);
        let settle = rows(&out, "settle")[0];
        assert_eq!((settle.card, settle.queue), (1, 0));
        assert_eq!(settle.data[3], a.trace.as_ref().unwrap().finished.load(Relaxed));
        assert!(rows(&out, "settle_wait").is_empty());
    }

    #[test]
    fn a_wait_on_a_running_job_samples_its_queued_sibling() {
        let a = traced_job(4, RUNNING);
        let b = traced_job(5, QUEUED);
        let worker = {
            let a = a.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(30));
                finish(&a);
            })
        };
        let (_, out) = run(&[seen(&a), seen(&b)]);
        worker.join().unwrap();
        let wait = rows(&out, "settle_wait");
        assert_eq!(wait.len(), 1);
        let w = wait[0];
        assert_eq!((w.list, w.host, w.card, w.queue), (4, 1, 0, 0));
        assert_eq!(w.data[1..], [0, 1, 5]);
        let jobs = rows(&out, "settle_job");
        assert_eq!((jobs[0].card, jobs[1].card), (WAITED, HELPED_HERE));
        assert!(jobs[0].data[3] >= 20_000_000, "the sleep is the thread's own time");
        let settle = rows(&out, "settle")[0];
        let sum = rows(&out, "settle_sum")[0];
        // Own times never overlap: their sum is within the settle's span.
        assert!(sum.data[0] + sum.data[1] <= settle.data[2] - settle.data[1]);
        assert_eq!(settle.data[3], b.trace.as_ref().unwrap().finished.load(Relaxed));
        assert_eq!((sum.data[2], sum.data[3]), (1, 1));
    }

    #[test]
    fn out_of_order_finishes_give_the_latest_and_one_wait() {
        let a = traced_job(6, RUNNING);
        let b = traced_job(7, RUNNING);
        let worker = {
            let (a, b) = (a.clone(), b.clone());
            std::thread::spawn(move || {
                finish(&b);
                std::thread::sleep(std::time::Duration::from_millis(20));
                finish(&a);
            })
        };
        let (_, out) = run(&[seen(&a), seen(&b)]);
        worker.join().unwrap();
        let jobs = rows(&out, "settle_job");
        assert_eq!(jobs[0].card, WAITED);
        assert_eq!(jobs[1].card, FOUND_DONE);
        let settle = rows(&out, "settle")[0];
        assert_eq!(settle.queue, 1);
        assert_eq!(settle.data[3], a.trace.as_ref().unwrap().finished.load(Relaxed));
        assert!(b.trace.as_ref().unwrap().finished.load(Relaxed) <= settle.data[3]);
    }

    #[test]
    fn a_list_reset_after_entry_keeps_the_job_seen_at_entry() {
        // The job seen at entry is held by its own reference: a newer job of the same list
        // (its next recording) neither replaces it nor lends it its state.
        let old = traced_job(8, RUNNING);
        let at_entry = [seen(&old)];
        let newer = traced_job(9, QUEUED);
        let worker = {
            let old = old.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(10));
                finish(&old);
            })
        };
        let (_, out) = run(&at_entry);
        worker.join().unwrap();
        let r = rows(&out, "settle_job")[0];
        assert_eq!(r.list, 8);
        assert_eq!(newer.state_now(), QUEUED);
    }

    #[test]
    fn an_untraced_job_and_no_job_are_counted_apart() {
        let untraced = Arc::new(Job::new(0, Ops::default(), None));
        untraced.state.store(DONE, Release);
        let none = Seen { this: std::ptr::null_mut(), job: None, at: AT_NONE, };
        let (_, out) = run(&[seen(&untraced), none]);
        let jobs = rows(&out, "settle_job");
        assert_eq!((jobs[0].list, jobs[0].card), (0, FOUND_DONE));
        assert_eq!((jobs[1].list, jobs[1].card), (0, NOTHING));
        assert_eq!(rows(&out, "settle_sum")[0].host, 1, "one trace missing");
    }

    #[test]
    fn states_at_entry() {
        let q = traced_job(10, QUEUED);
        assert_eq!(at_of(Some(q.state_now()), false, true), AT_QUEUED);
        assert_eq!(at_of(Some(q.state_now()), false, false), AT_NONE);
        assert_eq!(at_of(None, true, true), AT_UNDER_WAY);
        q.state.store(DONE, Release);
        assert_eq!(at_of(Some(q.state_now()), false, true), AT_DONE);
    }
}
