//! Opt-in restoration of a texture level the layer itself took off on a
//! full card (`crate::cardmem::second`), once the card has had ample room
//! for a sustained period.
//!
//! This is a pure, once-a-second state machine: the caller supplies the
//! figures and acts on the answer. It never restores the player's own
//! texture-detail choice and never goes above the title's choice: only an
//! auto-dropped level that is actually contributing to the effective drop
//! can be given back, one at a time. Nothing here writes `settings.ini`
//! or any other setting; the caller only lowers its in-memory auto-drop
//! count for this run.
//!
//! Default off. `LARP_TEXTURE_RESTORE=1` opts in for the run; any other
//! value (or none) leaves the previous behaviour untouched: an
//! auto-dropped level stays dropped for the run.
//!
//! A second qualifies only with generous headroom:
//! `used + streamed_estimate + margin <= target`, where `margin` is
//! `max(256 MiB, budget / 16)` and `target` is `budget - margin` (the
//! same target `crate::cardmem::Figures::target` aims under, so the
//! margin is held twice over). `streamed_estimate` is the caller's
//! estimate of what a restored level will stream back in; the caller
//! passes the streamed textures' currently taken heap bytes, i.e. room
//! for another streamed set of the present size. Sixty consecutive
//! qualifying seconds restore one level; any non-qualifying second
//! resets the count (the hysteresis against the full-card drop, which
//! needs the use past the budget or stalls near it). After a restore a
//! 120-second settle runs during which no qualifying seconds count, so
//! levels come back at most one per settle plus a fresh sustain. If the
//! layer has to drop a level again within 300 seconds of a restore, the
//! card has shown the room was not real: restoration locks out for the
//! rest of the run.

/// Consecutive qualifying seconds before one level is restored.
pub(crate) const SUSTAIN_SECONDS: u32 = 60;
/// Seconds after a restore during which no qualifying seconds count.
pub(crate) const SETTLE_SECONDS: u32 = 120;
/// A re-drop this many seconds or fewer after a restore locks out
/// restoration for the run.
pub(crate) const LOCKOUT_WINDOW_SECONDS: u32 = 300;
/// The least margin held past the estimate, as in `cardmem`.
const MARGIN_LEAST: u64 = 256 << 20;

/// Whether `LARP_TEXTURE_RESTORE` opts in: exactly `1` (trimmed).
/// Default off; `0`, `auto`, anything else, and unset all stay off.
fn enabled_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether restoration is opted in for this run, read once and disclosed
/// in the log when on.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled_from(std::env::var("LARP_TEXTURE_RESTORE").ok().as_deref());
        if on {
            tracing::info!(
                "card memory: texture-level restoration is on (LARP_TEXTURE_RESTORE=1): a level the layer took off on a \
                 full card may be given back after {SUSTAIN_SECONDS} s of ample room, one at a time, never above the \
                 title's choice and never the player's own texture detail; settings are not changed"
            );
        }
        on
    })
}

/// The margin held past the estimate for `budget`.
pub(crate) fn margin(budget: u64) -> u64 {
    (budget / 16).max(MARGIN_LEAST)
}

/// What the layer aims to stay under for `budget`: the budget less its
/// [`margin`], as `crate::cardmem::Figures::target`.
pub(crate) fn target(budget: u64) -> u64 {
    budget.saturating_sub(margin(budget))
}

/// Whether one second qualifies for restoration (module comment). A
/// budget of 0 is no reading and never qualifies; a sum past 64 bits
/// does not qualify either.
pub(crate) fn qualifies(used: u64, streamed_estimate: u64, budget: u64) -> bool {
    budget != 0
        && used
            .checked_add(streamed_estimate)
            .and_then(|u| u.checked_add(margin(budget)))
            .is_some_and(|u| u <= target(budget))
}

/// One second's figures for [`Restore::step`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Second {
    /// The opt-in (`LARP_TEXTURE_RESTORE=1`).
    pub(crate) enabled: bool,
    /// The card's own memory in use, and the layer's budget for it.
    pub(crate) used: u64,
    pub(crate) budget: u64,
    /// Estimated bytes a restored level streams back in.
    pub(crate) streamed_estimate: u64,
    /// Levels the player asked off, levels the layer took off by itself,
    /// and the effective drop (the capped sum): restoration needs an
    /// auto-dropped level that is actually contributing, so the
    /// effective drop stays at or above the player's choice and the
    /// result never goes above the title's choice (drop 0).
    pub(crate) player_drop: u32,
    pub(crate) auto_drop: u32,
    pub(crate) effective_drop: u32,
    /// The layer dropped a level this second (the full-card watch).
    pub(crate) dropped: bool,
}

/// What a second of the state machine asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    Nothing,
    /// Give one auto-dropped level back.
    Restore,
    /// A re-drop within the lockout window: restoration is off for the
    /// run from here; said once, by this act.
    Lockout,
}

/// The restoration state, a step a second ([`Restore::step`]).
#[derive(Debug, Default)]
pub(crate) struct Restore {
    /// Consecutive qualifying seconds counted towards the next restore.
    qualifying: u32,
    /// Seconds of settle left after a restore.
    settle: u32,
    /// Seconds since the last restore, while a re-drop would still lock
    /// out; `None` before any restore and once the window has passed.
    since_restore: Option<u32>,
    /// Locked out for the run after a re-drop within the window.
    locked_out: bool,
}

impl Restore {
    pub(crate) const fn new() -> Restore {
        Restore {
            qualifying: 0,
            settle: 0,
            since_restore: None,
            locked_out: false,
        }
    }

    /// A second with figures `s`. Timers advance every second; the
    /// qualifying count resets on any second that does not qualify,
    /// while opted out, while locked out, while nothing restorable is
    /// dropped, and during the settle after a restore.
    pub(crate) fn step(&mut self, s: Second) -> Act {
        // A re-drop soon after a restore locks restoration out for the
        // run, whatever else this second holds; a second a level was
        // dropped in never counts as qualifying.
        let lockout = s.dropped
            && self
                .since_restore
                .is_some_and(|elapsed_before_this_second| elapsed_before_this_second < LOCKOUT_WINDOW_SECONDS)
            && !self.locked_out;
        if lockout {
            self.locked_out = true;
        }
        if let Some(t) = self.since_restore {
            let t = t.saturating_add(1);
            self.since_restore = (t <= LOCKOUT_WINDOW_SECONDS).then_some(t);
        }
        let settling = self.settle > 0;
        if settling {
            self.settle -= 1;
        }
        if lockout {
            self.qualifying = 0;
            return Act::Lockout;
        }
        if s.dropped || settling {
            self.qualifying = 0;
            return Act::Nothing;
        }
        let restorable = s.auto_drop > 0 && s.effective_drop > s.player_drop;
        if !s.enabled
            || self.locked_out
            || !restorable
            || !qualifies(s.used, s.streamed_estimate, s.budget)
        {
            self.qualifying = 0;
            return Act::Nothing;
        }
        self.qualifying += 1;
        if self.qualifying < SUSTAIN_SECONDS {
            return Act::Nothing;
        }
        self.qualifying = 0;
        self.settle = SETTLE_SECONDS;
        self.since_restore = Some(0);
        Act::Restore
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    /// An 8 GiB-class budget: margin and target are budget/16 apart.
    const BUDGET: u64 = 8 << 30;

    /// A qualifying second with one auto-dropped level in effect:
    /// used + estimate + margin sits well under the target.
    fn roomy() -> Second {
        Second {
            enabled: true,
            used: 4 << 30,
            budget: BUDGET,
            streamed_estimate: 512 * MIB,
            player_drop: 0,
            auto_drop: 1,
            effective_drop: 1,
            dropped: false,
        }
    }

    fn run(r: &mut Restore, seconds: u32, s: Second) -> Vec<(u32, Act)> {
        (1..=seconds)
            .map(|n| (n, r.step(s)))
            .filter(|(_, a)| *a != Act::Nothing)
            .collect()
    }

    #[test]
    fn opt_in_is_exactly_one_and_off_by_default() {
        assert!(!enabled_from(None));
        assert!(!enabled_from(Some("")));
        assert!(!enabled_from(Some("0")));
        assert!(!enabled_from(Some("auto")));
        assert!(!enabled_from(Some("true")));
        assert!(enabled_from(Some("1")));
        assert!(enabled_from(Some(" 1 ")));
        // Opted out, ample room for any length restores nothing.
        let mut r = Restore::default();
        assert_eq!(
            run(
                &mut r,
                600,
                Second {
                    enabled: false,
                    ..roomy()
                }
            ),
            []
        );
    }

    #[test]
    fn sixty_consecutive_qualifying_seconds_restore_one_level() {
        let mut r = Restore::default();
        assert_eq!(run(&mut r, 59, roomy()), []);
        assert_eq!(r.step(roomy()), Act::Restore);
    }

    #[test]
    fn a_non_qualifying_second_resets_the_sustain() {
        let mut r = Restore::default();
        assert_eq!(run(&mut r, 59, roomy()), []);
        // One crowded second: the count starts over.
        let crowded = Second {
            used: BUDGET,
            ..roomy()
        };
        assert_eq!(r.step(crowded), Act::Nothing);
        assert_eq!(run(&mut r, 59, roomy()), []);
        assert_eq!(r.step(roomy()), Act::Restore);
    }

    #[test]
    fn the_budget_boundary_qualifies_and_a_byte_past_it_does_not() {
        // used + estimate + margin == target exactly: qualifies.
        let estimate = 512 * MIB;
        let used = target(BUDGET) - margin(BUDGET) - estimate;
        assert!(qualifies(used, estimate, BUDGET));
        assert!(!qualifies(used + 1, estimate, BUDGET));
        assert!(!qualifies(used, estimate + 1, BUDGET));
        // A small budget holds the 256 MiB least margin, not budget/16.
        let small = 2 << 30;
        assert_eq!(margin(small), 256 * MIB);
        assert_eq!(target(small), small - 256 * MIB);
        let used = target(small) - margin(small) - estimate;
        assert!(qualifies(used, estimate, small));
        assert!(!qualifies(used + 1, estimate, small));
        // A sum past 64 bits never qualifies.
        assert!(!qualifies(u64::MAX, 1, BUDGET));
    }

    #[test]
    fn a_zero_budget_is_no_reading_and_never_restores() {
        assert!(!qualifies(0, 0, 0));
        let mut r = Restore::default();
        assert_eq!(
            run(
                &mut r,
                600,
                Second {
                    used: 0,
                    budget: 0,
                    streamed_estimate: 0,
                    ..roomy()
                }
            ),
            []
        );
        // A real reading afterwards is watched as before.
        assert_eq!(run(&mut r, 60, roomy()), [(60, Act::Restore)]);
    }

    #[test]
    fn one_level_per_settle_then_a_fresh_sustain() {
        let mut r = Restore::default();
        let two = Second {
            auto_drop: 2,
            effective_drop: 2,
            ..roomy()
        };
        assert_eq!(run(&mut r, 60, two), [(60, Act::Restore)]);
        // The settle counts no qualifying seconds, however roomy.
        assert_eq!(run(&mut r, SETTLE_SECONDS, two), []);
        // Then a fresh sustain for the next level.
        assert_eq!(run(&mut r, 59, two), []);
        assert_eq!(r.step(two), Act::Restore);
    }

    #[test]
    fn a_redrop_within_the_window_locks_out_for_the_run() {
        let mut r = Restore::default();
        assert_eq!(run(&mut r, 60, roomy()), [(60, Act::Restore)]);
        // Re-dropped 300 s after the restore (settle included; the
        // restored level is back, so nothing is auto-dropped meanwhile):
        // lockout, said once.
        let none = Second {
            auto_drop: 0,
            effective_drop: 0,
            ..roomy()
        };
        assert_eq!(run(&mut r, 299, none), []);
        let redrop = Second {
            dropped: true,
            auto_drop: 2,
            effective_drop: 2,
            ..roomy()
        };
        assert_eq!(r.step(redrop), Act::Lockout);
        assert_eq!(r.step(redrop), Act::Nothing);
        // Ample room afterwards restores nothing, ever, this run.
        assert_eq!(
            run(
                &mut r,
                600,
                Second {
                    auto_drop: 2,
                    effective_drop: 2,
                    ..roomy()
                }
            ),
            []
        );
    }

    #[test]
    fn a_redrop_after_the_window_does_not_lock_out() {
        let mut r = Restore::default();
        assert_eq!(run(&mut r, 60, roomy()), [(60, Act::Restore)]);
        // 300 s pass, then a drop during the 301st second:
        // outside the window, so no lockout.
        let none = Second {
            auto_drop: 0,
            effective_drop: 0,
            ..roomy()
        };
        assert_eq!(run(&mut r, 300, none), []);
        assert_eq!(
            r.step(Second {
                dropped: true,
                ..roomy()
            }),
            Act::Nothing
        );
        assert_eq!(run(&mut r, 59, roomy()), []);
        assert_eq!(r.step(roomy()), Act::Restore);
    }

    #[test]
    fn never_above_the_title_and_never_the_players_choice() {
        // Nothing auto-dropped: nothing to give back, however roomy.
        let mut r = Restore::default();
        assert_eq!(
            run(
                &mut r,
                600,
                Second {
                    auto_drop: 0,
                    effective_drop: 0,
                    ..roomy()
                }
            ),
            []
        );
        // The player's own drop alone is never restored.
        assert_eq!(
            run(
                &mut r,
                600,
                Second {
                    player_drop: 1,
                    auto_drop: 0,
                    effective_drop: 1,
                    ..roomy()
                }
            ),
            []
        );
        // An auto level hidden under the effective cap (player 2 + auto 1,
        // effective 2) is not contributing: restoring it would change
        // nothing now and silently spend it, so it is left alone.
        assert_eq!(
            run(
                &mut r,
                600,
                Second {
                    player_drop: 2,
                    auto_drop: 1,
                    effective_drop: 2,
                    ..roomy()
                }
            ),
            []
        );
        // Player 1 + auto 1: the auto level may come back, landing on
        // the player's choice, still below the title's.
        assert_eq!(
            run(
                &mut r,
                60,
                Second {
                    player_drop: 1,
                    auto_drop: 1,
                    effective_drop: 2,
                    ..roomy()
                }
            ),
            [(60, Act::Restore)]
        );
    }
}
