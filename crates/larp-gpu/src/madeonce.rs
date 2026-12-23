//! Values made once for the whole run whose failure is not kept: a buffer
//! refused in one bad moment is asked for again when the rule of refused
//! memory lets it (`crate::shortmem`, "When to ask again"). Kept as a
//! failure, all the work that needs it was dropped until the game was
//! started again.

use std::sync::{Mutex, OnceLock};

use crate::shortmem::{Of, for_want_of_memory, granted, may_ask, refused};

/// What stands in the way of a value.
pub(crate) enum Not {
    /// The host's error: asked for again if for want of memory.
    Refused(windows::core::Error),
    /// Not wanted, or no host to ask.
    Off,
}

impl From<windows::core::Error> for Not {
    fn from(e: windows::core::Error) -> Not {
        Not::Refused(e)
    }
}

#[derive(Default)]
struct Gate {
    off: bool,
    refusals: u64,
}

/// A value made at its first use, by one thread. Read with no lock once
/// made. The making must not ask for the same value.
pub(crate) struct MadeOnce<T> {
    made: OnceLock<T>,
    gate: Mutex<Gate>,
}

impl<T> MadeOnce<T> {
    pub(crate) const fn new() -> MadeOnce<T> {
        MadeOnce { made: OnceLock::new(), gate: Mutex::new(Gate { off: false, refusals: 0 }) }
    }

    /// The value, `size` bytes of `of`'s memory, made by `make` if it may be
    /// asked for now. None: this use goes without, a later one asks again.
    pub(crate) fn get_or_try(
        &self,
        what: &'static str,
        of: Of,
        size: u64,
        make: impl FnOnce() -> Result<T, Not>,
    ) -> Option<&T> {
        self.get_by(what, || may_ask(of, size), |e| match e {
            Some(e) => refused(of, size, e),
            None => granted(of, size),
        }, make)
    }

    /// [`MadeOnce::get_or_try`] with the rule given: whether to ask, and what
    /// came of it.
    fn get_by(
        &self,
        what: &'static str,
        may: impl FnOnce() -> bool,
        came: impl FnOnce(Option<&windows::core::Error>),
        make: impl FnOnce() -> Result<T, Not>,
    ) -> Option<&T> {
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.made.get().is_some() || gate.off || !may() {
            return self.made.get();
        }
        match make() {
            Ok(value) => {
                came(None);
                if gate.refusals > 0 {
                    tracing::info!(what, refusals = gate.refusals, "made after being refused");
                }
                Some(self.made.get_or_init(|| value))
            }
            Err(Not::Refused(e)) => {
                came(Some(&e));
                gate.off = !for_want_of_memory(&e);
                gate.refusals += 1;
                if gate.off || gate.refusals == 1 {
                    tracing::warn!(what, error = %e, again = !gate.off, "refused: what needs it is dropped");
                }
                None
            }
            Err(Not::Off) => {
                gate.off = true;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};

    fn ask(cell: &MadeOnce<u32>, may: bool, got: Result<u32, Not>) -> (Option<u32>, bool) {
        let mut asked = false;
        let v = cell
            .get_by("test", || may, |_| {}, || {
                asked = true;
                got
            })
            .copied();
        (v, asked)
    }

    #[test]
    fn refused_memory_is_asked_for_again_when_the_rule_lets_it() {
        let cell = MadeOnce::new();
        let no = || Err(Not::Refused(E_OUTOFMEMORY.into()));
        assert_eq!(ask(&cell, true, no()), (None, true));
        assert_eq!(ask(&cell, false, Ok(1)), (None, false), "held back");
        assert_eq!(ask(&cell, true, no()), (None, true));
        assert_eq!(ask(&cell, true, Ok(2)), (Some(2), true));
        assert_eq!(ask(&cell, true, Ok(3)), (Some(2), false), "made once");
    }

    #[test]
    fn other_failures_and_off_stay() {
        let cell = MadeOnce::new();
        assert_eq!(ask(&cell, true, Err(Not::Refused(E_INVALIDARG.into()))), (None, true));
        assert_eq!(ask(&cell, true, Ok(1)), (None, false));
        let off = MadeOnce::new();
        assert_eq!(ask(&off, true, Err(Not::Off)), (None, true));
        assert_eq!(ask(&off, true, Ok(1)), (None, false));
    }

    #[test]
    fn many_threads_make_one() {
        let (cell, made) = (MadeOnce::new(), std::sync::atomic::AtomicU32::new(0));
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let v = cell.get_by("test", || true, |_| {}, || {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        Ok(made.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    });
                    assert_eq!(v, Some(&0));
                });
            }
        });
    }
}
