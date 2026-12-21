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
//! With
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

/// After each update (`apps/larp` `hooks::local_shadows_task`): the slots.
/// Keeps the hold's holders (lights in live slots).
pub fn after_update(slots: &[Slot]) {
    if hold().is_none() {
        return;
    }
    let now = keys(slots, true);
    let t = Instant::now();
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let held = held.get_or_insert_with(HashMap::new);
    held.retain(|k, _| now.binary_search(k).is_ok());
    for &k in &now {
        held.entry(k).or_insert(t);
    }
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

}
