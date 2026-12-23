//! Fast rejection of indirect executions whose bound pipeline is left out
//! by policy (on a host without ray queries, the ray-traced reflection
//! hit-shading bins and friends: `pipeline::make` `left_out`), or is one
//! of the console ray-tracing structure builder's (never run; host
//! structures answer its calls, `pipeline::is_builder`).
//!
//! Those executions are already dropped today, every frame, hundreds of
//! times: `State::execute_indirect` finds no host pipeline and returns
//! false, and `list::execute_indirect` then takes a global mutex
//! (`SEEN`) and linearly scans it just to decide not to log the drop
//! again. This module lets the drop be recognised from a verdict cached
//! on the pipeline when the policy decision was made
//! (`Pending::policy_left_out`), so the caller can skip that mutex (and
//! the `host_pipeline`/`ready` walk) entirely. Nothing that would have
//! run is rejected: the verdict is set only where `make` already
//! decided the pipeline gets no host pipeline, and a builder pipeline
//! never gets one. A pipeline still being made, refused, or
//! untranslated has no verdict and takes the old path unchanged.
//!
//! `LARP_INDIRECT_POLICY_FASTPATH=1` turns the fast rejection on. It is
//! off by default: with it off, behaviour is exactly the old path, and
//! the counters below only record how many drops the fast path *would*
//! have taken, so a run can prove the drops are policy bins before the
//! switch is ever flipped. Counters are reported (and reset) by
//! `list::take_indirect`, on the frame-report cadence.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What an indirect execution did, as `list::execute_indirect` needs to
/// know it: ran (including ran-empty by the title's own mask), dropped
/// because its pipeline is policy left-out or the structure builder's,
/// or dropped for any other reason (the old once-per-signature log).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ran,
    PolicyDrop,
    OtherDrop,
}

/// Why a pipeline's indirect executions are provably dropped already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Left out by policy in `pipeline::make` (`left_out`): no host
    /// pipeline is ever made for it in this run.
    Policy,
    /// The structure builder's: never made nor run.
    Builder,
    /// Anything else: real work, still being made, refused, or not yet
    /// decided. Never fast-rejected.
    Other,
}

/// Whether `verdict` may be rejected without the old path, given the
/// switch. Pure, so the gate is testable without a GPU or a title.
pub(crate) fn fast_reject(switch_on: bool, verdict: Verdict) -> bool {
    switch_on && verdict != Verdict::Other
}

/// Whether the fast rejection is on (`LARP_INDIRECT_POLICY_FASTPATH`,
/// read once; off unless set to an on word).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on("LARP_INDIRECT_POLICY_FASTPATH");
        tracing::info!(
            on,
            "indirect executions: policy left-out bins rejected without the dropped-signature lock \
             (LARP_INDIRECT_POLICY_FASTPATH; off unless set to 1)"
        );
        on
    })
}

// Drops by kind since the last report. Relaxed: these are counts for a
// log line, taken on branches already being taken.
static POLICY_FAST: AtomicU64 = AtomicU64::new(0);
static BUILDER_FAST: AtomicU64 = AtomicU64::new(0);
static POLICY_WOULD: AtomicU64 = AtomicU64::new(0);
static BUILDER_WOULD: AtomicU64 = AtomicU64::new(0);
static OTHER_DROPPED: AtomicU64 = AtomicU64::new(0);
static LAYOUT_NONE: AtomicU64 = AtomicU64::new(0);

/// A policy/builder drop the fast path took (switch on).
pub(crate) fn note_fast(verdict: Verdict) {
    match verdict {
        Verdict::Policy => POLICY_FAST.fetch_add(1, Relaxed),
        Verdict::Builder => BUILDER_FAST.fetch_add(1, Relaxed),
        Verdict::Other => return,
    };
}

/// A policy/builder drop the old path took that the fast path would
/// have taken (switch off): the proof count.
pub(crate) fn note_would(verdict: Verdict) {
    match verdict {
        Verdict::Policy => POLICY_WOULD.fetch_add(1, Relaxed),
        Verdict::Builder => BUILDER_WOULD.fetch_add(1, Relaxed),
        Verdict::Other => return,
    };
}

/// A drop that is neither policy nor builder (old path, logged once per
/// signature as before).
pub(crate) fn note_other() {
    OTHER_DROPPED.fetch_add(1, Relaxed);
}

/// An execution whose signature has no known layout: dropped, and in
/// the dropped-indirect total; counted here too so the report line
/// accounts for every dropped execution.
pub(crate) fn note_layout_none() {
    LAYOUT_NONE.fetch_add(1, Relaxed);
}

/// The report line for the window since the last call, resetting the
/// counters; `None` when the switch is off and nothing was dropped, so
/// a quiet run stays quiet. With the switch on the line is said even at
/// zero, so its absence cannot be mistaken for the switch being off.
pub(crate) fn take_report() -> Option<String> {
    let policy_fast = POLICY_FAST.swap(0, Relaxed);
    let builder_fast = BUILDER_FAST.swap(0, Relaxed);
    let policy_would = POLICY_WOULD.swap(0, Relaxed);
    let builder_would = BUILDER_WOULD.swap(0, Relaxed);
    let other = OTHER_DROPPED.swap(0, Relaxed);
    let layout_none = LAYOUT_NONE.swap(0, Relaxed);
    let on = on();
    if !on && policy_would + builder_would + other + layout_none == 0 {
        return None;
    }
    Some(format!(
        "indirect-fastpath: switch={} policy_fast={policy_fast} builder_fast={builder_fast} \
         policy_would={policy_would} builder_would={builder_would} other_dropped={other} \
         layout_none={layout_none} seen_locks_avoided={}",
        if on { "on" } else { "off" },
        policy_fast + builder_fast,
    ))
}

#[cfg(test)]
mod tests {
    use super::{Verdict, fast_reject};

    #[test]
    fn only_policy_and_builder_verdicts_are_fast_rejected() {
        assert!(fast_reject(true, Verdict::Policy));
        assert!(fast_reject(true, Verdict::Builder));
        // Real work, a pipeline still being made, and a refused or
        // untranslated pipeline all share this verdict and must never
        // be rejected by the fast path.
        assert!(!fast_reject(true, Verdict::Other));
    }

    #[test]
    fn the_switch_defaults_the_fast_path_off() {
        assert!(!fast_reject(false, Verdict::Policy));
        assert!(!fast_reject(false, Verdict::Builder));
        assert!(!fast_reject(false, Verdict::Other));
    }
}
