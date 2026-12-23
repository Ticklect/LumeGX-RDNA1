//! VRAM retention accounting around an upscaler mode change: a census of
//! the card before the title's frame reset takes a new upscaler or render
//! scale, the same census once the new context is made and again as it
//! settles, and the bytes the change retained, attributed to the context
//! generation that was replaced.
//!
//! Why: in two field logs (23-log synthesis, issue N1) cycling the
//! upscaler mode mid-session on 8 GB RDNA1 cards grew the alias pool
//! 783 -> 1,496 -> 2,694 -> 3,408 MB and texture objects 1,399 -> 2,814 MB
//! while streamed/geometry/title-copy pools stayed flat, taking the
//! process to 9.3-11.4 GB against a ~6.6-7.3 GB budget and collapsing
//! frame time (17.8 -> 12.2 fps on a render-size *drop*, then 4-7 fps;
//! lower modes did not recover). The existing card line
//! (`crate::hostmem::second`, every 10 s) shows the climb only after the
//! fact and cannot attribute it to a change, a context, or a pool. This
//! module is the accounting and the pressure trigger only: releasing or
//! reusing the retained placements on context reset is separate work, and
//! nothing here frees a resource, lowers a setting, or refuses a context
//! (the title does not test `ffxCreateContext`'s result, `crate::dlss`
//! `create_context`, so refusing one would break the upscaler rather than
//! defer it).
//!
//! **The census** is `crate::hostmem`'s account on the card (pools and
//! heap free space) plus the system's own figures (use, budget, shared).
//! It is taken at the reset that takes the change (`crate::dlss`
//! `resetting`), when the old context is destroyed and the new one made
//! (`destroy_context` / `create_context`), and from the once-a-second
//! look ([`second`]) about 2 s and 10 s after the change: in the logs the
//! alias pool's jump lands within tens of seconds of the switch, not in
//! the create call itself, so a create-time census alone would miss it.
//!
//! **Retained bytes** are the growth of the pools a mode change can
//! duplicate -- the alias pool, texture objects and title-memory copies
//! ([`SUSPECT`]) -- less an allowance for legitimate growth: switching to
//! a larger render size really does make larger targets, so growth up to
//! the suspect pools' before-bytes scaled by the render-pixel ratio
//! (less one), plus [`SLACK`], is not retention. A switch to a smaller
//! render size or another upscaler at the same size has no allowance:
//! any suspect growth past the slack is retained. Streamed textures are
//! excluded: the title bounds them by its own stream budget and they were
//! flat in both logs.
//!
//! **The warning** is said at the settled census (and early, if the 2 s
//! census is already far past it while the card is over budget) when
//! retained bytes pass [`threshold`]: 128 MiB by default, the same
//! distance past budget at which `crate::cardmem` calls a card full,
//! against retentions of 0.7-2.6 GB in the logs. The line names the
//! change, the replaced and new context generations, the before/after
//! census, the per-pool deltas and the over-budget bytes, so the next
//! field log decides the mechanism instead of suggesting it.
//!
//! **The guard** is behaviour-changing, so it is opt-in
//! (`LARP_RETENTION_GUARD=1`; accounting itself is on unless
//! `LARP_RETENTION_ACCOUNT=0`). When retention past the threshold is
//! detected it requests the kept-mip cache trim (`crate::mips::submission`)
//! at once instead of at its next scheduled look, and charges the retained bytes against
//! optional card placements for [`PRESSURE`]: `crate::cardmem::may_place`
//! and `grow` refuse while the charge stands, so copies go to the PC's
//! memory and streamed-texture heaps do not grow into a card that is
//! already paging. The charge clears early when a census shows the
//! suspect pools back near their before-bytes. It never triggers the
//! texture level drop: that is an image-quality cut, and
//! `crate::cardmem::second` remains its only owner.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::{POOLS, Place, Pool};

/// The pools a mode change can duplicate (module comment), in the order
/// their deltas are named.
const SUSPECT: [Pool; 3] = [Pool::AliasPool, Pool::Textures, Pool::Copies];

/// Growth forgiven on any change: rounding, a sharpening or frame-gen
/// texture remade at the new size, a heap made for the new targets.
const SLACK: u64 = 64 << 20;
/// The default retained-bytes warning threshold (module comment).
const THRESHOLD: u64 = 128 << 20;
/// The early and settled censuses, after the change is taken.
const EARLY: Duration = Duration::from_secs(2);
const SETTLED: Duration = Duration::from_secs(10);
/// How long the guard's charge stands if the suspect pools do not come
/// back down first.
const PRESSURE: Duration = Duration::from_secs(60);

/// Whether the accounting runs (`LARP_RETENTION_ACCOUNT`, on unless `0`
/// or `off`).
fn account_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(
        &ON,
        "LARP_RETENTION_ACCOUNT",
        "upscaler mode-change VRAM retention accounting",
    )
}

/// Whether the guard acts on detected retention (`LARP_RETENTION_GUARD=1`,
/// off by default: it changes where copies are placed).
fn guard_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_opt_in(
        &ON,
        "LARP_RETENTION_GUARD",
        "retention pressure guard on upscaler mode change",
    )
}

/// The retained-bytes threshold: `LARP_RETENTION_THRESHOLD_MB`, else
/// [`THRESHOLD`]. An unreadable or zero value is the default, never a
/// threshold everything passes.
fn threshold() -> u64 {
    static BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        parse_threshold(std::env::var("LARP_RETENTION_THRESHOLD_MB").ok().as_deref())
    })
}

fn parse_threshold(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&mb| mb > 0)
        .map_or(THRESHOLD, |mb| mb.min(1 << 13) << 20)
}

/// One census of the card: the layer's pools on it and its heaps' free
/// space (`crate::hostmem`), and the system's figures (0 where the system
/// reports none).
#[derive(Debug, Clone, Copy, Default)]
struct Census {
    /// Bytes on the card by pool, in [`POOLS`]' order.
    pools: [u64; POOLS.len()],
    free_card: u64,
    streamed_free: u64,
    layer_card: u64,
    system_used: u64,
    budget: u64,
    shared_used: u64,
}

impl Census {
    fn pool(&self, pool: Pool) -> u64 {
        self.pools[pool as usize]
    }

    /// The suspect pools together ([`SUSPECT`]).
    fn suspect(&self) -> u64 {
        SUSPECT.iter().map(|&p| self.pool(p)).sum()
    }

    /// Bytes the system's use is past its budget (0: under, or unknown).
    fn over_budget(&self) -> u64 {
        if self.budget == 0 {
            0
        } else {
            self.system_used.saturating_sub(self.budget)
        }
    }
}

/// Takes a census now. No lock of this module's is held: the account
/// reads the streamed-texture allocator's counts under its lock, and the
/// system figures are a call into the driver.
fn census() -> Census {
    let account = crate::hostmem::now();
    let mut pools = [0u64; POOLS.len()];
    for &pool in &POOLS {
        pools[pool as usize] = account.pools[pool as usize][Place::Card as usize];
    }
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    let (budget, system_used, shared_used) =
        groups.map_or((0, 0, 0), |[own, shared]| (own[0], own[1], shared[1]));
    Census {
        pools,
        free_card: account.free[Place::Card as usize],
        streamed_free: account.streamed_free,
        layer_card: account.total(Place::Card),
        system_used,
        budget,
        shared_used,
    }
}

/// What a census pair says about a change (module comment).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Report {
    suspect_before: u64,
    suspect_after: u64,
    /// Suspect growth less the legitimate-growth allowance and slack.
    retained: u64,
    allowance: u64,
    over_budget: u64,
    system_delta: i64,
    layer_delta: i64,
}

impl Report {
    fn past(&self, threshold: u64) -> bool {
        self.retained > threshold
    }
}

/// The legitimate-growth allowance for a render-scale change
/// `from_scale` -> `to_scale` on suspect bytes `before`: the before
/// bytes scaled by the render-pixel ratio less one, and nothing for a
/// smaller or equal size or an unreadable scale.
fn allowance(before: u64, from_scale: f32, to_scale: f32) -> u64 {
    if !(from_scale.is_finite()
        && to_scale.is_finite()
        && from_scale > 0.0
        && to_scale > from_scale)
    {
        return 0;
    }
    let ratio = f64::from(to_scale / from_scale);
    let grown = before as f64 * (ratio * ratio - 1.0);
    if grown.is_finite() && grown > 0.0 {
        grown.min(u64::MAX as f64) as u64
    } else {
        0
    }
}

fn evaluate(before: &Census, after: &Census, from_scale: f32, to_scale: f32) -> Report {
    let (suspect_before, suspect_after) = (before.suspect(), after.suspect());
    let allowance = allowance(suspect_before, from_scale, to_scale);
    let growth = suspect_after.saturating_sub(suspect_before);
    Report {
        suspect_before,
        suspect_after,
        retained: growth.saturating_sub(allowance).saturating_sub(SLACK),
        allowance,
        over_budget: after.over_budget(),
        system_delta: after.system_used as i64 - before.system_used as i64,
        layer_delta: after.layer_card as i64 - before.layer_card as i64,
    }
}

/// One side of a change: the upscaler answering and the render scale.
#[derive(Debug, Clone, Copy)]
struct Side {
    kind: &'static str,
    scale: f32,
}

/// A context generation, for attribution: its number in this run, the
/// upscaler it was made for and the sizes it was made with.
#[derive(Debug, Clone, Copy)]
struct Generation {
    number: u64,
    kind: &'static str,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
}

/// A change being accounted: its before census and which deferred
/// censuses are still owed.
struct Pending {
    from: Side,
    to: Side,
    before: Census,
    began: Instant,
    /// The generation the change replaced and the one made for it, as
    /// far as they have been seen.
    replaced: Option<Generation>,
    made: Option<Generation>,
    destroyed: bool,
    early_said: bool,
    /// The guard already acted on the early census.
    guard_acted: bool,
}

#[derive(Default)]
struct State {
    /// Contexts made in this run; the last one's generation.
    generations: u64,
    last: Option<Generation>,
    pending: Option<Pending>,
    /// The guard's charge: the suspect bytes before the change that
    /// raised it, the retained bytes charged, and when it lapses.
    pressure: Option<(u64, u64, Instant)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    generations: 0,
    last: None,
    pending: None,
    pressure: None,
});
/// Optional placements the guard refused under a charge, since the start.
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// The guard charge's deadline, milliseconds from [`START`], for
/// [`guard_blocks_optional`] without the state lock (0: no charge).
static CHARGE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Changes accounted, warnings said, guard charges raised.
static CHANGES: AtomicU64 = AtomicU64::new(0);
static WARNINGS: AtomicU64 = AtomicU64::new(0);
static CHARGES: AtomicU64 = AtomicU64::new(0);

fn mb(bytes: u64) -> u64 {
    bytes >> 20
}

fn signed_mb(bytes: i64) -> i64 {
    bytes / (1 << 20)
}

/// The per-pool deltas of `after` against `before`, largest growth
/// first, at most five, as `alias pool, shared +713 MB` pieces.
fn deltas(before: &Census, after: &Census) -> String {
    let mut rows: Vec<(Pool, i64)> = POOLS
        .iter()
        .map(|&p| (p, after.pool(p) as i64 - before.pool(p) as i64))
        .filter(|&(_, d)| d.abs() >= (1 << 20))
        .collect();
    rows.sort_by_key(|&(_, d)| std::cmp::Reverse(d));
    if rows.is_empty() {
        return "no pool moved by 1 MB".to_owned();
    }
    rows.iter()
        .take(5)
        .map(|&(p, d)| format!("{} {:+} MB", p.name(), signed_mb(d)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn generation_line(g: Option<Generation>) -> String {
    g.map_or_else(
        || "none seen".to_owned(),
        |g| {
            format!(
                "generation {} ({}, max render {}x{}, max upscale {}x{})",
                g.number, g.kind, g.max_render[0], g.max_render[1], g.max_upscale[0], g.max_upscale[1]
            )
        },
    )
}

fn census_line(when: &str, c: &Census) -> String {
    format!(
        "{when}: system {} MB of a {} MB budget ({} MB over, shared {} MB), layer {} MB on the card \
         (alias pool {} MB, texture objects {} MB, title copies {} MB, streamed {} MB, free in heaps {} MB          of it streamed textures' {} MB)",
        mb(c.system_used),
        mb(c.budget),
        mb(c.over_budget()),
        mb(c.shared_used),
        mb(c.layer_card),
        mb(c.pool(Pool::AliasPool)),
        mb(c.pool(Pool::Textures)),
        mb(c.pool(Pool::Copies)),
        mb(c.pool(Pool::Streamed)),
        mb(c.free_card),
        mb(c.streamed_free),
    )
}

/// The title's frame reset is taking a new upscaler or render scale
/// (`crate::dlss::resetting`, only where the choice changed): the before
/// census, and the change is accounted from here. A second change while
/// one is still settling replaces it, said in the log: its before census
/// is the first change's after state, so retention is attributed to the
/// latest change and the earlier one's settled census is lost -- the
/// mode-cycling case in the logs, where each switch added its own.
pub(crate) fn mode_change(
    from_kind: &'static str,
    from_scale: f32,
    to_kind: &'static str,
    to_scale: f32,
) {
    if !account_on() {
        return;
    }
    let before = census();
    let mut state = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(old) = &state.pending {
        tracing::info!(
            "upscaler retention: a further mode change ({} scale {:.3} -> {} scale {:.3}) before the last \
             settled; accounting restarts from here",
            old.from.kind,
            old.from.scale,
            old.to.kind,
            old.to.scale,
        );
    }
    CHANGES.fetch_add(1, Relaxed);
    tracing::info!(
        "upscaler retention: mode change {} scale {:.3} -> {} scale {:.3}; {}",
        from_kind,
        from_scale,
        to_kind,
        to_scale,
        census_line("before", &before),
    );
    let replaced = state.last;
    state.pending = Some(Pending {
        from: Side {
            kind: from_kind,
            scale: from_scale,
        },
        to: Side {
            kind: to_kind,
            scale: to_scale,
        },
        before,
        began: Instant::now(),
        replaced,
        made: None,
        destroyed: false,
        early_said: false,
        guard_acted: false,
    });
}

/// The title destroyed its FidelityFX context (`crate::dlss`
/// `destroy_context`, after the drop): if a change is being accounted,
/// the census as the old context goes, so a suspect pool that does not
/// fall here is retention the new context is then blamed for only by
/// comparison.
pub(crate) fn context_destroyed() {
    if !account_on() {
        return;
    }
    let after = census();
    let mut state = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(pending) = &mut state.pending else {
        return;
    };
    if pending.destroyed {
        return;
    }
    pending.destroyed = true;
    let report = evaluate(
        &pending.before,
        &after,
        pending.from.scale,
        pending.to.scale,
    );
    tracing::info!(
        "upscaler retention: old context destroyed (generation {}); {}; suspect pools {} -> {} MB",
        pending.replaced.map_or(0, |g| g.number),
        census_line("at destroy", &after),
        mb(report.suspect_before),
        mb(report.suspect_after),
    );
}

/// The title made a FidelityFX context (`crate::dlss` `create_context`):
/// its generation, and the census as it is admitted. With the guard's
/// charge standing the context is still made (module comment); the
/// charge is said here so the admission is in the log with its price.
pub(crate) fn context_created(kind: &'static str, max_render: [u32; 2], max_upscale: [u32; 2]) {
    if !account_on() {
        return;
    }
    let after = census();
    let mut state = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.generations += 1;
    let generation = Generation {
        number: state.generations,
        kind,
        max_render,
        max_upscale,
    };
    state.last = Some(generation);
    if let Some((_, charged, _)) = state.pressure {
        tracing::warn!(
            "upscaler retention: context generation {} ({kind}) admitted while {} MB of retained bytes are \
             charged against optional card placements (LARP_RETENTION_GUARD); the context is made all the \
             same, refusing it would break the upscaler",
            generation.number,
            mb(charged),
        );
    }
    let Some(pending) = &mut state.pending else {
        return;
    };
    if pending.made.is_some() {
        return;
    }
    pending.made = Some(generation);
    let report = evaluate(
        &pending.before,
        &after,
        pending.from.scale,
        pending.to.scale,
    );
    tracing::info!(
        "upscaler retention: new context generation {} ({kind}, max render {}x{}, max upscale {}x{}); {}; \
         suspect pools {} -> {} MB, retained so far {} MB",
        generation.number,
        max_render[0],
        max_render[1],
        max_upscale[0],
        max_upscale[1],
        census_line("at create", &after),
        mb(report.suspect_before),
        mb(report.suspect_after),
        mb(report.retained),
    );
}

/// What [`second`] decided, acted on with no lock of this module's held.
enum Act {
    Nothing,
    /// Say the early or settled report; `settled` ends the accounting.
    Report {
        pending: Box<Pending>,
        after: Census,
        report: Report,
        settled: bool,
    },
    /// The guard's charge cleared (suspect pools back down, or lapsed).
    Cleared {
        charged: u64,
        lapsed: bool,
    },
}

/// Once a second (`crate::hostmem::second`): the deferred censuses of a
/// change being accounted, and the guard charge's clearing. Costs a
/// census only while a change is settling or a charge stands.
pub(crate) fn second() {
    if !account_on() {
        return;
    }
    let act = {
        let mut state = STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        // A settling change is reported before the charge is looked at:
        // its census is the one that re-raises or replaces the charge,
        // and deferring it to the charge's lapse would date it a minute
        // late against a stale baseline.
        let settling_due = state.pending.as_ref().is_some_and(|pending| {
            let elapsed = now.duration_since(pending.began);
            elapsed >= SETTLED || (elapsed >= EARLY && !pending.early_said)
        });
        if settling_due {
            let pending = state.pending.as_ref().expect("checked above");
            let elapsed = now.duration_since(pending.began);
            if elapsed >= SETTLED {
                let pending = Box::new(state.pending.take().expect("checked above"));
                drop(state);
                let after = census();
                let report = evaluate(
                    &pending.before,
                    &after,
                    pending.from.scale,
                    pending.to.scale,
                );
                Act::Report {
                    pending,
                    after,
                    report,
                    settled: true,
                }
            } else {
                let mut pending = state.pending.take().expect("checked above");
                pending.early_said = true;
                let before = pending.before;
                let began = pending.began;
                let (from, to) = (pending.from.scale, pending.to.scale);
                state.pending = Some(pending);
                drop(state);
                let after = census();
                let report = evaluate(&before, &after, from, to);
                // The early census is said only where it already warns;
                // the settled one is always said. Re-take the pending
                // change for the report without ending its accounting.
                let mut state = STATE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.pending.as_ref().is_some_and(|p| p.began == began) {
                    let pending = Box::new(state.pending.take().expect("checked above"));
                    Act::Report {
                        pending,
                        after,
                        report,
                        settled: false,
                    }
                } else {
                    Act::Nothing
                }
            }
        } else if let Some((baseline, charged, until)) = state.pressure {
            if now >= until {
                state.pressure = None;
                CHARGE_UNTIL_MS.store(0, Relaxed);
                Act::Cleared {
                    charged,
                    lapsed: true,
                }
            } else if state.pending.is_none() {
                // Cleared early only with no change settling: that
                // change's own census is the one that matters, and its
                // report re-raises or replaces the charge.
                drop(state);
                let after = census();
                let mut state = STATE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match state.pressure {
                    Some((b, c, u))
                        if b == baseline
                            && c == charged
                            && u == until
                            && after.suspect() <= baseline + threshold() / 2 =>
                    {
                        state.pressure = None;
                        CHARGE_UNTIL_MS.store(0, Relaxed);
                        Act::Cleared {
                            charged,
                            lapsed: false,
                        }
                    }
                    _ => Act::Nothing,
                }
            } else {
                Act::Nothing
            }
        } else {
            Act::Nothing
        }
    };
    match act {
        Act::Nothing => {}
        Act::Cleared { charged, lapsed } => {
            tracing::info!(
                "upscaler retention: the guard's charge of {} MB {} ({} optional placements refused under it, \
                 LARP_RETENTION_GUARD)",
                mb(charged),
                if lapsed {
                    "lapsed"
                } else {
                    "cleared, the suspect pools came back down"
                },
                REFUSED.load(Relaxed),
            );
        }
        Act::Report {
            pending,
            after,
            report,
            settled,
        } => {
            let threshold = threshold();
            let warn = report.past(threshold);
            let early_alarm =
                !settled && report.retained > threshold.saturating_mul(2) && report.over_budget > 0;
            if settled || warn {
                let line = format!(
                    "upscaler retention: {} census for {} scale {:.3} -> {} scale {:.3} ({} -> {}): retained {} MB past an allowance of {} MB and {} MB of slack; suspect pools {} -> \
                     {} MB; {}; system {:+} MB, layer {:+} MB; pool deltas: {}",
                    if settled { "settled" } else { "early" },
                    pending.from.kind,
                    pending.from.scale,
                    pending.to.kind,
                    pending.to.scale,
                    generation_line(pending.replaced),
                    generation_line(pending.made),
                    mb(report.retained),
                    mb(report.allowance),
                    mb(SLACK),
                    mb(report.suspect_before),
                    mb(report.suspect_after),
                    census_line("after", &after),
                    signed_mb(report.system_delta),
                    signed_mb(report.layer_delta),
                    deltas(&pending.before, &after),
                );
                if warn {
                    WARNINGS.fetch_add(1, Relaxed);
                    tracing::warn!(
                        "{line}; past the {} MB threshold (LARP_RETENTION_THRESHOLD_MB): the card holds the \
                         earlier placement's memory beside the new one, which is the mode-change collapse of \
                         the field logs{}",
                        mb(threshold),
                        if guard_on() {
                            "; the guard triggers the quality-neutral pressure paths and charges the retained \
                             bytes against optional card placements (LARP_RETENTION_GUARD)"
                        } else {
                            "; LARP_RETENTION_GUARD=1 would trigger the quality-neutral pressure paths and charge \
                             the retained bytes against optional card placements"
                        },
                    );
                } else {
                    tracing::info!("{line}");
                }
            }
            // The guard acts at the settled census, or early where the
            // card is already paging on twice the threshold: waiting the
            // full settle then only pages longer. Once per change.
            let mut pending = *pending;
            if warn && guard_on() && (settled || early_alarm) && !pending.guard_acted {
                pending.guard_acted = true;
                raise_charge(report.suspect_before, report.retained);
            }
            if !settled {
                // Accounting continues to the settled census, unless a
                // newer change replaced this one while the census ran.
                let mut state = STATE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.pending.is_none() {
                    state.pending = Some(pending);
                }
            }
        }
    }
}

/// Raises (or replaces) the guard's charge and triggers the existing
/// kept-mip trim at once (module comment). No lock of this module is held
/// across that call: the trim takes the mip handles' lock and looks at the card.
fn raise_charge(baseline_suspect: u64, retained: u64) {
    {
        let mut state = STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pressure = Some((baseline_suspect, retained, Instant::now() + PRESSURE));
        CHARGE_UNTIL_MS.store(now_ms() + PRESSURE.as_millis() as u64, Relaxed);
    }
    CHARGES.fetch_add(1, Relaxed);
    crate::mips::submission();
    tracing::warn!(
        "upscaler retention: guard charged {} MB against optional card placements for {} s or until the \
         suspect pools return near {} MB; requested the kept-mip cache trim (LARP_RETENTION_GUARD; no texture level is taken off)",
        mb(retained),
        PRESSURE.as_secs(),
        mb(baseline_suspect),
    );
}

/// Whether an optional card placement is refused under the guard's
/// charge (`crate::cardmem::may_place` / `grow`): only with the guard
/// on and a charge standing. Counted; the total is said when the charge
/// clears.
pub(crate) fn guard_blocks_optional() -> bool {
    if !guard_on() {
        return false;
    }
    let until = CHARGE_UNTIL_MS.load(Relaxed);
    let blocked = until != 0 && now_ms() < until;
    if blocked {
        REFUSED.fetch_add(1, Relaxed);
    }
    blocked
}

/// For the card's line, if anything was accounted: changes, warnings and
/// guard charges this run.
pub(crate) fn counts() -> Option<String> {
    let (changes, warnings, charges) = (
        CHANGES.load(Relaxed),
        WARNINGS.load(Relaxed),
        CHARGES.load(Relaxed),
    );
    (changes > 0).then(|| {
        format!(
            "upscaler mode changes accounted {changes}, retention warnings {warnings}, guard charges {charges} \
             (LARP_RETENTION_ACCOUNT)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn census_with(alias: u64, textures: u64, copies: u64, used: u64, budget: u64) -> Census {
        let mut c = Census {
            system_used: used,
            budget,
            ..Default::default()
        };
        c.pools[Pool::AliasPool as usize] = alias;
        c.pools[Pool::Textures as usize] = textures;
        c.pools[Pool::Copies as usize] = copies;
        c.layer_card = alias + textures + copies;
        c
    }

    const MB: u64 = 1 << 20;

    #[test]
    fn the_field_collapse_is_retained_on_a_render_size_drop() {
        // Log A of the synthesis (anonymised): quality -> performance,
        // alias pool 783 -> 1,496 MB, texture objects flat, own use
        // 6,918 -> 7,659 MB of a 6,566 MB budget.
        let before = census_with(783 * MB, 1399 * MB, 800 * MB, 6918 * MB, 6566 * MB);
        let after = census_with(1496 * MB, 1430 * MB, 800 * MB, 7659 * MB, 6566 * MB);
        let report = evaluate(&before, &after, 0.667, 0.5);
        assert_eq!(
            report.allowance, 0,
            "a smaller render size earns no allowance"
        );
        assert_eq!(report.retained, (713 + 31) * MB - SLACK);
        assert!(report.past(THRESHOLD));
        assert_eq!(report.over_budget, (7659 - 6566) * MB);
    }

    #[test]
    fn a_larger_render_size_earns_its_growth() {
        // Quality -> native: suspect pools grow by the pixel ratio
        // (1/0.667)^2 ~= 2.25, which is the new targets, not retention.
        let before = census_with(800 * MB, 1400 * MB, 800 * MB, 6000 * MB, 7000 * MB);
        let grown = (3000.0 * (1.0f64 / 0.667).powi(2)) as u64 * MB;
        let after = census_with(grown / 3, grown / 3, grown / 3, 9000 * MB, 7000 * MB);
        let report = evaluate(&before, &after, 0.667, 1.0);
        assert_eq!(report.retained, 0);
        assert!(!report.past(THRESHOLD));
    }

    #[test]
    fn duplication_past_the_allowance_is_still_retained() {
        // Native again after cycling: growth far past the ratio.
        let before = census_with(783 * MB, 1399 * MB, 800 * MB, 6918 * MB, 6566 * MB);
        let after = census_with(3408 * MB, 2814 * MB, 876 * MB, 11433 * MB, 6558 * MB);
        let report = evaluate(&before, &after, 0.667, 1.0);
        // The allowance is deliberately generous (every suspect pool
        // scaled by the full pixel ratio), so this under-reports the
        // duplication; it still warns. Scale-down and same-size
        // changes, the collapse trigger in the logs, have no allowance
        // and are exact.
        assert!(
            report.retained > 256 * MB,
            "retained {} MB",
            report.retained >> 20
        );
        assert!(report.past(THRESHOLD));
    }

    #[test]
    fn a_clean_same_size_family_switch_retains_nothing() {
        let before = census_with(836 * MB, 1353 * MB, 710 * MB, 7107 * MB, 6626 * MB);
        let after = census_with(850 * MB, 1360 * MB, 715 * MB, 7150 * MB, 6626 * MB);
        let report = evaluate(&before, &after, 0.667, 0.667);
        assert_eq!(report.retained, 0, "growth inside the slack");
    }

    #[test]
    fn streamed_growth_is_not_retention() {
        // The title's streaming filling its budget after a change is its
        // own demand, flat in both field logs.
        let mut before = census_with(800 * MB, 1400 * MB, 800 * MB, 6000 * MB, 7000 * MB);
        let mut after = before;
        before.pools[Pool::Streamed as usize] = 700 * MB;
        after.pools[Pool::Streamed as usize] = 1700 * MB;
        assert_eq!(evaluate(&before, &after, 0.667, 0.5).retained, 0);
    }

    #[test]
    fn allowance_rejects_unreadable_scales() {
        assert_eq!(allowance(1000 * MB, 0.0, 1.0), 0);
        assert_eq!(allowance(1000 * MB, f32::NAN, 1.0), 0);
        assert_eq!(allowance(1000 * MB, 0.5, f32::INFINITY), 0);
        assert_eq!(allowance(1000 * MB, 1.0, 0.5), 0);
        assert_eq!(allowance(1000 * MB, 0.5, 0.5), 0);
        assert!(allowance(1000 * MB, 0.5, 1.0) > 2900 * MB);
    }

    #[test]
    fn the_threshold_env_is_mb_and_never_zero() {
        assert_eq!(parse_threshold(None), THRESHOLD);
        assert_eq!(parse_threshold(Some("0")), THRESHOLD);
        assert_eq!(parse_threshold(Some("lots")), THRESHOLD);
        assert_eq!(parse_threshold(Some(" 256 ")), 256 * MB);
        assert_eq!(parse_threshold(Some("18446744073709551615")), 8 << 30);
    }

    #[test]
    fn no_budget_is_no_over_budget() {
        let c = census_with(0, 0, 0, 9000 * MB, 0);
        assert_eq!(c.over_budget(), 0);
    }
}
