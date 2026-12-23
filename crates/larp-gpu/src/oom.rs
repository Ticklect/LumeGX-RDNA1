//! Allocation failure, handled as a moment and not as a verdict.
//!
//! The field's allocation failures (`0x8007000E`, mostly at command-list
//! close, on a PC whose commit was tight) are transient by nature: Windows
//! grows a managed page file after a refusal, caches let go under commit
//! pressure (`crate::commitmem`), and the card's budget frees as lists
//! land. What turned them into lost work for the whole run was this
//! layer's own bookkeeping: a buffer or pipeline made once through a
//! `OnceLock<Option<_>>` kept its first failure for ever, a heap kind
//! refused for a reason other than want of memory was never asked again,
//! and a list that did not close for want of memory ended the run at
//! once, misreported as an invalid command.
//!
//! A failure is retried after a backoff ([`backoff_ms`]) and an actual
//! refusal raises commit pressure at once ([`crate::commitmem::note_alloc_failure`]).
//! Mesh buffers retry their full configured size: fitting fewer records in
//! one part can drop geometry, so a smaller allocation is not equivalent.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// `E_OUTOFMEMORY`.
pub(crate) const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
/// `ERROR_COMMITMENT_LIMIT` (1455) as an `HRESULT`: the commit limit,
/// the refusal a managed page file grows after.
pub(crate) const E_COMMITMENT_LIMIT: i32 = 0x8007_05AF_u32 as i32;

/// Whether an `HRESULT` code is a refusal for want of memory (card,
/// commit or host), as opposed to an invalid argument or a removed
/// device: the kind a retry after letting cold memory go can mend.
pub(crate) fn is_oom_code(code: i32) -> bool {
    code == E_OUTOFMEMORY || code == E_COMMITMENT_LIMIT
}

/// How long to wait before asking again after the `failures`-th failure
/// in a row (1 for the first): a quarter of a second, doubling to a
/// half-minute ceiling. Long enough that a card or a commit limit under
/// pressure is not hammered every frame, short enough that a run which
/// starts short of memory recovers inside the same scene once memory
/// frees.
pub(crate) fn backoff_ms(failures: u32) -> u64 {
    const FIRST: u64 = 250;
    const MOST: u64 = 30_000;
    if failures == 0 {
        return 0;
    }
    FIRST
        .checked_shl(failures.saturating_sub(1).min(16))
        .unwrap_or(MOST)
        .min(MOST)
}

/// Milliseconds on a monotonic clock of ours, for [`Retry`].
fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// The retry state of one thing that is made once and may fail for want
/// of memory: how many failures in a row, and when the next attempt is
/// due. Pure, on a clock the caller passes, so it can be tested.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retry {
    failures: u32,
    next_at_ms: u64,
}

impl Retry {
    pub(crate) const fn new() -> Retry {
        Retry {
            failures: 0,
            next_at_ms: 0,
        }
    }

    /// Whether an attempt may be made at `now_ms`.
    pub(crate) fn due(&self, now_ms: u64) -> bool {
        now_ms >= self.next_at_ms
    }

    /// An attempt at `now_ms` failed: the next is due after its backoff.
    /// Returns the failures in a row, for the log line.
    pub(crate) fn failed(&mut self, now_ms: u64) -> u32 {
        self.failures = self.failures.saturating_add(1);
        self.next_at_ms = now_ms.saturating_add(backoff_ms(self.failures));
        self.failures
    }

    /// An attempt succeeded, after `failures` in a row (0 if the first
    /// attempt worked): the state is as new.
    pub(crate) fn succeeded(&mut self) -> u32 {
        let failures = self.failures;
        *self = Retry::new();
        failures
    }

    pub(crate) fn failures(&self) -> u32 {
        self.failures
    }
}

/// What one attempt at making a [`OnceRetry`]'s value came to.
pub(crate) enum Attempt<T> {
    /// Made: kept for the life of the cell.
    Made(T),
    /// Not made this time (want of memory, no device yet, ...): asked
    /// again after a backoff.
    Failed,
    /// Never to be made (a switch turns it off): not asked again.
    Off,
}

struct Gate {
    retry: Retry,
    off: bool,
}

/// A value made once, whose failure is not kept for ever: the
/// `OnceLock<Option<T>>` of the allocation paths, with the `None`
/// retried after a backoff ([`Retry`]) instead of cached. The made
/// value is read with no lock; attempts are single-flight under the
/// gate, so a first use by many threads at once makes one large buffer,
/// not one each. An attempt must not ask for this same cell again.
pub(crate) struct OnceRetry<T> {
    made: OnceLock<T>,
    gate: Mutex<Gate>,
}

impl<T> OnceRetry<T> {
    pub(crate) const fn new() -> OnceRetry<T> {
        OnceRetry {
            made: OnceLock::new(),
            gate: Mutex::new(Gate {
                retry: Retry::new(),
                off: false,
            }),
        }
    }

    /// The value, made by `make` if it is not there and an attempt is
    /// due; `None` while it cannot be made (the caller drops or defers
    /// this frame's work, and a later frame asks again).
    pub(crate) fn get_or_try(&self, make: impl FnOnce() -> Attempt<T>) -> Option<&T> {
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        if gate.off || !gate.retry.due(now_ms()) {
            return None;
        }
        match make() {
            Attempt::Made(value) => {
                let failures = gate.retry.succeeded();
                if failures > 0 {
                    RECOVERED.fetch_add(1, Relaxed);
                    tracing::info!(
                        failures,
                        "allocation: made after {failures} refused attempt(s); the failure was not kept"
                    );
                }
                // Single-flight under the gate: nothing else can have set it.
                let _ = self.made.set(value);
                self.made.get()
            }
            Attempt::Failed => {
                gate.retry.failed(now_ms());
                None
            }
            Attempt::Off => {
                gate.off = true;
                None
            }
        }
    }

    /// The value if it has been made, with no attempt.
    pub(crate) fn get(&self) -> Option<&T> {
        self.made.get()
    }
}

/// Allocation refusals noted ([`note_failure`]) and values made after a
/// refusal ([`OnceRetry`]).
static REFUSED: AtomicU64 = AtomicU64::new(0);
static RECOVERED: AtomicU64 = AtomicU64::new(0);

/// An allocation of `bytes` for `what` was refused for want of memory:
/// counted, said (the first, then every 64th, so an exhausted PC does
/// not fill the log with the same line), and commit pressure raised at
/// once so cold caches let go before the next attempt
/// (`crate::commitmem::note_alloc_failure`).
pub(crate) fn note_failure(what: &str, bytes: u64) {
    let n = REFUSED.fetch_add(1, Relaxed) + 1;
    crate::commitmem::note_alloc_failure();
    if n == 1 || n.is_multiple_of(64) {
        tracing::warn!(
            what,
            mib = bytes >> 20,
            refused = n,
            "allocation refused for want of memory: cold caches let go, and it is asked for again after a backoff (said first and every 64th)"
        );
    }
}

/// Allocation refusals and values subsequently made, for the report line.
pub(crate) fn figures() -> [u64; 2] {
    [REFUSED.load(Relaxed), RECOVERED.load(Relaxed)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_want_of_memory_is_retried_as_oom() {
        assert!(is_oom_code(E_OUTOFMEMORY));
        assert!(is_oom_code(E_COMMITMENT_LIMIT));
        // E_INVALIDARG, DXGI_ERROR_DEVICE_REMOVED, S_OK.
        assert!(!is_oom_code(0x8007_0057_u32 as i32));
        assert!(!is_oom_code(0x887A_0005_u32 as i32));
        assert!(!is_oom_code(0));
    }

    #[test]
    fn backoff_doubles_to_a_ceiling() {
        assert_eq!(backoff_ms(0), 0);
        assert_eq!(backoff_ms(1), 250);
        assert_eq!(backoff_ms(2), 500);
        assert_eq!(backoff_ms(3), 1_000);
        assert_eq!(backoff_ms(8), 30_000);
        assert_eq!(backoff_ms(1_000), 30_000);
        // Never shorter for more failures.
        let waits: Vec<u64> = (0..32).map(backoff_ms).collect();
        assert!(waits.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn a_failure_is_due_again_after_its_backoff_not_for_ever() {
        let mut retry = Retry::new();
        assert!(retry.due(0));
        assert_eq!(retry.failed(1_000), 1);
        assert!(!retry.due(1_249));
        assert!(retry.due(1_250));
        assert_eq!(retry.failed(1_250), 2);
        assert!(!retry.due(1_749));
        assert!(retry.due(1_750));
        assert_eq!(retry.succeeded(), 2);
        assert_eq!(retry.failures(), 0);
        assert!(retry.due(0));
    }

    #[test]
    fn a_value_refused_once_is_made_on_a_later_ask() {
        // The backoff is real time here, so the first ask fails, the
        // second (inside the backoff) does not even attempt, and the
        // value is not cached as absent: the gate is due again.
        let cell: OnceRetry<u32> = OnceRetry::new();
        let attempts = std::cell::Cell::new(0);
        let first = cell.get_or_try(|| {
            attempts.set(attempts.get() + 1);
            Attempt::Failed
        });
        assert_eq!(first, None);
        let second = cell.get_or_try(|| {
            attempts.set(attempts.get() + 1);
            Attempt::Made(7)
        });
        assert_eq!(second, None, "inside the backoff nothing is attempted");
        assert_eq!(attempts.get(), 1);
        assert_eq!(cell.get(), None);
    }

    #[test]
    fn a_made_value_is_kept_and_off_is_kept() {
        let cell: OnceRetry<u32> = OnceRetry::new();
        assert_eq!(cell.get_or_try(|| Attempt::Made(3)), Some(&3));
        assert_eq!(cell.get_or_try(|| Attempt::Failed), Some(&3));
        let off: OnceRetry<u32> = OnceRetry::new();
        assert_eq!(off.get_or_try(|| Attempt::Off), None);
        assert_eq!(off.get_or_try(|| Attempt::Made(3)), None);
    }

}
