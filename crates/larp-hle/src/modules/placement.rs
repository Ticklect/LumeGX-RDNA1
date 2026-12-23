//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`larp_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them. That holds where
//!   the cores are all alike and nothing is bound, too: a uniform host is
//!   exactly where a raw console mask pins a thread to one of its
//!   processors, and the scheduler spreads the thread better unpinned. In
//!   `title` mode such a mask is translated like a group mask; in `free`
//!   mode it is dropped, as every mask is.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where the
/// sizes of those caches differ (a processor with the stacked cache on one
/// half of its cores), else all of that class. `None` where the host does
/// not describe its cores or has several processor groups.
fn better() -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    // (size, the processors under it) of each third-level cache.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .collect();
    better_of(&cores, &caches)
}

/// [`better`] of `cores` (class, processors) and third-level `caches` (size,
/// the processors under it).
fn better_of(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<u64> {
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    let over = || caches.iter().filter(|cache| cache.1 & fast != 0);
    let largest = over().map(|cache| cache.0).max();
    let under = over().filter(|cache| Some(cache.0) == largest).fold(0, |all, cache| all | cache.1);
    Some(if under & fast != 0 { under & fast } else { fast })
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Fast,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LARP_CORES").as_deref().map(str::trim) {
            Ok("title") => Mode::Title,
            Ok("free") => Mode::Free,
            Ok("fast") | Err(_) => Mode::Fast,
            Ok(other) => {
                tracing::warn!("thread placement: LARP_CORES={other} is none of fast, title and free; fast is used");
                Mode::Fast
            }
        };
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode and, in [`Mode::Fast`], which processors threads are
/// bound to, and has the layer's frame threads bound as they start. Called
/// once, before any title code runs.
pub fn start() {
    say_processors();
    if bound_to().is_some() {
        larp_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(report);
    }
}

/// Of each efficiency class of `cores` (class, processors' mask), fastest
/// first: the class, its cores and their hardware threads.
fn kinds(cores: &[(u8, u64)]) -> Vec<(u8, usize, u32)> {
    let mut kinds: Vec<(u8, usize, u32)> = Vec::new();
    for &(class, mask) in cores {
        match kinds.iter_mut().find(|k| k.0 == class) {
            Some(k) => {
                k.1 += 1;
                k.2 += mask.count_ones();
            }
            None => kinds.push((class, 1, mask.count_ones())),
        }
    }
    kinds.sort_by(|a, b| b.0.cmp(&a.0));
    kinds
}

/// Says the host's processors in the log's block of what the host can do
/// (`host can:`, with the card's): cores and hardware threads by kind, and
/// the third-level caches.
fn say_processors() {
    match classed_cores() {
        Ok(cores) => {
            let kinds = kinds(&cores);
            let said: Vec<String> = kinds
                .iter()
                .map(|&(class, cores, threads)| format!("{cores} cores of class {class} with {threads} hardware threads"))
                .collect();
            tracing::info!("host can: processors: {}", said.join(", "));
        }
        Err(_) => tracing::info!("host can: processors: not described in one group"),
    }
    let caches: Vec<String> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= 56 && entry[8] == 3)
        .map(|entry| format!("{} MB over {}", word(entry, 12, 4) >> 20, listed(word(entry, 40, 8))))
        .collect();
    tracing::info!("host can: third-level caches: {}", if caches.is_empty() { "unknown".to_owned() } else { caches.join("; ") });
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| if mode() == Mode::Fast { chosen() } else { None })
}

fn chosen() -> Option<usize> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let Some(wanted) = fewer(better, allowed as u64) else {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    };
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    Some(wanted as usize)
}

/// The processors of `better` within `allowed`, where they are fewer than it.
fn fewer(better: u64, allowed: u64) -> Option<u64> {
    let wanted = better & allowed;
    (wanted != 0 && wanted != allowed).then_some(wanted)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`larp_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    if bound_to().is_none() {
        return create(attributes, stack, start, parameter, flags, id);
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    bind(thread, Side::Title);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: not passed on as it was given, in
/// any mode (the module's text, [`affinity`]); in `title` mode a mask of
/// console processors is translated to the host's cores. The answer is
/// the mask the thread is taken to have had.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    let bound = bound_to().map(|mask| mask as u64);
    let cores = (mode() == Mode::Title)
        .then(|| cores().as_ref().ok())
        .flatten();
    match affinity(mode(), bound, mask as u64, cores) {
        Affinity::Apply(host) => {
            let done = set(thread, host as usize);
            said(mask as u64, Some(host), done != 0);
            done
        }
        Affinity::Drop(answer) => {
            said(mask as u64, None, true);
            answer.map_or_else(|| mask_now(thread), |mask| mask as usize)
        }
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    placed_with(mask, cores().as_ref().ok())
}

/// [`placed`], with the host's cores given (`None`: it has no core for
/// each console processor).
fn placed_with(mask: u64, cores: Option<&[u64; CONSOLE_PROCESSORS]>) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores {
        Some(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        None => Placed::Dropped,
    }
}

/// What is done with a mask a title image gives a thread with
/// `SetThreadAffinityMask`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Affinity {
    /// Set this mask of host processors.
    Apply(u64),
    /// Set nothing; the answer is this mask where it is known (the better
    /// cores a bound thread is taken to have), else the mask the thread
    /// already has.
    Drop(Option<u64>),
}

/// [`Affinity`] for `mask` in `mode`, where threads are bound to `bound`
/// and a console processor is a host core of `cores` ([`placed_with`]).
/// A mask of one processor is never applied as it was given: it is a
/// console processor's number, not a host placement, and applying it pins
/// the thread to one host processor.
fn affinity(
    mode: Mode,
    bound: Option<u64>,
    mask: u64,
    cores: Option<&[u64; CONSOLE_PROCESSORS]>,
) -> Affinity {
    match mode {
        // Bound to the better cores, or all alike and bound to nothing:
        // either way the title's mask is not passed on.
        Mode::Fast => Affinity::Drop(bound),
        Mode::Free => Affinity::Drop(None),
        Mode::Title => match placed_with(mask, cores) {
            Placed::Host(host) => Affinity::Apply(host),
            Placed::Dropped => Affinity::Drop(None),
            Placed::AsItIs if mask.count_ones() == 1 => Affinity::Drop(None),
            Placed::AsItIs => Affinity::Apply(mask),
        },
    }
}

/// The mask `thread` already has, as the answer a dropped mask gives.
fn mask_now(thread: *mut c_void) -> usize {
    let mut now = GroupAffinity {
        mask: 0,
        group: 0,
        reserved: [0; 3],
    };
    let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
    if get(thread, &mut now) != 0 && now.mask != 0 {
        return now.mask;
    }
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) != 0 {
        return allowed;
    }
    0
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title {
        match placed(asked.mask as u64) {
            // Past the console's processors and a single one of them: a
            // pin to one host processor, not a placement.
            Placed::AsItIs if asked.mask.count_ones() == 1 => Placed::Dropped,
            placed => placed,
        }
    } else {
        Placed::Dropped
    };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

/// The title's priority for a thread: the layer's one rule for all threads says
/// what becomes of it (`larp_gpu::threadpol`, `LARP_FRAME_THREADS`).
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    larp_gpu::threadpol::title_sets(thread, priority)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
            hle_export!(SetThreadPriority),
            hle_export!(CreateThread),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::{Affinity, Mode, affinity, better_of, fewer};

    #[test]
    fn the_videos_one_processor_on_real_processors() {
        // `cores` cores of `threads` threads each from processor `at` on.
        let of = |class: u8, cores: u32, threads: u32, at: u32| (0..cores).map(move |k| (class, ((1u64 << threads) - 1) << (at + k * threads)));
        let asked = |cores: &[(u8, u64)], caches: &[(u64, u64)]| {
            let all = cores.iter().fold(0, |all, core| all | core.1);
            affinity(Mode::Fast, better_of(cores, caches).and_then(|better| fewer(better, all)), 0b1, None)
        };
        // A Core i5-10600K: six cores alike under one cache. Nothing is bound,
        // and the thread keeps all twelve.
        let i5: Vec<_> = of(0, 6, 2, 0).collect();
        assert_eq!(asked(&i5, &[(12 << 20, 0xFFF)]), Affinity::Drop(None));
        // Eight fast cores and eight slow ones: it stays on the fast ones.
        let hybrid: Vec<_> = of(1, 8, 2, 0).chain(of(0, 8, 1, 16)).collect();
        assert_eq!(asked(&hybrid, &[(30 << 20, 0xFF_FFFF)]), Affinity::Drop(Some(0xFFFF)));
        // Cores alike, the larger cache over the second half of them.
        let stacked: Vec<_> = of(0, 16, 2, 0).collect();
        assert_eq!(asked(&stacked, &[(32 << 20, 0xFFFF), (96 << 20, 0xFFFF_0000)]), Affinity::Drop(Some(0xFFFF_0000)));
    }

    #[test]
    fn a_raw_affinity_mask_is_not_passed_on_on_a_uniform_cpu() {
        // The video library's one console processor, on a host whose cores
        // are all alike (nothing bound): dropped, not a pin to one host
        // processor. The same in `free`, and bound to the better cores the
        // answer is those cores.
        assert_eq!(affinity(Mode::Fast, None, 0b1, None), Affinity::Drop(None));
        assert_eq!(
            affinity(Mode::Fast, None, 0b1111_0000, None),
            Affinity::Drop(None)
        );
        assert_eq!(affinity(Mode::Free, None, 0b1, None), Affinity::Drop(None));
        assert_eq!(
            affinity(Mode::Fast, Some(0xFF), 0b1, None),
            Affinity::Drop(Some(0xFF))
        );
    }

    #[test]
    fn in_title_mode_an_affinity_mask_is_translated_or_dropped() {
        // Console processors 8 to 12, a host core of two threads each.
        let cores: [u64; 14] = std::array::from_fn(|k| 0b11 << (2 * k));
        assert_eq!(
            affinity(Mode::Title, None, 0b1_1111 << 8, Some(&cores)),
            Affinity::Apply(0b11_1111_1111 << 16)
        );
        assert_eq!(
            affinity(Mode::Title, None, 0b1, Some(&cores)),
            Affinity::Apply(0b11)
        );
        // No core for each console processor: dropped. A mask past the
        // console's processors goes as it is, unless it is one processor.
        assert_eq!(affinity(Mode::Title, None, 0b1, None), Affinity::Drop(None));
        assert_eq!(
            affinity(Mode::Title, None, (1 << 16) - 1, None),
            Affinity::Apply((1 << 16) - 1)
        );
        assert_eq!(
            affinity(Mode::Title, None, 1 << 20, Some(&cores)),
            Affinity::Drop(None)
        );
    }

    #[test]
    fn kinds_count_cores_and_threads_fastest_first() {
        // Two fast cores of two threads each, two slower ones of one.
        let cores = [(0, 0b1_0000), (1, 0b11), (0, 0b10_0000), (1, 0b1100)];
        assert_eq!(super::kinds(&cores), vec![(1, 2, 4), (0, 2, 2)]);
        assert!(super::kinds(&[]).is_empty());
    }
}
