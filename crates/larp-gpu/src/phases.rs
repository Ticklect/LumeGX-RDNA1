//! What each of the title's render phases records (`LARP_PHASE_COUNTS=1`): per frame, its
//! draws, mesh dispatches, indirect executions and dispatches, and the time its recording
//! threads spent in it (the title's own work and the layer's, summed over threads, a nested
//! phase's time its own and not its caller's). Printed behind the frame line, heaviest first.
//!
//! The phases are named by the hook on the title's call of a render phase (`apps/larp`
//! `hooks::phase_invoke`, [`enter`] and [`leave`]), which runs on the recording thread itself:
//! the counts are the thread's own until the phase ends, then added to the phase's totals, so a
//! command costs no shared write. What a thread records outside any phase is put under
//! "outside the phases" when a phase starts on it.
//!
//! For the street's draws by pass: which phase holds the draws worth cutting (the frame costs
//! about 10 us a draw on an i3-10105, `docs`).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The kinds of commands counted.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// `DrawInstanced` and `DrawIndexedInstanced`.
    Draw = 0,
    /// `DispatchMesh` (direct).
    Mesh = 1,
    /// An indirect execution of draws or mesh dispatches.
    Indirect = 2,
    /// `Dispatch`, and indirect executions of dispatches.
    Dispatch = 3,
}
const KINDS: usize = 4;

/// Phase numbers are 8 bits; one more for "outside the phases".
const PHASES: usize = 257;
const OUTSIDE: usize = 256;

/// Whether `LARP_PHASE_COUNTS` is set and not 0.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PHASE_COUNTS").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// The phases' names, by number (from the hook's table).
static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();

/// The names of the phases by number, once, from the hook that knows them.
pub fn names(names: Vec<&'static str>) {
    let _ = NAMES.set(names);
}

/// Per phase: commands of each kind, nanoseconds, the thread's own cycles (the time it ran,
/// `QueryThreadCycleTime`), and calls.
struct Totals {
    kinds: [AtomicU64; KINDS],
    ns: AtomicU64,
    cycles: AtomicU64,
    calls: AtomicU64,
}

static TOTALS: [Totals; PHASES] = [const {
    Totals {
        kinds: [const { AtomicU64::new(0) }; KINDS],
        ns: AtomicU64::new(0),
        cycles: AtomicU64::new(0),
        calls: AtomicU64::new(0),
    }
}; PHASES];

/// Threads told apart (the first this many that record a phase).
const THREADS: usize = 64;
/// Per thread: its id, its time and cycles inside phases, and its time by phase.
static TIDS: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
static THREAD_NS: [AtomicU64; THREADS] = [const { AtomicU64::new(0) }; THREADS];
static THREAD_CYCLES: [AtomicU64; THREADS] = [const { AtomicU64::new(0) }; THREADS];
static BY_THREAD: [[AtomicU64; PHASES]; THREADS] = [const { [const { AtomicU64::new(0) }; PHASES] }; THREADS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The phase this thread records now.
    static NOW: Cell<usize> = const { Cell::new(OUTSIDE) };
    /// Since when this thread's time goes to [`NOW`] (none before its first phase), and its
    /// cycles then.
    static SINCE: Cell<Option<(std::time::Instant, u64)>> = const { Cell::new(None) };
    /// This thread's commands since [`SINCE`].
    static COUNTS: [Cell<u64>; KINDS] = const { [const { Cell::new(0) }; KINDS] };
    /// This thread's slot in the per-thread sums (`usize::MAX`: none yet; past [`THREADS`]: not
    /// told apart).
    static SLOT: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The cycles this thread has run (`QueryThreadCycleTime`; counted at the timestamp counter's
/// rate on a host with an invariant one).
fn thread_cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0u64;
    // SAFETY: the pseudo-handle of the calling thread and a local to write.
    unsafe { QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut cycles) };
    cycles
}

/// This thread's slot, taken at its first phase.
fn slot() -> usize {
    let s = SLOT.get();
    if s != usize::MAX {
        return s;
    }
    let s = NEXT_SLOT.fetch_add(1, Relaxed);
    if s < THREADS {
        // SAFETY: plain query of the calling thread's id.
        TIDS[s].store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
    }
    SLOT.set(s);
    s
}

/// A command of `kind` recorded on this thread.
#[inline(always)]
pub(crate) fn command(kind: Kind) {
    if on() {
        COUNTS.with(|c| c[kind as usize].set(c[kind as usize].get() + 1));
    }
}

/// The thread's counts and time since [`SINCE`] to the totals of the phase it was in.
fn settle(now: std::time::Instant) {
    let phase = NOW.get();
    let t = &TOTALS[phase];
    COUNTS.with(|c| {
        for (k, cell) in c.iter().enumerate() {
            let n = cell.replace(0);
            if n != 0 {
                t.kinds[k].fetch_add(n, Relaxed);
            }
        }
    });
    let cycles = thread_cycles();
    if let Some((since, since_cycles)) = SINCE.get() {
        let ns = now.saturating_duration_since(since).as_nanos() as u64;
        let ran = cycles.saturating_sub(since_cycles);
        t.ns.fetch_add(ns, Relaxed);
        t.cycles.fetch_add(ran, Relaxed);
        if phase != OUTSIDE {
            let s = slot();
            if s < THREADS {
                THREAD_NS[s].fetch_add(ns, Relaxed);
                THREAD_CYCLES[s].fetch_add(ran, Relaxed);
                BY_THREAD[s][phase].fetch_add(ns, Relaxed);
            }
        }
    }
    SINCE.set(Some((now, cycles)));
}

/// The timestamp counter's ticks a millisecond, measured between two reports.
fn ticks_per_ms() -> Option<f64> {
    static LAST: std::sync::Mutex<Option<(u64, std::time::Instant)>> = std::sync::Mutex::new(None);
    // SAFETY: reading the timestamp counter has no preconditions on x86-64.
    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let now = std::time::Instant::now();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let rate = last.and_then(|(t0, i0)| {
        let ms = now.saturating_duration_since(i0).as_secs_f64() * 1e3;
        (ms > 100.0).then(|| tsc.saturating_sub(t0) as f64 / ms)
    });
    *last = Some((tsc, now));
    rate
}

/// A phase started on this thread; what it was in before, for [`leave`].
pub struct Entered(usize);

/// The title calls render phase `id` on this thread.
pub fn enter(id: u32) -> Entered {
    let now = std::time::Instant::now();
    settle(now);
    let id = (id as usize).min(OUTSIDE - 1);
    TOTALS[id].calls.fetch_add(1, Relaxed);
    Entered(NOW.replace(id))
}

/// The phase [`enter`] started ended.
pub fn leave(before: Entered) {
    settle(std::time::Instant::now());
    NOW.set(before.0);
}

/// Whether the time threads lose inside phases is counted (`LARP_STUTTER`).
pub fn timed() -> bool {
    crate::stutter::on()
}

thread_local! {
    /// This thread is inside a phase [`Ran`] counts: one called from it is part of it.
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// A phase from here to the drop, for the late frames' counters: its time, and the part of it the
/// thread did not run. The title's render thread waits for every item and then for every recording
/// thread, so one thread without a processor holds the frame up by its whole wait.
pub struct Ran(Option<(std::time::Instant, u64, u64)>);

/// The title calls a render phase on this thread; nothing is counted unless [`timed`].
pub fn ran() -> Ran {
    Ran((timed() && !INSIDE.replace(true)).then(|| (std::time::Instant::now(), timestamp(), thread_cycles())))
}

impl Drop for Ran {
    fn drop(&mut self) {
        let Some((began, stamp, cycles)) = self.0 else { return };
        INSIDE.set(false);
        let ran = thread_cycles().saturating_sub(cycles);
        let us = began.elapsed().as_micros() as u64;
        crate::stutter::add(crate::stutter::Work::Phases, us);
        let lost = not_run_us(us, timestamp().saturating_sub(stamp), ran);
        if lost >= crate::stutter::HELD_AT_LEAST_US {
            crate::stutter::add(crate::stutter::Work::Held, lost);
        }
    }
}

fn timestamp() -> u64 {
    // SAFETY: reading the timestamp counter has no preconditions on x86-64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Of `us` microseconds in which the timestamp counter went on by `ticks`, those a thread that ran
/// `ran` cycles did not run.
fn not_run_us(us: u64, ticks: u64, ran: u64) -> u64 {
    if ticks == 0 {
        return 0;
    }
    (us as f64 * (ticks.saturating_sub(ran) as f64 / ticks as f64)) as u64
}

/// Behind the frame line: per frame over `frames`, the phases by time, heaviest first.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let frames = frames.max(1.0);
    let names = NAMES.get();
    let name_of = |phase: usize| names.and_then(|n| n.get(phase)).map_or_else(|| format!("phase {phase}"), |n| (*n).to_owned());
    // Cycles to ms; the first report has no rate yet (its cycles are dropped).
    let rate = ticks_per_ms();
    let ran_ms = |cycles: u64| rate.map_or(0.0, |r| cycles as f64 / r / frames);
    let mut rows: Vec<(f64, String)> = Vec::new();
    let mut all = [0.0f64; KINDS + 1];
    let mut all_ran = 0.0f64;
    for (phase, t) in TOTALS.iter().enumerate() {
        let kinds: Vec<f64> = t.kinds.iter().map(|k| k.swap(0, Relaxed) as f64 / frames).collect();
        let ms = t.ns.swap(0, Relaxed) as f64 / 1e6 / frames;
        let ran = ran_ms(t.cycles.swap(0, Relaxed));
        let calls = t.calls.swap(0, Relaxed) as f64 / frames;
        if ms < 0.05 && kinds.iter().all(|&k| k < 0.5) {
            continue;
        }
        for (k, v) in kinds.iter().enumerate() {
            all[k] += v;
        }
        // (a thread's time outside the phases is mostly its waits for the next one: left out)
        if phase == OUTSIDE {
            rows.push((
                -1.0,
                format!(
                    "outside the phases: {:.0} draws, {:.0} mesh, {:.0} indirect, {:.0} dispatches",
                    kinds[0], kinds[1], kinds[2], kinds[3]
                ),
            ));
            continue;
        }
        all[KINDS] += ms;
        all_ran += ran;
        let name = name_of(phase);
        rows.push((
            ms,
            format!(
                "{name}: {ms:.1} ms, {:.0} draws, {:.0} mesh, {:.0} indirect, {:.0} dispatches, {calls:.1} calls, ran \
                 {ran:.1} ms",
                kinds[0], kinds[1], kinds[2], kinds[3]
            ),
        ));
    }
    // By thread: its time inside phases, the part of it it ran, and its heaviest phases.
    let mut threads: Vec<(f64, String)> = Vec::new();
    for s in 0..NEXT_SLOT.load(Relaxed).min(THREADS) {
        let ms = THREAD_NS[s].swap(0, Relaxed) as f64 / 1e6 / frames;
        let ran = ran_ms(THREAD_CYCLES[s].swap(0, Relaxed));
        let mut by: Vec<(f64, usize)> = BY_THREAD[s]
            .iter()
            .enumerate()
            .map(|(p, a)| (a.swap(0, Relaxed) as f64 / 1e6 / frames, p))
            .filter(|&(ms, _)| ms >= 0.5)
            .collect();
        if ms < 0.5 {
            continue;
        }
        by.sort_by(|a, b| b.0.total_cmp(&a.0));
        let heaviest: Vec<String> = by.iter().take(6).map(|(ms, p)| format!("{} {ms:.1}", name_of(*p))).collect();
        threads.push((
            ms,
            format!("thread {} ({s}): {ms:.1} ms, ran {ran:.1} ms [{}]", TIDS[s].load(Relaxed), heaviest.join(", ")),
        ));
    }
    threads.sort_by(|a, b| b.0.total_cmp(&a.0));
    tracing::info!(
        "render phases by recording thread per frame (LARP_PHASE_COUNTS; time inside phases, the part the thread ran \
         by its cycles; all phases ran {all_ran:.1} ms): {}",
        threads.into_iter().map(|t| t.1).collect::<Vec<_>>().join("; ")
    );
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    tracing::info!(
        "render phases per frame (LARP_PHASE_COUNTS; recording threads' time summed): all {:.1} ms, {:.0} draws, {:.0} \
         mesh, {:.0} indirect, {:.0} dispatches; {}",
        all[KINDS],
        all[0],
        all[1],
        all[2],
        all[3],
        rows.into_iter().map(|r| r.1).collect::<Vec<_>>().join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_slept_did_not_run_and_one_that_worked_did() {
        assert_eq!(not_run_us(20_000, 82_000_000, 82_000_000), 0);
        assert_eq!(not_run_us(20_000, 82_000_000, 20_500_000), 15_000);
        assert_eq!(not_run_us(20_000, 82_000_000, 90_000_000), 0, "the two are not read at one moment");
        assert_eq!(not_run_us(5, 0, 0), 0);
        let (stamp, cycles, began) = (timestamp(), thread_cycles(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(30));
        let us = began.elapsed().as_micros() as u64;
        let lost = not_run_us(us, timestamp() - stamp, thread_cycles() - cycles);
        assert!(lost > us / 2, "{lost} of {us}");
    }
}
