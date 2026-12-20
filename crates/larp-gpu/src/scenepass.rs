//! The title's ray-tracing scene pass, left out when the host builds no ray-tracing structures
//! (`LARP_RT_PHASE`).
//!
//! Render phase 78 keeps the frame's ray-tracing scene. Its bookkeeping is the phase's own code
//! and stays: the frame's object records, the structure memory it frees two frames on, the sets
//! it flips, the wait and the signal it puts around its GPU work on the async queue. Its GPU work
//! is one function it calls once a frame (`rt_scene_fill`, `apps/larp` places the hook), between
//! that wait and that signal or on the graphics queue: the skinning of the vertices the bottom
//! levels are built from (`bvh_skinning`, `bvh_skinning_smh`), the rotation of the top level's
//! instance records in place (`instance_rotation_fixup`) and the top level's build, with their
//! binds and barriers.
//!
//! What it writes is read by the structure builder and by the programs that trace. Without host
//! ray queries every query site misses, every walk of a structure in title memory answers an empty
//! structure (`larp_shader::emit`), and the builder's calls make nothing (`crate::rt`): no program
//! reads what the pass would write, and no picture changes. Left out, the phase's lists lose its
//! dispatches, binds and barriers, and the host copies, uploads and compares of the buffers they
//! name; the wait and the signal stay, so the queues' order is the title's. The pass's own writes
//! to title memory (a flag of each record it builds from, the top level's scratch address) are
//! read by itself and by the scene's set-up, which takes a null address as its first one. Its
//! callers do not read what it returns.
//!
//! - `LARP_RT_PHASE=auto` (default, also when unset): left out exactly when the host builds no
//!   structures (`crate::rt::structures_wanted`): its ray queries are off (no ray tracing tier 1.1
//!   in the device's caps, or `LARP_RAY_QUERIES=0`) and `LARP_RT_STRUCTURES` does not ask for them.
//!   A host that builds them runs the pass as before.
//! - `run`: the pass runs.
//! - `skip`: left out always. With host ray tracing on, the traced picture then uses structures
//!   built from vertices not skinned this frame: a switch for measurement.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// What `LARP_RT_PHASE` asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Run,
    Auto,
    Skip,
}

impl Mode {
    /// Its value of `LARP_RT_PHASE`.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Run => "run",
            Mode::Auto => "auto",
            Mode::Skip => "skip",
        }
    }
}

/// The mode from the variable's value: `run` and `skip` by name, anything else (unset included)
/// is `auto`.
fn mode_from(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("run") => Mode::Run,
        Some("skip") => Mode::Skip,
        _ => Mode::Auto,
    }
}

/// `LARP_RT_PHASE` (`auto` unless set).
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| mode_from(std::env::var("LARP_RT_PHASE").ok().as_deref()))
}

/// Whether `mode` leaves the pass out, where the host builds structures (`structures`) or not.
fn leaves_out(mode: Mode, structures: bool) -> bool {
    match mode {
        Mode::Run => false,
        Mode::Auto => !structures,
        Mode::Skip => true,
    }
}

/// Set once the host device is made and has told the translator whether it runs ray queries
/// (`crate::host`), the input of [`crate::rt::structures_wanted`].
static HOST_KNOWN: AtomicBool = AtomicBool::new(false);

/// Called by the host device's set-up right after the host's ray queries are known.
pub(crate) fn host_known() {
    HOST_KNOWN.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether the pass is left out now. Decided once, at the first call after the host device is
/// made (it says whether the host has ray queries); until then, and without a host device, the
/// pass runs.
pub fn left_out() -> bool {
    static DECIDED: OnceLock<bool> = OnceLock::new();
    if let Some(&out) = DECIDED.get() {
        return out;
    }
    let mode = mode();
    if mode == Mode::Run {
        return *DECIDED.get_or_init(|| false);
    }
    if !HOST_KNOWN.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let structures = crate::rt::structures_wanted();
    *DECIDED.get_or_init(|| {
        let out = leaves_out(mode, structures);
        match (out, structures) {
            (true, false) => tracing::info!(
                "ray-tracing scene pass: left out (LARP_RT_PHASE={}): the host builds no ray-tracing structures, so \
                 no program reads the skinned vertices, instance records or top level it would write; phase 78 keeps \
                 its bookkeeping and its wait and signal",
                mode.name()
            ),
            (true, true) => tracing::warn!(
                "ray-tracing scene pass: left out (LARP_RT_PHASE=skip) while the host builds structures: the traced \
                 picture uses structures built from vertices not skinned this frame"
            ),
            (false, _) => tracing::info!(
                "ray-tracing scene pass: runs (LARP_RT_PHASE={}): the host builds ray-tracing structures from it, \
                 as without the switch",
                mode.name()
            ),
        }
        out
    })
}

/// Calls of the pass left out, and the objects its two lists held at those calls, since the last
/// window line.
static CALLS: AtomicU64 = AtomicU64::new(0);
static LISTED: AtomicU64 = AtomicU64::new(0);

/// A call of the pass left out, its lists holding `listed` objects.
pub fn counted(listed: u64) {
    CALLS.fetch_add(1, Relaxed);
    LISTED.fetch_add(listed, Relaxed);
}

/// The window's line, when the pass can be left out.
pub(crate) fn window(frames: f64) {
    if mode() == Mode::Run {
        return;
    }
    let calls = CALLS.swap(0, Relaxed);
    let listed = LISTED.swap(0, Relaxed);
    let frames = frames.max(1.0);
    tracing::info!(
        "ray-tracing scene pass (LARP_RT_PHASE={}): left out {:.2} calls a frame, its lists holding {:.1} objects a \
         frame (their skinning, rotation and top-level work not recorded, not replayed, their buffers not copied)",
        mode().name(),
        calls as f64 / frames,
        listed as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_names_three_modes_and_is_auto_otherwise() {
        assert_eq!(mode_from(Some("run")), Mode::Run);
        assert_eq!(mode_from(Some(" Run ")), Mode::Run);
        assert_eq!(mode_from(Some(" Auto ")), Mode::Auto);
        assert_eq!(mode_from(Some("skip")), Mode::Skip);
        assert_eq!(mode_from(Some("1")), Mode::Auto);
        assert_eq!(mode_from(Some("")), Mode::Auto);
    }

    /// Unset is `auto`: a host that builds structures runs the pass, one that builds none leaves
    /// it out.
    #[test]
    fn unset_is_auto_and_follows_the_structures() {
        let unset = mode_from(None);
        assert_eq!(unset, Mode::Auto);
        assert!(!leaves_out(unset, true));
        assert!(leaves_out(unset, false));
    }

    #[test]
    fn auto_leaves_the_pass_out_exactly_without_structures() {
        assert!(!leaves_out(Mode::Run, false));
        assert!(!leaves_out(Mode::Run, true));
        assert!(leaves_out(Mode::Auto, false));
        assert!(!leaves_out(Mode::Auto, true));
        assert!(leaves_out(Mode::Skip, false));
        assert!(leaves_out(Mode::Skip, true));
    }
}
