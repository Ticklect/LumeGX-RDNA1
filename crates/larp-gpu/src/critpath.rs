//! The submission critical path, stage by stage, in release builds.
//!
//! A title submission's entry to its first send was one number, and only
//! with written-down lists on (`crate::thin`): on a small CPU, where
//! those are off, the serial path from the title's `ExecuteCommandLists`
//! to the first list reaching a host queue was unattributed, and on a
//! large one the part after the thin settle (the sweep, the submission
//! lock, planning, the write-watch asking, the per-list steps, the
//! sends ahead of the title's lists) was one remainder. This module
//! times those stages where they already begin and end in
//! `Host::submit` and around it, so a play log says which serial
//! section to overlap next instead of guessing from the sum.
//!
//! Sums are over submissions and threads: nested work (a held queue's
//! drain submitting inside another submission's return path) counts in
//! both, so the stages need not add up to a frame. The longest single
//! stage in the window is reported beside each sum, because at
//! 16-21 fps the tail is the point. Nothing here changes what is
//! submitted, in what order, or when: a clock read and two relaxed
//! atomic adds a stage, about a dozen stages a submission.
//! `LARP_CRITPATH=0` turns the clock reads off too, for A/B.
//!
//! The labels are the ones a diagnostics bundle should mirror as
//! counters (`critpath_<stage>_us`, `critpath_<stage>_max_us`), beside
//! the thin settle and entry-to-first-send counts.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// The sweep before the submission lock (`Host::sweep_before_submit`):
/// on the submitting thread, so it delays this submission's first
/// send even though other submissions go on meanwhile.
pub(crate) const SWEEP: usize = 0;
/// Waiting for the submission lock: another submission preparing,
/// sending, joining the line of flights, or (a waited-for one)
/// waiting for the card and copying back under it.
pub(crate) const LOCK: usize = 1;
/// Planning what may go to the card and settling flights that block
/// this submission (`plan_card_order`, `late_blocked`, relay waits).
pub(crate) const PLAN_BLOCKED: usize = 2;
/// Making waiting descriptor slots, freeing view slots, ordering the
/// host queues, the title-event uploads, noting the ranges shaders
/// write: up to the write-watch asking.
pub(crate) const BEGIN: usize = 3;
/// The one write-watch asking and the settles its rechecks ask for.
pub(crate) const ASK: usize = 4;
/// Every list's deferred steps and prelude, in submission order.
pub(crate) const STEPS: usize = 5;
/// Flushing the batch, snapshots of the ranges shaders may write,
/// and a settle for card results.
pub(crate) const FLUSH_SNAP: usize = 6;
/// The sends ahead of the title's lists (pieces, textures, buffer
/// objects, small and heap copies, the ahead list, tile mappings,
/// card copies) and their signal. These reach the card before the
/// title's lists but are not the first send the thin count names.
pub(crate) const SENDS_AHEAD: usize = 7;
/// What the lists touch, kept for the other queue, and the waits
/// put on this queue ahead of them.
pub(crate) const TOUCH_ORDER: usize = 8;
/// Sending the title's lists (and, sent ahead, their signal): the
/// first send is inside this stage. A waited-for submission's stage
/// ends when its first group is sent and its event is set, before
/// the wait for the card.
pub(crate) const SEND: usize = 9;
/// After the send, still under the submission lock, for a submission
/// sent ahead: the ranges it declares, closed ranges, read-back
/// ranges and bottom-of-pipe writes, gathered for its flight. This
/// delays the *next* submission's lock, not this one's first send.
pub(crate) const AFTER_LATE: usize = 10;
/// After the send for a waited-for submission: the card wait and
/// the copy-back, under the submission lock.
pub(crate) const AFTER_SYNC: usize = 11;
/// Joining a sent-ahead submission to the line of flights, under
/// the submission lock.
pub(crate) const JOIN: usize = 12;
/// Waiting for fewer than `LATE_MOST` host lists in the air before
/// preparing a sent-ahead submission (no lock held).
pub(crate) const MOST_GATE: usize = 13;
/// The same wait after joining the line, for a submission that took
/// the count to the limit (no lock held; it used to hold the
/// submission lock for the whole wait).
pub(crate) const MOST_WAIT: usize = 14;
/// A queue submission before its lists run: the held check, the cut
/// scan, detaching the lists that run at once.
pub(crate) const QUEUE_PRE: usize = 15;
/// Detaching the parts a queue holds behind value waits and putting
/// them on its line, after the lists that ran at once.
pub(crate) const QUEUE_HELD: usize = 16;
/// Looking at the held queues after a submission ran: on the
/// submitting thread's return path, so it delays its next entry.
pub(crate) const RELEASE_HELD: usize = 17;

const STAGES: usize = 18;
const NAMES: [&str; STAGES] = [
    "sweep",
    "lock",
    "plan+blocked",
    "begin",
    "ask-once",
    "steps",
    "flush+snapshots",
    "sends-ahead",
    "touch+order",
    "send",
    "after-send(late)",
    "after-send(sync)",
    "join-line",
    "most-gate",
    "most-wait",
    "queue-pre",
    "queue-held",
    "release-held",
];

static SUM_US: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];
static MAX_US: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];
static COUNT: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];

/// Whether the stage clocks run (`LARP_CRITPATH`, on unless `0`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_CRITPATH", "submission critical-path stage times")
}

/// A stage boundary's clock, or `None` with the times off.
#[inline]
pub(crate) fn now() -> Option<Instant> {
    on().then(Instant::now)
}

/// Ends the stage that began at `from`, counts it under `stage`, and
/// returns the boundary clock for the next stage.
#[inline]
pub(crate) fn since(stage: usize, from: Option<Instant>) -> Option<Instant> {
    let from = from?;
    let at = Instant::now();
    add(stage, at.duration_since(from).as_micros() as u64);
    Some(at)
}

/// Counts one stage of `us` microseconds.
#[inline]
pub(crate) fn add(stage: usize, us: u64) {
    if stage < STAGES {
        SUM_US[stage].fetch_add(us, Relaxed);
        MAX_US[stage].fetch_max(us, Relaxed);
        COUNT[stage].fetch_add(1, Relaxed);
    }
}

/// The frame-rate window's line: each stage's summed ms a frame, its
/// longest single run in the window, and how often it ran a frame.
/// Stages that did not run are left out.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let frames = frames.max(1.0);
    let mut parts: Vec<String> = Vec::new();
    for stage in 0..STAGES {
        let n = COUNT[stage].swap(0, Relaxed);
        let sum = SUM_US[stage].swap(0, Relaxed);
        let max = MAX_US[stage].swap(0, Relaxed);
        if n > 0 {
            parts.push(format!(
                "{} {:.2} ms (longest {:.2}, {:.1} a frame)",
                NAMES[stage],
                sum as f64 / 1e3 / frames,
                max as f64 / 1e3,
                n as f64 / frames,
            ));
        }
    }
    if !parts.is_empty() {
        tracing::info!(
            "submission critical path (LARP_CRITPATH), summed over submissions a frame: {}",
            parts.join("; ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_are_named_and_counted() {
        assert_eq!(NAMES.len(), STAGES);
        assert!(NAMES.iter().all(|name| !name.is_empty()));
        // Counting is by stage index; an out-of-range stage is dropped
        // rather than panicking on a submitting thread.
        add(STAGES, 1);
        add(SEND, 0);
        assert!(COUNT[SEND].load(Relaxed) >= 1);
    }
}
