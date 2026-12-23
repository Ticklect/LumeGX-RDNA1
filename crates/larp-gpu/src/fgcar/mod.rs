//! Fixes for FSR 3.1 frame generation, each swapping one of AMD's passes for a
//! patched build ([`swap`]):
//!
//! - `LARP_FG_CAR_FIX`: in a chase camera the car stays still on screen while
//!   the road streams under it, and AMD's generator drags the car's colour
//!   across the road. [`mask`] marks the car each frame and hands the mark to
//!   our disocclusion pass in the distortion field; road the car hid in one
//!   real frame then takes its colour from the other. The mark also covers
//!   the zone where the car's shadow can fall: the shadow stays with the car
//!   while the road moves, so its edge would be drawn twice, and our
//!   interpolation pass leans toward the real frames where they disagree
//!   there.
//! - `LARP_FG_EDGE_FIX`: a screen-edge fade, against the smeared band along
//!   the screen's edges while the camera moves.
//! - `LARP_FG_CAR_LOW_FPS` (experimental, off unless set): the car fix's
//!   changes for a low real frame rate: the car's mark held between real
//!   frames, its shadow kept where both road samples miss it, and the bottom
//!   edge interpolated instead of a flat line (`patches/fsr3-car-low-fps.patch`).
//!   Only with the car fix.
//!
//! Only the generators whose passes [`swap`] knows by checksum (FSR 3.1.6); any
//! other version, FSR 4's network among them, runs as AMD made it.
//!
//! From larpcity/larp (c0ldpiston; GPL-3.0-or-later), with its patches of AMD's
//! passes (`patches/README.md`).

#[cfg(test)]
mod card;
pub(crate) mod mask;
pub(crate) mod swap;

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

use windows::Win32::Graphics::Direct3D12::ID3D12Device;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch("LARP_FG_CAR_FIX", "car fix"))
}

pub(crate) fn edge_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch("LARP_FG_EDGE_FIX", "screen-edge fade"))
}

/// The car fix's low frame rate changes: off unless `LARP_FG_CAR_LOW_FPS` is
/// an on word, and only with the car fix.
pub(crate) fn low_fps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = opt_in("LARP_FG_CAR_LOW_FPS", std::env::var_os("LARP_FG_CAR_LOW_FPS").as_deref());
        let on = asked && on();
        tracing::info!(
            "FSR frame generation car fix's low frame rate changes (LARP_FG_CAR_LOW_FPS, experimental): {}",
            if on { "on" } else if asked { "off (the car fix is off)" } else { "off" }
        );
        on
    })
}

/// The fixes that are on; none in a build without our passes ([`swap::built`]).
pub(crate) fn wanted() -> swap::Wanted {
    if !swap::built() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                "FSR frame generation fixes: not in this build (built without the FidelityFX SDK files; patches/README.md) (said once)"
            );
        }
        return swap::Wanted::default();
    }
    swap::Wanted { car: on(), edge: edge_on(), low_fps: low_fps() }
}

/// Hooks the new host `device` for the fixes that are on, before any other
/// thread has it. With every fix off, or no folder of AMD's runtime named
/// (`LARP_FSR_PATH`), it is left alone.
pub(crate) fn prepare(device: &ID3D12Device) {
    let runtime = std::env::var("LARP_FSR_PATH").is_ok_and(|folder| !folder.trim().is_empty());
    if runtime && wanted().any() {
        swap::install(device);
    }
}

/// Reads the default-on switch `variable` and logs it as `what`.
fn switch(variable: &str, what: &str) -> bool {
    let on = switch_in(variable, std::env::var_os(variable).as_deref());
    tracing::info!("FSR frame generation {what}: {}", if on { "on" } else { "off" });
    on
}

/// [`switch`] of a value already read: on unless it is an off word.
fn switch_in(variable: &str, value: Option<&OsStr>) -> bool {
    asked_in(variable, value).unwrap_or(true)
}

/// A default-on switch of frame generation's outside the car fix.
pub(crate) fn on_unless_off(variable: &str) -> bool {
    switch_in(variable, std::env::var_os(variable).as_deref())
}

/// An experimental switch of a value already read: off unless it is an on word.
pub(crate) fn opt_in(variable: &str, value: Option<&OsStr>) -> bool {
    asked_in(variable, value).unwrap_or(false)
}

/// What a switch word asks for; `None` (its default) for unset, empty and any
/// other value. One pair of double quotes, as cmd's `set X="0"` leaves, is
/// taken off.
fn asked_in(variable: &str, value: Option<&OsStr>) -> Option<bool> {
    let raw = value?.to_string_lossy();
    let word = raw.trim();
    let word = word.strip_prefix('"').and_then(|w| w.strip_suffix('"')).unwrap_or(word).trim();
    match word.to_ascii_lowercase().as_str() {
        "" => None,
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => {
            tracing::warn!("{variable}: {raw:?} is not a switch word, its default is kept; use 1 or 0");
            None
        }
    }
}

/// The field's value for a marked pixel: under half a pixel once the generator
/// scales it by the render size, so no lookup offset by it moves.
pub(crate) fn field_unit(size: [u32; 2]) -> f32 {
    0.49 / size[0].max(size[1]).max(1) as f32
}

/// One pixel in the field; the shadow's zone is 0.26 to 0.38 of it.
pub(crate) fn zone_unit(size: [u32; 2]) -> f32 {
    1.0 / size[0].max(size[1]).max(1) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `x` rounded to a half float's 10 mantissa bits (normal halves only).
    fn as_half(x: f32) -> f32 {
        assert!(x >= 6.2e-5, "below the half floats' normal range");
        f32::from_bits((x.to_bits() + 0x1000) & !0x1fff)
    }

    /// The fixes are on unless switched off; a word that is no switch word
    /// keeps them on.
    #[test]
    fn a_fix_is_off_only_for_an_off_word() {
        let on = |value: Option<&str>| switch_in("LARP_FG_EDGE_FIX", value.map(OsStr::new));
        for off in ["0", "off", "FALSE", " no ", "\"0\""] {
            assert!(!on(Some(off)), "{off:?} leaves the fix on");
        }
        for kept in [None, Some(""), Some("1"), Some("yes"), Some("bogus")] {
            assert!(on(kept), "{kept:?} turns the fix off");
        }
    }

    /// The low frame rate changes are on only for an on word: unset, an off
    /// word or a word that is none of them leaves them off.
    #[test]
    fn the_low_fps_changes_are_off_unless_asked() {
        let on = |value: Option<&str>| opt_in("LARP_FG_CAR_LOW_FPS", value.map(OsStr::new));
        for kept_off in [None, Some(""), Some("0"), Some("off"), Some("bogus")] {
            assert!(!on(kept_off), "{kept_off:?} turns them on");
        }
        for asked in ["1", "on", "TRUE", " yes "] {
            assert!(on(Some(asked)), "{asked:?} leaves them off");
        }
    }

    /// Stored as half floats, the field's levels still move no lookup
    /// (`int(field * size)`) and read apart in the patched passes.
    #[test]
    fn the_field_marks_without_moving_lookups() {
        for size in [[640, 360], [1280, 720], [1920, 1080], [1920, 1088], [2560, 1440], [3840, 2160], [4096, 4096]] {
            let unit = field_unit(size);
            let stored = as_half(unit);
            for axis in size {
                assert_eq!((stored * axis as f32) as i32, 0, "{size:?} moves a lookup");
            }
            let biggest = size[0].max(size[1]) as f32;
            assert!(stored * biggest > 0.4 && stored * biggest < 0.5, "{size:?} reads as unmarked");
            for level in [0.41, 0.43, 0.44, 0.46] {
                let strip = as_half(unit * level / 0.49) * biggest;
                assert!((strip - level).abs() < 0.002, "{size:?}: the strip's {level} reads as {strip}");
            }
            for (weight, low, high) in [(0.26, 0.25, 0.265), (0.38, 0.375, 0.39)] {
                let zone = as_half(zone_unit(size) * weight) * biggest;
                assert!(zone > low && zone < high, "{size:?}: the shadow's zone reads as {zone}");
            }
        }
    }
}
