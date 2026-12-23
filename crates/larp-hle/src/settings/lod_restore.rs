//! Opt-in LOD restoration (`LARP_LOD_RESTORE=auto`, default off).
//!
//! Field logs (anonymised census): `lod_scale <= 0.5` in 11/22 started
//! runs and `draw_scale` 60% modal — quality cuts that stay cut even in
//! scenes with headroom. When the player opts in, this governor walks the
//! effective world LOD scale back up from the cut they chose (the floor:
//! explicit `lod_scale`, else the `draw_scale`-derived value) toward the
//! title's own value (the cap, 1.0 in the logs) — never above the title,
//! never below the floor, so it can only restore picture, not spend past
//! the title's intent or undercut the player's choice.
//!
//! Budget/CPU-aware with hysteresis: a step up needs sustained headroom
//! on both axes (card room under target, frame interval at the cap) for
//! [`UP_DWELL_S`]; a step down needs sustained pressure for
//! [`DOWN_DWELL_S`] (a full/paging card steps down at once). Unknown card
//! figures fail closed for steps up. Every arm and step is said in the
//! log; `settings.ini` is never rewritten. Grass/cull keep the chosen
//! `draw_scale` — this restores the `lod_scale` component only, through
//! the existing LOD hold (`super::lod_scale_once`).

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// One restoration step of `lod_scale` (0.5 -> 0.625 -> ... -> 1.0).
const STEP: f64 = 0.125;
/// Card room under target (bytes) a step up requires: enough that the
/// extra streamed detail a wider LOD pulls in does not page an 8 GB card.
const UP_ROOM: u64 = 512 << 20;
/// Card room below which pressure counts toward a step down. The gap to
/// [`UP_ROOM`] is the budget hysteresis band.
const DOWN_ROOM: u64 = 192 << 20;
/// Seconds of continuous headroom before a step up.
const UP_DWELL_S: f64 = 10.0;
/// Seconds of continuous pressure before a step down (full card: at once).
const DOWN_DWELL_S: f64 = 3.0;
/// Seconds after a step up before the next (streaming settle).
const UP_COOLDOWN_S: f64 = 15.0;
/// Seconds after a step down before the next.
const DOWN_COOLDOWN_S: f64 = 5.0;
/// Frame-interval EMA within this factor of the cap counts as headroom;
/// past [`DOWN_FRAME_FACTOR`] counts as pressure. The band between is
/// neither: the CPU hysteresis.
const UP_FRAME_FACTOR: f64 = 1.05;
const DOWN_FRAME_FACTOR: f64 = 1.25;
/// Intervals past this are loads/hitches, not frame cost: ignored.
const HITCH_MS: f64 = 250.0;

/// `LARP_LOD_RESTORE` as written: `Some(true)` opted in, `Some(false)`
/// explicitly off, `None` unset or not a value it takes.
fn parse_env(text: Option<&str>) -> Option<bool> {
    match text.map(str::trim) {
        None | Some("") => None,
        Some(t)
            if t.eq_ignore_ascii_case("auto")
                || t.eq_ignore_ascii_case("on")
                || t.eq_ignore_ascii_case("true")
                || t.eq_ignore_ascii_case("yes")
                || t == "1" =>
        {
            Some(true)
        }
        Some(t)
            if t.eq_ignore_ascii_case("off")
                || t.eq_ignore_ascii_case("false")
                || t.eq_ignore_ascii_case("no")
                || t == "0" =>
        {
            Some(false)
        }
        Some(_) => None,
    }
}

/// Whether the player opted in. Default off: restoration is opt-in first.
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_LOD_RESTORE").ok();
        match parse_env(raw.as_deref()) {
            Some(on) => on,
            None => {
                if let Some(t) = raw.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                    tracing::warn!(
                        "settings: LARP_LOD_RESTORE={t} is not a value it takes (auto/off), not used"
                    );
                }
                false
            }
        }
    })
}

/// Why a step was taken, for the log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Headroom,
    Pressure,
    FullCard,
}

impl Reason {
    pub(super) fn text(self) -> &'static str {
        match self {
            Reason::Headroom => "sustained headroom",
            Reason::Pressure => "sustained pressure",
            Reason::FullCard => "card full/paging",
        }
    }
}

/// One governed change of the effective `lod_scale`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Step {
    pub from: f64,
    pub to: f64,
    pub reason: Reason,
}

/// The pure governor: floor/cap/target in, samples in, steps out.
/// Times are seconds on any monotonic clock the caller keeps.
#[derive(Debug, Clone)]
pub(super) struct Governor {
    floor: f64,
    cap: f64,
    target_ms: f64,
    current: f64,
    ema_ms: Option<f64>,
    good_since: Option<f64>,
    bad_since: Option<f64>,
    last_step_at: Option<f64>,
    last_was_up: bool,
}

impl Governor {
    /// `None` where there is nothing to restore (floor at/above cap, or
    /// a value that is not a usable scale).
    pub(super) fn new(floor: f64, cap: f64, target_ms: f64) -> Option<Self> {
        if !floor.is_finite() || !cap.is_finite() || floor <= 0.0 || cap <= floor {
            return None;
        }
        Some(Self {
            floor,
            cap,
            target_ms: if target_ms.is_finite() && target_ms > 0.0 {
                target_ms
            } else {
                1000.0 / 30.0
            },
            current: floor,
            ema_ms: None,
            good_since: None,
            bad_since: None,
            last_step_at: None,
            last_was_up: false,
        })
    }

    pub(super) fn current(&self) -> f64 {
        self.current
    }

    pub(super) fn floor(&self) -> f64 {
        self.floor
    }

    pub(super) fn cap(&self) -> f64 {
        self.cap
    }

    fn same(&self, floor: f64, cap: f64, target_ms: f64) -> bool {
        (self.floor - floor).abs() < 1e-9
            && (self.cap - cap).abs() < 1e-9
            && (self.target_ms - target_ms).abs() < 1e-6
    }

    fn cooldown_done(&self, now: f64) -> bool {
        match self.last_step_at {
            None => true,
            Some(at) => {
                now - at
                    >= if self.last_was_up {
                        UP_COOLDOWN_S
                    } else {
                        DOWN_COOLDOWN_S
                    }
            }
        }
    }

    fn step(&mut self, now: f64, to: f64, reason: Reason) -> Step {
        let from = self.current;
        self.current = to.clamp(self.floor, self.cap);
        self.last_step_at = Some(now);
        self.last_was_up = self.current > from;
        self.good_since = None;
        self.bad_since = None;
        Step {
            from,
            to: self.current,
            reason,
        }
    }

    /// One frame's sample: interval since the last ask (`None` first
    /// frame), card room under target (`None`: no figures), full card.
    pub(super) fn sample(
        &mut self,
        now: f64,
        dt_ms: Option<f64>,
        room: Option<u64>,
        full: bool,
    ) -> Option<Step> {
        if let Some(dt) = dt_ms.filter(|d| *d > 0.0 && *d <= HITCH_MS) {
            self.ema_ms = Some(match self.ema_ms {
                None => dt,
                Some(ema) => ema * 0.95 + dt * 0.05,
            });
        } else {
            // A loading gap (or absent sample) is not evidence of ten
            // seconds of sustained headroom. Require a fresh dwell.
            self.good_since = None;
            self.bad_since = None;
            self.ema_ms = None;
        }
        // A paging card gives detail back at once, dwell or not; the
        // floor still bounds it (never under the player's own cut).
        // Undo a just-raised level as soon as the device pages; keep the
        // normal down cooldown between subsequent pressure reductions.
        if full && self.current > self.floor && (self.last_was_up || self.cooldown_done(now)) {
            return Some(self.step(now, self.current - STEP, Reason::FullCard));
        }
        let frame_ok = self
            .ema_ms
            .is_some_and(|e| e <= self.target_ms * UP_FRAME_FACTOR);
        let frame_bad = self
            .ema_ms
            .is_some_and(|e| e > self.target_ms * DOWN_FRAME_FACTOR);
        let room_ok = room.is_some_and(|r| r >= UP_ROOM);
        let room_bad = room.is_some_and(|r| r < DOWN_ROOM);
        if frame_ok && room_ok && !full && self.current < self.cap {
            let since = *self.good_since.get_or_insert(now);
            self.bad_since = None;
            if now - since >= UP_DWELL_S && self.cooldown_done(now) {
                return Some(self.step(now, self.current + STEP, Reason::Headroom));
            }
        } else if (frame_bad || room_bad) && self.current > self.floor {
            let since = *self.bad_since.get_or_insert(now);
            self.good_since = None;
            if now - since >= DOWN_DWELL_S && self.cooldown_done(now) {
                return Some(self.step(now, self.current - STEP, Reason::Pressure));
            }
        } else {
            // Hysteresis band or unknown budget: neither clock runs.
            self.good_since = None;
            self.bad_since = None;
        }
        None
    }
}

struct Live {
    governor: Governor,
    start: Instant,
    last_ask: Option<Instant>,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// The arm was said for this floor/cap, so re-applies do not repeat it.
static SAID: Mutex<Option<(u64, u64)>> = Mutex::new(None);

fn live() -> std::sync::MutexGuard<'static, Option<Live>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Arm (or re-arm on a changed floor/cap/target) at a settings apply.
/// Returns the effective `lod_scale` to hold, or `None` when opted out
/// or nothing to restore. Disclosure is printed here, once per arm.
pub(super) fn arm(floor: f64, cap: f64, target_ms: f64) -> Option<f64> {
    if !enabled() {
        return None;
    }
    let mut guard = live();
    if let Some(l) = guard.as_ref()
        && l.governor.same(floor, cap, target_ms)
    {
        return Some(l.governor.current());
    }
    let Some(governor) = Governor::new(floor, cap, target_ms) else {
        *guard = None;
        let key = (floor.to_bits(), cap.to_bits());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said != Some(key) {
            *said = Some(key);
            println!(
                "settings       lod_restore auto (LARP_LOD_RESTORE): lod_scale {floor} is not below \
                 the title's {cap}, nothing to restore"
            );
        }
        return None;
    };
    println!(
        "settings       lod_restore auto (LARP_LOD_RESTORE): lod_scale held at the chosen {floor}, \
         restored toward the title's {cap} in {STEP} steps only with sustained headroom \
         (card room >= {} MiB and frame interval at the {:.1} ms cap for {UP_DWELL_S:.0} s; \
         given back under pressure); settings.ini unchanged, LARP_LOD_RESTORE=off stops it",
        UP_ROOM >> 20,
        governor.target_ms
    );
    let current = governor.current();
    *guard = Some(Live {
        governor,
        start: Instant::now(),
        last_ask: None,
    });
    Some(current)
}

/// One frame (the settings manager condition's ask): sample headroom and
/// return the new effective `lod_scale` when a step was taken.
pub(super) fn tick() -> Option<f64> {
    if !enabled() {
        return None;
    }
    let mut guard = live();
    let l = guard.as_mut()?;
    let now_instant = Instant::now();
    let dt_ms = l
        .last_ask
        .map(|at| now_instant.duration_since(at).as_secs_f64() * 1000.0);
    l.last_ask = Some(now_instant);
    let now = now_instant.duration_since(l.start).as_secs_f64();
    let (room, full) = larp_gpu::cardmem::headroom();
    let ema = l.governor.ema_ms;
    let step = l.governor.sample(now, dt_ms, room, full)?;
    println!(
        "settings       lod_restore: lod_scale {} -> {} ({}, card room {}, frame interval {}); \
         floor {}, title's {}; settings.ini unchanged",
        step.from,
        step.to,
        step.reason.text(),
        room.map_or_else(|| "unknown".to_owned(), |r| format!("{} MiB", r >> 20)),
        ema.map_or_else(|| "unknown".to_owned(), |e| format!("{e:.1} ms")),
        l.governor.floor(),
        l.governor.cap(),
    );
    Some(step.to)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOMY: Option<u64> = Some(1024 << 20);
    const TIGHT: Option<u64> = Some(64 << 20);

    fn gov() -> Governor {
        Governor::new(0.5, 1.0, 1000.0 / 30.0).expect("a cut to restore")
    }

    /// Feed 30 fps samples from `from` to `to` seconds; collect steps.
    fn run(
        g: &mut Governor,
        from: f64,
        to: f64,
        dt: f64,
        room: Option<u64>,
        full: bool,
    ) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut t = from;
        while t <= to {
            if let Some(s) = g.sample(t, Some(dt), room, full) {
                steps.push(s);
            }
            t += 1.0 / 30.0;
        }
        steps
    }

    #[test]
    fn env_is_opt_in_first() {
        assert_eq!(parse_env(None), None);
        assert_eq!(parse_env(Some("auto")), Some(true));
        assert_eq!(parse_env(Some("1")), Some(true));
        assert_eq!(parse_env(Some("off")), Some(false));
        assert_eq!(parse_env(Some("0")), Some(false));
        assert_eq!(parse_env(Some("sometimes")), None);
    }

    #[test]
    fn nothing_to_restore_at_or_above_the_title() {
        assert!(Governor::new(1.0, 1.0, 33.3).is_none());
        assert!(Governor::new(1.5, 1.0, 33.3).is_none());
        assert!(Governor::new(0.0, 1.0, 33.3).is_none());
        assert!(Governor::new(f64::NAN, 1.0, 33.3).is_none());
    }

    #[test]
    fn restores_to_the_title_and_never_past_it() {
        let mut g = gov();
        let steps = run(&mut g, 0.0, 400.0, 33.3, ROOMY, false);
        assert_eq!(g.current(), 1.0);
        assert!(
            steps
                .iter()
                .all(|s| s.to <= 1.0 && s.reason == Reason::Headroom)
        );
        // 0.5 -> 1.0 in 0.125 steps, dwell+cooldown spaced, not a jump.
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].from, 0.5);
    }

    #[test]
    fn no_headroom_no_restore() {
        // ~20 fps (the logs' median): frame pressure blocks every step.
        let mut g = gov();
        assert!(run(&mut g, 0.0, 120.0, 50.0, ROOMY, false).is_empty());
        assert_eq!(g.current(), 0.5);
        // Tight card room blocks it too, and unknown figures fail closed.
        let mut g = gov();
        assert!(run(&mut g, 0.0, 120.0, 33.3, TIGHT, false).is_empty());
        let mut g = gov();
        assert!(run(&mut g, 0.0, 120.0, 33.3, None, false).is_empty());
    }

    #[test]
    fn hysteresis_band_holds_and_pressure_gives_back_to_the_floor() {
        let mut g = gov();
        run(&mut g, 0.0, 60.0, 33.3, ROOMY, false);
        let raised = g.current();
        assert!(raised > 0.5);
        // In the band (room between DOWN_ROOM and UP_ROOM): no flap.
        assert!(run(&mut g, 60.0, 180.0, 33.3, Some(320 << 20), false).is_empty());
        assert_eq!(g.current(), raised);
        // Sustained pressure walks back down, never under the floor.
        run(&mut g, 180.0, 400.0, 50.0, ROOMY, false);
        assert_eq!(g.current(), 0.5);
    }

    #[test]
    fn full_card_steps_down_at_once_but_not_below_the_floor() {
        let mut g = gov();
        run(&mut g, 0.0, 60.0, 33.3, ROOMY, false);
        assert!(g.current() > 0.5);
        let s = g
            .sample(61.0, Some(33.3), TIGHT, true)
            .expect("immediate step down");
        assert_eq!(s.reason, Reason::FullCard);
        run(&mut g, 61.0, 200.0, 33.3, TIGHT, true);
        assert_eq!(g.current(), 0.5);
    }

    #[test]
    fn a_loading_gap_does_not_count_towards_headroom() {
        let mut g = gov();
        assert!(run(&mut g, 0.0, 4.0, 33.3, ROOMY, false).is_empty());
        assert_eq!(g.sample(20.0, Some(16_000.0), ROOMY, false), None);
        assert!(run(&mut g, 20.1, 29.5, 33.3, ROOMY, false).is_empty());
        assert_eq!(g.current(), g.floor());
        assert_eq!(run(&mut g, 30.2, 30.9, 33.3, ROOMY, false).len(), 1);
    }

    #[test]
    fn brief_headroom_does_not_step() {
        let mut g = gov();
        // Headroom for less than the dwell, repeatedly: no step.
        for burst in 0..6 {
            let t = burst as f64 * 20.0;
            assert!(run(&mut g, t, t + UP_DWELL_S - 1.0, 33.3, ROOMY, false).is_empty());
            run(&mut g, t + UP_DWELL_S, t + 19.0, 50.0, ROOMY, false);
        }
        assert_eq!(g.current(), 0.5);
    }
}
