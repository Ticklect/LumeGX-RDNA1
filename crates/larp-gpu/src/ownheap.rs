//! What the process's own allocator holds: said in the log, and given back
//! where much was freed.
//!
//! Freed blocks stay with the allocator for a while, and its pages are never
//! full, so it has more committed than is in use. Windows counts all of it
//! against the commit limit. [`line`] says both, beside what the whole
//! process has committed: with the memory line once a minute, as a frame
//! reset of the title's begins and some seconds later ([`reset`]), since it
//! makes and frees much at once. The highest values between two lines come
//! from a look once a second ([`second`]).
//!
//! **Given back at once** ([`give_back`]). The allocator returns freed pages
//! after a delay, on whichever thread frees one next: after a burst that
//! thread stands for tens of milliseconds. So once a frame reset has let its
//! old buffers go, a thread of its own asks for them, once, before the delay
//! is over. The thread that lets the caches go at a refusal
//! (`crate::shortmem`) asks for them too, before those who wait for it ask
//! Windows again. `LARP_HEAP_GIVE_BACK=0`: neither.
//!
//! The binary picks the allocator and says how to ask it ([`backed_by`]);
//! without that (tests, tools) nothing is done or written.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use crate::heaptally::Tally;

/// What the allocator says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Figures {
    /// Bytes committed now, and at most since the start.
    pub committed: u64,
    pub most: u64,
    /// After how many ms freed pages go back to the system.
    pub purge_ms: i64,
    /// Whether a page's memory is committed only as its blocks are used.
    pub on_demand: bool,
}

/// The binary's global allocator, which counts its blocks too
/// ([`crate::Tallied`]).
pub struct Allocator {
    pub figures: fn() -> Option<Figures>,
    /// Returns the pages freed by any thread to the system now. May take
    /// tens of milliseconds.
    pub give_back: fn(),
}

static BACKING: OnceLock<Allocator> = OnceLock::new();

/// Names the binary's global allocator.
pub fn backed_by(allocator: Allocator) {
    let _ = BACKING.set(allocator);
}

fn figures() -> Option<Figures> {
    BACKING.get().and_then(|a| (a.figures)())
}

/// Freed pages go back to the system now (module notes). Not for a thread
/// that records or presents.
pub(crate) fn give_back() {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(a) = BACKING.get()
        && crate::perf_flags::env_bool(&ON, "LARP_HEAP_GIVE_BACK", "the own allocator's freed pages given back at a frame reset and a refusal")
    {
        (a.give_back)();
    }
}

/// The highest looks since the last line: the allocator's bytes and the
/// process's.
static HIGH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Whether the thread of a frame reset runs.
static RUNS: AtomicBool = AtomicBool::new(false);
/// How long after a reset let its old buffers go the freed pages are given
/// back: what waits for the card has landed, and the allocator's own delay
/// (a second) is not over.
const GIVE_BACK_AFTER: Duration = Duration::from_millis(500);
/// How long after that the line is written.
const SAY_AFTER: Duration = Duration::from_millis(4_500);

/// The process's commit now and at most since the start, in bytes.
fn process() -> [u64; 2] {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    [c.PagefileUsage as u64, c.PeakPagefileUsage as u64]
}

/// The title's frame reset begins: a line for what was held before it.
pub(crate) fn reset_begins() {
    line("as the title's frame reset begins");
}

/// The frame reset let its old buffers go: what it freed is given back a
/// little later, and a line says what is held then. (Another reset within
/// those seconds has the first one's.)
pub(crate) fn reset_let_go() {
    if BACKING.get().is_none() || RUNS.swap(true, Relaxed) {
        return;
    }
    let run = || {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        // SAFETY: this thread's own handle.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        std::thread::sleep(GIVE_BACK_AFTER);
        let committed = || figures().map_or(0, |f| f.committed >> 20);
        let (before, start) = (committed(), std::time::Instant::now());
        give_back();
        tracing::info!(
            "own allocator: freed pages given back after the title's frame reset in {:.1} ms: {before} -> {} MB committed",
            start.elapsed().as_secs_f64() * 1e3,
            committed()
        );
        std::thread::sleep(SAY_AFTER);
        RUNS.store(false, Relaxed);
        line("after the title's frame reset");
    };
    if std::thread::Builder::new().name("larp-heap-back".into()).spawn(run).is_err() {
        RUNS.store(false, Relaxed);
    }
}

/// Once a second (`crate::hostmem::second`).
pub(crate) fn second() {
    let Some(figures) = figures() else { return };
    HIGH[0].fetch_max(figures.committed, Relaxed);
    HIGH[1].fetch_max(process()[0], Relaxed);
}

/// The line (module notes); `when` says at what.
pub(crate) fn line(when: &str) {
    /// The tally and the frames at the last line.
    static LAST: std::sync::Mutex<(Tally, u64)> =
        std::sync::Mutex::new((Tally { asks: 0, live: 0, big: 0, big_bytes: 0 }, 0));
    let Some(figures) = figures() else { return };
    let (tally, frames) = (crate::heaptally::tally(), crate::queue::presented());
    let last = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), (tally, frames));
    let process = process();
    let now = [figures.committed, process[0]];
    let high = [0, 1].map(|i| HIGH[i].swap(0, Relaxed).max(now[i]));
    tracing::info!("{}", text(when, &figures, high, process, [&last.0, &tally], frames.saturating_sub(last.1)));
}

/// `tallies`: at the last line and now, `frames` apart.
fn text(when: &str, figures: &Figures, high: [u64; 2], process: [u64; 2], tallies: [&Tally; 2], frames: u64) -> String {
    let mb = |b: u64| b >> 20;
    let [last, tally] = tallies;
    let each = |of: fn(&Tally) -> u64| of(tally).saturating_sub(of(last)) as f64 / frames.max(1) as f64;
    format!(
        "own allocator{}{when}: {} MB committed (at most {} since the last such line, {} since the start), {} MB in blocks \
         in use, {} MB held and not in use; the whole process {} MB committed (at most {} since the last such line, {} \
         since the start), the allocator's part {:.0} %; a frame, over {frames}: {:.0} blocks made, {:.2} of them of 1 MB \
         or more with {:.2} MB; freed pages go back after {} ms, pages committed {}",
        if when.is_empty() { "" } else { ", " },
        mb(figures.committed),
        mb(high[0]),
        mb(figures.most),
        mb(tally.live),
        mb(figures.committed.saturating_sub(tally.live)),
        mb(process[0]),
        mb(high[1]),
        mb(process[1]),
        100.0 * figures.committed as f64 / process[0].max(1) as f64,
        each(|t| t.asks),
        each(|t| t.big),
        each(|t| t.big_bytes) / (1 << 20) as f64,
        figures.purge_ms,
        if figures.on_demand { "as they are used" } else { "whole" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_says_what_is_held_and_not_used_and_what_a_frame_asks_for() {
        const MB: u64 = 1 << 20;
        let figures = Figures { committed: 2500 * MB, most: 3100 * MB, purge_ms: 1000, on_demand: false };
        let last = Tally { asks: 1_000, live: 0, big: 10, big_bytes: 10 * MB };
        let tally = Tally { asks: 101_000, live: 2000 * MB, big: 60, big_bytes: 160 * MB };
        let line = text("", &figures, [2600 * MB, 12_000 * MB], [10_000 * MB, 13_000 * MB], [&last, &tally], 100);
        assert_eq!(
            line,
            "own allocator: 2500 MB committed (at most 2600 since the last such line, 3100 since the start), 2000 MB in \
             blocks in use, 500 MB held and not in use; the whole process 10000 MB committed (at most 12000 since the last \
             such line, 13000 since the start), the allocator's part 25 %; a frame, over 100: 1000 blocks made, 0.50 of \
             them of 1 MB or more with 1.50 MB; freed pages go back after 1000 ms, pages committed whole"
        );
        // No frame yet, and none of the process's figures.
        assert!(text("x", &figures, [0; 2], [0; 2], [&last, &tally], 0).starts_with("own allocator, x: 2500 MB"));
    }
}
