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
//! `LARP_FRAME_THREADS=<policy>` (default `record`) changes priorities:
//! - `frame`: the title's frame threads (update, render, recording, submit) at
//!   least above normal;
//! - `record`: only the title's pool threads that record lists, at highest: the
//!   level of the title's job threads, which otherwise go ahead of them when
//!   processors run short. As many of them as the host has room for
//!   ([`record_room`]): with every processor taken by a thread at highest,
//!   the threads below (Windows' audio service among them) get none;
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
//! Never above highest (`record`; the others normal's next step) and never real-time or time-critical. A
//! thread's priority when it is first tagged (the title's own, which reaches
//! Windows unchanged: the layer hooks only affinity and `CreateThread`) is its
//! base: the policy only raises frame threads above it or lowers the others
//! below it, and `off` puts the base back. A priority the title sets later
//! stays until the next change of state.
//!
//! `LARP_FRAME_THREADS_ALTERNATE=<seconds>`: the policy is on and off in turn,
//! each state for that many seconds in whole frame-rate windows (the frame-rate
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
    /// A layer worker whose work no frame waits for (storage inflate).
    Background,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Frame,
    Audio,
    Background,
}

impl Role {
    /// A thread tagged with several roles keeps the highest.
    fn rank(self) -> u8 {
        match self {
            Role::TitleAudio | Role::Audio | Role::Background => 1,
            Role::Record => 2,
            Role::Submit => 3,
            Role::Update => 4,
            Role::Render => 5,
        }
    }
    fn class(self) -> Class {
        match self {
            Role::TitleAudio | Role::Audio => Class::Audio,
            Role::Background => Class::Background,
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
            Role::Background => "background",
        }
    }
}

/// What `LARP_FRAME_THREADS` asks for.
#[derive(Clone, Copy, Default)]
struct Policy {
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

fn policy() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let text = std::env::var("LARP_FRAME_THREADS").unwrap_or_default();
        let mut policy = match text.trim() {
            "off" => Policy::default(),
            "" | "record" => Policy { record: true, ..Policy::default() },
            "record+all" => Policy { record: true, all: true, ..Policy::default() },
            "frame" => Policy { frame: true, ..Policy::default() },
            "frame+bg" => Policy { frame: true, bg: true, ..Policy::default() },
            "frame+bg+audio" => Policy { frame: true, bg: true, audio: true, ..Policy::default() },
            other => {
                tracing::warn!(
                    "LARP_FRAME_THREADS={other} is none of off, record, record+all, frame, frame+bg and frame+bg+audio; off is used"
                );
                Policy::default()
            }
        };
        let audio_asked = std::env::var("LARP_AUDIO_WITH_RECORDERS").is_ok_and(|v| v.trim() == "1");
        policy.audio_up = audio_up(policy, audio_asked, processors());
        if policy.any() {
            tracing::info!(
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
    let p = policy();
    match (p.record, p.all, p.frame, p.bg, p.audio) {
        (true, true, ..) => "record+all",
        (true, false, ..) => "record",
        (false, _, true, true, true) => "frame+bg+audio",
        (false, _, true, true, false) => "frame+bg",
        (false, _, true, false, _) => "frame",
        _ => "off",
    }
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

/// The title's task workers, which it runs at highest itself.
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
/// ([`record_room`]).
struct Entry {
    id: u32,
    handle: usize,
    base: i32,
    role: Role,
    room: bool,
}

static THREADS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// Recording threads named so far.
static RECORDERS: AtomicU64 = AtomicU64::new(0);

/// The priority a thread of this role has now, from its base.
fn wanted(role: Role, base: i32, room: bool, active: bool) -> i32 {
    if active { policy().priority(role, base, room) } else { base }
}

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
    let room = recorder.is_some_and(|n| (n as usize) < record_room(processors()));
    // Only the title's threads (and the layer's unnamed ones) are named: a layer thread with a name keeps it.
    if matches!(role, Role::Record | Role::Submit | Role::Update | Role::Render | Role::TitleAudio) {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: this thread, a NUL-terminated text.
        unsafe { SetThreadDescription(own, wide.as_ptr()) };
    }
    let active = on();
    let mut threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = threads.iter_mut().find(|e| e.id == id) {
        entry.role = role;
        entry.room |= room;
        let priority = wanted(role, entry.base, entry.room, active);
        set_priority(entry.handle, priority);
        return;
    }
    // SAFETY: a plain query of this thread's priority and a handle for another thread's later use.
    let (base, handle) = unsafe {
        (GetThreadPriority(own), OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id) as usize)
    };
    if policy().any() {
        tracing::info!(thread = id, role = role.name(), base_priority = base, room, "frame threads: thread tagged");
    }
    if handle != 0 {
        set_priority(handle, wanted(role, base, room, active));
    }
    threads.push(Entry { id, handle, base, role, room });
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
        match (p.frame, p.bg, p.audio) {
            (false, ..) => "record",
            (_, true, true) => "frame+bg+audio",
            (_, true, false) => "frame+bg",
            _ => "frame",
        }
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
                set_priority(entry.handle, wanted(entry.role, entry.base, entry.room, now));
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
