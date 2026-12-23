//! Which of the process's threads pace the frame, named and, when asked,
//! given another scheduling priority than they have.
//!
//! On a host with few processors (4 cores, 8 hardware threads in the test
//! PC) the title's threads, the layer's and the host libraries' together use
//! some six of the eight in the street, so the threads that pace the
//! frame may wait for a processor while background work runs. The hypothesis
//! this tests: running them first shortens the frame.
//!
//! Naming ([`tag`]) is unconditional and changes nothing but the thread's
//! description (`SetThreadDescription`), so that samplers and tables can tell
//! the threads apart: "title update", "title render", "title record N",
//! "title submit", "title audio".
//!
//! `LARP_FRAME_THREADS=<policy>` changes priorities. Not set, it is `ranked` on a
//! host of [`RANKED_MOST`] processors or fewer and `record` on more ([`Policy::of`]):
//! - `ranked`: one order for all of them ([`ranked`]), top first: the title's
//!   mixer and its submitting thread (time critical, as it asks), the recording
//!   threads (highest, as many as the host has room for, [`ranked_room`]), the
//!   layer's sound decoders (above normal), the title's job threads (normal,
//!   where it asks for highest: they spin while they wait);
//! - `record`: as before `ranked`: the title's own priorities, and of the
//!   threads that record lists, the render thread among them, as many at
//!   highest as [`record_room`] says; the Opus decoders at highest;
//! - `frame`: the title's frame threads (update, render, recording, submit) at
//!   least above normal;
//! - `record+all`: every recording thread at highest, whatever the host;
//! - `frame+bg`: also the layer's background workers (storage inflate and
//!   streaming) at most below normal;
//! - `frame+bg+audio`: also the audio emulation threads (the title's mixer,
//!   which runs the layer's DSP, and the XMA decoder) at most below normal.
//!
//! `LARP_AUDIO_WITH_RECORDERS=1` (off when not set): with `record` or
//! `record+all`, where some recording thread is raised, those audio threads
//! go at least to highest with them ([`audio_up`]).
//!
//! Never above highest and never real-time or time-critical but where the title
//! asks for that itself. What the title asks for a thread is its base: read
//! where the thread is first tagged, and with `ranked` kept from each of the
//! title's calls ([`title_sets`]), which then gives the thread what the policy
//! makes of it. With the other policies those calls reach Windows unchanged,
//! and stay until the next change of state.
//!
//! `LARP_FRAME_THREADS_ALTERNATE=<seconds>`: the policy is on and off in turn
//! (`ranked`: off is `record`, so that the two are compared; else off is the bases), each state for that many seconds in whole frame-rate windows (the frame-rate
//! line's, five seconds), starting off, and the line after the frame-rate
//! line says which state its window was in ([`window`]).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

#[cfg(windows)]
mod usage;

/// What a thread is to the frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// A title thread that records command lists.
    Record,
    /// The title's submitting and presenting thread.
    Submit,
    /// The title's update (simulation) thread.
    Update,
    /// The title's render thread.
    Render,
    /// The title's audio mixer thread, which runs the layer's DSP.
    TitleAudio,
    /// A layer thread of audio emulation (the XMA decoder).
    Audio,
    /// A layer thread that decodes Opus packets and computes echoes ahead.
    Opus,
    /// A title thread with none of these roles that asked for more than normal:
    /// its job threads. Known by the title's own calls ([`title_sets`]) alone.
    Job,
    /// A layer worker whose work no frame waits for (storage inflate).
    Background,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Frame,
    Audio,
    Background,
    Job,
}

impl Role {
    /// A thread tagged with several roles keeps the highest.
    fn rank(self) -> u8 {
        match self {
            Role::Job => 0,
            Role::TitleAudio | Role::Audio | Role::Opus | Role::Background => 1,
            Role::Record => 2,
            Role::Submit => 3,
            Role::Update => 4,
            Role::Render => 5,
        }
    }
    fn class(self) -> Class {
        match self {
            Role::TitleAudio | Role::Audio | Role::Opus => Class::Audio,
            Role::Background => Class::Background,
            Role::Job => Class::Job,
            _ => Class::Frame,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Role::Record => "title record",
            Role::Submit => "title submit",
            Role::Update => "title update",
            Role::Render => "title render",
            Role::TitleAudio => "title audio",
            Role::Audio => "audio",
            Role::Opus => "opus",
            Role::Job => "title job",
            Role::Background => "background",
        }
    }
}

/// What `LARP_FRAME_THREADS` asks for.
#[derive(Clone, Copy, Default)]
struct Policy {
    /// [`ranked`]; with `record`, which is its state off.
    ranked: bool,
    record: bool,
    /// With `record`: every recording thread, not only those with room.
    all: bool,
    frame: bool,
    bg: bool,
    audio: bool,
    /// With `record`, where recording threads are raised: the audio threads
    /// (the title's mixer, the XMA decoder) at least at their level
    /// (`LARP_AUDIO_WITH_RECORDERS=1`).
    audio_up: bool,
}

impl Policy {
    fn any(self) -> bool {
        self.record || self.frame
    }

    /// The priority of thread `e` with the policy on (`active`) or off.
    fn wanted(self, e: &Entry, active: bool) -> i32 {
        match (self.ranked, active) {
            (true, true) => ranked(e.role, e.base, e.seat),
            // (Off, `ranked` is `record`: see the module.)
            (true, false) | (false, true) => self.priority(e.role, e.base, e.room),
            (false, false) => e.base,
        }
    }

    /// The priority of a thread of `role` whose own is `base`; `room`: a
    /// recording thread among those the host has room to raise
    /// ([`record_room`]).
    fn priority(self, role: Role, base: i32, room: bool) -> i32 {
        match role.class() {
            Class::Frame if self.record && role == Role::Record => {
                if room || self.all {
                    base.max(2)
                } else {
                    base
                }
            }
            Class::Frame if self.frame => base.max(1),
            Class::Audio if self.audio_up => base.max(2),
            Class::Background if self.bg => base.min(-1),
            Class::Audio if self.audio => base.min(-1),
            _ => base,
        }
    }
}

/// The order `ranked` puts the threads in: the priority of a thread of `role`
/// for which the title (or the layer, for its own) asks `asked`; `seat`: a
/// recording thread of the title's pool among those with room ([`ranked_room`]).
///
/// The job threads feed the recording threads, so they are held at normal and
/// not below. The render thread and the update thread keep what the title asks.
/// (The cap is Darner's, 0feb1b3e.)
fn ranked(role: Role, asked: i32, seat: bool) -> i32 {
    const TIME_CRITICAL: i32 = 15;
    if asked >= TIME_CRITICAL {
        return asked;
    }
    match role {
        Role::TitleAudio | Role::Submit => asked.max(2),
        Role::Record if seat => 2,
        Role::Opus => 1,
        Role::Record | Role::Job => asked.min(0),
        Role::Update | Role::Render | Role::Audio | Role::Background => asked,
    }
}

/// The most processors on which [`ranked`] is the default. It was measured on 12 (33.2 to
/// 29.2 ms a frame). With more, holding the title's job threads back is no gain we know of, and
/// clancy-larp (e7dde182) lost some 10 frames a second to it on 16 with the recording threads at
/// highest.
const RANKED_MOST: usize = 12;

impl Policy {
    /// What `text` (`LARP_FRAME_THREADS`) asks for on a host of `logical` processors.
    fn of(text: &str, logical: usize) -> Policy {
        match text.trim() {
            "" if logical <= RANKED_MOST => Policy::of("ranked", logical),
            "" => Policy::of("record", logical),
            "off" => Policy::default(),
            "ranked" => Policy { ranked: true, record: true, ..Policy::default() },
            "record" => Policy { record: true, ..Policy::default() },
            "record+all" => Policy { record: true, all: true, ..Policy::default() },
            "frame" => Policy { frame: true, ..Policy::default() },
            "frame+bg" => Policy { frame: true, bg: true, ..Policy::default() },
            "frame+bg+audio" => Policy { frame: true, bg: true, audio: true, ..Policy::default() },
            other => {
                tracing::warn!(
                    "LARP_FRAME_THREADS={other} is none of off, ranked, record, record+all, frame, frame+bg and frame+bg+audio; off is used"
                );
                Policy::default()
            }
        }
    }

    fn name(self) -> &'static str {
        if self.ranked {
            return "ranked";
        }
        match (self.record, self.all, self.frame, self.bg, self.audio) {
            (true, true, ..) => "record+all",
            (true, false, ..) => "record",
            (false, _, true, true, true) => "frame+bg+audio",
            (false, _, true, true, false) => "frame+bg",
            (false, _, true, false, _) => "frame",
            _ => "off",
        }
    }
}

fn policy() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let text = std::env::var("LARP_FRAME_THREADS").unwrap_or_default();
        let mut policy = Policy::of(&text, processors());
        let audio_asked = std::env::var("LARP_AUDIO_WITH_RECORDERS").is_ok_and(|v| v.trim() == "1");
        policy.audio_up = audio_up(policy, audio_asked, processors());
        if policy.any() {
            tracing::info!(
                policy = policy.name(),
                chosen_by = if text.trim().is_empty() { "processors" } else { "LARP_FRAME_THREADS" },
                processors = processors(),
                ranked = policy.ranked,
                ranked_room = ranked_room(processors()),
                record = policy.record,
                record_room = if policy.all { u64::MAX } else { record_room(processors()) as u64 },
                frame = policy.frame,
                bg = policy.bg,
                audio = policy.audio,
                audio_with_recorders = policy.audio_up,
                alternate_s = alternate().unwrap_or(0),
                "frame threads: scheduling priorities by role (LARP_FRAME_THREADS)"
            );
        }
        policy
    })
}

/// Whether the audio threads go up with the recording threads
/// (`LARP_AUDIO_WITH_RECORDERS=1`, `asked`): only under `record`, and only on a
/// host of `logical` processors where some recording thread is raised. With
/// the title's eight task workers and the raised recorders at highest, the XMA
/// decoder at above normal shares what is left with the layer's helpers at
/// above normal (two processors on twelve, four before recorders were raised),
/// and the title's mixer reads the rings it fills.
fn audio_up(policy: Policy, asked: bool, logical: usize) -> bool {
    asked && policy.record && (policy.all || record_room(logical) > 0)
}

/// The policy `LARP_FRAME_THREADS` came to, by its name (for the log's
/// block of host features, `crate::caps`).
pub(crate) fn policy_name() -> &'static str {
    policy().name()
}

/// `LARP_FRAME_THREADS_ALTERNATE=<seconds>`.
fn alternate() -> Option<u64> {
    static N: OnceLock<Option<u64>> = OnceLock::new();
    *N.get_or_init(|| std::env::var("LARP_FRAME_THREADS_ALTERNATE").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n >= 1))
}

/// Whether the policy is in force now.
static ON: AtomicBool = AtomicBool::new(false);
/// Whether [`ON`] was set from the environment yet.
static STARTED: std::sync::Once = std::sync::Once::new();

fn on() -> bool {
    STARTED.call_once(|| {
        // With an alternation the run starts off.
        ON.store(policy().any() && alternate().is_none(), Relaxed);
    });
    ON.load(Relaxed)
}

/// The title's task workers, which without [`ranked`] run at highest, as it asks.
const TASK_WORKERS: usize = 8;
/// Processors left to the threads below highest: one core's two.
const LEFT_BELOW: usize = 2;

/// How many recording threads a host of `logical` processors has room to
/// raise to highest: those that fit beside the title's task workers with
/// [`LEFT_BELOW`] processors still free. (Eight task workers and eight
/// recording threads at highest on 16 processors were heard as crackling
/// sound elsewhere.)
fn record_room(logical: usize) -> usize {
    logical.saturating_sub(TASK_WORKERS + LEFT_BELOW)
}

/// How many of the title's pool threads that record lists [`ranked`] puts at
/// highest on a host of `logical` processors. Threads at highest on every
/// processor starve those below, Windows' audio service first, so with each
/// thread at highest or above running at once there are left:
/// - [`LEFT_BELOW`] processors, as for [`record_room`];
/// - [`JOBS_LEFT`] for the title's job threads, which make what the recording
///   threads wait for. (With every recording thread at highest beside them,
///   frames came late.)
///
/// The job threads are at normal here and take none of the places; the threads
/// the title has at time critical ([`TIME_CRITICAL_THREADS`]) do.
fn ranked_room(logical: usize) -> usize {
    logical.saturating_sub(TIME_CRITICAL_THREADS + LEFT_BELOW + JOBS_LEFT)
}

/// The title's threads at time critical that work through a frame: the mixer's, the submitting and
/// the update thread.
const TIME_CRITICAL_THREADS: usize = 3;
/// Processors [`ranked_room`] leaves to the job threads: one core's two.
const JOBS_LEFT: usize = 2;

fn processors() -> usize {
    usable_processors()
}

fn machine_processors() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// The logical processors this process may run on: its affinity mask's, where
/// that is fewer than the machine's (`std::thread::available_parallelism` counts
/// the machine's on Windows, whatever the mask). For worker counts chosen by
/// processor count: a launch bound to 8 of 32 processors got 32 storage workers
/// and 24 pipeline workers on those 8 (ka1qux/clancy-larp 8d36fe3 counts the
/// mask too). On a machine of more than 64 (more than one processor group) the
/// machine's count is kept.
pub fn usable_processors() -> usize {
    static USABLE: OnceLock<usize> = OnceLock::new();
    *USABLE.get_or_init(|| {
        let machine = machine_processors();
        let usable = usable_of(machine, affinity_mask());
        if usable != machine {
            tracing::info!(usable, machine, "processors: the process may run on fewer than the machine has; worker counts go by those");
        }
        usable
    })
}

/// The process's affinity mask; `None` if the system would not say.
fn affinity_mask() -> Option<usize> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: the pseudo-handle of this process and two locals.
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
    (ok != 0).then_some(process)
}

fn usable_of(machine: usize, mask: Option<usize>) -> usize {
    match mask {
        Some(m) if m != 0 && machine <= 64 => (m.count_ones() as usize).clamp(1, machine.max(1)),
        _ => machine.max(1),
    }
}

#[cfg(test)]
mod usable_tests {
    use super::usable_of;

    #[test]
    fn the_mask_counts_where_it_is_fewer() {
        assert_eq!(usable_of(32, Some(0xFF)), 8);
        assert_eq!(usable_of(32, Some(0xFFFF_FFFF)), 32);
        assert_eq!(usable_of(32, None), 32);
        assert_eq!(usable_of(32, Some(0)), 32);
        assert_eq!(usable_of(128, Some(0xFF)), 128);
        assert_eq!(usable_of(8, Some(0x1)), 1);
    }
}

/// A tagged thread: its id, a handle to set its priority from another
/// thread (0: none), the priority it had when first tagged, its role, and
/// for a recording thread whether it is one of those with room
/// ([`record_room`]), and with [`ranked`] ([`ranked_room`]).
struct Entry {
    id: u32,
    handle: usize,
    base: i32,
    role: Role,
    room: bool,
    seat: bool,
}

impl Entry {
    /// The priority the thread is to have now.
    fn wanted(&self, active: bool) -> i32 {
        policy().wanted(self, active)
    }
}

static THREADS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// Recording threads named so far.
static RECORDERS: AtomicU64 = AtomicU64::new(0);

/// Gives recording threads their places in the order they first record. The
/// title's render thread is the first to record a list, for some 2 ms a frame,
/// and it is none of the pool's: the title asks more than normal for it and
/// normal for them. It took one of [`record_room`]'s places, and takes none
/// with [`ranked`].
#[derive(Default)]
struct Places {
    all: usize,
    pool: usize,
}

impl Places {
    /// Whether the next recording thread, for which the title asks `asked`, has a place on a
    /// host of `logical` processors: by [`record_room`], by [`ranked_room`].
    fn next(&mut self, asked: i32, logical: usize) -> (bool, bool) {
        let room = self.all < record_room(logical);
        self.all += 1;
        let pool = asked <= 0;
        let seat = pool && self.pool < ranked_room(logical);
        self.pool += usize::from(pool);
        (room, seat)
    }
}

static PLACES: Mutex<Places> = Mutex::new(Places { all: 0, pool: 0 });

#[cfg(windows)]
fn set_priority(handle: usize, priority: i32) {
    // SAFETY: a thread handle of ours with the right to set its priority.
    unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(handle as _, priority) };
}

/// The calling thread is of this role. Cheap after the first call of a role
/// (a thread-local read), so the title's hot calls may make it.
#[inline]
pub fn tag(role: Role) {
    thread_local! {
        static RANK: Cell<u8> = const { Cell::new(0) };
    }
    if RANK.with(|r| r.get()) >= role.rank() {
        return;
    }
    RANK.with(|r| r.set(role.rank()));
    #[cfg(windows)]
    tagged(role);
}

#[cfg(windows)]
#[cold]
fn tagged(role: Role) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, GetThreadPriority, OpenThread, SetThreadDescription, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_INFORMATION,
    };
    // SAFETY: the calling thread's own pseudo-handle, id and priority.
    let (id, own) = unsafe { (GetCurrentThreadId(), GetCurrentThread()) };
    // (Recording threads count from 0, in the order they first record.)
    let recorder = (role == Role::Record).then(|| RECORDERS.fetch_add(1, Relaxed));
    let name = match recorder {
        Some(n) => format!("title record {n}"),
        None => role.name().to_owned(),
    };
    // Only the title's threads (and the layer's unnamed ones) are named: a layer thread with a name keeps it.
    if matches!(role, Role::Record | Role::Submit | Role::Update | Role::Render | Role::TitleAudio) {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: this thread, a NUL-terminated text.
        unsafe { SetThreadDescription(own, wide.as_ptr()) };
    }
    let active = on();
    let mut threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
    let known = threads.iter().position(|e| e.id == id);
    let at = known.unwrap_or_else(|| {
        // SAFETY: a plain query of this thread's priority and a handle for another thread's later use.
        let (base, handle) = unsafe {
            (GetThreadPriority(own), OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id) as usize)
        };
        threads.push(Entry { id, handle, base, role, room: false, seat: false });
        threads.len() - 1
    });
    let entry = &mut threads[at];
    entry.role = role;
    if recorder.is_some() {
        (entry.room, entry.seat) = PLACES.lock().unwrap_or_else(|e| e.into_inner()).next(entry.base, processors());
    }
    let given = entry.wanted(active);
    if policy().any() {
        tracing::info!(
            thread = id,
            role = role.name(),
            base_priority = entry.base,
            room = if policy().ranked { entry.seat } else { entry.room },
            given,
            "frame threads: thread tagged"
        );
    }
    if entry.handle != 0 {
        set_priority(entry.handle, given);
    }
}

/// The title asks priority `asked` for the thread of `thread` (its handle, or
/// the calling thread's pseudo-handle). With [`ranked`] that is the thread's base
/// from now on and it gets what the policy makes of it; a thread with no role
/// for which more than normal is asked is taken for one of the title's job
/// threads ([`Role::Job`]). With another policy the call is Windows' alone, and
/// so are the background modes, which are no levels. The answer is Windows'.
#[cfg(windows)]
pub fn title_sets(thread: *mut std::ffi::c_void, asked: i32) -> i32 {
    title_sets_by(policy(), thread, asked)
}

#[cfg(windows)]
fn title_sets_by(policy: Policy, thread: *mut std::ffi::c_void, asked: i32) -> i32 {
    use windows_sys::Win32::System::Threading::{
        GetThreadId, OpenThread, SetThreadPriority, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
    };
    const TIME_CRITICAL: i32 = 15;
    let mut given = asked;
    let mut threads;
    if policy.ranked && asked <= TIME_CRITICAL {
        let active = on();
        // Held over the call below: a thread tagged at the same time reads all of this or none.
        threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the handle is the title's; the answer is 0 for one that is not a thread's.
        let id = unsafe { GetThreadId(thread) };
        let mut at = threads.iter().position(|e| id != 0 && e.id == id);
        if at.is_none() && id != 0 && (1..TIME_CRITICAL).contains(&asked) {
            threads.retain(|e| !e.ended());
            // SAFETY: a handle of ours to a thread of this process.
            let handle = unsafe { OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id) as usize };
            if handle != 0 {
                threads.push(Entry { id, handle, base: asked, role: Role::Job, room: false, seat: false });
                at = Some(threads.len() - 1);
                tracing::debug!(thread = id, asked, "frame threads: a title thread asks for more than normal");
            }
        }
        if let Some(at) = at {
            threads[at].base = asked;
            given = policy.wanted(&threads[at], active);
        }
    }
    // SAFETY: the title's call, its level perhaps changed.
    unsafe { SetThreadPriority(thread, given) }
}

#[cfg(windows)]
impl Entry {
    /// Whether this is a job thread that has ended; its handle is closed then (the title makes
    /// some for a video's length). The entry must go.
    fn ended(&self) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::GetExitCodeThread;
        if self.role != Role::Job {
            return false;
        }
        let mut code = 0u32;
        // SAFETY: the entry's own handle, closed once: the caller drops the entry.
        unsafe {
            let ended = GetExitCodeThread(self.handle as _, &mut code) != 0 && code != STILL_ACTIVE as u32;
            if ended {
                CloseHandle(self.handle as _);
            }
            ended
        }
    }
}

/// A handle to the calling thread by which another may set its priority ([`raise`]); 0 if there
/// is none. Never closed: for threads that live as long as the process.
pub(crate) fn own_handle() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenThread, THREAD_SET_LIMITED_INFORMATION};
    // SAFETY: the calling thread's own id.
    unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, GetCurrentThreadId()) as usize }
}

/// Puts the thread of `handle` ([`own_handle`]) above normal priority, or back at normal.
pub(crate) fn raise(handle: usize, up: bool) {
    use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL};
    if handle != 0 {
        // SAFETY: a handle of this process's own, never closed.
        unsafe { SetThreadPriority(handle as _, if up { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL }) };
    }
}

/// Puts the calling thread at highest, as the raised recording threads are:
/// for a short piece of work the frame waits for, or short ones at their time.
pub(crate) fn highest() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    // SAFETY: the calling thread's pseudo-handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

/// Names the calling thread: its description (which samplers and the
/// debugger show) and the profiler's name for it. For threads the layer
/// starts that `std::thread::Builder` did not name.
pub fn name(name: &str) {
    larp_tracy::thread_name(name);
    #[cfg(windows)]
    {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the calling thread's pseudo-handle and a NUL-terminated text.
        unsafe { windows_sys::Win32::System::Threading::SetThreadDescription(windows_sys::Win32::System::Threading::GetCurrentThread(), wide.as_ptr()) };
    }
}

/// What the audio path counts to show starvation, for the line after the
/// frame-rate line (`larp-hle` sets it).
static HEALTH: OnceLock<fn() -> String> = OnceLock::new();

/// Sets what [`window`] says of the audio path's health.
pub fn on_health(health: fn() -> String) {
    let _ = HEALTH.set(health);
}

/// Called by the frame-rate line right after it: says which state the window
/// it ended was in and the audio path's counters, and changes the state when
/// the alternation says so. CPU accounting is independent of priorities.
pub(crate) fn window(frames: u64) {
    #[cfg(windows)]
    usage::window(frames);
    static CHANGED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let p = policy();
    if !p.any() {
        return;
    }
    let state = on();
    let health = HEALTH.get().map(|h| h()).unwrap_or_default();
    tracing::info!(
        "frame threads window: {} ({}); audio {health}",
        if state { "on" } else { "off" },
        policy_name()
    );
    let Some(seconds) = alternate() else { return };
    let mut changed = CHANGED.lock().unwrap_or_else(|e| e.into_inner());
    let since = *changed.get_or_insert_with(std::time::Instant::now);
    // Whole windows: the state changes at this line once its time is up (a window may be a little over 5 s).
    if since.elapsed().as_secs_f64() + 1.0 >= seconds as f64 {
        *changed = Some(std::time::Instant::now());
        let now = !state;
        ON.store(now, Relaxed);
        #[cfg(windows)]
        for entry in THREADS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if entry.handle != 0 {
                set_priority(entry.handle, entry.wanted(now));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_raises_the_recording_threads_alone_and_lowers_none() {
        let p = Policy { record: true, ..Policy::default() };
        assert_eq!(p.priority(Role::Record, 0, true), 2);
        assert_eq!(p.priority(Role::Record, 15, true), 15);
        for role in [Role::Submit, Role::Update, Role::Render, Role::TitleAudio, Role::Audio, Role::Background] {
            assert_eq!(p.priority(role, 0, true), 0, "{role:?}");
        }
        let p = Policy { frame: true, bg: true, ..Policy::default() };
        assert_eq!([Role::Record, Role::Render, Role::Background, Role::Audio].map(|r| p.priority(r, 0, false)), [1, 1, -1, 0]);
    }

    #[test]
    fn a_recording_thread_without_room_stays_as_made_unless_all_are_asked_for() {
        let p = Policy { record: true, ..Policy::default() };
        assert_eq!(p.priority(Role::Record, 0, false), 0);
        let p = Policy { record: true, all: true, ..Policy::default() };
        assert_eq!(p.priority(Role::Record, 0, false), 2);
        // Beside eight task workers, with two processors left free.
        assert_eq!([8, 12, 16, 20, 32].map(record_room), [0, 2, 6, 10, 22]);
    }

    /// The whole order on a host of `logical` processors: the title's render thread records
    /// first, then its `pool` recording threads. Render, recording threads, mixer, submission,
    /// Opus, XMA, a job thread.
    fn order(p: Policy, active: bool, logical: usize, pool: usize) -> (i32, Vec<i32>, [i32; 5]) {
        let mut places = Places::default();
        let mut recorder = |base, role| {
            let (room, seat) = places.next(base, logical);
            p.wanted(&Entry { id: 0, handle: 0, base, role, room, seat }, active)
        };
        let render = recorder(1, Role::Render);
        let pool = (0..pool).map(|_| recorder(0, Role::Record)).collect();
        let other = |role, base| p.wanted(&Entry { id: 0, handle: 0, base, role, room: false, seat: false }, active);
        let rest = [(Role::TitleAudio, 15), (Role::Submit, 15), (Role::Opus, 2), (Role::Audio, 1), (Role::Job, 2)];
        (render, pool, rest.map(|(role, base)| other(role, base)))
    }

    const RANKED: Policy = Policy { ranked: true, record: true, all: false, frame: false, bg: false, audio: false, audio_up: false };

    #[test]
    fn ranked_is_the_default_up_to_twelve_processors_and_record_above() {
        assert_eq!([2, 8, 12, 13, 16, 32].map(|n| Policy::of("", n).name()), ["ranked", "ranked", "ranked", "record", "record", "record"]);
        for asked in ["ranked", "off", "record", "record+all", "frame", "frame+bg", "frame+bg+audio"] {
            assert_eq!([8, 32].map(|n| Policy::of(asked, n).name()), [asked; 2]);
        }
        // Above: the title's own priorities and 1.0.11's for the sound's threads.
        let record = order(Policy::of("", 16), true, 16, 6);
        assert_eq!(record, order(Policy { record: true, ..Policy::default() }, true, 16, 6));
        assert_eq!(record.2, [15, 15, 2, 1, 2]);
    }

    #[test]
    fn ranked_is_one_order_from_the_sound_to_the_job_threads() {
        for (logical, raised) in [(8, 1), (12, 5), (16, 6), (32, 6)] {
            let (render, pool, rest) = order(RANKED, true, logical, 6);
            let expected: Vec<i32> = (0..6).map(|n| if n < raised { 2 } else { 0 }).collect();
            assert_eq!((render, pool), (1, expected), "{logical}");
            assert_eq!(rest, [15, 15, 1, 1, 0], "{logical}");
            // With all of them running at once, the threads below highest have four processors.
            assert!(raised + TIME_CRITICAL_THREADS + LEFT_BELOW + JOBS_LEFT <= logical, "{logical}");
        }
        assert_eq!([2, 4, 6, 7, 8, 16].map(ranked_room), [0, 0, 0, 0, 1, 9]);
    }

    #[test]
    fn ranked_off_is_record_as_it_was() {
        let record = Policy { record: true, ..Policy::default() };
        for (logical, raised) in [(8, 0), (12, 1), (16, 5), (32, 6)] {
            let off = order(RANKED, false, logical, 6);
            assert_eq!(off, order(record, true, logical, 6), "{logical}");
            // The render thread, which records first, has one of the places.
            assert_eq!(off.1.iter().filter(|&&p| p == 2).count(), raised, "{logical}");
            assert_eq!(off.2, [15, 15, 2, 1, 2], "{logical}");
        }
    }

    #[test]
    fn a_job_thread_is_held_at_normal_and_never_below_what_it_asks() {
        assert_eq!([-15, -2, -1, 0, 1, 2, 15].map(|asked| ranked(Role::Job, asked, false)), [-15, -2, -1, 0, 0, 0, 15]);
        // Submission and mixer never under the recording threads.
        assert_eq!([Role::Submit, Role::TitleAudio].map(|r| ranked(r, 0, false)), [2, 2]);
    }

    #[cfg(windows)]
    #[test]
    fn what_the_title_asks_is_the_base_and_the_order_stays_on_top() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadPriority};
        std::thread::spawn(|| {
            // SAFETY: the calling thread's own pseudo-handle, id and priority.
            let (own, id) = unsafe { (GetCurrentThread(), GetCurrentThreadId()) };
            let now = || unsafe { GetThreadPriority(own) };
            let base = || THREADS.lock().unwrap().iter().find(|e| e.id == id).map(|e| (e.role, e.base));
            // Normal or less: Windows' alone.
            assert_ne!(title_sets_by(RANKED, own, -1), 0);
            assert_eq!((now(), base()), (-1, None));
            // More: a job thread, held at normal with what it asked kept.
            assert_ne!(title_sets_by(RANKED, own, 2), 0);
            assert_eq!((now(), base()), (0, Some((Role::Job, 2))));
            // It records lists, and the title asks again.
            THREADS.lock().unwrap().iter_mut().filter(|e| e.id == id).for_each(|e| (e.role, e.seat) = (Role::Record, true));
            assert_ne!(title_sets_by(RANKED, own, 0), 0);
            assert_eq!((now(), base()), (2, Some((Role::Record, 0))));
            assert_ne!(title_sets_by(RANKED, own, 15), 0);
            assert_eq!((now(), base()), (15, Some((Role::Record, 15))));
            // With another policy the title's call is not looked at.
            assert_ne!(title_sets_by(Policy { ranked: false, ..RANKED }, own, 1), 0);
            assert_eq!((now(), base()), (1, Some((Role::Record, 15))));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn audio_goes_up_with_the_recorders_only_when_asked_and_they_are_raised() {
        let record = Policy { record: true, ..Policy::default() };
        // Asked, on 12 processors (two recorders raised): the decoder from above
        // normal and the mixer from the title's time-critical, both at least highest.
        let p = Policy { audio_up: audio_up(record, true, 12), ..record };
        assert!(p.audio_up);
        assert_eq!([(Role::Audio, 1), (Role::TitleAudio, 15), (Role::Audio, -1)].map(|(r, b)| p.priority(r, b, false)), [2, 15, 2]);
        assert_eq!(p.priority(Role::Record, 0, true), 2);
        assert_eq!(p.priority(Role::Background, 0, false), 0);
        // Not asked, or no recorder raised (8 processors), or not `record`: as before.
        assert!(!audio_up(record, false, 12));
        assert!(!audio_up(record, true, 8));
        assert!(audio_up(Policy { all: true, ..record }, true, 8));
        let frame = Policy { frame: true, bg: true, audio: true, ..Policy::default() };
        assert!(!audio_up(frame, true, 32));
        assert_eq!(record.priority(Role::Audio, 1, false), 1);
        assert_eq!(frame.priority(Role::Audio, 1, false), -1);
    }
}
