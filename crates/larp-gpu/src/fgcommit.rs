//! Frame generation stays off while Windows has next to no commit left.
//!
//! What generates frames makes its heaps, textures and pipelines at the first
//! frame it is given, and AMD's runtime does not look at all of what it asked
//! for: with the commit gone a descriptor heap is refused, it reads through the
//! null it got, and the game ends in its library. So under [`Limits::least`]
//! bytes of commit left the generator goes off, which gives back what it holds,
//! and it comes on again with twice that left for [`BACK_AFTER_MS`]: more than
//! it takes itself, so that making it again does not end it again. Looked at
//! once a present of the title's while frames are asked for, one call.
//!
//! `LARP_FG_LEAST_COMMIT` (MB, 1024; 0: never off for it). Not under Wine, whose
//! commit figures are not Windows'.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// How long there must be enough again before it comes back.
const BACK_AFTER_MS: u64 = 10_000;

const DEFAULT_MB: u64 = crate::commitmem::CRITICAL_UNDER >> 20;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Limits {
    least: u64,
    enough: u64,
}

impl Limits {
    /// By the variable's text; `None`: never off for it.
    fn of(text: Option<&str>) -> Option<Limits> {
        let mb = text.and_then(|t| t.trim().parse().ok()).unwrap_or(DEFAULT_MB);
        (mb != 0).then_some(Limits { least: mb << 20, enough: mb << 21 })
    }
}

#[derive(Default)]
struct Watch {
    short: bool,
    /// Since when there is enough again.
    enough_since: Option<u64>,
}

impl Watch {
    /// Whether it is short with `left` bytes left at `now` ms (0: not known, as it was).
    fn step(&mut self, limits: Limits, left: u64, now: u64) -> bool {
        if left == 0 {
            return self.short;
        }
        if left < limits.least {
            (self.short, self.enough_since) = (true, None);
        } else if self.short && left >= limits.enough {
            let since = *self.enough_since.get_or_insert(now);
            if now.saturating_sub(since) >= BACK_AFTER_MS {
                (self.short, self.enough_since) = (false, None);
            }
        } else {
            self.enough_since = None;
        }
        self.short
    }
}

/// The last answer, for the settings menu.
static SHORT: AtomicBool = AtomicBool::new(false);

/// Whether it is off for want of commit, as last looked at.
pub(crate) fn off() -> bool {
    SHORT.load(Relaxed)
}

fn limits() -> Option<Limits> {
    static LIMITS: OnceLock<Option<Limits>> = OnceLock::new();
    *LIMITS.get_or_init(|| {
        if crate::host::on_wine() {
            return None;
        }
        Limits::of(std::env::var("LARP_FG_LEAST_COMMIT").ok().as_deref())
    })
}

/// Looks, at a present of the title's: whether no frames are to be generated.
/// A change is said.
pub(crate) fn short() -> bool {
    static WATCH: Mutex<Watch> = Mutex::new(Watch { short: false, enough_since: None });
    let Some(limits) = limits() else { return false };
    let left = crate::commitmem::left();
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let was = watch.short;
    let short = watch.step(limits, left, crate::host::now_ms());
    if short != was {
        SHORT.store(short, Relaxed);
        if short {
            tracing::warn!(
                "frame generation: off, Windows has {} MB of memory left to give out (RAM and page file; under {} MB); back once \
                 {} MB are left for {} s (LARP_FG_LEAST_COMMIT)",
                left >> 20,
                limits.least >> 20,
                limits.enough >> 20,
                BACK_AFTER_MS / 1000
            );
        } else {
            tracing::info!("frame generation: may run again, {} MB of memory left to give out", left >> 20);
        }
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn off_under_the_least_and_back_only_after_a_while_with_twice_that() {
        let l = Limits::of(None).unwrap();
        assert_eq!(l, Limits { least: 1024 * MB, enough: 2048 * MB });
        let mut w = Watch::default();
        assert!(!w.step(l, 1024 * MB, 0), "just enough");
        assert!(w.step(l, 1023 * MB, 1));
        // What it gave back when it went off does not bring it on again.
        assert!(w.step(l, 1700 * MB, 20_000));
        assert!(w.step(l, 2048 * MB, 30_000));
        assert!(w.step(l, 0, 35_000), "a failed reading changes nothing");
        assert!(w.step(l, 2047 * MB, 39_000), "the wait starts again");
        assert!(w.step(l, 3000 * MB, 40_000));
        assert!(w.step(l, 3000 * MB, 49_999));
        assert!(!w.step(l, 3000 * MB, 50_000));
        assert!(!w.step(l, 1100 * MB, 50_001));
    }

    #[test]
    fn the_variable_moves_the_limit_or_ends_it() {
        assert_eq!(Limits::of(Some(" 0 ")), None);
        assert_eq!(Limits::of(Some("512")), Some(Limits { least: 512 * MB, enough: 1024 * MB }));
        assert_eq!(Limits::of(Some("x")), Limits::of(None));
    }
}
