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
//! `LARP_FRAME_THREADS=<policy>` changes priorities. Its axes are
//! independent and joined with `+`, so the combination a small PC needs
//! can be said in one switch:
//! - `frame`: the title's frame threads (update, render, recording, submit) at
//!   least above normal;
//! - `record`: only the title's pool threads that record lists, at highest: the
//!   level of the title's job threads, which otherwise go ahead of them when
//!   processors run short. As many of them as the host has room for
//!   ([`record_room`]): with every processor taken by a thread at highest,
//!   the threads below (Windows' audio service among them) get none. On
//!   eight processors that room is none, so `record` alone raises nobody
//!   there, and says so in the log;
//! - `record+all`: every recording thread at highest, whatever the host;
//! - `bg`: the layer's background workers (storage inflate and streaming)
//!   at most below normal;
//! - `audio-up`: the audio emulation threads (the title's mixer, which runs
//!   the layer's DSP, and the XMA decoder) at least at highest, with the
//!   frame's threads, so they are not what those starve;
//! - `audio`: those audio threads at most below normal, as
//!   `frame+bg+audio` always meant (kept for the runs that named it);
//! - `small`: `frame+bg+audio-up`, the small PC's combination.
//!
//! Unset, the policy is the thread budget's (`larp_core::recording`):
//! `small` on a PC of eight or fewer processors, `record` above that, as
//! before. The chosen policy and the budget are logged once.
//!
//! `LARP_AUDIO_WITH_RECORDERS=1` (off when not set) adds `audio-up` to
//! whatever policy was chosen (unless it lowers audio by name:
//! `frame+bg+audio`), and is honoured even where `record` has room to
//! raise nobody: on a small host that is exactly where the single XMA
//! decoder starves under the title's highest-priority task workers and
//! the Opus threads, and silently ignoring the switch there made the
//! documented remedy a no-op.
//!
//! Audio is budgeted, not just ranked ([`AudioBudget`]): the recorder room
//! is what is left beside the title's task workers, one processor-equivalent
//! reserved for the audio threads together (the time-critical mixer, the
//! one XMA decoder at highest, and the Opus threads at highest together
//! measured ~0.26-0.36 of a core, but they must not queue behind a full
//! machine of highest-priority recorders), and [`LEFT_BELOW`] processors
//! for everything below highest.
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
    /// The layer's XMA decoder thread (one; fills the mixer's rings).
    Xma,
    /// A layer Opus decoder thread (2-4; see [`AudioBudget::opus_threads`]).
    Opus,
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
            Role::Background => 1,
            Role::Opus => 2,
            Role::Xma => 3,
            Role::TitleAudio => 4,
            Role::Record => 5,
            Role::Submit => 6,
            Role::Update => 7,
            Role::Render => 8,
        }
    }
    /// The role as a thread-local remembers it ([`tag`]): a thread that
    /// changes role is tagged again, whatever the roles are.
    fn code(self) -> u8 {
        match self {
            Role::Record => 1,
            Role::Submit => 2,
            Role::Update => 3,
            Role::Render => 4,
            Role::TitleAudio => 5,
            Role::Xma => 6,
            Role::Opus => 7,
            Role::Background => 8,
        }
    }
    fn class(self) -> Class {
        match self {
            Role::TitleAudio | Role::Xma | Role::Opus => Class::Audio,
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
            Role::Xma => "xma decoder",
            Role::Opus => "opus decoder",
            Role::Background => "background",
        }
    }
}

/// What `LARP_FRAME_THREADS` asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Policy {
    record: bool,
    /// With `record`: every recording thread, not only those with room.
    all: bool,
    frame: bool,
    bg: bool,
    audio: bool,
    /// The audio threads (the title's mixer, the XMA decoder) at least at
    /// highest, with the frame's threads.
    audio_up: bool,
}

impl Policy {
    fn any(self) -> bool {
        self.record || self.frame || self.bg || self.audio || self.audio_up
    }

    /// The policy by its axes, as `LARP_FRAME_THREADS` names it.
    fn name(self) -> String {
        if self == (Policy { frame: true, bg: true, audio_up: true, ..Policy::default() }) {
            return "small".to_owned();
        }
        let mut axes = Vec::new();
        if self.record {
            axes.push("record");
        }
        if self.all {
            axes.push("all");
        }
        if self.frame {
            axes.push("frame");
        }
        if self.bg {
            axes.push("bg");
        }
        if self.audio {
            axes.push("audio");
        }
        if self.audio_up {
            axes.push("audio-up");
        }
        if axes.is_empty() { "off".to_owned() } else { axes.join("+") }
    }

    /// The priority of a thread of `role` whose own is `base`; `room`: a
    /// recording thread among those the host has room to raise
    /// ([`record_room`]).
    fn priority(self, role: Role, base: i32, room: bool) -> i32 {
        match role.class() {
            Class::Frame if self.record && role == Role::Record && (room || self.all) => base.max(2),
            Class::Frame if self.frame => base.max(1),
            // Up wins over down where both were asked for: starving the
            // decoder is the failure the raise exists to prevent.
            Class::Audio if self.audio_up => base.max(2),
            Class::Background if self.bg => base.min(-1),
            Class::Audio if self.audio => base.min(-1),
            _ => base,
        }
    }
}

/// The policy `text` (`LARP_FRAME_THREADS`, unset where `None`) asks for on
/// a host of `logical` processors, with `audio_asked`
/// (`LARP_AUDIO_WITH_RECORDERS=1`) adding `audio-up`. `Err`: the text as
/// given, where it names no policy.
fn parse_policy(text: Option<&str>, logical: usize, audio_asked: bool) -> Result<Policy, String> {
    let mut policy = Policy::default();
    match text.map(str::trim) {
        // Unset: the thread budget's policy for this PC.
        None | Some("") => {
            policy = if larp_core::recording::small_cpu(logical) {
                Policy { frame: true, bg: true, audio_up: true, ..Policy::default() }
            } else {
                Policy { record: true, ..Policy::default() }
            };
        }
        Some("off") => {}
        Some(text) => {
            for axis in text.split('+').map(str::trim) {
                match axis {
                    "record" => policy.record = true,
                    "all" => {
                        policy.record = true;
                        policy.all = true;
                    }
                    "frame" => policy.frame = true,
                    "bg" => policy.bg = true,
                    "audio" => policy.audio = true,
                    "audio-up" => policy.audio_up = true,
                    "small" => {
                        policy.frame = true;
                        policy.bg = true;
                        policy.audio_up = true;
                    }
                    _ => return Err(text.to_owned()),
                }
            }
        }
    }
    if audio_up(policy, audio_asked) {
        policy.audio_up = true;
    }
    Ok(policy)
}

fn policy() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let logical = processors();
        let text = std::env::var("LARP_FRAME_THREADS").ok();
        let audio_asked = std::env::var("LARP_AUDIO_WITH_RECORDERS").is_ok_and(|v| v.trim() == "1");
        let policy = parse_policy(text.as_deref(), logical, audio_asked).unwrap_or_else(|other| {
            tracing::warn!(
                "LARP_FRAME_THREADS={other} is none of off, small, record, record+all, frame, bg, audio and \
                 audio-up joined with +; off is used"
            );
            Policy { audio_up: audio_asked, ..Policy::default() }
        });
        let budget = larp_core::recording::thread_budget(logical);
        let room = record_room(logical);
        // The chosen policy and the budget it sits in, once: a log that
        // says a policy is on while it raises nobody is how the small-PC
        // default hid.
        tracing::info!(
            policy = policy.name(),
            processors = logical,
            record_room = if policy.all { u64::MAX } else { room as u64 },
            recorders = budget.recorders,
            async_compute = budget.async_compute,
            thin_workers = budget.thin_workers,
            pipeline_background = budget.pipeline_background,
            dstorage_workers = budget.dstorage_workers,
            audio_up = policy.audio_up,
            opus_threads = audio_budget().opus_threads,
            audio_room = audio_budget().audio_room,
            alternate_s = alternate().unwrap_or(0),
            "thread budget: frame threads' scheduling priorities by role (LARP_FRAME_THREADS)"
        );
        if policy.record && !policy.all && room == 0 {
            tracing::warn!(
                processors = logical,
                "frame threads: record has room to raise no recording thread on this PC; \
                 LARP_FRAME_THREADS=small raises the frame's threads and the audio instead"
            );
        }
        policy
    })
}

/// Whether the audio threads go at least to highest
/// (`LARP_AUDIO_WITH_RECORDERS=1`, `asked`). Honoured under `record` and
/// `frame` alike, and whether or not any recording thread is raised: the
/// starvation it remedies (one XMA decoder under eight highest-priority
/// task workers plus the Opus threads) is worst on the small hosts where
/// [`record_room`] is 0. The one policy it does not override is
/// `frame+bg+audio`, which lowers audio by name; asking for both is a
/// contradiction, and the policy name wins so an A/B of that policy stays
/// an A/B of it.
fn audio_up(policy: Policy, asked: bool) -> bool {
    asked && !policy.audio
}

/// The policy `LARP_FRAME_THREADS` came to, by its name (for the log's
/// block of host features, `crate::caps`).
pub(crate) fn policy_name() -> String {
    policy().name()
}

/// `LARP_FRAME_THREADS_ALTERNATE=<seconds>`.
fn alternate() -> Option<u64> {
    static N: OnceLock<Option<u64>> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LARP_FRAME_THREADS_ALTERNATE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n >= 1)
    })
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
/// Processor-equivalents reserved for audio as a whole before any
/// recording thread is raised to highest. The audio threads are several
/// (mixer, XMA, Opus) but together measured well under one core; what
/// they need is not a core each, it is that the highest-priority class
/// does not fill the whole machine ahead of them.
const AUDIO_ROOM: usize = 1;

/// The audio threads' share of a host, as one explicit budget. This is
/// the interface the small-CPU thread policy (PR-3) should build its
/// core-count table on: recorder counts, async compute and background
/// workers are chosen around these numbers, not beside them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AudioBudget {
    /// Logical processors this process may run on.
    pub logical: usize,
    /// The title's own highest-priority task workers.
    pub task_workers: usize,
    /// Opus decoder threads at highest priority.
    pub opus_threads: usize,
    /// XMA decoder threads at highest priority (always one).
    pub xma_threads: usize,
    /// Processor-equivalents reserved for audio before recorders rise.
    pub audio_room: usize,
    /// Processors left to threads below highest priority.
    pub left_below: usize,
    /// Recording threads that may be raised to highest within the budget.
    pub record_room: usize,
}

/// The budget for a host of `logical` processors. Pure, so the table is
/// testable without a host of each size.
pub fn audio_budget_for(logical: usize) -> AudioBudget {
    AudioBudget {
        logical,
        task_workers: TASK_WORKERS,
        // The count the Opus decoders have always used, now from the
        // budget so the two cannot drift apart.
        opus_threads: (logical / 4).clamp(2, 4),
        xma_threads: 1,
        audio_room: AUDIO_ROOM,
        left_below: LEFT_BELOW,
        record_room: logical.saturating_sub(TASK_WORKERS + AUDIO_ROOM + LEFT_BELOW),
    }
}

/// The budget for this host (by usable processors, so an affinity-bound
/// launch budgets for the processors it may actually run on).
pub fn audio_budget() -> AudioBudget {
    audio_budget_for(processors())
}

/// How many recording threads a host of `logical` processors has room to
/// raise to highest: those that fit beside the title's task workers and
/// the audio reserve with [`LEFT_BELOW`] processors still free. (Eight
/// task workers and eight recording threads at highest on 16 processors
/// were heard as crackling sound elsewhere; the Opus threads at highest
/// were not counted at all before the budget.)
fn record_room(logical: usize) -> usize {
    audio_budget_for(logical).record_room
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
/// mask is the process's group and its count is kept: the machine's count
/// overstated every worker count of a process confined to one group. Only
/// where the host will not give a mask is the machine's count kept.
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
        Some(m) if m != 0 => (m.count_ones() as usize).clamp(1, machine.max(1)),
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
        assert_eq!(usable_of(128, Some(0xFF)), 8, "confined to one group of a larger machine");
        assert_eq!(usable_of(128, None), 128);
        assert_eq!(usable_of(8, Some(0x1)), 1);
    }
}

/// A tagged thread: its id and when it was created (an id alone is reused
/// by a later thread), a handle to set its priority from another thread
/// (0: none), the priority it had when first tagged, its role, its number
/// among the recording threads where it is one, and whether it is one of
/// those with room ([`record_room`]) while it records.
struct Entry {
    id: u32,
    created: u64,
    handle: usize,
    base: i32,
    role: Role,
    recorder: Option<u64>,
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
    if handle != 0 {
        // SAFETY: a thread handle of ours with the right to set its priority.
        unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(handle as _, priority) };
    }
}

/// When the thread of `handle` was created and when it ended (0: it has
/// not), as `GetThreadTimes` tells them; `None` where it would not say.
#[cfg(windows)]
fn thread_times(handle: usize) -> Option<(u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetThreadTimes;
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [created, exit, kernel, user] = &mut times;
    // SAFETY: a thread handle of ours and four distinct outputs.
    let ok = unsafe { GetThreadTimes(handle as _, created, exit, kernel, user) };
    let ticks = |time: &FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    (ok != 0).then(|| (ticks(&times[0]), ticks(&times[1])))
}

/// Lets go of the tagged threads that have ended, closing their handles:
/// the registry is of the threads there are, not of every thread there
/// was, and a reused id finds no stale entry. A thread with no handle
/// cannot be asked after and is kept: its priority was never set from
/// here, and it is one entry.
#[cfg(windows)]
fn prune_dead(threads: &mut Vec<Entry>) {
    threads.retain(|entry| {
        let ended = entry.handle != 0 && thread_times(entry.handle).is_some_and(|(_, exit)| exit != 0);
        if ended {
            // SAFETY: a handle of ours, closed once, here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(entry.handle as _) };
        }
        !ended
    });
}

/// The calling thread is of this role. Cheap while the role is the one it
/// had (a thread-local read), so the title's hot calls may make it; a
/// thread that changes role is tagged again, so the policy follows the
/// role it has, not the first it had.
#[inline]
pub fn tag(role: Role) {
    thread_local! {
        static ROLE: Cell<u8> = const { Cell::new(0) };
    }
    if ROLE.with(|r| r.get()) == role.code() {
        return;
    }
    ROLE.with(|r| r.set(role.code()));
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
    let created = thread_times(own as usize).map_or(0, |(created, _)| created);
    let active = on();
    let mut threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
    if threads.len() > 512 {
        prune_dead(&mut threads);
    }
    // An entry of this id but another creation is a thread that ended and
    // whose id this thread was given: it is let go of, not inherited.
    if let Some(at) = threads.iter().position(|e| e.id == id && created != 0 && e.created != 0 && e.created != created) {
        let stale = threads.remove(at);
        if stale.handle != 0 {
            // SAFETY: a handle of ours, closed once, here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(stale.handle as _) };
        }
    }
    if let Some(entry) = threads.iter_mut().find(|e| e.id == id) {
        entry.role = role;
        if role == Role::Record && entry.recorder.is_none() {
            entry.recorder = Some(RECORDERS.fetch_add(1, Relaxed));
        }
        // Room is a recording thread's: a recorder that goes on to submit
        // does not keep it into the other role.
        entry.room = role == Role::Record
            && entry.recorder.is_some_and(|n| (n as usize) < record_room(processors()));
        let priority = wanted(role, entry.base, entry.room, active);
        set_priority(entry.handle, priority);
        name_title_thread(role, entry.recorder, own as usize);
        return;
    }
    // (Recording threads count from 0, in the order they first record.)
    let recorder = (role == Role::Record).then(|| RECORDERS.fetch_add(1, Relaxed));
    let room = recorder.is_some_and(|n| (n as usize) < record_room(processors()));
    name_title_thread(role, recorder, own as usize);
    // SAFETY: a plain query of this thread's priority and a handle for another thread's later use.
    let (base, handle) = unsafe {
        (GetThreadPriority(own), OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id) as usize)
    };
    if policy().any() {
        tracing::info!(thread = id, role = role.name(), base_priority = base, room, "frame threads: thread tagged");
    }
    set_priority(handle, wanted(role, base, room, active));
    threads.push(Entry { id, created, handle, base, role, recorder, room });
}

/// Names a title thread for samplers and tables. Only the title's threads
/// (and the layer's unnamed ones) are named: a layer thread with a name
/// keeps it.
#[cfg(windows)]
fn name_title_thread(role: Role, recorder: Option<u64>, own: usize) {
    if !matches!(role, Role::Record | Role::Submit | Role::Update | Role::Render | Role::TitleAudio) {
        return;
    }
    let name = match recorder {
        Some(n) if role == Role::Record => format!("title record {n}"),
        _ => role.name().to_owned(),
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: this thread, a NUL-terminated text.
    unsafe { windows_sys::Win32::System::Threading::SetThreadDescription(own as _, wide.as_ptr()) };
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
    #[cfg(windows)]
    prune_dead(&mut THREADS.lock().unwrap_or_else(|e| e.into_inner()));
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
        p.name()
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
        let p = Policy {
            record: true,
            ..Policy::default()
        };
        assert_eq!(p.priority(Role::Record, 0, true), 2);
        assert_eq!(p.priority(Role::Record, 15, true), 15);
        for role in [
            Role::Submit,
            Role::Update,
            Role::Render,
            Role::TitleAudio,
            Role::Xma,
            Role::Opus,
            Role::Background,
        ] {
            assert_eq!(p.priority(role, 0, true), 0, "{role:?}");
        }
        let p = Policy {
            frame: true,
            bg: true,
            ..Policy::default()
        };
        assert_eq!(
            [Role::Record, Role::Render, Role::Background, Role::Xma]
                .map(|r| p.priority(r, 0, false)),
            [1, 1, -1, 0]
        );
    }

    #[test]
    fn a_recording_thread_without_room_stays_as_made_unless_all_are_asked_for() {
        let p = Policy {
            record: true,
            ..Policy::default()
        };
        assert_eq!(p.priority(Role::Record, 0, false), 0);
        let p = Policy {
            record: true,
            all: true,
            ..Policy::default()
        };
        assert_eq!(p.priority(Role::Record, 0, false), 2);
        // Beside eight task workers and the audio reserve, with two
        // processors left free: one fewer recorder than before the budget
        // at every size where any are raised.
        assert_eq!([8, 12, 16, 20, 32].map(record_room), [0, 1, 5, 9, 21]);
    }

    #[test]
    fn audio_goes_up_when_asked_even_where_no_recorder_is_raised() {
        let record = Policy {
            record: true,
            ..Policy::default()
        };
        // Asked under `record`: the decoders from above normal and the
        // mixer from the title's time-critical, both at least highest.
        // (The XMA decoder's own base is highest now; this also covers a
        // user who set LARP_XMA_PRIORITY lower and asks for this instead.)
        let p = Policy {
            audio_up: audio_up(record, true),
            ..record
        };
        assert!(p.audio_up);
        assert_eq!(
            [
                (Role::Xma, 1),
                (Role::Opus, 2),
                (Role::TitleAudio, 15),
                (Role::Xma, -1)
            ]
            .map(|(r, b)| p.priority(r, b, false)),
            [2, 2, 15, 2]
        );
        assert_eq!(p.priority(Role::Record, 0, true), 2);
        assert_eq!(p.priority(Role::Background, 0, false), 0);
        // Not asked: as before. Asked where record_room is 0 (8 logical,
        // the i3 case): honoured now, where it used to be a silent no-op.
        assert!(!audio_up(record, false));
        assert_eq!(record_room(8), 0);
        assert!(audio_up(record, true));
        assert!(audio_up(
            Policy {
                all: true,
                ..record
            },
            true
        ));
        // `frame` with the switch: audio to highest, frame threads above
        // normal. `frame+bg+audio` lowers audio by name and wins.
        let frame = Policy {
            frame: true,
            bg: true,
            ..Policy::default()
        };
        assert!(audio_up(frame, true));
        let frame_audio_down = Policy {
            frame: true,
            bg: true,
            audio: true,
            ..Policy::default()
        };
        assert!(!audio_up(frame_audio_down, true));
        assert_eq!(record.priority(Role::Xma, 2, false), 2);
        assert_eq!(frame_audio_down.priority(Role::Xma, 2, false), -1);
        assert_eq!(frame_audio_down.priority(Role::Opus, 2, false), -1);
        // `off` with the switch: the explicit ask is still honoured.
        assert!(audio_up(Policy::default(), true));
    }

    #[test]
    fn the_audio_budget_counts_every_highest_priority_thread() {
        // i3 class: no recorder room, two Opus threads, one XMA.
        let b = audio_budget_for(8);
        assert_eq!((b.opus_threads, b.xma_threads, b.record_room), (2, 1, 0));
        // 16 logical: four Opus threads were previously uncounted beside
        // six raised recorders and eight task workers (18 at highest).
        let b = audio_budget_for(16);
        assert_eq!((b.opus_threads, b.record_room), (4, 5));
        assert!(b.task_workers + b.record_room + b.audio_room + b.left_below <= b.logical);
        for logical in [1, 2, 4, 8, 12, 16, 24, 32, 64] {
            let b = audio_budget_for(logical);
            assert_eq!(b.xma_threads, 1);
            assert!((2..=4).contains(&b.opus_threads), "{logical}");
            assert_eq!(b.record_room, record_room(logical));
            // The budget never promises more processors than there are,
            // once the machine is big enough to hold the fixed parts.
            if logical >= b.task_workers + b.audio_room + b.left_below {
                assert_eq!(
                    b.task_workers + b.audio_room + b.left_below + b.record_room,
                    logical
                );
            }
        }
    }

    #[test]
    fn non_frame_roles_have_distinct_ranks() {
        // Re-tagging background -> opus -> xma -> title audio upgrades
        // each time; the reverse order keeps the higher role.
        assert!(Role::Background.rank() < Role::Opus.rank());
        assert!(Role::Opus.rank() < Role::Xma.rank());
        assert!(Role::Xma.rank() < Role::TitleAudio.rank());
        assert!(Role::TitleAudio.rank() < Role::Record.rank());
    }

    #[test]
    fn frame_up_background_down_and_audio_up_in_one_policy() {
        // The small PC's combination, which no policy could say before:
        // frame threads above normal, background below it, and the audio
        // threads at highest with the frame's instead of below normal.
        let small = parse_policy(Some("small"), 8, false).unwrap();
        assert_eq!(small, parse_policy(Some("frame+bg+audio-up"), 8, false).unwrap());
        assert_eq!(small.name(), "small");
        assert_eq!(
            [Role::Record, Role::Submit, Role::Update, Role::Render].map(|r| small.priority(r, 0, false)),
            [1, 1, 1, 1]
        );
        assert_eq!(small.priority(Role::Background, 0, false), -1);
        // The decoder from above normal, the mixer from the title's
        // time-critical: both at least highest, neither lowered.
        assert_eq!([(Role::Xma, 1), (Role::TitleAudio, 15)].map(|(r, b)| small.priority(r, b, false)), [2, 15]);
        // A base above the policy's level is kept, below it is raised or
        // lowered to it, and nothing goes past highest.
        assert_eq!(small.priority(Role::Render, 2, false), 2);
        assert_eq!(small.priority(Role::Background, -2, false), -2);
    }

    #[test]
    fn the_default_policy_is_small_on_a_small_pc_and_record_above_it() {
        assert_eq!(parse_policy(None, 8, false).unwrap().name(), "small");
        assert_eq!(parse_policy(Some(""), 4, false).unwrap().name(), "small");
        assert_eq!(parse_policy(None, 12, false).unwrap().name(), "record");
        assert_eq!(parse_policy(None, 32, false).unwrap().name(), "record");
        // What was named before parses as it did, `frame+bg+audio`
        // lowering the audio threads included.
        let old = parse_policy(Some("frame+bg+audio"), 8, false).unwrap();
        assert_eq!(old.priority(Role::Xma, 1, false), -1);
        assert_eq!(parse_policy(Some("record+all"), 8, false).unwrap().priority(Role::Record, 0, false), 2);
        assert_eq!(parse_policy(Some("off"), 8, false).unwrap().name(), "off");
        assert!(parse_policy(Some("everything"), 8, false).is_err());
        assert!(parse_policy(Some("frame+everything"), 8, false).is_err());
    }

    #[test]
    fn audio_asked_for_is_honoured_where_record_raises_nobody() {
        // On eight processors `record` has room for nobody; the explicit
        // ask still raises the audio threads instead of being dropped.
        let p = parse_policy(Some("record"), 8, true).unwrap();
        assert_eq!(record_room(8), 0);
        assert_eq!(p.priority(Role::Record, 0, false), 0);
        assert_eq!(p.priority(Role::Xma, 1, false), 2);
        assert_eq!(p.name(), "record+audio-up");
        // And with no policy named at all.
        assert_eq!(parse_policy(Some("off"), 8, true).unwrap().priority(Role::Xma, 1, false), 2);
        // Not asked: as before.
        assert_eq!(parse_policy(Some("record"), 12, false).unwrap().priority(Role::Xma, 1, false), 1);
    }
}
