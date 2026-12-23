//! What our threads are waiting for when the title stops making frames.
//!
//! Each thread that waits at one of our locks or conditions notes what it
//! waits for in a slot of its own ([`doing`]: a word, an address or number,
//! and since when), and puts back what it noted before when the wait ends.
//! The noting is a few atomic stores, made only where a thread is about to
//! block (a lock found held, a condition waited on), so it costs nothing
//! on the paths that do not wait.
//!
//! A thread of ours ([`start`]) looks at the frame count once a second.
//! When no frame has begun for `LARP_STALL_S` seconds (20 by default; 0
//! turns it off), and again a quarter of that later with every thread's
//! stack ([`stacks`]), it says every slot that is not idle: the
//! thread (its id and name), what it waits for, where, and for how long;
//! and the state of the locks it can look at without waiting (the guards'
//! and the journal's: held or free, and the thread that last took each).
//! One run stopped for 4 min 30 s with nothing said; this says who waits for
//! whom.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// What a thread is doing, as noted in its slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Doing {
    /// Nothing noted (running, or never waited).
    Nothing = 0,
    /// A kept thread with nothing to do (`crate::shadow`'s wide refresh).
    Idle,
    /// Waiting for the guards' lock (`crate::watch`).
    GuardsLock,
    /// Waiting for the write-watch journal's lock.
    JournalLock,
    /// Waiting to read title memory in place while the runtime changes its
    /// mapping (argument: the address).
    ReadingWait,
    /// The runtime waiting to change title memory's mapping until reads in
    /// place end (argument: the address).
    ChangeWait,
    /// Our handler of a write to a guarded block (argument: the address).
    Handler,
    /// Waiting for the card (a fence).
    CardWait,
    /// Waiting for the line of submissions sent ahead to move (a flight
    /// landed, joined, or the relay moved).
    LineWait,
    /// Waiting for the other threads' jobs of a wide refresh.
    WideWait,
    /// Waiting for a pipeline another thread makes.
    PipelineWait,
    /// Making a pipeline on this thread (a draw or dispatch waits for it).
    PipelineMake,
    /// A title thread in a call that makes something of the card's or a runtime's: a resource, a
    /// heap, an upscaler's context (argument: a [`Making`]). The driver's time, mostly.
    HostCall,
    /// In the swap chain's `Present` or `ResizeBuffers`: the driver's or the desktop's time, or a
    /// message to the window's thread that is not taken.
    Present,
    /// A title thread in a file read of its own (argument: the bytes asked).
    FileRead,
}

/// Notes that this thread reads a file for the title until what this returns is dropped.
pub fn title_file_read(len: usize) -> FileRead {
    FileRead(doing(Doing::FileRead, len as u64))
}

/// What [`title_file_read`] returns.
pub struct FileRead(#[allow(dead_code)] Noted);

/// What a [`Doing::HostCall`] makes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u64)]
pub(crate) enum Making {
    Resource = 1,
    Submission,
    Upscaler,
}

/// Calls of title threads that got something done ([`title_call`], [`progress`]).
static PROGRESS: AtomicU64 = AtomicU64::new(0);

/// A title thread got something done (a list closed, a submission sent, something made): what
/// tells a slow frame from one that will never end ([`SlowFrame`]).
pub(crate) fn progress() {
    PROGRESS.fetch_add(1, Relaxed);
}

/// What [`title_call`] returns.
pub(crate) struct TitleCall(#[allow(dead_code)] Noted);

impl Drop for TitleCall {
    fn drop(&mut self) {
        progress();
    }
}

/// A title thread makes something of the card's until what this returns is dropped: noted, and
/// counted as progress. (A wait at a lock of ours inside it is noted over it: no progress then.)
pub(crate) fn title_call(what: Making) -> TitleCall {
    TitleCall(doing(Doing::HostCall, what as u64))
}

/// Whether a title thread is in a [`title_call`] now, waiting for nothing of ours.
fn in_title_call() -> bool {
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    SLOT[..taken].iter().any(|s| s.what.load(Relaxed) == Doing::HostCall as u32)
}

/// A frame that is slow and not stuck: the title's watchdog is fed for it (`crate::pipeline`).
///
/// The title's watchdog asks for a frame's begin on the render thread every 30 s. A change of
/// settings makes some thousand resources inside one frame, on a card or PC short of memory each
/// can take a tenth of a second and one alone many seconds, and the first frame of an upscaler
/// compiles its shaders in the driver: players' logs show the run ended with the frame still
/// going on. So past [`Self::AFTER`] the watchdog is fed while title threads get things done or
/// stand in a call of the driver's; a frame in which nothing moves for [`Self::STILL`] is left to
/// the watchdog, and any after [`Self::MOST`].
pub(crate) struct SlowFrame {
    frame: u64,
    since: std::time::Instant,
    progress: u64,
    moved: std::time::Instant,
    said: bool,
}

impl SlowFrame {
    const AFTER: std::time::Duration = std::time::Duration::from_secs(5);
    const STILL: std::time::Duration = std::time::Duration::from_secs(3);
    const MOST: std::time::Duration = std::time::Duration::from_secs(180);

    pub(crate) fn new(now: std::time::Instant) -> SlowFrame {
        SlowFrame { frame: 0, since: now, progress: 0, moved: now, said: false }
    }

    /// A look at `now`: whether the watchdog is fed for the frame under way.
    pub(crate) fn feeds(&mut self, now: std::time::Instant) -> bool {
        self.look(now, crate::frame::current(), PROGRESS.load(Relaxed), in_title_call())
    }

    fn look(&mut self, now: std::time::Instant, frame: u64, progress: u64, in_call: bool) -> bool {
        if frame != self.frame {
            if std::mem::take(&mut self.said) {
                tracing::warn!(
                    s = now.duration_since(self.since).as_secs(),
                    "title's watchdog: the slow frame it was fed for has ended"
                );
            }
            (self.frame, self.since) = (frame, now);
        }
        if progress != self.progress || in_call {
            (self.progress, self.moved) = (progress, now);
        }
        let quiet = now.duration_since(self.since);
        let feeds = quiet >= Self::AFTER && quiet < Self::MOST && now.duration_since(self.moved) < Self::STILL;
        if feeds && !self.said {
            self.said = true;
            tracing::warn!(
                frame,
                in_a_call_of_the_drivers = in_call,
                "title's watchdog: fed for a frame that is slow and goes on, {} s at most",
                Self::MOST.as_secs()
            );
        }
        feeds
    }
}

impl Doing {
    fn from(n: u32) -> Doing {
        const ALL: [Doing; 15] = [
            Doing::Nothing,
            Doing::Idle,
            Doing::GuardsLock,
            Doing::JournalLock,
            Doing::ReadingWait,
            Doing::ChangeWait,
            Doing::Handler,
            Doing::CardWait,
            Doing::LineWait,
            Doing::WideWait,
            Doing::PipelineWait,
            Doing::PipelineMake,
            Doing::HostCall,
            Doing::Present,
            Doing::FileRead,
        ];
        ALL.get(n as usize).copied().unwrap_or(Doing::Nothing)
    }
}

/// Threads with a slot at most; later ones note nothing.
const SLOTS: usize = 256;

/// A cache line of its own: only its thread writes it, and a slot shared
/// a line with two others before (each store of one thread took the line
/// from the others).
#[repr(align(64))]
struct Slot {
    /// The thread's id (0: free).
    thread: AtomicU32,
    what: AtomicU32,
    arg: AtomicU64,
    /// Milliseconds since the process's clock began, as [`COARSE`] had it.
    since: AtomicU64,
    /// Notes made ([`doing`]) and locks taken ([`took`]) by the thread
    /// (diagnostics; only the thread itself counts, with a plain store).
    #[cfg(feature = "diagnostics")]
    counts: [AtomicU64; 2],
}

static SLOT: [Slot; SLOTS] = [const {
    Slot {
        thread: AtomicU32::new(0),
        what: AtomicU32::new(0),
        arg: AtomicU64::new(0),
        since: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        counts: [const { AtomicU64::new(0) }; 2],
    }
}; SLOTS];

/// The process's clock in milliseconds ([`now_ms`]) as the thread that
/// watches for stalls last read it (every 100 ms): what a note stores,
/// with no clock read of its own. One run: 8,346 notes and 26,239 locks
/// taken a frame, each with a read of the clock.
static COARSE: AtomicU64 = AtomicU64::new(0);

/// [`COARSE`], or the clock itself while nothing keeps it (the watching
/// thread not started, or `LARP_STALL_S=0`).
fn coarse() -> u64 {
    match COARSE.load(Relaxed) {
        0 => now_ms(),
        at => at,
    }
}
static TAKEN: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// This thread's slot (`u32::MAX`: none yet; `SLOTS`: none left).
    static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn slot() -> Option<&'static Slot> {
    let i = MINE.try_with(|m| {
        if m.get() == u32::MAX {
            let i = TAKEN.fetch_add(1, Relaxed).min(SLOTS as u32);
            if (i as usize) < SLOTS {
                SLOT[i as usize].thread.store(thread_id(), Relaxed);
            }
            m.set(i);
        }
        m.get()
    });
    i.ok().and_then(|i| SLOT.get(i as usize))
}

/// What [`doing`] returns: puts the slot back as it was when dropped.
pub(crate) struct Noted {
    before: Option<(u32, u64, u64)>,
    /// The profiler's zone of it (`larp_tracy`).
    #[allow(dead_code)]
    zone: larp_tracy::Zone,
}

/// The profiler's zone of `what`.
fn zone(what: Doing) -> larp_tracy::Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return larp_tracy::Zone::off();
    }
    larp_tracy::Zone::at(match what {
        Doing::Nothing => return larp_tracy::Zone::off(),
        Doing::Idle => at!("idle"),
        Doing::GuardsLock => at!("wait: the guards' lock"),
        Doing::JournalLock => at!("wait: the write-watch journal's lock"),
        Doing::ReadingWait => at!("wait: reading in place while the mapping changes"),
        Doing::ChangeWait => at!("wait: a mapping change until reads in place end"),
        Doing::Handler => at!("guard fault: a write to a guarded block"),
        Doing::CardWait => at!("wait: the card (a fence)"),
        Doing::LineWait => at!("wait: the line of flights"),
        Doing::WideWait => at!("wait: the other threads' refresh jobs"),
        Doing::PipelineWait => at!("pipeline: wait for another thread's"),
        Doing::PipelineMake => at!("pipeline: make here"),
        Doing::HostCall => at!("title call: makes something of the card's"),
        Doing::Present => at!("swap chain: Present or ResizeBuffers"),
        Doing::FileRead => at!("title call: reads a file"),
    })
}

impl Drop for Noted {
    fn drop(&mut self) {
        if let (Some((what, arg, since)), Some(s)) = (self.before, slot()) {
            s.what.store(what, Relaxed);
            s.arg.store(arg, Relaxed);
            s.since.store(since, Relaxed);
        }
    }
}

/// Notes in this thread's slot that it is doing `what` (at `arg`) until
/// what this returns is dropped: plain stores into the thread's own cache
/// line, the time from [`COARSE`].
pub(crate) fn doing(what: Doing, arg: u64) -> Noted {
    let zone = zone(what);
    let Some(s) = slot() else {
        return Noted { before: None, zone };
    };
    #[cfg(feature = "diagnostics")]
    s.counts[0].store(s.counts[0].load(Relaxed) + 1, Relaxed);
    let before = (s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed));
    s.arg.store(arg, Relaxed);
    s.since.store(coarse(), Relaxed);
    s.what.store(what as u32, Relaxed);
    Noted { before: Some(before), zone }
}

/// Diagnostics: notes made ([`doing`]) and locks taken ([`took`]) since
/// the last call, all threads: summed from the slots.
#[cfg(feature = "diagnostics")]
pub(crate) fn notes() -> [u64; 2] {
    static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    std::array::from_fn(|i| {
        let all: u64 = SLOT[..taken].iter().map(|s| s.counts[i].load(Relaxed)).sum();
        all.saturating_sub(LAST[i].swap(all, Relaxed))
    })
}

/// The thread that last took a lock of [`crate::watch`] (0 the guards', 1
/// the journal's), and when ([`COARSE`]).
pub(crate) static TAKER: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// This thread took lock `which` of [`TAKER`]. Stored only where it
/// changes: a thread that takes the lock again and again within the same
/// tenth of a second reads the line and leaves it shared.
pub(crate) fn took(which: usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(s) = slot() {
        s.counts[1].store(s.counts[1].load(Relaxed) + 1, Relaxed);
    }
    let (thread, at) = (u64::from(thread_id()), coarse());
    if TAKER[which][0].load(Relaxed) != thread {
        TAKER[which][0].store(thread, Relaxed);
    }
    if TAKER[which][1].load(Relaxed) != at {
        TAKER[which][1].store(at, Relaxed);
    }
}

/// The seconds without a new frame after which the stall is said
/// (`LARP_STALL_S`, 20 by default; 0: never).
fn after_s() -> u64 {
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *S.get_or_init(|| std::env::var("LARP_STALL_S").ok().and_then(|v| v.parse().ok()).unwrap_or(20))
}

/// The seconds without a new frame after which a stall is said again, with
/// every thread's stack: 25 by default. The title's own watchdog ends the
/// game at about 30, so anything later never got to a player's log.
fn again_s(first: u64) -> u64 {
    first + (first / 4).max(1)
}

/// The milliseconds without a new frame after which a short stall in steady
/// play is said ([`Short`]; `LARP_STALL_SHORT_MS`, 300 by default; 0: never).
fn short_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| std::env::var("LARP_STALL_SHORT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(300))
}

/// Which stalls of a part of a second are said: single frames of 0.3 to some
/// seconds between ordinary ones, which players' logs show every few minutes
/// of play with no work of ours in them. Only after [`Short::STEADY`] looks
/// without one (a load or a change of settings is many slow frames in a row),
/// [`Short::GAP_MS`] apart and [`Short::MOST`] a run: each prints every
/// thread's stack.
///
/// One in which a thread stands at a pipeline is known for what it is
/// ([`at_pipelines`]): it takes none of those, and has a line of its own.
/// (A PC's first hour has some sixty of them, which took all five in minutes.)
#[derive(Default)]
struct Short {
    /// This stall was one at a pipeline.
    known: bool,
    steady: u32,
    said: u32,
    last_ms: u64,
}

/// What a look at a short stall says ([`Short::look`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Look {
    Nothing,
    /// Every thread's stack.
    Stacks,
    /// A line once it ends.
    Pipeline,
}

/// Threads that make a pipeline or wait for another's, and how long the longest has, in ms.
fn at_pipelines() -> (u32, u64) {
    let now = now_ms();
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    SLOT[..taken]
        .iter()
        .filter(|s| matches!(Doing::from(s.what.load(Relaxed)), Doing::PipelineMake | Doing::PipelineWait))
        .fold((0, 0), |(n, longest), s| (n + 1, longest.max(now.saturating_sub(s.since.load(Relaxed)))))
}

impl Short {
    /// Looks (a tenth of a second each) with frames going on before a stall counts.
    const STEADY: u32 = 100;
    const GAP_MS: u64 = 20_000;
    const MOST: u32 = 5;

    /// A look `now_ms` into the run, `quiet_ms` after the last frame seen to
    /// begin, `pipeline_ms` into the longest wait for a pipeline under way:
    /// whether this stall is said now. (Once each: the count of steady looks
    /// starts again; not after one at a pipeline, which took a third of it.)
    fn look(&mut self, quiet_ms: u64, at_least_ms: u64, now_ms: u64, pipeline_ms: u64) -> Look {
        if at_least_ms == 0 || quiet_ms < at_least_ms {
            self.steady = self.steady.saturating_add(1);
            self.known = false;
            return Look::Nothing;
        }
        if self.known {
            return Look::Nothing;
        }
        if pipeline_ms * 3 >= quiet_ms {
            self.known = true;
            return if self.steady >= Self::STEADY { Look::Pipeline } else { Look::Nothing };
        }
        let steady = std::mem::take(&mut self.steady) >= Self::STEADY;
        let due = self.said == 0 || now_ms.saturating_sub(self.last_ms) >= Self::GAP_MS;
        if !steady || !due || self.said >= Self::MOST {
            return Look::Nothing;
        }
        self.said += 1;
        self.last_ms = now_ms;
        Look::Stacks
    }
}

/// Starts the thread that watches for stalls, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if after_s() == 0 {
        return;
    }
    ONCE.call_once(|| {
        COARSE.store(now_ms(), Relaxed);
        let _ = std::thread::Builder::new().name("larp-stall".into()).spawn(|| {
            larp_core::stack::commit();
            let mut frame = crate::frame::current();
            let mut since = std::time::Instant::now();
            // Said at the time, and once more a quarter of it later (what
            // moved between the two tells a slow wait from a stuck one).
            let mut said = 0;
            let mut short = Short::default();
            let mut short_said = false;
            // Threads at a pipeline in the stall under way.
            let mut at_pipeline = None;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                COARSE.store(now_ms(), Relaxed);
                crate::host::tick();
                let now = crate::frame::current();
                if now != frame {
                    if std::mem::take(&mut short_said) {
                        tracing::warn!("stall: frame {frame} went on after about {} ms", since.elapsed().as_millis());
                    }
                    if let Some(threads) = at_pipeline.take() {
                        tracing::info!(
                            "stall: a short one at a pipeline: frame {frame} went on after about {} ms, {threads} threads \
                             made one or waited for one; {}",
                            since.elapsed().as_millis(),
                            crate::pipeline::background_now()
                        );
                    }
                    short.look(0, short_ms(), now_ms(), 0);
                    (frame, since, said) = (now, std::time::Instant::now(), 0);
                    continue;
                }
                let quiet = since.elapsed().as_millis() as u64;
                if quiet >= 100
                    && let Some(look) = LOOK.get()
                {
                    look(quiet);
                }
                let (threads, longest) = at_pipelines();
                match short.look(quiet, short_ms(), now_ms(), longest) {
                    Look::Nothing => {}
                    Look::Pipeline => at_pipeline = Some(threads),
                    Look::Stacks => {
                        short_said = true;
                        say(&format!("a short one: no frame begun for {quiet} ms (frame {frame})"));
                        if let Some(dump) = STACKS.get() {
                            dump();
                        }
                    }
                }
                let s = since.elapsed().as_secs();
                if (said == 0 && s >= after_s()) || (said == 1 && s >= again_s(after_s())) {
                    said += 1;
                    say(&format!("no frame begun for {s} s (frame {frame})"));
                    if said == 2 {
                        stacks("still no frame");
                    }
                }
            }
        });
    });
}

/// What prints every thread's stack (`larp_loader::dump_stacks`,
/// [`stacks_with`]).
static STACKS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Keeps `dump` for [`stacks`].
pub(crate) fn stacks_with(dump: fn()) {
    let _ = STACKS.set(dump);
}

/// What looks at a title that makes no frame ([`looks_with`]).
static LOOK: std::sync::OnceLock<fn(u64)> = std::sync::OnceLock::new();

/// Keeps `look`, called while no frame begins with the milliseconds since the last.
pub(crate) fn looks_with(look: fn(u64)) {
    let _ = LOOK.set(look);
}

/// The title's watchdog ([`watchdog_with`]): the addresses of the time it was
/// fed, of what it calls first, and the callback for the render thread's wait.
static WATCHDOG: std::sync::OnceLock<[usize; 3]> = std::sync::OnceLock::new();

/// Keeps where the title's watchdog has its figures, for [`say`].
///
/// # Safety
/// `fed` and `told` are readable for as long as the process runs, eight bytes
/// each and aligned.
pub(crate) unsafe fn watchdog_with(fed: usize, told: usize, for_render: usize) {
    let _ = WATCHDOG.set([fed, told, for_render]);
}

/// Which of the title's threads stands still, as its watchdog has it: one
/// that waits for the render thread says so before the wait.
fn stands(told: usize, for_render: usize, fed_ms: u64) -> String {
    let who = match told {
        0 => "its update thread stands still, in no wait it told of".to_owned(),
        t if t == for_render => "its update thread waits for the render thread".to_owned(),
        t => format!("its update thread is in a wait of its own (callback {t:#x})"),
    };
    format!("the title's watchdog: {who}; fed {fed_ms} ms ago")
}

/// [`stands`] now, and the streamed pool's figures.
fn title_stands() -> Option<String> {
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let &[fed, told, for_render] = WATCHDOG.get()?;
    let (mut now, mut a_second) = (0i64, 0i64);
    // SAFETY: two outputs; and the title's two words, by `watchdog_with`'s contract.
    let (fed, told) = unsafe {
        QueryPerformanceCounter(&mut now);
        QueryPerformanceFrequency(&mut a_second);
        ((fed as *const i64).read_volatile(), (told as *const usize).read_volatile())
    };
    let ms = (now.saturating_sub(fed).max(0) as u64).saturating_mul(1000) / a_second.max(1) as u64;
    let pool = crate::pager::pool_now()
        .map(|(used, budget)| format!("; its streamed pool holds {} of {} MB", used >> 20, budget >> 20))
        .unwrap_or_default();
    Some(stands(told, for_render, ms) + &pool)
}

/// Every thread's stack, at most three times a run (a long load can be the
/// first): where each thread waits during a
/// stall (at a lock of ours, the title's, or in the system). At the second
/// report of a stall ([`again_s`]): a title that has stopped for good says
/// nothing else, and no debugger attaches from outside under Proton. `LARP_STACKS` (diagnostics
/// builds) prints them at set times instead.
fn stacks(why: &str) {
    static DONE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(dump) = STACKS.get() else { return };
    if DONE.fetch_add(1, Relaxed) >= 3 {
        return;
    }
    tracing::warn!("stall: {why}; every thread's stack follows (at most three times a run)");
    dump();
}

/// The name a thread was given (`SetThreadDescription`), if any.
fn name_of(thread: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: a handle opened and closed here; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = GetThreadDescription(handle, &mut text) >= 0 && !text.is_null();
        let mut name = String::new();
        if ok {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        CloseHandle(handle);
        name
    }
}

/// Says what every thread with a slot is waiting for, and the locks'
/// state, under `why`.
pub(crate) fn say(why: &str) {
    let now = now_ms();
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let mut lines = Vec::new();
    let mut idle = 0;
    for s in &SLOT[..taken] {
        let what = Doing::from(s.what.load(Relaxed));
        match what {
            Doing::Nothing => continue,
            Doing::Idle => {
                idle += 1;
                continue;
            }
            _ => {}
        }
        let thread = s.thread.load(Relaxed);
        let arg = s.arg.load(Relaxed);
        let at = format!("at {arg:#x}");
        lines.push(format!(
            "thread {thread} \"{}\": {what:?} {at} for {} ms",
            name_of(thread),
            now.saturating_sub(s.since.load(Relaxed))
        ));
    }
    let noted = lines.len();
    lines.extend(title_stands());
    // What waiting queues hold: a title thread may wait for a fence whose
    // signal a queue holds behind a wait (`crate::queue::held_report`).
    let queues = crate::queue::held_report();
    let locks = crate::watch::locks_state();
    let taker = |w: usize| {
        let (t, at) = (TAKER[w][0].load(Relaxed), TAKER[w][1].load(Relaxed));
        format!("last taken by thread {t} \"{}\" {} ms ago", name_of(t as u32), now.saturating_sub(at))
    };
    let head = format!(
        "stall: {why}; {}; {}; {} threads of ours noted a wait ({idle} more idle); guards' lock {} ({}), journal's {} ({}); {}",
        crate::host::submitting_now(),
        crate::pipeline::background_now(),
        noted,
        if locks.0 { "held" } else { "free" },
        taker(0),
        if locks.1 { "held" } else { "free" },
        taker(1),
        locks.2
    );
    // Into a file of its own first (`stalls.log` in `LARP_DATA_DIR`):
    // if what stopped the title is the log itself (a writer that no
    // longer reads the output), the lines below never come out.
    if let Some(dir) = std::env::var_os("LARP_DATA_DIR") {
        use std::io::Write;
        if let Ok(mut file) =
            std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("stalls.log"))
        {
            let _ = writeln!(file, "{head}");
            for line in lines.iter().chain(&queues) {
                let _ = writeln!(file, "  {line}");
            }
        }
    }
    tracing::warn!("{head}");
    for line in lines.iter().chain(&queues) {
        tracing::warn!("  stall: {line}");
    }
}

#[cfg(test)]
mod short_tests {
    use super::{Look, Short};

    /// [`Short::look`] with no thread at a pipeline: whether it says every thread's stack.
    trait Says {
        fn says(&mut self, quiet_ms: u64, at_least_ms: u64, now_ms: u64) -> bool;
    }

    impl Says for Short {
        fn says(&mut self, quiet_ms: u64, at_least_ms: u64, now_ms: u64) -> bool {
            self.look(quiet_ms, at_least_ms, now_ms, 0) == Look::Stacks
        }
    }

    /// Any number of stalls at pipelines leave the five for the others, and the steady play
    /// before one of those need not begin again after them.
    #[test]
    fn a_stall_at_a_pipeline_takes_none_of_the_five() {
        let mut s = Short::default();
        assert_eq!(s.look(400, 300, 0, 400), Look::Nothing, "while it loads");
        (0..Short::STEADY).for_each(|_| assert_eq!(s.look(50, 300, 0, 50), Look::Nothing));
        for n in 0..50 {
            assert_eq!(s.look(300, 300, n * 1000, 150), Look::Pipeline, "{n}");
            assert_eq!(s.look(400, 300, n * 1000 + 100, 0), Look::Nothing, "the same one, its pipeline made");
            assert_eq!(s.look(0, 300, n * 1000 + 200, 0), Look::Nothing);
        }
        assert_eq!(s.look(600, 300, 60_000, 100), Look::Stacks, "a wait too short to be the cause");
    }

    #[test]
    fn a_short_stall_is_said_once_after_steady_play_and_seldom() {
        let mut s = Short::default();
        let steady = |s: &mut Short| (0..Short::STEADY).for_each(|_| assert!(!s.says(50, 300, 0)));
        // Loading: slow frames from the start.
        assert!(!s.says(400, 300, 1_000));
        steady(&mut s);
        assert!(!s.says(200, 300, 20_000));
        assert!(s.says(300, 300, 20_100));
        assert!(!s.says(400, 300, 20_200), "the same one again");
        steady(&mut s);
        assert!(!s.says(300, 300, 30_000), "too soon");
        for n in 1..10 {
            steady(&mut s);
            assert_eq!(s.says(900, 300, 40_100 + n * Short::GAP_MS), n < u64::from(Short::MOST), "{n}");
        }
        steady(&mut s);
        assert!(!s.says(900, 0, 900_000), "switched off");
    }
}

#[cfg(test)]
mod slow_frame_tests {
    use super::SlowFrame;
    use std::time::{Duration, Instant};

    /// Looks twice a second for `s` seconds; `at` gives progress and whether a call is under way.
    /// Returns the longest time the watchdog would have gone without food.
    fn longest_unfed(s: u64, at: impl Fn(u64) -> (u64, bool)) -> u64 {
        let start = Instant::now();
        let mut slow = SlowFrame::new(start);
        let (mut fed, mut longest) = (0, 0);
        for ms in (0..s * 1000).step_by(500) {
            let (progress, in_call) = at(ms);
            if slow.look(start + Duration::from_millis(ms), 7, progress, in_call) {
                fed = ms;
            }
            longest = longest.max(ms - fed);
        }
        longest / 1000
    }

    #[test]
    fn a_slow_frame_that_goes_on_is_not_ended() {
        // A settings change of 60 s, something made every 2 s.
        assert!(longest_unfed(60, |ms| (ms / 2000, false)) < 10);
        // One call of the driver's for 40 s.
        assert!(longest_unfed(40, |_| (1, true)) < 10);
    }

    #[test]
    fn a_stuck_frame_is_left_to_the_watchdog() {
        assert!(longest_unfed(60, |_| (5, false)) >= 30, "nothing moves");
        assert!(longest_unfed(60, |ms| (ms.min(15_000) / 500, false)) >= 30, "work that ran dry");
        assert!(longest_unfed(300, |ms| (ms, true)) >= 30, "an end to it");
    }

    #[test]
    fn a_new_frame_starts_again() {
        let start = Instant::now();
        let mut slow = SlowFrame::new(start);
        assert!(!slow.look(start, 1, 0, true));
        assert!(slow.look(start + Duration::from_secs(6), 1, 0, true));
        assert!(!slow.look(start + Duration::from_secs(7), 2, 0, true));
    }
}

#[cfg(test)]
mod again_tests {
    /// The two kinds of freeze the title's watchdog ends at two addresses.
    #[test]
    fn a_stall_names_the_title_thread_that_stands_still() {
        assert!(super::stands(0, 0x23, 24_000).contains("update thread stands still"));
        assert!(super::stands(0x23, 0x23, 24_000).contains("waits for the render thread; fed 24000 ms ago"));
        assert!(super::stands(0x77, 0x23, 1).contains("callback 0x77"));
        assert_eq!(super::title_stands(), None, "no title");
    }

    /// Both reports come before the title's watchdog, which ends the game
    /// after some 30 s.
    #[test]
    fn the_stacks_come_before_the_titles_watchdog() {
        assert_eq!(super::again_s(20), 25);
        assert_eq!(super::again_s(2), 3);
    }
}
