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
//!
//! **World entry ([`preflight`]).** An upscaler context is made in the
//! menus but its heavy allocation lands at the first dispatch -- entering
//! the world, beside the streamed pool's growth -- and a second upscaler
//! stacked in an injected proxy (OptiScaler/HelixSR-style) makes its own
//! burst in the same seconds. Field logs (anonymised) show that stack
//! dying at world entry in half its runs while card-own VRAM stayed low:
//! system commit, not the card budget, ran out (`0x8007000E` texture/twin
//! failures, then the proxy's own exception), and the once-a-second level
//! above could still read none when the burst started. So every upscaler
//! context creation/initialisation first takes [`preflight`]: a fresh
//! commit reading (raising the level at once, not up to a second later),
//! the reclaimable caches let go before the burst when commit is tight,
//! and creations ordered one at a time so two contexts of ours never
//! burst together. It never refuses and never touches a quality setting:
//! worst case it discloses, in named figures, that commit is critical and
//! a stacked proxy/second upscaler is the likely other claimant, and a
//! failed creation is retried once after a release
//! ([`release_for_retry`]) before the existing record-nothing fallback is
//! disclosed as such ([`failed`]).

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

/// OOM and upscaler preflight can run before the first periodic tick.
fn watch_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_for(crate::caps::Switch::from_env_or("LARP_COMMIT_PRESSURE", crate::caps::Switch::Auto), crate::host::on_wine()))
}

/// An allocation was refused for want of memory (`crate::oom`): the
/// reading once a second is too slow for that, and in the field the
/// warning preceded the crash with nothing done in between. So the
/// level goes to critical at once (unless the watch is off, whose
/// caches are left as they are) and the empty heaps of placed buffers
/// let go now, not at the next second. The level then falls by the
/// ordinary readings ([`step`]) once commit is back: the caches fill
/// again as the frames ask, and no quality setting is touched. A
/// refusal for card memory raises it too: the kept mip textures and
/// upload memory the critical cuts let go are card memory as well.
pub(crate) fn note_alloc_failure() {
    if !watch_enabled() {
        return;
    }
    let was = level();
    if was < Pressure::Critical {
        LEVEL.store(Pressure::Critical as u8, Relaxed);
        tracing::warn!(
            "commit pressure: critical (was {}): an allocation was refused for want of memory; \
             no kept mip textures and the tight cuts until the readings say otherwise",
            was.name()
        );
    }
    let [heaps, bytes] = crate::heaps::let_go_empty();
    if heaps > 0 {
        tracing::debug!(
            "commit pressure: {heaps} empty heaps of placed buffers let go at once ({} MB)",
            bytes >> 20
        );
    }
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

/// One upscaler creation burst at a time, across XeSS/FSR/DLSS: two
/// contexts of ours (a mode change, a second title context) must not
/// allocate their temp heaps in the same instant on a commit-tight PC.
/// Held only across the runtime's create/init call itself.
static ORDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What an upscaler context of `output` size is estimated to commit at
/// creation/initialisation (temp heaps, history, pipelines): a disclosed
/// estimate for the preflight comparison, not an accounting figure.
/// 64 bytes per output pixel is ~236 MB at 2560x1440, the field case.
pub(crate) fn context_estimate(output: [u32; 2]) -> u64 {
    u64::from(output[0]).saturating_mul(u64::from(output[1])).saturating_mul(64)
}

/// Whether a creation burst should first let the reclaimable caches go:
/// commit already tight/critical, or the burst alone would take more
/// than half of what is left. Never a refusal (that would cut quality
/// by recording nothing); release-then-proceed is the whole guard.
pub(crate) fn release_first(level: Pressure, commit_left: Option<u64>, estimate: u64) -> bool {
    level >= Pressure::Tight || commit_left.is_some_and(|left| estimate > left / 2)
}

/// The ordered-creation guard [`preflight`] hands back; drop it when the
/// runtime's create/init call is done.
pub(crate) struct Preflight {
    _order: std::sync::MutexGuard<'static, ()>,
    /// The level at the fresh reading (after any release).
    pub(crate) level: Pressure,
    /// Commit left at the fresh reading, where Windows reported it.
    pub(crate) commit_left: Option<u64>,
}

impl Preflight {
    /// Whether a failed creation is worth one retry after a release:
    /// only where commit was actually tight, so a plain refusal (bad
    /// arguments, unsupported card) is not repeated pointlessly.
    pub(crate) fn retry_worth_it(&self) -> bool {
        self.level >= Pressure::Tight
    }
}

/// Before an upscaler context is created or initialised (`what`, for the
/// log; `estimate` from [`context_estimate`]): order the burst, read
/// commit afresh, raise the level at once if the reading says so (the
/// once-a-second watch may not have run since the menus), and let the
/// reclaimable caches go first where [`release_first`] says to. A tight
/// or critical reading is disclosed with its figures and the stacked-
/// proxy advice; creation then proceeds unchanged either way.
pub(crate) fn preflight(what: &str, estimate: u64) -> Preflight {
    let order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    if !watch_enabled() {
        return Preflight { _order: order, level: Pressure::None, commit_left: None };
    }
    let mut reading = read();
    let mut level = level();
    if let Some([left, ..]) = reading {
        let now = step(level, left);
        if now > level {
            // Raise only: lowering stays the once-a-second watch's job,
            // with its hysteresis, so a burst cannot flap the caches.
            LEVEL.store(now as u8, Relaxed);
            level = now;
        }
    }
    if release_first(level, reading.map(|[left, ..]| left), estimate) {
        let [heaps, bytes] = crate::heaps::let_go_empty();
        if heaps > 0 {
            tracing::debug!(
                "world-entry guard: {heaps} empty heaps let go before {what} ({} MB)",
                bytes >> 20
            );
        }
        reading = read().or(reading);
        if let Some([left, ..]) = reading {
            level = step(level, left).max(level);
        }
    }
    if level >= Pressure::Tight {
        let mb = |b: u64| format!("{} MB", b >> 20);
        let left = reading.map_or_else(|| "unknown".to_owned(), |[left, ..]| mb(left));
        let room = crate::cardmem::room().1.map_or_else(|| "unknown".to_owned(), mb);
        tracing::warn!(
            "world-entry guard: {what} with commit {} ({left} left, ~{} MB estimated for the context, card room \
             {room}); reclaimable caches were let go first and no quality setting was changed. If an upscaler \
             proxy/second upscaler is stacked on this one, it claims commit in the same seconds -- removing it \
             or enlarging the page file is what gives this burst room",
            level.name(),
            estimate >> 20
        );
    }
    Preflight { _order: order, level, commit_left: reading.map(|[left, ..]| left) }
}

/// After a creation failed under tight commit: let the reclaimable
/// caches go once more and say so, for the caller's single retry.
pub(crate) fn release_for_retry(what: &str) {
    let [heaps, bytes] = crate::heaps::let_go_empty();
    let left =
        read().map_or_else(|| "unknown".to_owned(), |[left, ..]| format!("{} MB", left >> 20));
    tracing::warn!(
        "world-entry guard: {what} failed under commit pressure; {heaps} empty heaps let go ({} MB, {left} of \
         commit left) and it is retried once, unchanged",
        bytes >> 20
    );
}

/// A creation that still failed: the fallback (dispatches record
/// nothing) disclosed by name with the commit figure, never silently
/// and never as a quality change the player did not choose.
pub(crate) fn failed(what: &str) {
    let left =
        read().map_or_else(|| "unknown".to_owned(), |[left, ..]| format!("{} MB", left >> 20));
    tracing::error!(
        "world-entry guard: {what} could not be made ({left} of commit left); its dispatches record nothing and \
         the output keeps what it had -- no quality setting was changed. A stacked upscaler proxy/second \
         upscaler, or a page file too small for this PC, is the likely cause"
    );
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
    fn a_world_entry_burst_releases_first_only_when_commit_is_short() {
        // The field case: 1.4-1.9 GB left, 2560x1440 XeSS (~236 MB est).
        let est = context_estimate([2560, 1440]);
        assert_eq!(est >> 20, 225);
        assert!(release_first(Pressure::Tight, Some(1_600 * MB), est));
        assert!(release_first(Pressure::Critical, Some(900 * MB), est));
        // Plenty left and no pressure: proceed without touching caches.
        assert!(!release_first(Pressure::None, Some(8_000 * MB), est));
        // No reading (Wine/off): level alone decides, never a refusal.
        assert!(!release_first(Pressure::None, None, est));
        // A burst over half of what is left releases even before the
        // level itself trips (two stacked contexts in the same second).
        assert!(release_first(Pressure::None, Some(400 * MB), est));
        assert!(!release_first(Pressure::None, Some(500 * MB), est));
        // Degenerate sizes estimate to nothing, not a panic.
        assert_eq!(context_estimate([0, 1440]), 0);
        assert_eq!(context_estimate([u32::MAX, u32::MAX]), u64::MAX);
    }

    #[test]
    fn on_by_default_on_windows_and_the_switch_says_it() {
        assert!(on_for(Switch::Auto, false));
        assert!(!on_for(Switch::Auto, true));
        assert!(!on_for(Switch::Off, false));
        assert!(on_for(Switch::On, true));
    }
}
