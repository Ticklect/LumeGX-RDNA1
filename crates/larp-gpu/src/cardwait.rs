//! Bounded waits for the card: every wait on an event a host fence sets
//! goes through here, in slices, so that a fence that never signals is
//! named, checked against a removed device, and ended cleanly instead of
//! hanging a thread for ever.
//!
//! Before this, only the relay's and one submission path's waits were
//! sliced ([`crate::host`]'s old `wait_card`); a synchronous submission, a
//! level read back, the relay's fetch and the card clock's threads waited
//! `INFINITE`, with no line in the log, no watchdog feeding and no
//! device-removed check. On a removed device a fence may never signal
//! (vkd3d-proton with its fault report or breadcrumbs on leaves fences
//! where they were), so those waits were the hang: nothing said, the
//! title's watchdog the only way out, and no report naming the wait.
//!
//! The policy, in [`Mode::Essential`] (work the frame stands for):
//!
//! - The first slice is [`GRACE_MS`]: past the frame times of a card that
//!   is merely busy, and the point the title's watchdog was already fed
//!   from. A wait that ends inside it costs exactly one
//!   `WaitForSingleObject`, as before.
//! - Past it the wait is said, the watchdog is fed
//!   (`crate::pipeline::card_wait_feeds`), and the wait continues in
//!   [`SLICE_MS`] slices, checking after each whether the device was
//!   removed. A removed device ends the wait at once ([`Outcome::Removed`]
//!   ); the caller turns that into the usual device-removed report rather
//!   than standing in a fence that will never move. One long submission
//!   of 33 s on an 8 GB card at its memory budget is on record, and the
//!   card went on after it, so nothing here gives up at watchdog scale.
//! - The wait is said again at 30 s and each doubling after it.
//! - At [`max_ms`] (180 s by default, `LARP_CARD_WAIT_MAX_S`; 0 = never)
//!   the wait gives up ([`Outcome::GaveUp`]). The caller must not simply
//!   go on as if the card had finished — what it waited for may still be
//!   running, and resetting its allocator or reading its buffer would be
//!   use-after-free on the card — so an essential caller ends the run
//!   with a report naming the wait. That is the bounded form of the old
//!   behaviour, where the feeding stopped at 60 s and the title's
//!   watchdog ended the run about 30 s later with nothing naming the
//!   fence; with no watchdog heartbeat known for the build, or feeding
//!   turned off, the old wait simply never ended. 180 s is over five
//!   times the longest legitimate submission on record; Windows' own GPU
//!   timeout removes a hung device long before it unless that timeout
//!   was raised far or turned off, which is the case this bounds.
//!   Feeding lasts until the cap, so the watchdog does not end the run
//!   first with the worse report; with the cap off (`0`) feeding keeps
//!   its old 60 s bound, so an unbounded wait is still the title's
//!   watchdog's to end, as before.
//!
//! [`Mode::Observer`] is for threads that only measure (the card clock):
//! no feeding, no stall note, said once, and the thread may simply stop
//! measuring when the wait gives up or the device is removed — nothing
//! it holds is needed to go on. [`Mode::Probe`] is for a check with a
//! safe fallback (the half-conversion check at startup, whose `Off`
//! answer is the exact integer sequence): a short cap of its own, no
//! feeding, and the caller falls back — leaking what the card may still
//! be writing rather than freeing it under the card.

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::WaitForSingleObject;

/// The first slice of a wait, and the point from which a wait that has
/// not ended is said and the title's watchdog fed for it.
pub(crate) const GRACE_MS: u64 = 5_000;
/// Slices after [`GRACE_MS`]: how often a removed device is looked for.
const SLICE_MS: u64 = 1_000;
/// The second saying of a wait, doubling after it.
const SECOND_WARN_MS: u64 = 30_000;
/// How long the watchdog is fed for a wait with no cap
/// (`LARP_CARD_WAIT_MAX_S=0`): the bound feeding had before the cap.
const FEED_MOST_MS: u64 = 60_000;
/// The default cap on an essential or observer wait, in seconds
/// (`LARP_CARD_WAIT_MAX_S`).
const MAX_S: u64 = 180;

/// What a wait is for, and so what may happen when it does not end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Work the frame stands for: fed, said, capped at [`max_ms`]; the
    /// caller ends the run on [`Outcome::Removed`] or
    /// [`Outcome::GaveUp`], never goes on as if the card had finished.
    Essential,
    /// A measuring thread: not fed, said once, capped at [`max_ms`]; the
    /// caller stops measuring on any outcome but [`Outcome::Completed`].
    Observer,
    /// A check with a safe fallback: capped at the given milliseconds,
    /// not fed; the caller falls back on any outcome but
    /// [`Outcome::Completed`].
    Probe(u32),
}

/// How a wait ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Outcome {
    /// The event was set on a device that was not reported removed.
    Completed,
    /// The device was removed while waiting: the fence may never move.
    Removed,
    /// The cap ran out with the event still unset.
    GaveUp { elapsed_ms: u64 },
    /// `WaitForSingleObject` itself failed (an invalid handle is a bug
    /// of ours): the wait's result says nothing about the card.
    Failed(u32),
}

/// A D3D12 device removal completes its fences at UINT64_MAX. This is a
/// terminal status, not a very large successful completion.
pub(crate) fn completed_value(raw: u64) -> Option<u64> {
    (raw != u64::MAX).then_some(raw)
}

/// Windows also signals already-armed events on device removal. Distinguish
/// that from success before the caller retires resources or starts a readback.
fn signalled(removed: bool) -> Outcome {
    if removed { Outcome::Removed } else { Outcome::Completed }
}

/// The cap on essential and observer waits, in milliseconds
/// (`LARP_CARD_WAIT_MAX_S`, 180 by default; 0 = never). Read once.
pub(crate) fn max_ms() -> u64 {
    static MAX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| parse_max_s(std::env::var("LARP_CARD_WAIT_MAX_S").ok().as_deref()))
}

/// [`max_ms`]'s parsing: seconds, 0 = never, anything unreadable the
/// default. A cap under the grace is the caller's choice and stands.
fn parse_max_s(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(s) => s.saturating_mul(1_000),
        None => MAX_S * 1_000,
    }
}

/// The cap a mode waits under, in milliseconds (0 = never).
fn cap_ms(mode: Mode) -> u64 {
    match mode {
        Mode::Essential | Mode::Observer => max_ms(),
        Mode::Probe(ms) => u64::from(ms),
    }
}

/// The next slice to wait, in milliseconds, for a wait that has already
/// lasted `elapsed_ms` under `cap_ms` (0 = never): the grace first,
/// then [`SLICE_MS`] at a time, never past the cap. `None`: the cap has
/// run out and the wait gives up.
fn slice_ms(elapsed_ms: u64, cap_ms: u64) -> Option<u32> {
    if cap_ms != 0 && elapsed_ms >= cap_ms {
        return None;
    }
    let slice = if elapsed_ms == 0 { GRACE_MS } else { SLICE_MS };
    let slice = if cap_ms == 0 {
        slice
    } else {
        slice.min(cap_ms - elapsed_ms)
    };
    Some(slice as u32)
}

/// Whether the title's watchdog is fed for a wait that has lasted
/// `elapsed_ms`: from the grace until the cap, or for [`FEED_MOST_MS`]
/// in all where there is no cap.
fn feed_active(elapsed_ms: u64, cap_ms: u64) -> bool {
    elapsed_ms >= GRACE_MS && elapsed_ms < if cap_ms == 0 { FEED_MOST_MS } else { cap_ms }
}

/// The next saying of a wait: `Some(next)` where one is due at
/// `elapsed_ms`, given the threshold `next_warn_ms` it was waiting for.
fn warn_due(elapsed_ms: u64, next_warn_ms: u64) -> Option<u64> {
    (elapsed_ms >= next_warn_ms).then(|| next_warn_ms.saturating_mul(2).max(SECOND_WARN_MS))
}

/// Waits for `event`, which the card sets at a fence value, under
/// `mode`; `what` names the wait in the log. `removed` says whether the
/// host device has been removed, looked at after every slice past the
/// grace. `first_warn` is called once, at the first saying past the
/// grace (a diagnostics build names the unfinished flights there).
///
/// # Safety
///
/// `event` must be a live event handle for the whole wait, set by the
/// fence the caller armed it on before calling.
pub(crate) unsafe fn wait(
    event: HANDLE,
    what: &'static str,
    mode: Mode,
    removed: &dyn Fn() -> bool,
    first_warn: &dyn Fn(),
) -> Outcome {
    let _noted =
        (mode != Mode::Observer).then(|| crate::stall::doing(crate::stall::Doing::CardWait, 0));
    let cap = cap_ms(mode);
    let started = std::time::Instant::now();
    let mut feed = None;
    let mut next_warn = GRACE_MS;
    let mut warned = false;
    loop {
        let elapsed = started.elapsed().as_millis() as u64;
        let Some(slice) = slice_ms(elapsed, cap) else {
            tracing::warn!(
                what,
                elapsed_ms = elapsed,
                "card wait: not ended at its cap; giving up on it"
            );
            return Outcome::GaveUp {
                elapsed_ms: elapsed,
            };
        };
        // SAFETY: the caller's event, live for the wait.
        let result = unsafe { WaitForSingleObject(event, slice) };
        let elapsed = started.elapsed().as_millis() as u64;
        if result == WAIT_OBJECT_0 {
            let outcome = signalled(removed());
            if warned && outcome == Outcome::Completed {
                tracing::warn!(what, elapsed_ms = elapsed, "card wait: ended after all");
            }
            return outcome;
        }
        if result != WAIT_TIMEOUT {
            tracing::warn!(
                what,
                result = result.0,
                elapsed_ms = elapsed,
                "card wait: the wait itself failed"
            );
            return Outcome::Failed(result.0);
        }
        if removed() {
            tracing::warn!(
                what,
                elapsed_ms = elapsed,
                "card wait: the device was removed while it waited"
            );
            return Outcome::Removed;
        }
        if let Some(next) = warn_due(elapsed, next_warn) {
            next_warn = next;
            if !warned {
                warned = true;
                tracing::warn!(
                    what,
                    elapsed_ms = elapsed,
                    cap_ms = cap,
                    "card wait: not ended yet; the card, a fence nothing signals, or a removed device is what it stands in"
                );
                first_warn();
            } else if mode != Mode::Observer {
                tracing::warn!(
                    what,
                    elapsed_ms = elapsed,
                    cap_ms = cap,
                    "card wait: still not ended"
                );
            }
        }
        if mode == Mode::Essential {
            if feed_active(elapsed, cap) {
                if feed.is_none() {
                    feed = crate::pipeline::card_wait_feeds();
                    if feed.is_some() {
                        tracing::warn!(
                            what,
                            "card wait: the title's watchdog is fed while it lasts"
                        );
                    }
                }
            } else if feed.is_some() {
                feed = None;
                tracing::warn!(
                    what,
                    elapsed_ms = elapsed,
                    "card wait: the title's watchdog is no longer fed for it"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_is_not_completion_even_when_windows_signals_the_event() {
        assert_eq!(signalled(false), Outcome::Completed);
        assert_eq!(signalled(true), Outcome::Removed);
        assert_eq!(completed_value(u64::MAX), None);
        assert_eq!(completed_value(0), Some(0));
        assert_eq!(completed_value(u64::MAX - 1), Some(u64::MAX - 1));
    }

    #[test]
    fn a_wait_is_the_grace_then_slices_never_past_its_cap() {
        assert_eq!(slice_ms(0, 180_000), Some(5_000));
        assert_eq!(slice_ms(5_000, 180_000), Some(1_000));
        assert_eq!(slice_ms(179_500, 180_000), Some(500));
        assert_eq!(slice_ms(180_000, 180_000), None);
        // A probe shorter than the grace waits only its own cap.
        assert_eq!(slice_ms(0, 2_000), Some(2_000));
        assert_eq!(slice_ms(2_000, 2_000), None);
        // No cap: slices for ever, which is the caller's explicit choice.
        assert_eq!(slice_ms(0, 0), Some(5_000));
        assert_eq!(slice_ms(999_000, 0), Some(1_000));
    }

    #[test]
    fn feeding_runs_from_the_grace_to_the_cap_or_its_old_bound() {
        assert!(!feed_active(4_999, 180_000));
        assert!(feed_active(5_000, 180_000));
        assert!(feed_active(179_999, 180_000));
        assert!(!feed_active(180_000, 180_000));
        // Uncapped waits keep the old 60 s of feeding, so the title's
        // watchdog still ends one that never comes back.
        assert!(feed_active(59_999, 0));
        assert!(!feed_active(60_000, 0));
    }

    #[test]
    fn a_wait_is_said_at_the_grace_then_at_doublings() {
        assert_eq!(warn_due(4_999, GRACE_MS), None);
        assert_eq!(warn_due(5_000, GRACE_MS), Some(SECOND_WARN_MS));
        assert_eq!(warn_due(29_999, SECOND_WARN_MS), None);
        assert_eq!(warn_due(30_000, SECOND_WARN_MS), Some(60_000));
        assert_eq!(warn_due(120_000, 120_000), Some(240_000));
    }

    #[test]
    fn the_cap_parses_in_seconds_with_zero_for_never() {
        assert_eq!(parse_max_s(None), 180_000);
        assert_eq!(parse_max_s(Some("0")), 0);
        assert_eq!(parse_max_s(Some(" 45 ")), 45_000);
        assert_eq!(parse_max_s(Some("soon")), 180_000);
        assert_eq!(parse_max_s(Some("-1")), 180_000);
    }
}
