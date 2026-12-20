//! The title's auto exposure on a host without ray tracing: how far it may
//! open.
//!
//! `PS_CalculateExposure` works the frame's exposure out from the scene's
//! measured luminance (two curves of it, blended), clamps it between two
//! bounds (log2, `LIMITS` of its constants: the two first floats), adapts
//! from the frame before and writes it (2^E, E, the target, ...) for the
//! passes after it. On a host without ray queries the light the title's
//! global illumination would bounce into a room is missing, the room
//! measures darker than on the console, and the exposure opens further: a
//! room in daylight blew out white (play43-play45, RX 5700 XT), and two EV
//! less (F10, Exposure -2) put it right, while the street outside, which
//! the sun lights itself, needed nothing.
//!
//! So at each bind of that program the upper bound in its constants, in title
//! memory, can be lowered (`LARP_EXPOSURE_DROP`, EV; the block lies in the fed
//! heap, so the written float is sent up again, `crate::heapfeed::layer_wrote`):
//! the title's own shader
//! then clamps to it, and what it derives from the exposure (the tone curve
//! it blends by it, the adaptation from the frame before) follows. A scene
//! whose exposure stays under the lowered bound (daylight outside) is not
//! touched. `LARP_EXPOSURE_SWEEP=1` steps the drop through [`SWEEP`] every
//! few seconds, shown in the window's title, for finding one by eye; the
//! title's bounds are said every few seconds while either is set.
//!
//! The bound is not one number: 3 EV in the rooms and street of play64, 6 EV
//! in the user's house (1.0.3), where a view with no light in it opened the
//! exposure all the way over the haze alone and the picture went blue. So on
//! a host without ray queries the upper bound is also held to a ceiling
//! (`LARP_EXPOSURE_CEILING`, EV; [`DEFAULT_CEILING`]; `off`: none), whatever
//! the title's own is.

use std::sync::Mutex;
use std::sync::OnceLock;

/// `PS_CalculateExposure_396dfccc`.
pub(crate) const CALCULATE: &str = "00fae01469d3945d";

/// The entry of its view table that holds its constants (the program reads
/// the constants view's slot at byte 160 of the table's list).
pub(crate) const ENTRY: u64 = 5;

/// Byte offsets in the constants: the exposure's two bounds (log2) and
/// two more floats; the two curves' factors; their blend.
const LIMITS: u64 = 1056;
const CURVES: u64 = 864;
const BLEND: u64 = 896;
/// The fewest bytes a constants view of the program holds.
const LEAST: u32 = 1072;

/// The ceiling of the upper bound on a host without ray queries, in EV.
const DEFAULT_CEILING: f32 = 3.0;

/// The daylight preset couples the exposure cap and the fill. Keep manual
/// exposure and ambient settings, including sweeps, independent of it.
pub(crate) fn daylight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_AMBIENT_DAYLIGHT").is_ok_and(|v| v.trim() == "1")
            && !larp_shader::emit::host_ray_queries()
            && !said()
            && std::env::var_os("LARP_EXPOSURE_CEILING").is_none()
            && crate::ambient::uses_default_fill()
    })
}

/// Two coefficients of the adaptation curve in the block logged as `fixed`.
const ADAPTATION: u64 = 1012;
pub(crate) const DAYLIGHT_CAP: f32 = -8.0;

/// A heuristic for the daylight profile measured in the starting house.
/// Its upper bound was 3.0 to 3.36, but the upper bound alone also occurs
/// outdoors. Fade out as the exposure curve or either bound changes.
fn daylight_cap(lower: f32, title: f32, curve: [f32; 2]) -> Option<f32> {
    if ![lower, title, curve[0], curve[1]].iter().all(|v| v.is_finite()) {
        return None;
    }
    let distance = ((title - 3.0).abs() / 0.4)
        .max((lower + 12.9).abs() / 0.2)
        .max((curve[0] - 8.0).abs() / 0.35)
        .max((curve[1] + 4.0).abs() / 0.35);
    if distance >= 3.0 {
        return None;
    }
    let t = ((distance - 1.0) * 0.5).max(0.0);
    let fade = t * t * (3.0 - 2.0 * t);
    Some(DAYLIGHT_CAP + (DEFAULT_CEILING - DAYLIGHT_CAP) * fade)
}

/// The ceiling the upper bound is held to (`LARP_EXPOSURE_CEILING`: EV, or
/// `off`; unset, [`DEFAULT_CEILING`] on a host without ray queries).
fn ceiling() -> Option<f32> {
    static CEILING: OnceLock<Option<f32>> = OnceLock::new();
    *CEILING.get_or_init(|| match std::env::var("LARP_EXPOSURE_CEILING") {
        Ok(v) if v.trim().eq_ignore_ascii_case("off") => None,
        Ok(v) => v.trim().parse::<f32>().ok().filter(|c| c.is_finite()),
        Err(_) => (!larp_shader::emit::host_ray_queries()).then_some(DEFAULT_CEILING),
    })
}

/// The drops a sweep steps through, in EV.
const SWEEP: [f32; 6] = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
const SWEEP_SECONDS: u64 = 4;
/// How often the bounds are said.
const SAY_SECONDS: u64 = 5;

fn sweeping() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_EXPOSURE_SWEEP").is_ok_and(|v| v.trim() == "1"))
}

/// The drop asked for (`LARP_EXPOSURE_DROP`, EV; 0 unless set).
fn asked() -> f32 {
    static ASKED: OnceLock<f32> = OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var("LARP_EXPOSURE_DROP")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|d| d.is_finite() && *d >= 0.0)
            .unwrap_or(0.0)
    })
}

/// The upper bound of the exposure (log2) the title's program last ran with,
/// as bits: the title's, or the lowered one written in its place. 3.0 until
/// one is read (the bound of play64's rooms and street).
static UPPER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x4040_0000);

/// The most the title's exposure opens now (log2), for the ambient fill's
/// floor (`crate::ambient`).
pub(crate) fn upper() -> f32 {
    f32::from_bits(UPPER.load(std::sync::atomic::Ordering::Relaxed))
}

/// Whether the bounds are lowered or said at all.
fn on() -> bool {
    said() || ceiling().is_some()
}

/// Whether the bounds are said every few seconds: while a drop is tried.
fn said() -> bool {
    sweeping() || asked() > 0.0
}

/// The drop now: the sweep's step, or the one asked for.
fn drop_now() -> f32 {
    if sweeping() {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        let step = START.get_or_init(std::time::Instant::now).elapsed().as_secs() / SWEEP_SECONDS;
        return SWEEP[(step as usize) % SWEEP.len()];
    }
    asked()
}

/// For the window's title: the drop while sweeping.
pub(crate) fn title() -> String {
    if sweeping() { format!(" | exposição -{}", drop_now()) } else { String::new() }
}

/// Per constants' address: the upper bound the title wrote there and the
/// one written in its place (bits), so that a block the title does not
/// write anew every frame is not lowered again from the lowered bound.
#[derive(Default)]
struct Kept {
    bounds: std::collections::HashMap<u64, (u32, u32)>,
    said: Option<std::time::Instant>,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

/// What [`bound`] works out of the two bounds it reads.
#[derive(Debug, PartialEq)]
struct Lowered {
    /// Which of the two is the upper one, the lower one, the upper one now.
    upper: usize,
    lower: f32,
    now: f32,
    /// The upper bound the title wrote, and the one to write in its place.
    title: f32,
    want: f32,
}

/// The bounds `limits` as read, `kept` what was kept for their block (the
/// title's upper bound and the one written in its place, as bits), `drop`
/// the drop now, `ceiling` the ceiling if any: the upper bound the title
/// wrote (the kept one where the block still holds the one written), lowered
/// by `drop` and to `ceiling`, but not under the lower bound. The program
/// clamps between the two in either order.
fn lowered(limits: [f32; 2], kept: Option<(u32, u32)>, drop: f32, ceiling: Option<f32>) -> Lowered {
    let upper = usize::from(limits[1] >= limits[0]);
    let lower = limits[1 - upper];
    let now = limits[upper];
    let title = match kept {
        Some((title, ours)) if now.to_bits() == ours => f32::from_bits(title),
        _ => now,
    };
    Lowered { upper, lower, now, title, want: (title - drop).min(ceiling.unwrap_or(f32::INFINITY)).max(lower) }
}

/// A bind of [`CALCULATE`] whose constants view (its table's [`ENTRY`]) is
/// `size` bytes at title address `address`: the upper bound of the
/// exposure there lowered by the drop now, or given back to the title's.
pub(crate) fn bound(address: u64, size: u32) {
    if size < LEAST || address == 0 {
        return;
    }
    let at = (address + LIMITS) as *mut f32;
    // SAFETY: title memory of a constants view of at least `LEAST` bytes,
    // the block the title wrote for this draw (the layer reads constants
    // from title memory the same way).
    let limits = unsafe { [at.read_unaligned(), at.add(1).read_unaligned()] };
    if !limits.iter().all(|l| l.is_finite()) {
        return;
    }
    if !on() {
        // Only what looks like the exposure's bounds (the title's are -12.9 and 3.0): the
        // program's other tables may hold a constants view at the same entry.
        let (low, high) = (limits[0].min(limits[1]), limits[0].max(limits[1]));
        if (-20.0..=0.0).contains(&low) && (0.0..=6.0).contains(&high) {
            UPPER.store(high.to_bits(), std::sync::atomic::Ordering::Relaxed);
        }
        return;
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = kept.get_or_insert_with(Kept::default);
    let Lowered { upper, lower, now, title, mut want } = lowered(limits, kept.bounds.get(&address).copied(), drop_now(), ceiling());
    if daylight() {
        // SAFETY: the two floats are within the same LEAST-byte view as LIMITS.
        let curve = unsafe { ((address + ADAPTATION) as *const [f32; 2]).read_unaligned() };
        if let Some(cap) = daylight_cap(lower, title, curve) {
            want = want.min(cap).max(lower);
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| {
                tracing::info!(title, written = want, ?curve, "exposure: daylight fill profile active (LARP_AMBIENT_DAYLIGHT)");
            });
        }
    }
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if want < title && !said() && !HELD.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!(
            title,
            written = want,
            "exposure: the upper bound of the title's exposure (log2) is held to a ceiling from here on (LARP_EXPOSURE_CEILING)"
        );
    }
    UPPER.store(want.to_bits(), std::sync::atomic::Ordering::Relaxed);
    if want.to_bits() != now.to_bits() {
        // SAFETY: as above; one float of the same block.
        unsafe { at.add(upper).write_unaligned(want) };
        // The block lies in the fed heap, whose card copy took the title's
        // bytes when it announced them: the written float goes up again ahead
        // of the next submission (play47 wrote title memory alone, and the
        // card read the title's bound).
        crate::heapfeed::layer_wrote((address + LIMITS) as usize + upper * 4, 4);
    }
    if kept.bounds.len() > 64 {
        kept.bounds.clear();
    }
    kept.bounds.insert(address, (title.to_bits(), want.to_bits()));
    if said() && kept.said.is_none_or(|t| t.elapsed().as_secs() >= SAY_SECONDS) {
        kept.said = Some(std::time::Instant::now());
        let read = |offset: u64, n: usize| -> Vec<f32> {
            // SAFETY: as above, within the block's `LEAST` bytes.
            (0..n).map(|i| unsafe { ((address + offset) as *const f32).add(i).read_unaligned() }).collect()
        };
        tracing::info!(
            lower,
            upper = title,
            written = want,
            drop = drop_now(),
            more = ?read(LIMITS + 8, 2),
            curves = ?read(CURVES, 8),
            blend = read(BLEND, 1)[0],
            fixed = ?read(1008, 8),
            manual = read(1040, 1)[0],
            fed = crate::heapfeed::holds(address, u64::from(size)),
            "exposure: the title's bounds of its exposure (log2) and the upper one written (LARP_EXPOSURE_DROP, \
             LARP_EXPOSURE_SWEEP)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Lowered, lowered};

    #[test]
    fn the_daylight_preset_is_off_whatever_the_launch_sets() {
        // `LARP_AMBIENT_DAYLIGHT=1` (the launcher's interior lighting before) asked for a preset made for the old
        // fill; with the screen-probe light's fill it stays off, so a launch with it, without it or bare gives the
        // same exposure.
        assert!(!crate::ambient::uses_default_fill());
        assert!(!super::daylight());
    }

    #[test]
    fn daylight_matches_the_room_and_fades_back_to_the_normal_cap() {
        use super::{DAYLIGHT_CAP, daylight_cap};
        let curve = [7.9596, -4.0712];
        assert_eq!(daylight_cap(-12.9, 3.0536, curve), Some(DAYLIGHT_CAP));
        assert_eq!(daylight_cap(-12.9, 3.3556, [7.86, -4.166]), Some(DAYLIGHT_CAP));
        assert_eq!(daylight_cap(-12.9, 5.981, [7.15, -5.05]), None);
        assert_eq!(daylight_cap(-12.9, 3.791, [12.57, -6.16]), None);
        assert_eq!(daylight_cap(-12.9, 3.0, [f32::NAN, -4.0]), None);
        assert_eq!(daylight_cap(-2.0, 3.0, curve), None);
        assert_eq!(daylight_cap(-12.9, 0.0, curve), None);
        let mut last = DAYLIGHT_CAP;
        // Smoothstep has peak slope 1.5 over the 0.8-wide transition.
        let max_step = (3.0 - DAYLIGHT_CAP) * 1.5 * 0.01 / 0.8;
        for i in 0..=150 {
            let cap = daylight_cap(-12.9, 3.0 + i as f32 * 0.01, curve).unwrap_or(3.0);
            assert!(cap >= last && cap - last <= max_step + 1e-5);
            last = cap;
        }
        assert_eq!(last, 3.0);
    }

    #[test]
    fn the_upper_bound_is_lowered_once_and_given_back() {
        // The title's bounds, in either order: the upper one lowered by the drop.
        assert_eq!(lowered([-4.0, 10.0], None, 2.0, None), Lowered { upper: 1, lower: -4.0, now: 10.0, title: 10.0, want: 8.0 });
        assert_eq!(lowered([10.0, -4.0], None, 2.0, None).upper, 0);
        // Read again as written: lowered from the title's, not again.
        let kept = Some((10.0f32.to_bits(), 8.0f32.to_bits()));
        assert_eq!(lowered([-4.0, 8.0], kept, 2.0, None).want, 8.0);
        assert_eq!(lowered([-4.0, 8.0], kept, 3.0, None).want, 7.0);
        // No drop: the title's own given back.
        assert_eq!(lowered([-4.0, 8.0], kept, 0.0, None).want, 10.0);
        // A bound the title wrote anew is its own.
        assert_eq!(lowered([-4.0, 12.0], kept, 2.0, None).want, 10.0);
        // A ceiling holds the title's bound down, a bound under it is left, and a drop still counts.
        assert_eq!(lowered([-12.9, 6.0], None, 0.0, Some(3.0)).want, 3.0);
        assert_eq!(lowered([-12.9, 2.0], None, 0.0, Some(3.0)).want, 2.0);
        assert_eq!(lowered([-12.9, 6.0], None, 4.0, Some(3.0)).want, 2.0);
        assert_eq!(lowered([-12.9, 3.0], Some((6.0f32.to_bits(), 3.0f32.to_bits())), 0.0, Some(3.0)).title, 6.0);
        // Never under the lower bound.
        assert_eq!(lowered([5.0, 6.0], None, 3.0, None).want, 5.0);
    }
}
