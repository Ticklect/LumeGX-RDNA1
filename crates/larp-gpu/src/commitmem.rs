//! Windows' commit charge as the layer goes by it: when what is left under
//! the commit limit runs low, the layer lets go of memory it keeps only for
//! speed, so that a commit of the title's or the driver's is not refused
//! (error 1455, the commit limit) and the run does not end there. Mostly on
//! PCs of 16 GB or less, whose page file is small or grows only after a
//! refusal.
//!
//! **The reading.** Once a second ([`second`], from `crate::hostmem`'s), the
//! commit left under today's limit (`GlobalMemoryStatusEx`,
//! `ullAvailPageFile`): one call, no lock. A page file Windows manages grows
//! after a refusal, not before it, so today's limit is the one read.
//!
//! **The levels** ([`step`]), with room between entering and leaving each so
//! that a reading near a threshold does not flap:
//! - [`Pressure::Tight`] under [`TIGHT_UNDER`] left, until over
//!   [`TIGHT_LEFT`]: the kept mip textures at most [`TIGHT_KEPT`]
//!   (`crate::mips`); the empty heaps of placed buffers released once a
//!   second, the spare of each kind too (`crate::heaps::let_go_empty`); host
//!   copies of title memory let go after the shortest idle time, as on a PC
//!   short of physical memory (`crate::shadow`); upload arenas and kept
//!   upload buffers let go as with the card past its target
//!   (`crate::staging`).
//! - [`Pressure::Critical`] under [`CRITICAL_UNDER`] left, until over
//!   [`CRITICAL_LEFT`] (then tight): as tight, and no mip texture kept.
//!
//! Each cut is read where its cache is looked at anyway (one relaxed load),
//! and lifts by itself once the level falls: the caches fill again as the
//! frames ask. Nothing the title or a frame needs is let go.

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// How short the commit left is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Pressure {
    None = 0,
    Tight = 1,
    Critical = 2,
}

impl Pressure {
    fn from_u8(v: u8) -> Pressure {
        match v {
            1 => Pressure::Tight,
            2 => Pressure::Critical,
            _ => Pressure::None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Pressure::None => "none",
            Pressure::Tight => "tight",
            Pressure::Critical => "critical",
        }
    }
}

const GIB: u64 = 1 << 30;
/// Tight under this much commit left: about what a load commits in a few
/// seconds (the streamed pool's growth, a burst of host copies and uploads),
/// so the caches are let go before the title's own commits are refused.
const TIGHT_UNDER: u64 = 2 * GIB;
/// Back to none over this: a gigabyte over the threshold, more than the
/// caches the cuts let go, so letting them go does not by itself end the
/// level and bring them back at once.
const TIGHT_LEFT: u64 = 3 * GIB;
/// Critical under this: within one burst of the limit.
const CRITICAL_UNDER: u64 = GIB;
/// Back to tight over this.
const CRITICAL_LEFT: u64 = 3 * GIB / 2;

/// The most kept mip textures hold while tight: half of a small card's
/// default ceiling (`crate::mips`, 512 MB at a budget of 8.5 GB or less).
pub(crate) const TIGHT_KEPT: u64 = 256 << 20;

/// The level after one more reading of `left` bytes of commit left, the
/// level having been `level`.
pub(crate) fn step(level: Pressure, left: u64) -> Pressure {
    match level {
        _ if left < CRITICAL_UNDER => Pressure::Critical,
        Pressure::Critical if left <= CRITICAL_LEFT => Pressure::Critical,
        Pressure::Critical if left <= TIGHT_LEFT => Pressure::Tight,
        Pressure::Tight if left <= TIGHT_LEFT => Pressure::Tight,
        Pressure::None if left < TIGHT_UNDER => Pressure::Tight,
        _ => Pressure::None,
    }
}

/// The level now ([`second`]); none with the watch off.
static LEVEL: AtomicU8 = AtomicU8::new(Pressure::None as u8);

/// The level now: one relaxed load, for the caches' looks.
pub(crate) fn level() -> Pressure {
    Pressure::from_u8(LEVEL.load(Relaxed))
}

/// Whether the level is tight or critical.
pub(crate) fn tight() -> bool {
    level() >= Pressure::Tight
}

/// The ceiling of the kept mip textures at `level`: none at none, [`TIGHT_KEPT`] when tight, 0
/// when critical.
pub(crate) fn kept_cap_at(level: Pressure) -> Option<u64> {
    match level {
        Pressure::None => None,
        Pressure::Tight => Some(TIGHT_KEPT),
        Pressure::Critical => Some(0),
    }
}

/// The idle time after which host copies of title memory go, `normal` being the time by the
/// PC's free physical memory (`crate::host::ram_idle_ms`): the shortest of those while tight.
pub(crate) fn idle_ms_at(level: Pressure, normal: u64) -> u64 {
    if level >= Pressure::Tight { normal.min(SHORTEST_IDLE_MS) } else { normal }
}

/// `crate::host::ram_idle_ms`'s shortest idle time, on a PC short of physical memory.
const SHORTEST_IDLE_MS: u64 = 2_000;

/// Whether the watch is on with `LARP_COMMIT_PRESSURE` `switch`, under Wine (`wine`) or not:
/// `auto` on Windows (Wine's commit figures are not Windows'), `1` anywhere, `0` never.
fn on_for(switch: crate::caps::Switch, wine: bool) -> bool {
    use crate::caps::Switch;
    match switch {
        Switch::Off => false,
        Switch::On => true,
        Switch::Auto => !wine,
    }
}

/// The commit left under today's limit, the limit and the PC's physical memory, in bytes.
fn read() -> Option<[u64; 3]> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some([m.ullAvailPageFile, m.ullTotalPageFile, m.ullTotalPhys])
}

/// Once a second: the reading, the level, and while tight the empty heaps of placed buffers let
/// go. A change of level is said (a rise as a warning, with what is cut).
pub(crate) fn second() {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        let switch = crate::caps::Switch::from_env_or("LARP_COMMIT_PRESSURE", crate::caps::Switch::Auto);
        let wine = crate::host::on_wine();
        let on = on_for(switch, wine);
        let figures = read().map_or_else(
            || "no reading".to_owned(),
            |[left, limit, ram]| {
                format!("{} MB of commit left of a limit of {} MB, {} MB of physical memory", left >> 20, limit >> 20, ram >> 20)
            },
        );
        crate::caps::said(
            "caches let go when the commit left is low (LARP_COMMIT_PRESSURE)",
            "LARP_COMMIT_PRESSURE",
            on,
            &format!("{}; {figures}", if wine { "Wine's commit figures are not Windows'" } else { "Windows" }),
        );
        on
    });
    if !on {
        return;
    }
    let Some([left, limit, _]) = read() else { return };
    let was = level();
    let now = step(was, left);
    if now != was {
        LEVEL.store(now as u8, Relaxed);
        let mb = |b: u64| b >> 20;
        let cuts = match now {
            Pressure::None => "the caches fill again as before".to_owned(),
            Pressure::Tight => format!(
                "kept mip textures at most {} MB, empty heaps of placed buffers let go, host copies of title memory let go \
                 after {} s idle, idle upload memory let go",
                mb(TIGHT_KEPT),
                SHORTEST_IDLE_MS / 1000
            ),
            Pressure::Critical => "no kept mip textures, and the tight cuts".to_owned(),
        };
        let line = format!(
            "commit pressure: {} (was {}): {} MB of commit left of a limit of {} MB; {cuts} (LARP_COMMIT_PRESSURE=0 leaves \
             the caches as they are)",
            now.name(),
            was.name(),
            mb(left),
            mb(limit)
        );
        if now > was {
            tracing::warn!("{line}");
        } else {
            tracing::info!("{line}");
        }
    }
    if now >= Pressure::Tight {
        let [heaps, bytes] = crate::heaps::let_go_empty();
        if heaps > 0 {
            tracing::debug!("commit pressure: {heaps} empty heaps of placed buffers let go ({} MB)", bytes >> 20);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::Switch;

    const MB: u64 = 1 << 20;

    /// The levels after each reading of `left` MB, from none.
    fn walk(left: &[u64]) -> Vec<Pressure> {
        let mut level = Pressure::None;
        left.iter()
            .map(|&l| {
                level = step(level, l * MB);
                level
            })
            .collect()
    }

    #[test]
    fn plenty_of_commit_left_is_no_pressure() {
        assert_eq!(walk(&[16_000, 8_000, 3_000, 2_048]), [Pressure::None; 4]);
    }

    #[test]
    fn tight_under_2_gib_and_left_only_over_3() {
        use Pressure::{None, Tight};
        assert_eq!(walk(&[4_000, 2_047, 2_500, 3_072, 3_073]), [None, Tight, Tight, Tight, None]);
        // Back near the threshold after leaving: none until under 2 GiB again.
        assert_eq!(walk(&[2_047, 3_100, 2_100, 2_047]), [Tight, None, None, Tight]);
    }

    #[test]
    fn critical_under_1_gib_and_left_only_over_1_5() {
        use Pressure::{Critical, None, Tight};
        assert_eq!(walk(&[1_023, 1_400, 1_536, 1_537, 2_000, 3_073]), [Critical, Critical, Critical, Tight, Tight, None]);
        // Straight from critical to none when much is freed at once.
        assert_eq!(walk(&[500, 8_000]), [Critical, None]);
        // Tight to critical and back.
        assert_eq!(walk(&[1_900, 900, 1_600, 1_100, 999]), [Tight, Critical, Tight, Tight, Critical]);
    }

    #[test]
    fn a_reading_that_hovers_at_a_threshold_does_not_flap() {
        let hover = [2_040, 2_060, 2_040, 2_060, 2_040, 2_060];
        assert_eq!(walk(&hover), [Pressure::Tight; 6]);
        let hover = [1_020, 1_030, 1_020, 1_030];
        assert_eq!(walk(&hover), [Pressure::Critical; 4]);
    }

    #[test]
    fn each_level_says_what_the_caches_keep() {
        assert_eq!(kept_cap_at(Pressure::None), Option::None);
        assert_eq!(kept_cap_at(Pressure::Tight), Some(256 * MB));
        assert_eq!(kept_cap_at(Pressure::Critical), Some(0));
        assert_eq!(idle_ms_at(Pressure::None, 10_000), 10_000);
        assert_eq!(idle_ms_at(Pressure::Tight, 10_000), 2_000);
        assert_eq!(idle_ms_at(Pressure::Critical, 5_000), 2_000);
        // Never longer than the time the PC's physical memory already asks for.
        assert_eq!(idle_ms_at(Pressure::Tight, 2_000), 2_000);
    }

    #[test]
    fn on_by_default_on_windows_and_the_switch_says_it() {
        assert!(on_for(Switch::Auto, false));
        assert!(!on_for(Switch::Auto, true));
        assert!(!on_for(Switch::Off, false));
        assert!(on_for(Switch::On, true));
    }
}
