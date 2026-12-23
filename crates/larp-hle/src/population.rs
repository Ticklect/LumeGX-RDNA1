//! Live crowd/traffic population scaling (`larp_game::hooks::Population`) for
//! reducing dense-scene CPU and draw overhead.
//!
//! Population density getters in the title return a `f32` multiplier in `xmm0`.
//! Multiplying those return values live scales ambient pedestrian counts,
//! scenario peds, active traffic vehicles, and parked vehicles without waiting
//! for a restart or modifying assets.
//!
//! Disclosure (quality restoration): 100% is the title's own density. Anything
//! below it is a quality cut, never a silent default: the layer default is
//! 100%, a cut only ever comes from an explicit choice (F10, the settings
//! file, an environment variable, or a launcher profile the player applied),
//! and every cut is named in the log and in the F10 status line with the
//! effective value against the title value the getters actually returned
//! (recorded by the detours before scaling). Setting 100% restores the
//! title's density live; nothing here lowers density by itself, and the
//! restoration hint below is only ever a hint the player acts on.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const MAX_DENSITY_SCALE: f32 = 1.5;

static CROWD_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static CROWD_CAP_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static TRAFFIC_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
/// Which of the five getters were actually detoured (bit per [`GETTERS`]
/// entry). A partial placement used to read as simply "unavailable" while
/// most sliders worked, and a missing getter meant that part of the density
/// silently stayed at the title's value whatever the slider said.
static HOOKED_MASK: AtomicU32 = AtomicU32::new(0);
/// The last value each title getter returned, before scaling (`f32` bits;
/// NaN until first observed). Written by the detours in `apps/larp`.
static SEEN_BITS: [AtomicU32; 5] = [
    AtomicU32::new(f32::NAN.to_bits()),
    AtomicU32::new(f32::NAN.to_bits()),
    AtomicU32::new(f32::NAN.to_bits()),
    AtomicU32::new(f32::NAN.to_bits()),
    AtomicU32::new(f32::NAN.to_bits()),
];
/// The effective-vs-title line is logged once per scale change, when a title
/// value has first been observed to put beside it.
static LOGGED_OBSERVED: AtomicBool = AtomicBool::new(false);

/// The five density getters, in detour order: crowd cap, ambient crowd,
/// scenario crowd, road traffic, parked traffic.
pub const GETTERS: [&str; 5] = [
    "ped desired scale",
    "ped density",
    "ped scenario density",
    "vehicle density",
    "vehicle parked density",
];

struct HookTargets {
    crowd_cap: &'static AtomicU32,
    crowd: &'static AtomicU32,
    traffic: &'static AtomicU32,
    seen: [&'static AtomicU32; 5],
}

static HOOK_TARGETS: OnceLock<HookTargets> = OnceLock::new();

fn clamp_scale(scale: Option<f32>) -> f32 {
    match scale {
        Some(v) if v.is_finite() => v.clamp(0.0, MAX_DENSITY_SCALE),
        _ => 1.0,
    }
}

/// Registers local hook atomics in the binary crate so naked detours can
/// load scale factors with a single local RIP-relative `vmulss`.
pub fn set_hook_targets(
    crowd_cap: &'static AtomicU32,
    crowd: &'static AtomicU32,
    traffic: &'static AtomicU32,
    seen: [&'static AtomicU32; 5],
) {
    crowd_cap.store(
        CROWD_CAP_SCALE_BITS.load(Ordering::Acquire),
        Ordering::Release,
    );
    crowd.store(CROWD_SCALE_BITS.load(Ordering::Acquire), Ordering::Release);
    traffic.store(
        TRAFFIC_SCALE_BITS.load(Ordering::Acquire),
        Ordering::Release,
    );
    let _ = HOOK_TARGETS.set(HookTargets {
        crowd_cap,
        crowd,
        traffic,
        seen,
    });
}

/// Marks whether population hooks were successfully placed for this executable build.
pub fn mark_hooked(on: bool) {
    mark_hooked_mask(if on { 0b1_1111 } else { 0 });
}

/// Marks which getters were detoured (bit per [`GETTERS`] entry), so a
/// partial placement is disclosed as partial instead of all-or-nothing.
pub fn mark_hooked_mask(mask: u8) {
    HOOKED_MASK.store(u32::from(mask & 0b1_1111), Ordering::Release);
    if mask != 0 && (crowd() < 1.0 || traffic() < 1.0) {
        tracing::info!("{}", disclosure_line());
    }
}

/// The last title value getter `i` returned, before scaling; `None` until
/// the title has called it (or where no detour records it).
fn seen(i: usize) -> Option<f32> {
    let bits = match HOOK_TARGETS.get() {
        Some(t) => t.seen[i].load(Ordering::Acquire),
        None => SEEN_BITS[i].load(Ordering::Acquire),
    };
    let v = f32::from_bits(bits);
    v.is_finite().then_some(v)
}

/// Logical processors at or above which restoring a cut density to the
/// title's 100% is worth hinting at: the title's own recording threads plus
/// the layer's leave headroom for the extra simulation and draws. A hint
/// only; the player moves the slider, nothing is raised by itself.
pub const RESTORE_HINT_THREADS: usize = 16;

/// Whether to hint that a cut (`scale` below the title's 1.0) could be
/// restored on a machine with `threads` logical processors.
pub fn restore_hint(scale: f32, threads: usize) -> bool {
    scale.is_finite() && scale < 1.0 && threads >= RESTORE_HINT_THREADS
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// One density against the title's: the scale, what it does to the picture,
/// and the effective value beside the title value last observed.
fn describe(name: &str, scale: f32, cap: Option<f32>, title: Option<f32>, hint: bool) -> String {
    let pct = (scale * 100.0).round() as i64;
    let mut out = if scale < 1.0 {
        format!("{name} {pct}% of the title's density (a cut; 100% restores it)")
    } else if scale > 1.0 {
        format!("{name} {pct}% of the title's density (above the title)")
    } else {
        format!("{name} 100% (the title's own density)")
    };
    if let Some(cap) = cap.filter(|c| *c < scale) {
        // Above 100% the desired-active cap stays at the title's: spawners
        // scale up, the pool they fill does not. Say so; it was silent.
        out.push_str(&format!(
            "; desired-active cap held at {}%",
            (cap * 100.0).round() as i64
        ));
    }
    match title {
        Some(t) => out.push_str(&format!("; title {t:.2} -> effective {:.2}", t * scale)),
        None => out.push_str("; title value not observed yet"),
    }
    if hint {
        out.push_str("; this PC has CPU headroom: 100% is worth trying");
    }
    out
}

/// The log line naming both densities against the title's, hooked or not.
pub fn disclosure_line() -> String {
    let mask = HOOKED_MASK.load(Ordering::Acquire) as u8;
    let hooked = if mask == 0 {
        "population hooks unavailable for this build: the sliders do nothing, density is the title's".to_owned()
    } else if mask == 0b1_1111 {
        "population hooks placed".to_owned()
    } else {
        let missing: Vec<&str> = GETTERS
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) == 0)
            .map(|(_, n)| *n)
            .collect();
        format!(
            "population hooks partly placed; not scaled: {} (those stay at the title's density)",
            missing.join(", ")
        )
    };
    format!(
        "population density: {}; {}; {hooked}",
        describe(
            "crowd",
            crowd(),
            Some(crowd_cap()),
            seen(1),
            restore_hint(crowd(), threads())
        ),
        describe(
            "traffic",
            traffic(),
            None,
            seen(3),
            restore_hint(traffic(), threads())
        ),
    )
}

/// Sets the live ambient pedestrian & scenario crowd density multiplier (`0.0..=1.5`, `None` -> `1.0`).
/// Desired active-pool cap scale is clamped to `<= 1.0` so pool capacity is never exceeded.
pub fn set_crowd(scale: Option<f32>) {
    let s = clamp_scale(scale);
    if s != crowd() {
        LOGGED_OBSERVED.store(false, Ordering::Release);
        tracing::info!(
            "{}",
            describe(
                "crowd",
                s,
                Some(s.min(1.0)),
                seen(1),
                restore_hint(s, threads())
            )
        );
    }
    let cap = s.min(1.0).to_bits();
    let dens = s.to_bits();
    CROWD_CAP_SCALE_BITS.store(cap, Ordering::Release);
    CROWD_SCALE_BITS.store(dens, Ordering::Release);
    if let Some(t) = HOOK_TARGETS.get() {
        t.crowd_cap.store(cap, Ordering::Release);
        t.crowd.store(dens, Ordering::Release);
    }
}

/// Current live pedestrian crowd density multiplier.
pub fn crowd() -> f32 {
    f32::from_bits(CROWD_SCALE_BITS.load(Ordering::Acquire))
}

/// Current live pedestrian desired-cap multiplier (clamped to `<= 1.0`).
pub fn crowd_cap() -> f32 {
    f32::from_bits(CROWD_CAP_SCALE_BITS.load(Ordering::Acquire))
}

/// Sets the live road & parked traffic density multiplier (`0.0..=1.5`, `None` -> `1.0`).
pub fn set_traffic(scale: Option<f32>) {
    let s = clamp_scale(scale);
    if s != traffic() {
        LOGGED_OBSERVED.store(false, Ordering::Release);
        tracing::info!(
            "{}",
            describe("traffic", s, None, seen(3), restore_hint(s, threads()))
        );
    }
    let dens = s.to_bits();
    TRAFFIC_SCALE_BITS.store(dens, Ordering::Release);
    if let Some(t) = HOOK_TARGETS.get() {
        t.traffic.store(dens, Ordering::Release);
    }
}

/// Current live vehicle traffic density multiplier.
pub fn traffic() -> f32 {
    f32::from_bits(TRAFFIC_SCALE_BITS.load(Ordering::Acquire))
}

/// Status string for the F10 menu: the effective density against the
/// title's, so a cut (or a slider that does nothing on this build) is
/// visible where it was chosen, not only in the log.
pub fn status() -> String {
    status_for(true)
}

/// [`status`] for one slider: `crowd` or traffic.
pub fn status_for(crowd_slider: bool) -> String {
    let mask = HOOKED_MASK.load(Ordering::Acquire) as u8;
    if mask == 0 {
        return "Hooks unavailable for this build: this slider does nothing, density is the title's.".to_owned();
    }
    // First title value observed beside a cut: put the pair in the log once,
    // for support logs that never open F10.
    if (crowd() < 1.0 || traffic() < 1.0)
        && (seen(1).is_some() || seen(3).is_some())
        && !LOGGED_OBSERVED.swap(true, Ordering::AcqRel)
    {
        tracing::info!("{}", disclosure_line());
    }
    let partial = if mask == 0b1_1111 {
        String::new()
    } else {
        let missing: Vec<&str> = GETTERS
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) == 0)
            .map(|(_, n)| *n)
            .collect();
        format!(" Not scaled on this build: {}.", missing.join(", "))
    };
    let line = if crowd_slider {
        describe(
            "Crowd",
            crowd(),
            Some(crowd_cap()),
            seen(1),
            restore_hint(crowd(), threads()),
        )
    } else {
        describe(
            "Traffic",
            traffic(),
            None,
            seen(3),
            restore_hint(traffic(), threads()),
        )
    };
    format!("{line}.{partial}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crowd_and_traffic_scales_clamp_safely() {
        set_crowd(None);
        assert_eq!(crowd(), 1.0);
        assert_eq!(crowd_cap(), 1.0);

        set_crowd(Some(-0.5));
        assert_eq!(crowd(), 0.0);
        assert_eq!(crowd_cap(), 0.0);

        set_crowd(Some(0.4));
        assert!((crowd() - 0.4).abs() < 1e-6);
        assert!((crowd_cap() - 0.4).abs() < 1e-6);

        // Elevated crowd density scales spawners up to 1.5x while capping desired active cap at 1.0x.
        set_crowd(Some(2.5));
        assert_eq!(crowd(), 1.5);
        assert_eq!(crowd_cap(), 1.0);

        set_crowd(Some(f32::NAN));
        assert_eq!(crowd(), 1.0);
        assert_eq!(crowd_cap(), 1.0);

        set_traffic(None);
        assert_eq!(traffic(), 1.0);
        set_traffic(Some(-1.0));
        assert_eq!(traffic(), 0.0);
        set_traffic(Some(1.25));
        assert_eq!(traffic(), 1.25);
        set_traffic(Some(3.0));
        assert_eq!(traffic(), 1.5);
        set_traffic(Some(f32::INFINITY));
        assert_eq!(traffic(), 1.0);

        set_crowd(None);
        set_traffic(None);
    }
    #[test]
    fn disclosure_names_the_cut_and_the_effective_value() {
        let cut = describe("crowd", 0.5, Some(0.5), Some(0.8), false);
        assert!(
            cut.contains("50% of the title's density (a cut; 100% restores it)"),
            "{cut}"
        );
        assert!(cut.contains("title 0.80 -> effective 0.40"), "{cut}");
        let parity = describe("traffic", 1.0, None, Some(1.0), false);
        assert!(
            parity.contains("100% (the title's own density)"),
            "{parity}"
        );
        assert!(!parity.contains("a cut"), "{parity}");
        // Above 100% the held cap is disclosed, not silent.
        let over = describe("crowd", 1.5, Some(1.0), None, false);
        assert!(over.contains("desired-active cap held at 100%"), "{over}");
        assert!(over.contains("title value not observed yet"), "{over}");
    }

    #[test]
    fn restoration_is_a_hint_only_with_cpu_headroom() {
        assert!(restore_hint(0.5, RESTORE_HINT_THREADS));
        assert!(!restore_hint(0.5, RESTORE_HINT_THREADS - 1));
        assert!(
            !restore_hint(1.0, 64),
            "nothing to restore at the title's density"
        );
        assert!(!restore_hint(1.25, 64));
        assert!(!restore_hint(f32::NAN, 64));
    }

    #[test]
    fn partial_hooks_are_disclosed_as_partial() {
        mark_hooked_mask(0b0_1011);
        let line = disclosure_line();
        assert!(line.contains("partly placed"), "{line}");
        assert!(line.contains("ped scenario density"), "{line}");
        assert!(line.contains("vehicle parked density"), "{line}");
        assert!(
            status_for(true).contains("Not scaled on this build"),
            "{}",
            status_for(true)
        );
        mark_hooked_mask(0);
        assert!(
            status_for(false).contains("does nothing"),
            "{}",
            status_for(false)
        );
        mark_hooked(true);
        assert!(
            disclosure_line().contains("hooks placed"),
            "{}",
            disclosure_line()
        );
        mark_hooked_mask(0);
    }
}
