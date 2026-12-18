//! Diagnostics: the title's choice of which local lights get a shadow slot,
//! logged with the frame-rate line under `LARP_CARD_TIMES`.
//!
//! Each frame the title's shadow manager scores the lights in view that want
//! a shadow, sorts them and gives the first ones one of its 20 slots, at
//! most a cap of lights (16, 12 at the lowest local shadow quality) less a
//! few it keeps back. A light past the cap has no shadow map that frame: one
//! just past it fades out, one further down loses it at once. A light it
//! had last frame scores 15 % more, so the choice holds a little. After each
//! update (`apps/larp` `hooks::local_shadows`) the slots' lights and the
//! lights that wanted one are given to [`note`]: a light that gains or loses
//! a slot that draws a map (a live slot, [`Slot::live`]) is a handover. A
//! light the update turned off (state 2, past its shadow distance) still
//! takes a slot, but the light pass finds no map in it (it may use the
//! light's cached map), so such slots are counted apart.
//!
//! With `LARP_SHADOW_CHURN_TRACE` the light score is watched too: an update
//! with more than 3 handovers starts a window of 5 updates whose changed
//! lights are logged with their score inputs ([`after_update`]). With
//! `LARP_SHADOW_HOLD=<ms>` (1000 when unset, 0 none) a light that got a slot ranks above the others
//! for that long while it stays in view ([`held_score`]).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Whether the choice is watched (`LARP_CARD_TIMES` set and not 0).
pub fn on() -> bool {
    crate::cardzones::times()
}

/// The cap the layer sets instead of the title's (`LARP_LOCAL_SHADOW_CAP`, 1 to
/// 20), if any. The slots are 20 and their maps are made for 20 lights, so a
/// cap up to 20 needs no memory.
pub fn cap() -> Option<u8> {
    static CAP: std::sync::OnceLock<Option<u8>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let value = std::env::var("LARP_LOCAL_SHADOW_CAP").ok()?;
        match value.trim().parse::<u8>() {
            Ok(n @ 1..=20) => Some(n),
            _ => {
                tracing::warn!("LARP_LOCAL_SHADOW_CAP={value}: not 1 to 20, the title's cap stays");
                None
            }
        }
    })
}

/// Whether the lights that change slots are logged (`LARP_SHADOW_CHURN_TRACE`
/// set and not 0, with `LARP_CARD_TIMES`).
pub fn churn_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    on() && *ON.get_or_init(|| std::env::var("LARP_SHADOW_CHURN_TRACE").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// The hold when `LARP_SHADOW_HOLD` is unset, in milliseconds.
const DEFAULT_HOLD: &str = "1000";

/// The hold in milliseconds (`LARP_SHADOW_HOLD`, 1 to 60000; 1000 when unset, 0 none): a
/// light that got a slot is ranked above the lights without one for that
/// long while it stays in view.
pub fn hold() -> Option<u32> {
    static HOLD: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *HOLD.get_or_init(|| {
        let value = std::env::var("LARP_SHADOW_HOLD").unwrap_or_else(|_| DEFAULT_HOLD.to_owned());
        match value.trim().parse::<u32>() {
            Ok(0) => None,
            Ok(n @ 1..=60_000) => Some(n),
            _ => {
                tracing::warn!("LARP_SHADOW_HOLD={value}: not 0 to 60000 ms, no hold");
                None
            }
        }
    })
}

/// Added to a held light's score. The score is at most 10000 before the
/// title's flag factors, so a held light ranks above every other one but
/// the few the title marks for a much larger factor.
const HOLD_BOOST: f32 = 20_000.0;

/// A slot after the update: its light's key (0 when free), its tier and its
/// flags (+0x240).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Slot {
    pub key: u64,
    pub tier: u8,
    pub flags: u32,
}

impl Slot {
    /// Whether the light pass takes its map (title+0x51CD4C0): in use, not
    /// 0x400, and drawn (0x4) or both 0x40 and 0x2. A light turned off
    /// (state 2) loses 0x4 in the update and keeps its slot without a map.
    pub fn live(&self) -> bool {
        self.key != 0 && self.flags & 1 != 0 && self.flags & 0x400 == 0 && (self.flags & 4 != 0 || self.flags & 0x42 == 0x42)
    }
}

/// The sorted keys of the slots that are in use, or of those that are live.
fn keys(slots: &[Slot], live: bool) -> Vec<u64> {
    let mut k: Vec<u64> = slots.iter().filter(|s| s.key != 0 && (!live || s.live())).map(|s| s.key).collect();
    k.sort_unstable();
    k.dedup();
    k
}

/// One light as the update scored it (the trace).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scored {
    /// Its key (the scene light's +0x340).
    pub key: u64,
    /// The score the update used (with the hold's boost) and the title's.
    pub score: f32,
    pub raw: f32,
    /// Distance from the camera, screen cover (before the 1/4 power).
    pub distance: f32,
    pub cover: f32,
    /// In view; in the camera's room; in last update's list and not off.
    pub in_view: bool,
    pub room: bool,
    pub last: bool,
    /// Rank among the lights in view (1 first), 0 when not in view.
    pub rank: u16,
    /// Its cached map's index (+0x354), -1 for none.
    pub cache: i32,
}

/// The lights scored in the update running now.
static SCORED: Mutex<Vec<Scored>> = Mutex::new(Vec::new());

/// A light scored by the update (`apps/larp` `hooks::local_shadow_score`).
pub fn scored(light: Scored) {
    SCORED.lock().unwrap_or_else(|e| e.into_inner()).push(light);
}

/// The slot holders and since when they hold one (the hold).
static HELD: Mutex<Option<HashMap<u64, Instant>>> = Mutex::new(None);
/// Since the last line: scores the hold raised.
static BOOSTED: AtomicU64 = AtomicU64::new(0);

/// The score the update is to use for a light: the title's, or with the
/// hold on, the title's raised by [`HOLD_BOOST`] for a light in view that
/// got its slot less than the hold ago.
pub fn held_score(key: u64, in_view: bool, raw: f32) -> f32 {
    let Some(ms) = hold() else { return raw };
    if key == 0 || !in_view || !(raw > 0.0) {
        return raw;
    }
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    match held.as_ref().and_then(|h| h.get(&key)) {
        Some(since) if since.elapsed() < Duration::from_millis(u64::from(ms)) => {
            BOOSTED.fetch_add(1, Relaxed);
            raw + HOLD_BOOST
        }
        _ => raw,
    }
}

/// The trace's state between updates.
struct Trace {
    /// Slot holders after the last update (sorted), and its lights.
    slots: Vec<u64>,
    scored: Vec<Scored>,
    /// Updates left to log, and the earliest start of the next window.
    left: u8,
    next: Option<Instant>,
}

static TRACE: Mutex<Trace> = Mutex::new(Trace { slots: Vec::new(), scored: Vec::new(), left: 0, next: None });

/// Updates logged per window: the one with the handovers and the next 4.
const WINDOW: u8 = 5;
/// Windows start at most this often.
const WINDOW_EVERY: Duration = Duration::from_secs(2);
/// Lights listed on a line.
const LISTED: usize = 8;

/// Ranks the lights in view by score, highest first (ties by key, as the
/// title sorts).
fn rank(lights: &mut [Scored]) {
    let mut order: Vec<usize> = (0..lights.len()).filter(|&i| lights[i].in_view).collect();
    order.sort_by(|&a, &b| {
        lights[b].score.partial_cmp(&lights[a].score).unwrap_or(std::cmp::Ordering::Equal).then(lights[a].key.cmp(&lights[b].key))
    });
    for (r, &i) in order.iter().enumerate() {
        lights[i].rank = (r + 1).min(usize::from(u16::MAX)) as u16;
    }
}

/// After each update (`apps/larp` `hooks::local_shadows_task`): the slots,
/// the states of the lights in the update's list, and the camera-cut byte.
/// Keeps the hold's holders (lights in live slots) and writes the trace's
/// lines (lights that gain or lose a live slot).
pub fn after_update(slots: &[Slot], states: &[(u64, u32)], cut: bool) {
    let mut lights = std::mem::take(&mut *SCORED.lock().unwrap_or_else(|e| e.into_inner()));
    let now = keys(slots, true);
    if hold().is_some() {
        let t = Instant::now();
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        let held = held.get_or_insert_with(HashMap::new);
        held.retain(|k, _| now.binary_search(k).is_ok());
        for &k in &now {
            held.entry(k).or_insert(t);
        }
    }
    if !churn_trace() {
        return;
    }
    rank(&mut lights);
    let mut trace = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    let gained: Vec<u64> = now.iter().copied().filter(|k| trace.slots.binary_search(k).is_err()).collect();
    let lost: Vec<u64> = trace.slots.iter().copied().filter(|k| now.binary_search(k).is_err()).collect();
    let t = Instant::now();
    if trace.left == 0 && gained.len() + lost.len() > 3 && trace.next.is_none_or(|n| t >= n) {
        trace.left = WINDOW;
        trace.next = Some(t + WINDOW_EVERY);
    }
    if trace.left > 0 {
        let line = churn_line(WINDOW - trace.left + 1, &gained, &lost, &lights, &trace.scored, slots, states, cut);
        tracing::info!("{line}");
        trace.left -= 1;
    }
    trace.slots = now;
    trace.scored = lights;
}

/// One update's trace line: the lights that gained (+) or lost (-) a slot,
/// at most [`LISTED`], with what the update scored for them (a lost light
/// not scored is out of the update's lights: no longer wanting a shadow;
/// its last score follows).
#[allow(clippy::too_many_arguments)]
fn churn_line(
    nth: u8,
    gained: &[u64],
    lost: &[u64],
    lights: &[Scored],
    before: &[Scored],
    slots: &[Slot],
    states: &[(u64, u32)],
    cut: bool,
) -> String {
    use std::fmt::Write;
    let in_view = lights.iter().filter(|l| l.in_view).count();
    let used = slots.iter().filter(|s| s.key != 0).count();
    let live = slots.iter().filter(|s| s.live()).count();
    let mut line = format!(
        "local shadow churn (LARP_SHADOW_CHURN_TRACE) update {nth} of {WINDOW}: camera cut {}, in view {in_view}, slots {used} \
         ({live} live), live slots {} gained, {} lost:",
        u8::from(cut),
        gained.len(),
        lost.len(),
    );
    let changed = gained.iter().map(|&k| ('+', k)).chain(lost.iter().map(|&k| ('-', k))).take(LISTED);
    for (sign, key) in changed {
        let _ = write!(line, " [{sign}{key:#x}");
        match lights.iter().find(|l| l.key == key) {
            Some(l) => {
                let _ = write!(
                    line,
                    " score {:.4}{} d {:.1} cover {:.4} view {} room {} last {} rank {} cache {}",
                    l.raw,
                    if l.score != l.raw { " held" } else { "" },
                    l.distance,
                    l.cover,
                    u8::from(l.in_view),
                    u8::from(l.room),
                    u8::from(l.last),
                    l.rank,
                    l.cache,
                );
            }
            None => line.push_str(" not scored"),
        }
        match slots.iter().find(|s| s.key == key) {
            Some(s) => {
                let _ = write!(line, " slot {} tier {}", if s.live() { "live" } else { "idle" }, s.tier);
            }
            None => line.push_str(" slot -"),
        }
        match states.iter().find(|s| s.0 == key) {
            Some(s) => {
                let _ = write!(line, " state {}", s.1);
            }
            None => line.push_str(" state -"),
        }
        if let Some(b) = before.iter().find(|l| l.key == key) {
            let _ = write!(line, " (before: score {:.4} rank {})", b.raw, b.rank);
        }
        line.push(']');
    }
    line
}

/// Since the last line: updates, lights that gained a live slot, lights
/// that lost one, live slots summed, lights wanting a shadow summed, those
/// of them without a live slot summed, those fading summed, handovers of
/// any slot, slots in use summed, wanting lights turned off summed.
static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
/// Since the last line: the most slots in use in one update, and the cap
/// seen then.
static MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The keys of the lights that held a slot after the last update.
static LAST: Mutex<(Vec<u64>, Vec<u64>)> = Mutex::new((Vec::new(), Vec::new()));

/// One update's result: the slots, the lights in view that wanted a shadow
/// (key, state: 0 on, 1 fading in, 2 off, 3 fading out), and the cap.
pub fn note(slots: &[Slot], wanting: impl Iterator<Item = (u64, u32)>, cap: u8) {
    let now = keys(slots, true);
    let any = keys(slots, false);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let changed = |now: &[u64], last: &[u64]| {
        let gained = now.iter().filter(|k| last.binary_search(k).is_err()).count() as u64;
        (gained, last.iter().filter(|k| now.binary_search(k).is_err()).count() as u64)
    };
    let (gained, lost) = changed(&now, &last.0);
    let (any_gained, any_lost) = changed(&any, &last.1);
    let (mut wanted, mut without, mut fading, mut off) = (0u64, 0u64, 0u64, 0u64);
    for (key, state) in wanting {
        wanted += 1;
        without += u64::from(now.binary_search(&key).is_err());
        fading += u64::from(state == 1 || state == 3);
        off += u64::from(state == 2);
    }
    let c = &COUNTS;
    for (i, n) in [1, gained, lost, now.len() as u64, wanted, without, fading, any_gained + any_lost, any.len() as u64, off]
        .into_iter()
        .enumerate()
    {
        c[i].fetch_add(n, Relaxed);
    }
    if MOST[0].fetch_max(now.len() as u64, Relaxed) <= now.len() as u64 {
        MOST[1].store(u64::from(cap), Relaxed);
    }
    *last = (now, any);
}

/// The frame-rate line's part: handovers a second and per update, slots in
/// use, lights in view wanting a shadow and those without a slot (empty
/// without `LARP_CARD_TIMES` or before the first update).
pub(crate) fn line(seconds: f64) -> String {
    if !on() {
        return String::new();
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let [most, cap] = MOST.each_ref().map(|m| m.swap(0, Relaxed));
    if c[0] == 0 {
        return String::new();
    }
    let per = |n: u64| n as f64 / c[0] as f64;
    format!(
        "; local shadow slots (LARP_CARD_TIMES) over {} updates: handovers of slots with a map {:.1} a second ({} gained, \
         {} lost), of any slot {:.1} a second; slots with a map {:.1} (at most {most}, cap {cap}), any slot {:.1}; lights in view \
         wanting a shadow {:.1}, of them without a slot with a map {:.1}, fading {:.1}, off {:.1}",
        c[0],
        (c[1] + c[2]) as f64 / seconds.max(1e-3),
        c[1],
        c[2],
        c[7] as f64 / seconds.max(1e-3),
        per(c[3]),
        per(c[8]),
        per(c[4]),
        per(c[5]),
        per(c[6]),
        per(c[9]),
    ) + &held_part(c[0])
}

/// The hold's part of the line: scores it raised per update.
fn held_part(updates: u64) -> String {
    let boosted = BOOSTED.swap(0, Relaxed);
    match hold() {
        Some(ms) => format!(
            "; held (LARP_SHADOW_HOLD={ms}): {:.1} lights raised a update",
            boosted as f64 / updates.max(1) as f64
        ),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handovers_are_the_lights_that_gain_or_lose_a_slot_with_a_map() {
        let _ = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
        *LAST.lock().unwrap() = (Vec::new(), Vec::new());
        let on = |key| Slot { key, tier: 1, flags: 5 };
        // Turned off: in use, no 0x4.
        let idle = |key| Slot { key, tier: 1, flags: 1 };
        note(&[on(1), on(2), Slot::default(), idle(3)], [(1, 0), (2, 0), (3, 2), (4, 1)].into_iter(), 16);
        note(&[on(2), on(3), on(5), idle(1)], [(2, 0), (3, 0), (5, 0), (1, 2)].into_iter(), 16);
        let c = COUNTS.each_ref().map(|c| c.load(Relaxed));
        // Updates 2; live gained 1, 2 then 3, 5; lost 1; live 2 + 3; wanting 4 + 4;
        // without a live slot 3, 4 then 1; fading 1; any slot: gained 3 then 1 (5), lost
        // none; in use 3 + 4; off 1 + 1.
        assert_eq!(c, [2, 4, 1, 5, 8, 3, 1, 4, 7, 2]);
    }

    #[test]
    fn a_slot_has_a_map_when_drawn_or_both_0x40_and_0x2() {
        let s = |flags| Slot { key: 9, tier: 1, flags }.live();
        assert!(s(0x5) && s(0x43) && !s(0x1) && !s(0x3) && !s(0x405) && !s(0x4));
        assert!(!Slot { key: 0, tier: 1, flags: 5 }.live());
    }

    fn light(key: u64, score: f32, in_view: bool) -> Scored {
        Scored { key, score, raw: score, distance: 10.0, cover: 0.01, in_view, ..Scored::default() }
    }

    #[test]
    fn lights_in_view_rank_by_score_then_key() {
        let mut l = [light(5, 1.0, true), light(3, 2.0, true), light(4, 9.0, false), light(2, 1.0, true)];
        rank(&mut l);
        assert_eq!(l.map(|l| l.rank), [3, 1, 0, 2]);
    }

    #[test]
    fn a_line_lists_gained_and_lost_lights_with_their_inputs() {
        let mut now = [light(1, 3.0, true), light(2, 1.0, true)];
        rank(&mut now);
        let before = [Scored { rank: 1, ..light(7, 4.0, true) }];
        let slots = [Slot { key: 1, tier: 2, flags: 5 }, Slot::default(), Slot { key: 3, tier: 1, flags: 1 }];
        let line = churn_line(1, &[1], &[7], &now, &before, &slots, &[(1, 0), (7, 2)], true);
        assert!(line.contains("camera cut 1, in view 2, slots 2 (1 live), live slots 1 gained, 1 lost:"), "{line}");
        assert!(
            line.contains("[+0x1 score 3.0000 d 10.0 cover 0.0100 view 1 room 0 last 0 rank 1 cache 0 slot live tier 2 state 0]"),
            "{line}"
        );
        assert!(line.contains("[-0x7 not scored slot - state 2 (before: score 4.0000 rank 1)]"), "{line}");
    }

    #[test]
    fn a_line_lists_at_most_eight_lights() {
        let gained: Vec<u64> = (1..=12).collect();
        let line = churn_line(2, &gained, &[], &[], &[], &[], &[], false);
        assert_eq!(line.matches('[').count(), LISTED);
    }
}
