//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice; on a card that stays full,
//!   or stalls near its budget (the layer waiting on it while the system
//!   pages its memory, [NEAR]), the layer takes a level off by itself, for
//!   the run ([`second`]); only under the opt-in `LARP_TEXTURE_RESTORE=1`
//!   (off by default, `crate::texture_restore`) may such a level be given
//!   back after sustained ample room, never the player's own drop and
//!   never above the title's choice;
//! - the rest is required and is never refused.
//!
//! **Pressure, after admission** (G3-01/G3-04). Admission alone cannot
//! answer a budget that shrinks or required pools that arrive after copies
//! filled the allowance during load, so a controller ([`Stage`]) watches
//! the use against the target with grace and hysteresis: sustained over
//! target first releases held-free memory (empty card heaps, idle sparse
//! chunks, spare command allocators, idle upload memory), and only if the
//! card stays over does it demote cold placeable copies, byte-capped a
//! frame, to be remade in the PC's memory on next use. A budget shrink
//! while over target shortens the grace instead of drifting. Nothing
//! required, owned or in flight is touched, and no picture changes: a
//! demoted copy holds title memory's bytes and is refreshed as before.
//! `LARP_PRESSURE_DEMOTE=0` leaves the controller at calm (admission and
//! the kept trim as before).
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]) and, at info, with the card's line ([`pressure_line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// Under this budget of the card's memory the layer takes a card for a small
/// one (`crate::heaps`' card heaps, [`reserve_second`]): the 4 to 8 GB cards
/// and a 10 GB card, whose budget is about 9 GiB; not 12 GB and larger.
pub(crate) const SMALL_CARD: u64 = 10 << 30;

/// The layer's budget of the card's memory from the system's `system` (0:
/// not known): the launch's (`--card-budget`, [`ask`]) where it is lower or
/// the system's is not known.
pub(crate) fn layer_budget(system: u64) -> u64 {
    budget_of(system, ASKED.load(Relaxed))
}

/// The lower of the system's budget `system` and the launch's `asked`, 0 being neither.
fn budget_of(system: u64, asked: u64) -> u64 {
    if asked != 0 && (system == 0 || asked < system) { asked } else { system }
}

/// The layer's budget of the card's memory at the start (the host's own
/// figure, the launch's where lower; 0: not known, or no host yet): what
/// fixed overheads are sized by, once, where they are made
/// ([`table_arena_pages`], [`scratch_spare_bytes`]).
/// A budget that later shrinks does not resize them; the margin in
/// [`Figures::target`] is for that.
pub(crate) fn start_budget() -> u64 {
    crate::host::host().map_or(0, |h| layer_budget(h.caps.local_budget))
}

/// Pages of the published-table arena (`crate::tabledirect`, 8 KiB pages)
/// for a card budget of `budget` bytes (0: not known), `asked` being
/// `LARP_TABLE_ARENA_PAGES` where set. The flat 8,192 pages (64 MiB) were
/// about a tenth taken at their peak in a 6 GB card's log (810 pages);
/// 4,096 pages (32 MiB) is still five times that peak, 2,048 (16 MiB) on
/// a 4 GB card two and a half times, and a publish with no page free
/// falls back to building the list at the bind, so a smaller arena costs
/// CPU at worst, never a wrong picture. A large or unknown budget keeps
/// the old size.
pub(crate) fn table_arena_pages(budget: u64, asked: Option<u64>) -> u32 {
    if let Some(pages) = asked {
        return pages.clamp(512, 16_384) as u32;
    }
    match budget {
        0 => 8_192,
        b if b >= 9 << 30 => 8_192,
        b if b >= 9 << 29 => 4_096,
        _ => 2_048,
    }
}

/// Bytes of list scratch chunks kept while no list holds them
/// (`crate::host`'s spare pool) for a card budget of `budget` bytes (0:
/// not known), `asked_mb` being `LARP_SCRATCH_SPARE_MB` where set. The
/// spare is idle by definition: past the cap a chunk is freed and the
/// next list makes its own, so a smaller cap on a small card trades a
/// bounded number of chunk makings for card memory held for nothing. A
/// large or unknown budget keeps the old 128 MiB.
pub(crate) fn scratch_spare_bytes(budget: u64, asked_mb: Option<u64>) -> u64 {
    if let Some(mb) = asked_mb {
        return mb.clamp(4, 512) << 20;
    }
    match budget {
        0 => 128 << 20,
        b if b >= 9 << 30 => 128 << 20,
        b if b >= 9 << 29 => 64 << 20,
        _ => 32 << 20,
    }
}

/// The mesh-record capacity is part of the draw's admission limit, not just
/// a cache size. Keep the established capacity at every budget unless the
/// operator explicitly overrides it. Some dispatches cannot be split.
pub(crate) fn mesh_half_bytes(asked_mb: Option<u64>) -> u64 {
    asked_mb.unwrap_or(128).clamp(16, 1024) << 20
}

/// Whether the card's memory is reserved for the process ([`reserve_second`]) with
/// `LARP_VRAM_RESERVE` `switch`, on a host whose card memory is the PC's (`uma`: never) and
/// with the layer's budget at the start `budget` (0: not known): `auto` on a small card
/// ([`SMALL_CARD`]), `1` on any card of its own memory, `0` never (as before).
fn reserve_for(switch: crate::caps::Switch, uma: bool, budget: u64) -> bool {
    use crate::caps::Switch;
    match switch {
        _ if uma => false,
        Switch::Off => false,
        Switch::On => true,
        Switch::Auto => budget != 0 && budget < SMALL_CARD,
    }
}

/// What to reserve: the layer's `budget`, at most what the system says can still be reserved
/// (`available`) or holds for the process already (`current`, ours to keep: should the system
/// count what can be reserved net of it, the next look does not take it down).
fn reserve_target(available: u64, current: u64, budget: u64) -> u64 {
    available.max(current).min(budget)
}

/// A change of the reservation's target this large, or the system holding this much less than
/// it, sets it again ([`reserve_due`]): the budget moves by tens of MB a second while the title
/// streams, and a set is a call into the system's video memory manager.
const RESERVE_STEP: u64 = 64 << 20;
/// Refusals in a row after which the reservation is not asked again.
const RESERVE_TRIES: u32 = 3;

/// Whether the reservation is set again for `target`: none set yet (`set`), the target moved by
/// [`RESERVE_STEP`] since it was set, or the system holds that much less (`current`). A target
/// of 0 (nothing can be reserved) leaves what is held.
fn reserve_due(target: u64, set: Option<u64>, current: u64) -> bool {
    target != 0 && set.is_none_or(|s| s.abs_diff(target) >= RESERVE_STEP || current.saturating_add(RESERVE_STEP) <= target)
}

/// The reservation's state: whether it is made (`None` until the first look), what was last
/// set, refusals in a row.
struct Reservation {
    on: Option<bool>,
    set: Option<u64>,
    refused: u32,
}

static RESERVATION: Mutex<Reservation> = Mutex::new(Reservation { on: None, set: None, refused: 0 });

/// Once a second (`crate::hostmem` `second`), with the system's figures of the card's own memory
/// for the process, `own` (budget, use, can still be reserved, reserved): on a small card the
/// layer's budget is reserved as the process's own (`IDXGIAdapter3::SetVideoMemoryReservation`).
/// The system's budget for the process does not go under its reservation, and memory under it is
/// the last the system moves to the PC's when others want the card: a spike past the budget no
/// longer leaves part of the layer's memory in the PC's after the use is back under it. Set again
/// when the target moves ([`reserve_due`]); a refusal is said once and the run goes on, and after
/// [`RESERVE_TRIES`] in a row it is not asked again. `LARP_VRAM_RESERVE=0`: nothing is asked.
pub(crate) fn reserve_second(own: [u64; 4]) {
    let Some(host) = crate::host::host() else { return };
    let mut r = RESERVATION.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let on = *r.on.get_or_insert_with(|| {
        let budget = layer_budget(host.caps.local_budget);
        let switch = crate::caps::Switch::from_env_or("LARP_VRAM_RESERVE", crate::caps::Switch::Auto);
        let on = reserve_for(switch, host.caps.uma, budget);
        crate::caps::said(
            "the card's memory reserved for this process (LARP_VRAM_RESERVE)",
            "LARP_VRAM_RESERVE",
            on,
            &if host.caps.uma {
                "the card's memory is the PC's".to_owned()
            } else {
                format!(
                    "a budget of {} MB, {} {} MB",
                    budget >> 20,
                    if budget != 0 && budget < SMALL_CARD { "under" } else { "not under" },
                    SMALL_CARD >> 20
                )
            },
        );
        on
    });
    if !on || r.refused >= RESERVE_TRIES {
        return;
    }
    let [system, _, available, current] = own;
    let budget = layer_budget(system);
    let target = reserve_target(available, current, budget);
    if !reserve_due(target, r.set, current) {
        return;
    }
    match host.reserve_video_memory(target) {
        Ok(()) => {
            let held = host.video_memory_groups().map_or(target, |[own, _]| own[3]);
            let line = format!(
                "card memory: {} MB of the card's own reserved for this process (LARP_VRAM_RESERVE): asked {} MB, the system \
                 could reserve {} MB, the budget {} MB (the system's {} MB), held before {} MB",
                held >> 20,
                target >> 20,
                available >> 20,
                budget >> 20,
                system >> 20,
                current >> 20
            );
            if r.set.is_none() {
                tracing::info!("{line}");
            } else {
                tracing::debug!("{line}");
            }
            (r.set, r.refused) = (Some(target), 0);
        }
        Err(e) => {
            r.refused += 1;
            if r.refused == 1 || r.refused == RESERVE_TRIES {
                tracing::warn!(
                    "card memory: the system refused to reserve {} MB of the card's own for this process ({e}; it could \
                     reserve {} MB, {} MB held){}",
                    target >> 20,
                    available >> 20,
                    current >> 20,
                    if r.refused == RESERVE_TRIES { "; not asked again" } else { "; the run goes on" }
                );
            }
        }
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// The most use at which a placeable copy is still admitted to the card
/// for a `budget` (G3-04). Reserve a quarter on small budgets, 1,280 MiB
/// between 5,120 and 6,400 MiB, then a fifth on larger budgets. The
/// required pools arriving after load (targets, alias pool, pipelines)
/// are sized by the title and the output, not by the card.
fn admit_limit(budget: u64) -> u64 {
    // Smooth, no cliff at any budget: a quarter, floored by a fifth and
    // capped at the least reserve. 5,072 MB reserves 1,268; 7,050
    // reserves its fifth (1,410) as before; a 4 GB card's budget
    // reserves a quarter where it needs it most.
    let reserve = (budget / 5).max((budget / 4).min(ADMIT_RESERVE_LEAST));
    budget.saturating_sub(reserve)
}
/// Plateau between the small-budget quarter and large-budget fifth reserves.
const ADMIT_RESERVE_LEAST: u64 = 1280 << 20;

/// How hard the card-pressure controller is pressing (module comment).
/// Ordered: each stage does everything the one below it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Stage {
    /// At or under the target, or only briefly over it (a load, a scene
    /// change): admission and the kept trim only.
    Calm = 0,
    /// Sustained over the target: held-free memory is released (empty
    /// card heaps incl. the spare, idle sparse chunks unmapped, spare
    /// command allocators dropped, idle upload memory let go early).
    HeldFree = 1,
    /// Still over after that had its chance, or past the budget itself:
    /// cold placeable copies are demoted too, byte-capped a frame.
    Demote = 2,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Calm => "calm",
            Stage::HeldFree => "held-free release",
            Stage::Demote => "demotion",
        }
    }
}

/// Milliseconds sustained over the target before held-free release, and
/// before demotion. A load passes the target for a moment; paging is a
/// cliff measured in seconds (the field data in [FULL_PAST]), so the
/// grace is short against a session and long against a spike. Past the
/// budget itself the demotion grace is the shorter one.
const HELD_FREE_AFTER_MS: u64 = 1_000;
const DEMOTE_AFTER_MS: u64 = 3_000;
const DEMOTE_PAST_BUDGET_MS: u64 = 1_000;
/// Milliseconds back under the exit line before a stage is left: the
/// hysteresis that keeps a use hovering at the target from releasing and
/// remaking the same memory every few frames.
const LEAVE_AFTER_MS: u64 = 2_000;
/// A budget shrink of at least this while over the target shortens the
/// grace to [`SHRINK_GRACE_MS`]: the room the copies were admitted into
/// is gone, and waiting the full grace only pages meanwhile (G3-04).
/// Shrink trigger: budget/256, floored at 16 MiB.
fn shrink_least(budget: u64) -> u64 {
    (budget / 256).max(16 << 20)
}
const SHRINK_GRACE_MS: u64 = 200;

/// The card-pressure controller's state. Stepped once a look
/// ([`lock_look`]) with the figures and the milliseconds since the last
/// look; pure but for the counters its caller keeps, so the staging,
/// grace, hysteresis and shrink rules are unit-tested.
#[derive(Debug)]
struct Controller {
    stage: Stage,
    /// Milliseconds in a row over the target (and, of those, past the
    /// budget), and back under the current stage's exit line.
    over_ms: u64,
    past_ms: u64,
    under_ms: u64,
    /// The last budget seen (0: none yet) and the shrink not yet answered:
    /// bytes the budget fell while over the target, capped, decaying once
    /// back under it.
    budget: u64,
    shrink_debt: u64,
    /// A shrink seen while under target, and how long ago (ms): if use
    /// crosses the target within the window, it becomes debt — copies
    /// admitted into the old room are stranded either way.
    recent_shrink: u64,
    recent_shrink_ms: u64,
    /// Milliseconds at Demote while still over target, and whether
    /// non-convergence was escalated this episode.
    demote_ms: u64,
    escalated: bool,
    /// The time-over-target integral since the last line, in MB·ms: how
    /// much paging exposure there was, not just whether (STUTTER-03).
    integral_mb_ms: u64,
    /// The demotion token bucket, in bytes (negative: overshoot debt a
    /// single large copy charged), and when it was last refilled. Per
    /// second, not per frame: paging frames are slow exactly when
    /// reclaim is urgent, and fast frames must not get a huge budget.
    bucket: i64,
    bucket_at: Option<std::time::Instant>,
}

impl Controller {
    const NEW: Controller = Controller {
        stage: Stage::Calm,
        over_ms: 0,
        past_ms: 0,
        under_ms: 0,
        budget: 0,
        shrink_debt: 0,
        recent_shrink: 0,
        recent_shrink_ms: 0,
        demote_ms: 0,
        escalated: false,
        integral_mb_ms: 0,
        bucket: 0,
        bucket_at: None,
    };

    /// One look: `f` the figures, `dt_ms` since the last look (clamped by
    /// the caller, so a suspended title does not wake to a full grace
    /// already spent). The stage after it; a change is the caller's to say.
    fn step(&mut self, f: Figures, dt_ms: u64) -> Stage {
        if self.budget != 0 && f.budget < self.budget {
            let fell = self.budget - f.budget;
            if f.used > f.target() {
                self.shrink_debt = self.shrink_debt.saturating_add(fell).min(f.budget / 8);
            } else {
                self.recent_shrink = self.recent_shrink.saturating_add(fell);
                self.recent_shrink_ms = 0;
            }
        }
        self.recent_shrink_ms = self.recent_shrink_ms.saturating_add(dt_ms);
        if self.recent_shrink_ms > 10_000 {
            self.recent_shrink = 0;
        }
        if f.used > f.target() && self.recent_shrink > 0 {
            self.shrink_debt = self
                .shrink_debt
                .saturating_add(self.recent_shrink)
                .min(f.budget / 8);
            self.recent_shrink = 0;
        }
        self.budget = f.budget;
        let over = f.used.saturating_sub(f.target());
        self.integral_mb_ms = self
            .integral_mb_ms
            .saturating_add((over >> 20).saturating_mul(dt_ms));
        if over > 0 {
            self.over_ms = self.over_ms.saturating_add(dt_ms);
            self.under_ms = 0;
            if f.used > f.budget {
                self.past_ms = self.past_ms.saturating_add(dt_ms);
            } else {
                self.past_ms = 0;
            }
            // A shrink while over: most of the entry grace is already
            // spent. Entry only: held-free still gets its staged chance
            // before demotion, shrink or not.
            if self.shrink_debt >= shrink_least(f.budget) && self.stage == Stage::Calm {
                self.over_ms = self
                    .over_ms
                    .max(HELD_FREE_AFTER_MS.saturating_sub(SHRINK_GRACE_MS));
            }
            if self.stage == Stage::Calm && self.over_ms >= HELD_FREE_AFTER_MS {
                self.stage = Stage::HeldFree;
            }
            // Severity-scaled grace: far past budget, paging frames are
            // 150-190 ms and waiting is the cost. A shrink debt of
            // budget/16 or more likewise satisfies the demote grace —
            // budget shrink is a first-class 8 GB event.
            if f.used > f.budget + f.budget / 4 {
                self.stage = Stage::Demote;
            } else if f.used > f.budget + f.budget / 16 {
                self.past_ms = self.past_ms.max(DEMOTE_PAST_BUDGET_MS - SHRINK_GRACE_MS);
            }
            if self.stage == Stage::HeldFree
                && (self.over_ms >= DEMOTE_AFTER_MS
                    || self.past_ms >= DEMOTE_PAST_BUDGET_MS
                    || self.shrink_debt >= f.budget / 16)
            {
                self.stage = Stage::Demote;
            }
            if self.stage == Stage::Demote {
                self.demote_ms = self.demote_ms.saturating_add(dt_ms);
            }
        } else {
            self.demote_ms = 0;
            self.escalated = false;
            // Decay, not reset: a use oscillating around the target
            // pages half the time and must still press.
            self.over_ms = self.over_ms.saturating_sub(dt_ms / 2);
            self.past_ms = self.past_ms.saturating_sub(dt_ms / 2);
            self.shrink_debt = self.shrink_debt.saturating_sub(dt_ms << 16);
            // Exit lines below the target, deeper the harder the stage:
            // what was released is not remade for a use still near it.
            let exit = match self.stage {
                Stage::Calm => f.target(),
                Stage::HeldFree => f.target().saturating_sub(f.budget / 16),
                Stage::Demote => f.target().saturating_sub(f.budget / 32),
            };
            if f.used <= exit {
                self.under_ms = self.under_ms.saturating_add(dt_ms);
                if self.under_ms >= LEAVE_AFTER_MS {
                    self.stage = match self.stage {
                        Stage::Demote => Stage::HeldFree,
                        _ => Stage::Calm,
                    };
                    self.under_ms = 0;
                }
            } else {
                self.under_ms = 0;
            }
        }
        self.stage
    }

    /// Demotion bytes allowed now for a `budget`: the token bucket
    /// refilled at [`demote_cap`] x 15 a second (the 15 fps paging
    /// rate), burst two caps. Spending may take it negative (one large
    /// copy is never undemotable); the debt is repaid by refill before
    /// more goes.
    fn allowance(&mut self, budget: u64) -> u64 {
        self.allowance_at(budget, Instant::now())
    }

    fn allowance_at(&mut self, budget: u64, now: Instant) -> u64 {
        let cap = demote_cap(budget) as i64;
        if let Some(at) = self.bucket_at {
            // Keep sub-millisecond credit and avoid an overflowing multiply after a long suspend.
            let elapsed = now.saturating_duration_since(at).as_nanos();
            let refill = elapsed.saturating_mul(cap as u128 * 15) / 1_000_000_000;
            self.bucket = (i128::from(self.bucket) + refill.min(i64::MAX as u128) as i128)
                .min(i128::from(2 * cap)) as i64;
        } else {
            self.bucket = cap;
        }
        self.bucket_at = Some(now);
        self.bucket.max(0) as u64
    }

    fn spend(&mut self, bytes: u64) {
        self.bucket = self.bucket.saturating_sub(i64::try_from(bytes).unwrap_or(i64::MAX));
    }
}

/// The demotion rate's unit for a `budget`: refilled fifteen of these
/// a second, burst two ([`Controller::allowance`]). Enough to clear a
/// few hundred MB in a second or two of paging, little enough that the
/// drops, retirements and later remakes cannot bunch into one tail.
fn demote_cap(budget: u64) -> u64 {
    (budget / 256).clamp(8 << 20, 32 << 20)
}

/// Whether the pressure controller presses at all
/// (`LARP_PRESSURE_DEMOTE`, on unless `0` / `off`).
fn pressure_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(
        &ON,
        "LARP_PRESSURE_DEMOTE",
        "card-pressure held-free release and cold-copy demotion",
    )
}

static CONTROLLER: Mutex<Controller> = Mutex::new(Controller::NEW);
/// The stage now, for readers that must not take a look or a lock
/// (`crate::staging`, `crate::sparse`): one relaxed load.
static STAGE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(Stage::Calm as u8);

/// The pressure stage now ([`Stage`]).
pub(crate) fn stage() -> Stage {
    match STAGE.load(Relaxed) {
        1 => Stage::HeldFree,
        2 => Stage::Demote,
        _ => Stage::Calm,
    }
}

/// A look's figures step the controller ([`Controller::step`]); a stage
/// change is said at info with the figures that caused it, so a user log
/// shows when release and demotion started and stopped and why.
/// Bytes pressure release/demotion has given back this run: the
/// full-card watch (`second`) defers its texture-level drop while
/// this is still rising, so reclaim gets its chance before quality
/// is taken for the run.
static RECLAIMED: AtomicU64 = AtomicU64::new(0);
/// Figures vanished after being seen (device removed / driver loss):
/// latched for the run; pressure never re-enters on a transient return.
static REMOVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Reclaim at Demote for 10 s and still far over: not converging
/// (e.g. stale-placement duplication no demotion can absorb). The
/// full-card path proceeds; auto-drop deferral stops.
static ESCALATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn step_controller(f: Option<Figures>, dt_ms: u64) {
    let Some(f) = f.filter(|f| f.budget != 0) else {
        // No figures (device removed, driver loss): fall back to calm
        // explicitly, not press on stale evidence.
        if STAGE.swap(Stage::Calm as u8, Relaxed) != Stage::Calm as u8 {
            let mut c = CONTROLLER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            c.stage = Stage::Calm;
            c.over_ms = 0;
            c.past_ms = 0;
            tracing::info!("card memory: pressure calm (no figures reported)");
        }
        return;
    };
    if !pressure_asked() {
        return;
    }
    let (was, now, debt, escalate) = {
        let mut c = CONTROLLER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = c.stage;
        let now = c.step(f, dt_ms.min(250));
        let escalate = now == Stage::Demote
            && c.demote_ms >= 10_000
            && f.used > f.budget + f.budget / 16
            && !std::mem::replace(&mut c.escalated, true);
        if now != Stage::Demote {
            c.escalated = false;
        }
        ESCALATED.store(c.escalated, Relaxed);
        (was, now, c.shrink_debt, escalate)
    };
    if escalate {
        tracing::warn!(
            "card memory: pressure reclaim not converging ({} MB in use of a budget of {} MB after 10 s of demotion): what is over is not cold copies or held-free memory (stale placements or required pools); the full-card path proceeds and texture-level deferral stops",
            f.used >> 20,
            f.budget >> 20,
        );
    }
    if now != was {
        STAGE.store(now as u8, Relaxed);
        let mb = |b: u64| b >> 20;
        tracing::info!(
            "card memory: pressure {} (was {}): {} MB in use, target {} MB, budget {} MB{} (LARP_PRESSURE_DEMOTE=0 leaves held-free memory and cold copies where they are)",
            now.name(),
            was.name(),
            mb(f.used),
            mb(f.target()),
            mb(f.budget),
            if debt >= shrink_least(f.budget) {
                format!(", the budget shrank {} MB under it", mb(debt))
            } else {
                String::new()
            },
        );
    }
}

/// Once a frame at most, before a submission (`crate::host`'s sweep, with
/// no submission lock held): the staged release the controller asks for.
/// Held-free first and every frame it lasts (each site is bounded and
/// idempotent: an empty heap, an idle chunk, a spare allocator); demotion
/// only at [`Stage::Demote`], token-bucket capped ([`demote_cap`]).
/// What each gave back is counted for [`pressure_line`]. A device removed
/// is not answered here: the host's own failure path owns that, and every
/// release below is of memory nothing names, through the same retirement
/// as the idle paths, so a removal mid-sweep frees nothing twice.
pub(crate) fn pressure_sweep() {
    static SWEPT_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    let frame = crate::frame::current();
    if SWEPT_FRAME.swap(frame, Relaxed) == frame {
        return;
    }
    // Whole sweep gated on figures present and not removed: after a
    // removal nothing here releases or demotes into a dead device.
    if REMOVED.load(Relaxed) || figures().is_none() {
        return;
    }
    let stage = stage();
    // Commit pressure alone also earns held-free release: empty heaps
    // and spare allocators are commit as much as VRAM, and the OOM
    // cliff is the same shape. Demotion stays card-stage only.
    if stage == Stage::Calm && !crate::commitmem::tight() {
        return;
    }
    // Held-free release every 15 frames, not every frame: an empty heap
    // released and remade by the next placement each frame is heap
    // churn, not pressure relief. Demotion below is token-bucket
    // capped per second, scanned every fourth frame.
    if frame % 15 == 0 {
        let [heaps, heap_bytes] = crate::heaps::let_go_empty_card();
        let allocators = crate::allocators::trim_free();
        if heaps > 0 || allocators > 0 {
            add(RELEASED_HEAPS, heaps);
            add(RELEASED_BYTES, heap_bytes);
            add(RELEASED_ALLOCATORS, allocators);
            RECLAIMED.fetch_add(heap_bytes, Relaxed);
        }
    }
    if stage < Stage::Demote {
        return;
    }
    // Joint card+commit decision: a demoted copy remakes in PC memory
    // on next ask, which is commit. At commit-critical that trades a
    // paging frame for an OOM refusal; held-free release above still
    // runs, demotion waits.
    if crate::commitmem::kept_cap_at(crate::commitmem::level()) == Some(0) {
        return;
    }
    // The demote scan walks every copy: every fourth frame, the token
    // bucket carrying the rate between scans.
    if frame % 4 != 0 {
        return;
    }
    let Some(f) = figures() else { return };
    let allowance = CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .allowance(f.budget);
    if allowance == 0 {
        return;
    }
    let (bytes, copies) = crate::shadow::demote_cold(allowance);
    if bytes > 0 {
        CONTROLLER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .spend(bytes);
        add(DEMOTED_BYTES, bytes);
        add(DEMOTED_COPIES, copies);
        RECLAIMED.fetch_add(bytes, Relaxed);
        tracing::debug!(
            "card memory: {copies} cold copies demoted ({} MB) under pressure; remade in the PC's memory on next use",
            bytes >> 20
        );
    }
}

/// The pressure part of the card's line (`crate::hostmem` `card_line`, at
/// info in every build): the stage, what release and demotion gave back
/// since the last line, the kept store's hit rate, and the
/// time-over-target integral. The counts are taken.
pub(crate) fn pressure_line() -> String {
    // Only this line's counts are taken; the budget line (`line`, debug)
    // keeps its own.
    let take = |i: usize| COUNT[i].swap(0, Relaxed);
    let (heaps, heap_bytes, allocators) = (
        take(RELEASED_HEAPS),
        take(RELEASED_BYTES),
        take(RELEASED_ALLOCATORS),
    );
    let (copies, demoted) = (take(DEMOTED_COPIES), take(DEMOTED_BYTES));
    let (hit, miss) = (take(KEPT_HIT), take(KEPT_MISS));
    let integral = {
        let mut ctl = CONTROLLER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut ctl.integral_mb_ms)
    };
    let mb = |b: u64| b >> 20;
    let asks = hit + miss;
    format!(
        "; pressure: {} (commit {}), released {} empty card heaps ({} MB) and {} spare allocators, demoted {} cold copies ({} MB), kept textures answered {}/{} asks ({}%), over the target by {} MB·s since the last line",
        stage().name(),
        match crate::commitmem::level() {
            crate::commitmem::Pressure::None => "none",
            crate::commitmem::Pressure::Tight => "tight",
            crate::commitmem::Pressure::Critical => "critical",
        },
        heaps,
        mb(heap_bytes),
        allocators,
        copies,
        mb(demoted),
        hit,
        asks,
        if asks == 0 { 0 } else { hit * 100 / asks },
        integral / 1000,
    )
}

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, the bytes of the streamed textures' heaps then, and the bytes of
/// copies [`may_place`] allowed since. The three are of one look: a new look
/// sets the figures and the heaps and clears the copies under the one lock,
/// and a copy is allowed under it too, so no copy is counted against a look
/// it was not allowed by, and none allowed is lost to a look taken while it
/// was being allowed.
///
/// What is on the card, or coming, past the look's use is one sum for both
/// askers ([`Look::admit`], [`Look::admit_growth`]): the copies allowed
/// since the look, what the heaps grew by since it (the allocator's own
/// count, so a heap made past the target or for one large texture is in it
/// too), and the heaps allowed that are being made. Each is counted once:
/// a heap being made is in `growing` until its maker is done, and from then
/// in the allocator's count.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    placed: u64,
    /// The bytes of heap growth allowed whose allocation has not returned
    /// ([`Growing`]). Of no one look: a look taken while a heap is being
    /// made has it neither in its use nor, yet, in its heaps.
    growing: u64,
    /// The count of looks taken, for [`Placed`]: a copy allowed by one look
    /// is given back only to that look.
    count: u64,
}

/// A copy [`may_place`] allowed: `bytes` counted with the look `look`. A
/// copy that is then not made is given back ([`unplace`]).
#[must_use]
#[derive(Debug)]
pub(crate) struct Placed {
    look: u64,
    bytes: u64,
}

impl Look {
    const NONE: Look = Look { frame: 0, at: None, figures: None, heaps: 0, placed: 0, growing: 0, count: 0 };

    /// A look that gave `figures`, with `heaps` bytes of the streamed
    /// textures' heaps: what was allowed since the last is in its use now,
    /// or will be, and is counted anew from here.
    fn sample(&mut self, figures: Option<Figures>, heaps: u64) {
        (self.figures, self.heaps, self.placed) = (figures, heaps, 0);
        self.count = self.count.wrapping_add(1);
    }

    /// Whether a copy of `bytes` may be placed on the card ([`may_place`]):
    /// the use, with what was allowed since the look and these bytes, stays
    /// at or under [`admit_limit`]; counted with the look if so.
    /// With `heaps_now` (the heaps' bytes now), what the heaps grew by since
    /// the look and what they are growing by are in the sum; `None` leaves
    /// the heaps out ([`mixed`] off). With no figures, it may, and nothing
    /// is counted. A sum past 64 bits is refused.
    fn admit(&mut self, bytes: u64, heaps_now: Option<u64>) -> Option<Placed> {
        let Some(f) = self.figures else { return Some(Placed { look: self.count, bytes: 0 }) };
        let next = self.placed.checked_add(bytes)?;
        let heaps = match heaps_now {
            Some(now) => now.saturating_sub(self.heaps).checked_add(self.growing)?,
            None => 0,
        };
        if f.used.checked_add(next)?.checked_add(heaps)? > admit_limit(f.budget) {
            return None;
        }
        self.placed = next;
        Some(Placed { look: self.count, bytes })
    }

    /// Whether the streamed textures' heaps may grow by `bytes` ([`grow`]),
    /// `heaps_now` being their bytes now: the use, with what the heaps grew
    /// by since the look and these bytes, stays at or under the target; and
    /// the bytes held as growing until the allocation returns
    /// ([`Look::grown`]). With `mixed`, the copies allowed since the look
    /// and the growth allowed and not yet made are in the sum, and a yes
    /// holds its bytes; without it neither is counted and nothing is held.
    /// With no figures, they may, and nothing is held. A no holds nothing:
    /// a heap made all the same (a texture the title shows) is in the
    /// allocator's count once made.
    fn admit_growth(&mut self, bytes: u64, heaps_now: u64, mixed: bool) -> (bool, u64) {
        let Some(f) = self.figures else { return (true, 0) };
        let (placed, growing) = if mixed { (self.placed, self.growing) } else { (0, 0) };
        let Some(grown) = heaps_now.saturating_sub(self.heaps).checked_add(growing) else { return (false, 0) };
        if !growth_fits(f, placed, grown, bytes) {
            return (false, 0);
        }
        if !mixed {
            return (true, 0);
        }
        // (No overflow: the sum that fits holds both.)
        self.growing += bytes;
        (true, bytes)
    }

    /// An allocation that held `bytes` as growing has returned: what it made
    /// is in the allocator's count now.
    fn grown(&mut self, bytes: u64) {
        self.growing = self.growing.saturating_sub(bytes);
    }

    /// A copy `p` allowed that was not made: its bytes come off the look
    /// that allowed it. A later look's use was taken without it, so it is
    /// not taken off a later look.
    fn give_back(&mut self, p: Placed) {
        if p.look == self.count {
            self.placed = self.placed.saturating_sub(p.bytes);
        }
    }
}

static LOOK: Mutex<Look> = Mutex::new(Look::NONE);

/// The card's room under the target at the last look, with the count of
/// looks it is from, in one word ([`room`]): the count in the high 32 bits,
/// the room in the low 32 in [`ROOM_UNIT`]s, [`NO_FIGURES`] where the system
/// reports none. One word, so a reader never pairs one look's count with
/// another look's room: two words, however ordered, let a reader take the
/// count of one look and the room of the next. Before a look: count 0, no
/// figures.
static ROOM_LOOK: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
/// The room's unit in [`ROOM_LOOK`]: the pager's own (it counts its use in
/// 64 KiB). A room is rounded down to it, never up past what the look gave.
const ROOM_UNIT: u64 = 64 << 10;
const NO_FIGURES: u32 = u32::MAX;

/// A look that gave `room` (`None`: no figures), published in `word` in one
/// store with the next count of looks (wrapping at 32 bits; a count is only
/// compared with another for change).
fn publish_room(word: &AtomicU64, room: Option<u64>) {
    let units = room.map_or(NO_FIGURES, |r| (r / ROOM_UNIT).min(u64::from(NO_FIGURES - 1)) as u32);
    let _ = word.fetch_update(std::sync::atomic::Ordering::Release, Relaxed, |w| {
        Some(((w >> 32).wrapping_add(1) & 0xFFFF_FFFF) << 32 | u64::from(units))
    });
}

/// The count of looks and the room (`None`: no figures) in `word`, both of
/// one look ([`publish_room`]).
fn read_room(word: &AtomicU64) -> (u64, Option<u64>) {
    let w = word.load(std::sync::atomic::Ordering::Acquire);
    let units = w as u32;
    (w >> 32, (units != NO_FIGURES).then(|| u64::from(units) * ROOM_UNIT))
}

/// The card's room under the target as of the last look ([`ROOM_LOOK`]),
/// `None` where the system reports no figures, with the count of looks it
/// is from: without a look, for a caller under a lock of the title's, which
/// a look (this module's lock, the system's figures, the heaps' count)
/// must not be taken under (`crate::pager`'s loan). The room is the card's
/// free memory under the target past everything on it now, whoever's.
pub(crate) fn room() -> (u64, Option<u64>) {
    read_room(&ROOM_LOOK)
}

/// A look at the card that gave `room` (`None`: no figures), for tests.
#[cfg(test)]
pub(crate) fn set_room(room: Option<u64>) {
    publish_room(&ROOM_LOOK, room);
}


/// The look's lock, with the look taken anew where it is out of date: the
/// system is asked at the first call of a frame (and after [`HELD`] where
/// none begins).
fn lock_look() -> std::sync::MutexGuard<'static, Look> {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return l;
    }
    let asked = ASKED.load(Relaxed);
    let figures = crate::host::host()
        .and_then(|h| h.video_memory())
        .map(|[system, used, ..]| Figures {
            budget: if asked == 0 {
                system
            } else {
                system.min(asked)
            },
            system,
            used,
        });
    let dt_ms = l.at.map_or(0, |at| at.elapsed().as_millis() as u64);
    l.sample(
        figures,
        crate::texheap::bytes().map_or(0, |[heaps, _]| heaps),
    );
    publish_room(
        &ROOM_LOOK,
        l.figures.map(|f| f.target().saturating_sub(f.used)),
    );
    (l.frame, l.at) = (frame, Some(Instant::now()));
    // Under the look's lock, so the figures stepped on are this look's;
    // the controller's lock is only ever taken inside the look's or alone
    // (`pressure_sweep` reads `figures` before it), never the other way.
    step_controller(figures, dt_ms);
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    l
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    lock_look().figures
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice, the player's and those the layer
/// took off by itself for a full card ([`second`]); read at every band the
/// title chooses.
pub fn texture_drop() -> u32 {
    ((TEXTURE_DROP.load(Relaxed) + AUTO_DROP.load(Relaxed)) as u32).min(MOST_TEXTURE_DROP)
}

/// The levels the layer took off by itself this run, past the player's
/// ([`second`]). Given back only under the opt-in restoration
/// (`crate::texture_restore`, `LARP_TEXTURE_RESTORE=1`, off by default):
/// the textures that come back with a level fill the card again, and
/// each change is streamed anew, so restoration needs sustained ample
/// room, settles between levels, and locks out if a level has to be
/// taken off again soon after. The player's own drop is never restored
/// and the effective drop never goes below it, so the result is never
/// above the title's choice; no setting is written.
static AUTO_DROP: AtomicU64 = AtomicU64::new(0);

/// The opt-in restoration's state (`crate::texture_restore`), stepped
/// once a second by [`second`].
static RESTORE: Mutex<crate::texture_restore::Restore> = Mutex::new(crate::texture_restore::Restore::new());

/// Whether the card is full now ([`Watch::full`]), for the panel.
static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The use this far past the system's budget is a full card. The system
/// moves what is past its budget to the PC's memory, and how far past
/// decides the frame: on an RX 5700 XT of 8 GB (LumeGX-RDNA1 issue 2) 20 and
/// 37 MB past ran as under it (16 to 21 frames a second), 193 MB past ran at
/// 4 to 5 with 150 to 190 ms of the card's time a frame.
/// Keep the original texture-quality trigger; cache reclamation is independent.
const FULL_PAST: u64 = 128 << 20;
/// The seconds in a row past it that make a full card: a load passes it for
/// a moment and comes back.
const FULL_SECONDS: u32 = 5;
/// The seconds a level taken off is given to show in the use, before
/// another is: the title drops the levels through its own jobs.
const SETTLE_SECONDS: u32 = 30;

/// A card that pages before its use is past the budget: the use this close to it, or past
/// it, with the layer waiting on the card [`STALL_WAIT_MS`] of a second. The system starts
/// to move memory near the budget, and the card then waits on the PC's memory. The user's
/// device removal of 2026-12-11 (RX 5700 XT, 13:11 local): the waits on the card were 0.0 ms
/// a frame for the whole session, then 32 to 39 ms a frame for 15 s with the use 75 to 123
/// MB under the budget (streamed textures 86 to 1,180 MB in two minutes), the use passed the
/// budget by 10 MB and the device was removed 6 s later, a full card never seen.
/// Keep the original 160 MiB band; widening it can reduce texture detail earlier.
const NEAR: u64 = 160 << 20;
/// Milliseconds of a second the layer waited on the card that make a stalled second (the
/// user's stall: 32 to 39 ms a frame at 9 to 12 frames a second, 300 to 450 ms).
const STALL_WAIT_MS: u64 = 250;
/// Stalled seconds in a row that make a full card: a heavy scene that waits on the card for
/// a moment near the budget is not one.
const STALL_SECONDS: u32 = 2;

/// Whether a card that stalls near its budget counts as full ([NEAR];
/// `LARP_TEXTURE_AUTO_STALL`, on unless `0` / `off`).
fn stall_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_TEXTURE_AUTO_STALL", "a card that stalls near its budget counts as full")
}

/// Microseconds the layer waited on the card since the last [`second`] (`crate::host`).
static WAITED_US: AtomicU64 = AtomicU64::new(0);

/// The layer waited `us` microseconds on the card (a submission's lists to finish).
pub(crate) fn waited_on_card(us: u64) {
    WAITED_US.fetch_add(us, Relaxed);
}

/// The watch on a full card, a step a second ([`Watch::step`]).
#[derive(Debug)]
struct Watch {
    /// Seconds in a row the card stalled near its budget ([NEAR]).
    stalled: u32,
    /// Seconds in a row the use was [FULL_PAST] past the budget.
    past: u32,
    /// Seconds left of [`SETTLE_SECONDS`].
    settle: u32,
    /// Whether this full card was said with nothing left to take off; again
    /// once the use was back under the budget.
    said: bool,
    /// Seconds of texture-level drop still deferred while pressure
    /// reclaim is landing ([`second`]): reclaim first, quality last,
    /// but bounded so a card that stays full still gets its level.
    defer_left: u32,
    /// Whether the deferral was said this episode.
    defer_said: bool,
}

/// Seconds a full card's texture-level drop is deferred while pressure
/// reclaim is still landing: demotion starts ~1 s past budget and
/// reclaims at a token-bucket rate plus retirement lag, so the 5 s
/// full-card drop could take a level for the run just before the
/// reclaim showed — the IQ loss the pressure controller exists to
/// prevent. Bounded: after this, the drop proceeds as before.
const DEFER_SECONDS: u32 = 10;

impl Default for Watch {
    fn default() -> Watch {
        Watch { stalled: 0, past: 0, settle: 0, said: false, defer_left: DEFER_SECONDS, defer_said: false }
    }
}

/// What a second of the watch asks for.
#[derive(Debug, PartialEq, Eq)]
enum Act {
    Nothing,
    /// A level off the streamed textures.
    Drop,
    /// The card is full and there is nothing to take off: say it.
    Say,
    /// Full, but pressure reclaim is landing: defer the level drop.
    Defer,
}

impl Watch {
    /// Whether the card counts as full: past the budget by [FULL_PAST],
    /// or stalling near it ([NEAR]).
    fn full(&self) -> bool {
        self.past >= FULL_SECONDS || self.stalls()
    }

    /// Whether the card counts as full by its stalls alone.
    fn stalls(&self) -> bool {
        self.stalled >= STALL_SECONDS
    }

    /// A second with `used` of the system's `budget` in use and `waited_ms`
    /// of it the layer waited on the card (0 leaves stalls out); `may_drop`:
    /// a level can be taken off the streamed textures.
    fn step(&mut self, used: u64, budget: u64, waited_ms: u64, may_drop: bool, reclaiming: bool) -> Act {
        // A budget of 0 is no reading (some drivers early in a run, or
        // under Wine): no full card, no stall, no level taken off for the run.
        // From larpcity/larp bde4e376b (#162).
        if budget == 0 {
            self.stalled = 0;
            self.past = 0;
            return Act::Nothing;
        }
        self.settle = self.settle.saturating_sub(1);
        let stalling = used.saturating_add(NEAR) > budget && waited_ms >= STALL_WAIT_MS;
        self.stalled = if stalling { self.stalled.saturating_add(1) } else { 0 };
        if used <= budget.saturating_add(FULL_PAST) {
            self.past = 0;
            if used <= budget && !stalling {
                self.said = false;
                self.defer_left = DEFER_SECONDS;
                self.defer_said = false;
            }
            if !self.stalls() {
                return Act::Nothing;
            }
        } else {
            self.past = self.past.saturating_add(1);
        }
        if !self.full() || self.settle > 0 {
            return Act::Nothing;
        }
        if may_drop {
            if reclaiming && self.defer_left > 0 {
                self.defer_left -= 1;
                return Act::Defer;
            }
            self.settle = SETTLE_SECONDS;
            self.said = false;
            self.defer_left = DEFER_SECONDS;
            self.defer_said = false;
            return Act::Drop;
        }
        if std::mem::replace(&mut self.said, true) { Act::Nothing } else { Act::Say }
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch { stalled: 0, past: 0, settle: 0, said: false, defer_left: DEFER_SECONDS, defer_said: false });

/// Whether the layer takes levels off the streamed textures by itself on a
/// full card (`LARP_TEXTURE_AUTO`, on unless `0` / `off`).
fn auto_drop_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_TEXTURE_AUTO", "a level off the streamed textures by itself on a full card")
}

/// Once a second (`crate::hostmem` `second`), with the system's count of the
/// card's own memory, `used` of `budget`: a card full for [`FULL_SECONDS`]
/// has a level taken off the streamed textures for the run, and another
/// [`SETTLE_SECONDS`] later while it stays full; with none left to take (or
/// `LARP_TEXTURE_AUTO=0`, or a build without the band choice) it is said
/// once, with what the player can lower. The system's own budget, not the
/// launch's (`--card-budget`): past that one nothing slows. A card that
/// stalls near its budget for [`STALL_SECONDS`] ([NEAR]) counts as full
/// too: it pages before the use shows it past the budget.
pub(crate) fn second(used: u64, budget: u64) {
    let may_drop = TEXTURE_DROP_PLACED.load(Relaxed) && texture_drop() < MOST_TEXTURE_DROP && auto_drop_asked();
    let waited_ms = WAITED_US.swap(0, Relaxed) / 1000;
    let waits = if stall_asked() { waited_ms } else { 0 };
    // Reclaim landing: pressure stage up and bytes given back since
    // the last second. The level drop defers while that lasts
    // ([`DEFER_SECONDS`]), so quality is taken only if reclaim fails.
    static RECLAIM_SEEN: AtomicU64 = AtomicU64::new(0);
    let reclaimed = RECLAIMED.load(Relaxed);
    let reclaim_delta = reclaimed.wrapping_sub(RECLAIM_SEEN.swap(reclaimed, Relaxed));
    let over_budget = used.saturating_sub(budget);
    // Rate-aware: defer only while reclaim is on course to close the
    // overage within the deferral window, and not once escalated.
    let reclaiming = stage() >= Stage::HeldFree
        && !ESCALATED.load(Relaxed)
        && reclaim_delta.saturating_mul(DEFER_SECONDS as u64) >= over_budget
        && reclaim_delta > 0;
    let (act, past, stalled, defer_say) = {
        let mut w = WATCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let act = w.step(used, budget, waits, may_drop, reclaiming);
        let defer_say = act == Act::Defer && !std::mem::replace(&mut w.defer_said, true);
        FULL.store(w.full(), Relaxed);
        (act, w.past, (w.past < FULL_SECONDS && w.stalls()).then_some(w.stalled), defer_say)
    };
    if defer_say {
        tracing::info!(
            "card memory: full, but pressure reclaim is landing ({} MB given back in the last second, stage {}): the streamed textures' level drop is deferred while it lasts, at most {DEFER_SECONDS} s",
            reclaim_delta >> 20,
            stage().name(),
        );
    }
    let mb = |b: u64| b >> 20;
    let dropped = act == Act::Drop;
    if let (Some(seconds), Act::Drop | Act::Say) = (stalled, &act) {
        tracing::warn!(
            "card memory: the card stalls near its budget, {} MB in use of {} MB with the layer waiting on it {waited_ms} ms \
             of the last second, for {seconds} s: the system pages the card's memory (LARP_TEXTURE_AUTO_STALL=0 leaves this \
             out)",
            mb(used),
            mb(budget),
        );
    }
    match act {
        Act::Nothing | Act::Defer => {}
        Act::Drop => {
            AUTO_DROP.fetch_add(1, Relaxed);
            tracing::warn!(
                "card memory: full, {} MB in use of a budget of {} MB for {past} s: the system moves what is past the budget to \
                 the PC's memory and the card's frames take many times longer. Streamed textures are now {} levels below the \
                 title's choice, for this run (LARP_TEXTURE_AUTO=0 leaves them as set); a lower upscaler mode or texture \
                 detail in the settings keeps the card under its budget",
                mb(used),
                mb(budget),
                texture_drop(),
            );
        }
        Act::Say => tracing::warn!(
            "card memory: full, {} MB in use of a budget of {} MB for {past} s: the system moves what is past the budget to the \
             PC's memory and the card's frames take many times longer. Nothing is taken off by the layer ({}); a lower \
             upscaler mode, output resolution or texture detail takes less of the card",
            mb(used),
            mb(budget),
            if !TEXTURE_DROP_PLACED.load(Relaxed) {
                "the texture detail does nothing on this build"
            } else if texture_drop() >= MOST_TEXTURE_DROP {
                "the streamed textures are at their coarsest"
            } else {
                "LARP_TEXTURE_AUTO=0"
            },
        ),
    }
    restore_second(used, budget, dropped);
}

/// The opt-in restoration's second (`crate::texture_restore`,
/// `LARP_TEXTURE_RESTORE=1`, off by default), stepped by [`second`] after
/// the full-card watch, so a level dropped this second is seen by it (a
/// re-drop soon after a restore locks restoration out for the run). The
/// estimate for what a restored level streams back in is the streamed
/// textures' taken heap bytes: room for another streamed set of the
/// present size, on top of the margin, under the target. The layer's
/// budget (`--card-budget` where lower) is the one held to; a system
/// budget of 0 is no reading and restores nothing. A restore only lowers
/// [`AUTO_DROP`] in memory: the player's drop and `settings.ini` are
/// untouched, and the effective drop never goes below the player's.
fn restore_second(used: u64, budget: u64, dropped: bool) {
    use crate::texture_restore::{Act as RestoreAct, Second};
    let budget = if budget == 0 { 0 } else { layer_budget(budget) };
    let streamed_estimate = crate::texheap::bytes().map_or(0, |[_, taken]| taken);
    let act = RESTORE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).step(Second {
        enabled: crate::texture_restore::enabled(),
        used,
        budget,
        streamed_estimate,
        player_drop: TEXTURE_DROP.load(Relaxed) as u32,
        auto_drop: AUTO_DROP.load(Relaxed) as u32,
        effective_drop: texture_drop(),
        dropped,
    });
    let mb = |b: u64| b >> 20;
    match act {
        RestoreAct::Nothing => {}
        RestoreAct::Restore => {
            // One auto-dropped level back, never below none: the
            // effective drop stays at or above the player's choice.
            let _ = AUTO_DROP.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
            tracing::info!(
                "card memory: {} MB in use of a budget of {} MB, with an estimated {} MB to stream back and a {} MB margin \
                 under the {} MB target for {} s: streamed textures are now {} levels below the title's choice \
                 (LARP_TEXTURE_RESTORE=1; the player's texture detail and settings are unchanged)",
                mb(used),
                mb(budget),
                mb(streamed_estimate),
                mb(crate::texture_restore::margin(budget)),
                mb(crate::texture_restore::target(budget)),
                crate::texture_restore::SUSTAIN_SECONDS,
                texture_drop(),
            );
        }
        RestoreAct::Lockout => tracing::warn!(
            "card memory: a texture level had to be taken off again within {} s of one being restored \
             (LARP_TEXTURE_RESTORE=1): restoration is locked out for this run, and levels the layer takes off stay off",
            crate::texture_restore::LOCKOUT_WINDOW_SECONDS,
        ),
    }
}

/// For the panel: the levels the layer took off by itself this run, and
/// whether the card is full now.
pub(crate) fn full_card() -> (u32, bool) {
    (AUTO_DROP.load(Relaxed) as u32, FULL.load(Relaxed))
}

/// Headroom for quality restoration (`larp_hle` `lod_restore`): the card's
/// room under target at the last look (`None`: no figures yet, or the
/// system reports none — callers fail closed) and whether the card is
/// full/paging. Reads published state only; takes no look of its own, so
/// it is safe on a per-frame path under no lock of the title's.
pub fn headroom() -> (Option<u64>, bool) {
    (room().1, full_card().1)
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        match AUTO_DROP.load(Relaxed) {
            0 => String::new(),
            _ => larp_core::i18n::format("status.texture_drop_auto", &[&texture_drop()]),
        }
    } else {
        larp_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// The bytes of the streamed textures' heaps now, by the allocator's count.
/// Asked under the look's lock, as a look asks it ([`lock_look`]).
fn heaps_now() -> u64 {
    crate::texheap::bytes().map_or(0, |[heaps, _]| heaps)
}

/// Heap growth [`grow`] allowed, held as growing until this is dropped: the
/// allocation it was asked for has returned by then, with or without a heap
/// made.
#[must_use]
pub(crate) struct Growing(u64);

impl Drop for Growing {
    fn drop(&mut self) {
        if self.0 != 0 {
            LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).grown(self.0);
        }
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. The copies [`may_place`] allowed since that look are counted
/// with it (they are on the card but not yet in the look's use), and so is
/// growth allowed on other threads and not yet made: the answer is held
/// with the look until the caller drops it, after its allocation, so two
/// threads are not both given the last heap. `LARP_GROW_COUNTS_COPIES=0`:
/// neither is counted, as before. With no figures, they may.
///
/// A policy, not a bound: a texture that finds no room in the heaps there
/// are has a heap made all the same (`crate::texheap`), and that heap is in
/// the allocator's count, so in the next answers here and of [`may_place`].
/// While the retention guard's charge stands (`crate::retention`, opt-in)
/// the answer is no without a look.
pub(crate) fn grow(bytes: u64) -> (bool, Growing) {
    if crate::retention::guard_blocks_optional() {
        return (false, Growing(0));
    }
    let mixed = mixed();
    let mut l = lock_look();
    if l.figures.is_none() {
        return (true, Growing(0));
    }
    let (may, held) = l.admit_growth(bytes, heaps_now(), mixed);
    (may, Growing(held))
}

/// Whether the use `f.used` with `placed` bytes of copies and `grown` of
/// heaps since its look, and `bytes` more, stays at or under the target; a
/// sum past 64 bits does not.
fn growth_fits(f: Figures, placed: u64, grown: u64, bytes: u64) -> bool {
    f.used
        .checked_add(placed)
        .and_then(|u| u.checked_add(grown))
        .and_then(|u| u.checked_add(bytes))
        .is_some_and(|u| u <= f.target())
}

/// Whether the copies placed and the heaps' growth are counted together
/// ([`Look`]): a copy is allowed by the use with the heaps' growth since
/// the look, a heap by the use with the copies allowed since it. On unless
/// `LARP_GROW_COUNTS_COPIES=0`, which counts each by itself, as before.
fn mixed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("LARP_GROW_COUNTS_COPIES").is_ok_and(|v| v.trim() == "0");
        if off {
            tracing::info!("card memory: copies placed and the streamed textures' heaps' growth are each counted by themselves (LARP_GROW_COUNTS_COPIES=0)");
        }
        !off
    })
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under [`admit_limit`]. Copies are made as the world loads, before its
/// textures and targets are on the card: the reserve is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks. A
/// policy of the layer's, not a bound of the card's: the caller asks only
/// for a copy it can make, after its own limits, and gives back one that is
/// then not made ([`unplace`]). While the retention guard's charge
/// stands (`crate::retention`, opt-in) the answer is no without a look:
/// the copy goes in the PC's memory instead.
pub(crate) fn may_place(bytes: u64) -> Option<Placed> {
    if crate::retention::guard_blocks_optional() {
        return None;
    }
    let mut l = lock_look();
    // (With no figures nothing is counted: the heaps are not asked.)
    let heaps = (l.figures.is_some() && mixed()).then(heaps_now);
    l.admit(bytes, heaps)
}

/// A copy [`may_place`] allowed that was not made (its buffer was not
/// had): its bytes come off the look that allowed it, and off no other.
pub(crate) fn unplace(p: Placed) {
    LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).give_back(p);
}

/// Why [`place`] made no copy on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotPlaced {
    /// Past the caller's own limit.
    Limit,
    /// Past the layer's budget ([`may_place`]).
    Budget,
    /// Allowed, and its buffer was not had.
    NotMade,
}

/// A copy of `size` bytes on the card, made by `make`: within the caller's
/// own count `taken` of at most `most` bytes, then the layer's budget
/// ([`may_place`]), in that order, so a copy refused by one is not counted
/// by the other. A copy not made is taken off both: off the budget only
/// while the look that allowed it is the last ([`unplace`]).
pub(crate) fn place<T>(taken: &AtomicU64, most: u64, size: u64, make: impl FnOnce() -> Option<T>) -> Result<T, NotPlaced> {
    place_by(taken, most, size, may_place, unplace, make)
}

/// [`place`], with the budget's `admit` and `give_back` named (for tests).
fn place_by<T>(
    taken: &AtomicU64,
    most: u64,
    size: u64,
    admit: impl FnOnce(u64) -> Option<Placed>,
    give_back: impl FnOnce(Placed),
    make: impl FnOnce() -> Option<T>,
) -> Result<T, NotPlaced> {
    // Rejected reservations must never be visible to competing allocators.
    // In particular, publishing a wrapped sum can admit another allocation.
    if taken.fetch_update(Relaxed, Relaxed, |n| n.checked_add(size).filter(|&sum| sum <= most)).is_err() {
        return Err(NotPlaced::Limit);
    }
    let Some(placed) = admit(size) else {
        taken.fetch_sub(size, Relaxed);
        return Err(NotPlaced::Budget);
    };
    match make() {
        Some(made) => Ok(made),
        None => {
            taken.fetch_sub(size, Relaxed);
            give_back(placed);
            Err(NotPlaced::NotMade)
        }
    }
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `LARP_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
    })
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
/// Held-free release under pressure ([`pressure_sweep`]): empty card
/// heaps and their bytes, spare command allocators dropped.
pub(crate) const RELEASED_HEAPS: usize = 9;
pub(crate) const RELEASED_BYTES: usize = 10;
pub(crate) const RELEASED_ALLOCATORS: usize = 11;
/// Cold copies demoted under pressure, and their card bytes.
pub(crate) const DEMOTED_COPIES: usize = 12;
pub(crate) const DEMOTED_BYTES: usize = 13;
/// Kept-store asks answered from a kept texture, and not answered
/// (`crate::mips`): the hit rate the trim's floor is judged by.
pub(crate) const KEPT_HIT: usize = 14;
pub(crate) const KEPT_MISS: usize = 15;
const COUNTS: usize = 16;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let mb = |b: u64| b >> 20;
    // Figures first (G3-05): swapping the counters before this check
    // discarded a window's census whenever the system reported none.
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    // Only this line's counts (the first nine); the pressure line keeps
    // its own (RELEASED_* onwards), so do not swap all COUNTS here.
    let c: [u64; 9] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all, dedicated, dedicated_bytes, holes]| {
        format!(
            "; the streamed textures' heaps: {blocks} holding {} MB, {} MB in heaps of one texture \
             ({dedicated} such heaps made since the start, {} MB of them in all; {holes} textures \
             took free space of a heap there was)",
            mb(pooled),
            mb(all.saturating_sub(pooled)),
            mb(dedicated_bytes)
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_look_is_read_with_its_own_room() {
        let word = AtomicU64::new(NO_FIGURES as u64);
        assert_eq!(read_room(&word), (0, None));
        publish_room(&word, Some(300 << 20));
        assert_eq!(read_room(&word), (1, Some(300 << 20)));
        // Rounded down to the pager's 64 KiB, never up past what was seen.
        publish_room(&word, Some((1 << 20) + 1));
        assert_eq!(read_room(&word), (2, Some(1 << 20)));
        publish_room(&word, None);
        assert_eq!(read_room(&word), (3, None));
        // More room than the word holds: the most it holds, still a room.
        publish_room(&word, Some(u64::MAX));
        assert_eq!(read_room(&word), (4, Some(u64::from(NO_FIGURES - 1) * ROOM_UNIT)));
        // The count wraps at 32 bits.
        word.store((0xFFFF_FFFF << 32) | u64::from(NO_FIGURES), Relaxed);
        publish_room(&word, Some(ROOM_UNIT));
        assert_eq!(read_room(&word), (0, Some(ROOM_UNIT)));
    }

    /// The room of the look with `count`, for the race test: a function of
    /// the count, so a read that pairs one look's count with another's room
    /// shows.
    fn room_of(count: u64) -> u64 {
        (count % 4093 + 1) * ROOM_UNIT
    }

    /// Review on #2203: a reader must never take one look's count with
    /// another look's room. A writer publishes looks whose room is a
    /// function of their count while readers on other threads check every
    /// read against it; one word leaves no state between a look's room and
    /// its count for a reader to fall into.
    #[test]
    fn a_reader_never_pairs_one_looks_count_with_anothers_room() {
        static WORD: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
        static DONE: AtomicBool = AtomicBool::new(false);
        /// The readers that have read a look.
        static READING: AtomicU64 = AtomicU64::new(0);
        let readers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(|| {
                    let (mut reads, mut last) = (0u64, 0u64);
                    while !DONE.load(Relaxed) {
                        let (count, room) = read_room(&WORD);
                        if count == 0 {
                            assert_eq!(room, None, "before the first look");
                        } else {
                            assert_eq!(room, Some(room_of(count)), "look {count} read with another look's room");
                            if last == 0 {
                                READING.fetch_add(1, Relaxed);
                            }
                        }
                        assert!(count >= last, "a look read before one already read");
                        last = count;
                        reads += 1;
                    }
                    reads
                })
            })
            .collect();
        // On past 200,000 looks until every reader has read one of them: on a busy PC the looks may
        // all be out before a reader first gets a processor. (One whose check failed has ended.)
        let mut count = 0;
        while count < 200_000 || READING.load(Relaxed) < 3 && !readers.iter().any(|r| r.is_finished()) {
            count += 1;
            publish_room(&WORD, Some(room_of(count)));
        }
        DONE.store(true, Relaxed);
        for reader in readers {
            assert!(reader.join().expect("a reader held") > 0);
        }
        assert_eq!(read_room(&WORD), (count, Some(room_of(count))));
    }
}

#[cfg(test)]
mod full_card_tests {
    use super::*;

    const BUDGET: u64 = 6803 << 20;

    /// `seconds` steps at `past` MB past the budget; the acts that were not
    /// [`Act::Nothing`], with the second of each.
    fn run(w: &mut Watch, seconds: u32, past: i64, may_drop: bool) -> Vec<(u32, Act)> {
        waiting(w, seconds, past, 0, may_drop)
    }

    /// [`run`] with the layer waiting `waited_ms` of each second on the card.
    fn waiting(w: &mut Watch, seconds: u32, past: i64, waited_ms: u64, may_drop: bool) -> Vec<(u32, Act)> {
        let used = (BUDGET as i64 + past * (1 << 20)) as u64;
        (1..=seconds)
            .map(|s| (s, w.step(used, BUDGET, waited_ms, may_drop, false)))
            .filter(|(_, a)| *a != Act::Nothing)
            .collect()
    }

    #[test]
    fn a_budget_of_zero_is_no_reading_and_never_a_full_card() {
        let mut w = Watch::default();
        let acts: Vec<Act> =
            (0..60).map(|_| w.step(4 << 30, 0, 1000, true, false)).filter(|a| *a != Act::Nothing).collect();
        assert_eq!(acts, []);
        assert!(!w.full());
        // A real reading afterwards is watched as before.
        assert_eq!(run(&mut w, 70, 193, true), [(5, Act::Drop), (35, Act::Drop), (65, Act::Drop)]);
    }

    #[test]
    fn reclaim_landing_defers_the_level_drop_bounded() {
        // Full card, reclaim landing every second: the drop defers
        // DEFER_SECONDS past the usual fifth second, then proceeds.
        let mut w = Watch::default();
        let used = BUDGET + 193 * (1 << 20);
        let acts: Vec<(u32, Act)> = (1..=20)
            .map(|s| (s, w.step(used, BUDGET, 0, true, true)))
            .filter(|(_, a)| *a != Act::Nothing)
            .collect();
        assert_eq!(acts.first(), Some(&(5, Act::Defer)));
        assert_eq!(acts.last(), Some(&(5 + DEFER_SECONDS, Act::Drop)));
        assert_eq!(acts.iter().filter(|(_, a)| *a == Act::Defer).count(), DEFER_SECONDS as usize);
        // Reclaim stops: no deferral.
        let mut w = Watch::default();
        assert_eq!(run(&mut w, 6, 193, true), [(5, Act::Drop)]);
    }

    #[test]
    fn a_little_past_the_budget_is_not_a_full_card() {
        // Issue 2's FSR performance and balanced runs: 37 and 20 MB past.
        let mut w = Watch::default();
        assert_eq!(run(&mut w, 600, 37, true), []);
        assert!(!w.full());
    }

    #[test]
    fn a_full_card_drops_a_level_and_waits_for_it_to_show() {
        // Issue 2's FSR quality run: 193 MB past.
        let mut w = Watch::default();
        assert_eq!(run(&mut w, 70, 193, true), [(5, Act::Drop), (35, Act::Drop), (65, Act::Drop)]);
        assert!(w.full());
    }

    #[test]
    fn a_load_that_passes_the_budget_for_a_moment_drops_nothing() {
        let mut w = Watch::default();
        for _ in 0..20 {
            assert_eq!(run(&mut w, 4, 400, true), []);
            assert_eq!(run(&mut w, 1, -100, true), []);
        }
    }

    #[test]
    fn with_nothing_to_drop_it_is_said_once_until_the_card_was_under_its_budget() {
        let mut w = Watch::default();
        assert_eq!(run(&mut w, 120, 193, false), [(5, Act::Say)]);
        // Between the budget and the margin: not full, the same full card.
        assert_eq!(run(&mut w, 10, 50, false), []);
        assert_eq!(run(&mut w, 60, 193, false), []);
        assert_eq!(run(&mut w, 1, -1, false), []);
        assert_eq!(run(&mut w, 60, 193, false), [(5, Act::Say)]);
    }

    #[test]
    fn the_last_level_dropped_is_followed_by_the_word_once() {
        let mut w = Watch::default();
        assert_eq!(run(&mut w, 5, 193, true), [(5, Act::Drop)]);
        // Still full after the level had its time, none left.
        assert_eq!(run(&mut w, 120, 193, false), [(30, Act::Say)]);
    }

    #[test]
    fn the_users_stall_of_2026_12_11_drops_a_level_before_the_removal() {
        // Waits of 0 ms with the use 300 MB under the budget, then 32 to 39 ms a frame at
        // 9 to 12 frames a second (about 350 ms a second) 123 to 75 MB under it.
        let mut w = Watch::default();
        assert_eq!(waiting(&mut w, 60, -300, 0, true), []);
        assert_eq!(waiting(&mut w, 1, -123, 350, true), []);
        assert_eq!(waiting(&mut w, 1, -110, 380, true), [(1, Act::Drop)]);
        assert!(w.full());
        // The level is given its time before another.
        assert_eq!(waiting(&mut w, 29, -75, 350, true), []);
        assert_eq!(waiting(&mut w, 1, -75, 350, true), [(1, Act::Drop)]);
    }

    #[test]
    fn waits_far_from_the_budget_drop_nothing() {
        // A scene that waits on the card with room to spare is the card's work, not paging.
        let mut w = Watch::default();
        assert_eq!(waiting(&mut w, 600, -400, 900, true), []);
        assert!(!w.full());
    }

    #[test]
    fn a_moment_of_waiting_near_the_budget_drops_nothing() {
        let mut w = Watch::default();
        for _ in 0..50 {
            assert_eq!(waiting(&mut w, 1, -50, 400, true), []);
            assert_eq!(waiting(&mut w, 1, -50, 100, true), []);
        }
        assert!(!w.full());
    }

    #[test]
    fn short_waits_near_the_budget_drop_nothing() {
        // Issue 2's runs a little past the budget ran well: their waits stay under a stall's.
        let mut w = Watch::default();
        assert_eq!(waiting(&mut w, 600, 37, 120, true), []);
    }

    #[test]
    fn a_stall_with_nothing_to_drop_is_said_once_until_it_ends() {
        let mut w = Watch::default();
        assert_eq!(waiting(&mut w, 30, -60, 400, false), [(2, Act::Say)]);
        // Waits end, the use stays under the budget: said again at the next stall.
        assert_eq!(waiting(&mut w, 1, -60, 0, false), []);
        assert_eq!(waiting(&mut w, 30, -60, 400, false), [(2, Act::Say)]);
    }
}

#[cfg(test)]
mod placement_budget_tests {
    use super::*;

    /// Figures in bytes. The small budgets below reserve a quarter (rounded
    /// down); check independent boundary values rather than calling the policy.
    fn figures(used: u64, budget: u64) -> Figures {
        Figures { budget, system: budget, used }
    }

    fn look(figures: Option<Figures>) -> Look {
        let mut l = Look::NONE;
        l.sample(figures, 0);
        l
    }

    #[test]
    fn only_one_racing_request_can_take_the_last_bytes() {
        // Limit 23 (30 minus its rounded-down quarter); 15 used leaves exactly 8.
        let l = std::sync::Mutex::new(look(Some(figures(15, 30))));
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        l.lock().unwrap().admit(8, Some(0)).is_some()
                    })
                })
                .collect();
            workers.into_iter().map(|w| usize::from(w.join().unwrap())).sum::<usize>()
        });
        assert_eq!(winners, 1);
        let mut l = l.into_inner().unwrap();
        assert_eq!(l.placed, 8);
        assert!(l.admit(1, Some(0)).is_none());
        assert_eq!(l.placed, 8);
        // Past the limit already: not even nothing fits.
        let mut over = look(Some(figures(24, 30)));
        assert!(over.admit(0, Some(0)).is_none());
        // A sum past 64 bits is refused, and counts nothing.
        let mut big = look(Some(figures(0, u64::MAX)));
        assert!(big.admit(8, Some(0)).is_some());
        assert!(big.admit(u64::MAX, Some(0)).is_none());
        assert_eq!(big.placed, 8);
    }

    #[test]
    fn many_threads_never_place_past_the_limit() {
        let budget = 10_000u64;
        let l = std::sync::Mutex::new(look(Some(figures(1_000, budget))));
        let taken = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|t| {
                    let l = &l;
                    s.spawn(move || (0..1_000u64).filter(|i| l.lock().unwrap().admit(1 + (i + t) % 7, Some(0)).is_some()).map(|i| 1 + (i + t) % 7).sum::<u64>())
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).sum::<u64>()
        });
        let l = l.into_inner().unwrap();
        assert_eq!(l.placed, taken, "each allowed copy counted once");
        let limit = 7_500; // 10,000 minus its quarter.
        assert!(1_000 + l.placed <= limit);
        assert!(limit - (1_000 + l.placed) < 7, "filled to within a copy of the limit");
    }

    #[test]
    fn with_no_figures_copies_are_placed_and_not_counted() {
        let mut l = look(None);
        assert!(l.admit(u64::MAX, Some(0)).is_some());
        assert!(l.admit(1 << 40, Some(0)).is_some());
        assert_eq!(l.placed, 0);
    }

    #[test]
    fn a_new_look_counts_copies_anew_with_its_own_heaps() {
        let mut l = look(Some(figures(0, 100)));
        assert!(l.admit(60, Some(0)).is_some());
        assert!(l.admit(16, Some(0)).is_none());
        // The next look's use holds the 60; what is allowed from here is counted against it.
        l.sample(Some(figures(60, 100)), 512);
        assert_eq!((l.placed, l.heaps), (0, 512));
        assert!(l.admit(16, Some(0)).is_none());
        assert!(l.admit(15, Some(0)).is_some());
        assert_eq!(l.placed, 15);
        // A look with no figures clears the count too, and the next one starts from nothing.
        l.sample(None, 0);
        assert_eq!(l.placed, 0);
        l.sample(Some(figures(0, 100)), 0);
        assert!(l.admit(75, Some(0)).is_some());
    }

    #[test]
    fn a_copy_not_made_is_given_back_to_its_own_look_only() {
        let mut l = look(Some(figures(0, 100)));
        let kept = l.admit(30, Some(0)).unwrap();
        let failed = l.admit(40, Some(0)).unwrap();
        assert_eq!(l.placed, 70);
        // Its buffer was not had: the room is the look's again.
        l.give_back(failed);
        assert_eq!(l.placed, 30);
        assert!(l.admit(45, Some(0)).is_some());
        assert_eq!(l.placed, 75);
        // A copy allowed by one look and given back after the next was taken
        // takes nothing off the next: that look's use was taken without it.
        let late = l.admit(0, Some(0)).unwrap();
        let stale = Placed { look: late.look, bytes: 30 };
        drop(late);
        drop(kept);
        l.sample(Some(figures(50, 100)), 0);
        assert!(l.admit(5, Some(0)).is_some());
        l.give_back(stale);
        assert_eq!(l.placed, 5);
        // One allowed with no figures counted nothing and gives back nothing.
        let mut none = look(None);
        let p = none.admit(64, Some(0)).unwrap();
        assert_eq!(p.bytes, 0);
        none.sample(Some(figures(0, 100)), 0);
        assert!(none.admit(10, Some(0)).is_some());
        let q = Placed { look: none.count, bytes: p.bytes };
        none.give_back(q);
        assert_eq!(none.placed, 10);
    }

    /// [`place_by`] against the look `l`, with `made` saying whether the
    /// buffer is had; `sample` is taken between the budget's yes and the
    /// buffer, as a look on another thread may be.
    fn place_on(
        l: &std::sync::Mutex<Look>,
        taken: &AtomicU64,
        most: u64,
        size: u64,
        made: bool,
        sample: Option<Figures>,
    ) -> Result<(), NotPlaced> {
        place_by(
            taken,
            most,
            size,
            |b| l.lock().unwrap().admit(b, Some(0)),
            |p| l.lock().unwrap().give_back(p),
            || {
                if let Some(f) = sample {
                    l.lock().unwrap().sample(Some(f), 0);
                }
                made.then_some(())
            },
        )
    }

    #[test]
    fn the_local_limit_cannot_wrap_under_competing_reservations() {
        let l = std::sync::Mutex::new(look(None));
        let taken = AtomicU64::new(u64::MAX - 64);
        let made = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                let mut made = 0;
                for _ in 0..256 {
                            assert_eq!(
                                place_on(&l, &taken, u64::MAX, 128, true, None),
                                Err(NotPlaced::Limit)
                            );
                    if place_on(&l, &taken, u64::MAX, 1, true, None).is_ok() {
                        made += 1;
                    }
                }
                made
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(made, 64);
        assert_eq!(taken.load(Relaxed), u64::MAX);
    }

    #[test]
    fn a_copy_refused_or_not_made_is_counted_nowhere() {
        let l = std::sync::Mutex::new(look(Some(figures(0, 100))));
        let taken = AtomicU64::new(0);
        // Made: counted by both.
        assert_eq!(place_on(&l, &taken, 50, 20, true, None), Ok(()));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (20, 20));
        // Past the caller's own limit: the budget is not asked.
        assert_eq!(place_on(&l, &taken, 50, 31, true, None), Err(NotPlaced::Limit));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (20, 20));
        // One past the admission limit (20 + 56 > 75): the caller's count is taken back.
        assert_eq!(place_on(&l, &taken, 1000, 56, true, None), Err(NotPlaced::Budget));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (20, 20));
        // Allowed and not made: taken off both.
        assert_eq!(place_on(&l, &taken, 50, 30, false, None), Err(NotPlaced::NotMade));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (20, 20));
        // A limit sum past 64 bits is past the limit.
        let full = AtomicU64::new(u64::MAX - 1);
        assert_eq!(place_on(&l, &full, u64::MAX, 8, true, None), Err(NotPlaced::Limit));
        assert_eq!(full.load(Relaxed), u64::MAX - 1);
    }

    #[test]
    fn a_copy_not_made_after_a_new_look_takes_nothing_off_it() {
        let l = std::sync::Mutex::new(look(Some(figures(0, 100))));
        let taken = AtomicU64::new(0);
        assert_eq!(place_on(&l, &taken, 1000, 10, true, None), Ok(()));
        // A look between the yes and the failed buffer: the new look's count stays its own.
        assert_eq!(place_on(&l, &taken, 1000, 40, false, Some(figures(10, 100))), Err(NotPlaced::NotMade));
        assert_eq!(l.lock().unwrap().placed, 0);
        assert_eq!(taken.load(Relaxed), 10);
        assert_eq!(place_on(&l, &taken, 1000, 5, true, None), Ok(()));
        assert_eq!(l.lock().unwrap().placed, 5);
        // One made after a new look stays counted by the look that allowed it, now gone.
        assert_eq!(place_on(&l, &taken, 1000, 7, true, Some(figures(15, 100))), Ok(()));
        assert_eq!(l.lock().unwrap().placed, 0);
    }

    const MB: u64 = 1 << 20;
    // A 356 MiB budget targets 100 MiB of use and admits copies up to
    // 267 MiB (three quarters). These are deliberately separate limits.
    const COPY_LIMIT_356_MB: u64 = 267 * MB;

    #[test]
    fn copies_and_heaps_share_the_room_in_either_order() {
        let f = figures(0, 356 * MB);
        assert_eq!(f.target(), 100 * MB);
        // Copies first: 60 MB of them, then a heap of 64 is past the target.
        let mut l = look(Some(f));
        assert!(l.admit(60 * MB, Some(0)).is_some());
        assert_eq!(l.admit_growth(64 * MB, 0, true), (false, 0));
        // (Each by itself, as before: the heap is allowed.)
        assert_eq!(l.admit_growth(64 * MB, 0, false), (true, 0));
        assert_eq!(l.growing, 0);
        // A heap first, still being made: a copy is counted with it.
        let limit = COPY_LIMIT_356_MB;
        let mut l = look(Some(f));
        assert_eq!(l.admit_growth(64 * MB, 0, true), (true, 64 * MB));
        assert!(l.admit(limit - 64 * MB + 1, Some(0)).is_none());
        assert!(l.admit(limit - 64 * MB, Some(0)).is_some());
        // Made: out of what is growing and in the allocator's count, once.
        l.grown(64 * MB);
        assert_eq!(l.growing, 0);
        assert!(l.admit(1, Some(64 * MB)).is_none());
        // (Had the texture fitted with no heap made, the room would be a copy's again.)
        assert!(l.admit(1, Some(0)).is_some());
        // (Each by itself: the heaps are left out of a copy's sum.)
        let mut alone = look(Some(f));
        assert!(alone.admit(limit, None).is_some());
    }

    #[test]
    fn two_threads_are_not_both_given_the_last_heap() {
        let l = std::sync::Mutex::new(look(Some(figures(0, 356 * MB))));
        let barrier = std::sync::Barrier::new(8);
        // No heap is made while they ask: the allocator's count stays 0.
        let held = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        l.lock().unwrap().admit_growth(64 * MB, 0, true)
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(held.iter().filter(|h| h.0).count(), 1);
        assert_eq!(held.iter().map(|h| h.1).sum::<u64>(), 64 * MB);
        let mut l = l.into_inner().unwrap();
        assert_eq!(l.growing, 64 * MB);
        // Its allocation returned with no heap made (the texture fitted): the room is back.
        l.grown(64 * MB);
        assert_eq!(l.admit_growth(64 * MB, 0, true), (true, 64 * MB));
    }

    #[test]
    fn a_heap_made_past_the_target_is_counted_once_made() {
        let f = figures(90 * MB, 356 * MB);
        let mut l = look(Some(f));
        // Refused: nothing held. The allocator made it all the same.
        assert_eq!(l.admit_growth(64 * MB, 0, true), (false, 0));
        assert_eq!(l.growing, 0);
        let limit = COPY_LIMIT_356_MB;
        assert!(l.admit(limit - 90 * MB - 64 * MB + 1, Some(64 * MB)).is_none());
        assert!(l.admit(limit - 90 * MB - 64 * MB, Some(64 * MB)).is_some());
        assert_eq!(l.admit_growth(1, 64 * MB, true), (false, 0));
    }

    #[test]
    fn growth_outlasts_a_look_and_copies_do_not() {
        let f = figures(0, 356 * MB);
        let mut l = look(Some(f));
        assert!(l.admit(30 * MB, Some(0)).is_some());
        assert_eq!(l.admit_growth(64 * MB, 0, true), (true, 64 * MB));
        // A look while the heap is being made: the copies are in its use, the heap in neither
        // its use nor its heaps, so it stays held.
        l.sample(Some(figures(30 * MB, 356 * MB)), 0);
        assert_eq!((l.placed, l.growing), (0, 64 * MB));
        assert_eq!(l.admit_growth(64 * MB, 0, true), (false, 0));
        assert_eq!(l.admit_growth(6 * MB, 0, true), (true, 6 * MB));
        l.grown(6 * MB);
        // Made after the look: in the allocator's count past the look's heaps.
        l.grown(64 * MB);
        assert_eq!(l.admit_growth(6 * MB, 64 * MB, true), (true, 6 * MB));
        assert_eq!(l.admit_growth(1, 64 * MB, true), (false, 0));
        l.grown(6 * MB);
        // The next look has it in its use and its heaps: counted there alone.
        l.sample(Some(figures(94 * MB, 356 * MB)), 64 * MB);
        assert_eq!(l.admit_growth(6 * MB, 64 * MB, true), (true, 6 * MB));
        // A heap freed since the look takes nothing off the sum.
        assert_eq!(l.admit_growth(1, 0, true), (false, 0));
        // One returned twice, or never held, takes nothing off another's.
        l.grown(u64::MAX);
        assert_eq!(l.growing, 0);
    }

    #[test]
    fn with_no_figures_heaps_grow_and_nothing_is_held() {
        let mut l = look(None);
        assert_eq!(l.admit_growth(u64::MAX, u64::MAX, true), (true, 0));
        assert_eq!(l.admit_growth(64 * MB, 0, false), (true, 0));
        assert_eq!(l.growing, 0);
        // Growth held under figures is still returned after a look without them.
        l.sample(Some(figures(0, 356 * MB)), 0);
        assert_eq!(l.admit_growth(64 * MB, 0, true), (true, 64 * MB));
        l.sample(None, 0);
        assert_eq!(l.admit_growth(1 << 40, 0, true), (true, 0));
        l.grown(64 * MB);
        assert_eq!(l.growing, 0);
    }

    #[test]
    fn sums_past_64_bits_are_refused_and_count_nothing() {
        let mut l = look(Some(figures(0, u64::MAX)));
        assert_eq!(l.admit_growth(8, 0, true), (true, 8));
        // The heaps' growth with what is growing, and a copy with either.
        assert_eq!(l.admit_growth(1, u64::MAX, true), (false, 0));
        assert!(l.admit(1, Some(u64::MAX)).is_none());
        assert!(l.admit(u64::MAX - 7, Some(0)).is_none());
        assert_eq!((l.placed, l.growing), (0, 8));
        assert_eq!(l.admit_growth(u64::MAX, 0, true), (false, 0));
        assert_eq!(l.growing, 8);
    }

    #[test]
    fn a_copy_refused_for_the_heaps_growth_is_counted_nowhere() {
        // The caller's path ([`place_by`]) against a look whose heaps grew by 65 since it: a
        // copy the budget refuses for them leaves the caller's count as it was (the caller
        // then keeps its copy in the PC's memory), and one not made gives its room back.
        let f = figures(0, 100);
        let l = std::sync::Mutex::new(look(Some(f)));
        let taken = AtomicU64::new(0);
        let on = |size: u64, made: bool| {
            place_by(&taken, 1000, size, |b| l.lock().unwrap().admit(b, Some(65)), |p| l.lock().unwrap().give_back(p), || made.then_some(()))
        };
        assert_eq!(on(11, true), Err(NotPlaced::Budget));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (0, 0));
        assert_eq!(on(10, false), Err(NotPlaced::NotMade));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (0, 0));
        assert_eq!(on(10, true), Ok(()));
        assert_eq!((taken.load(Relaxed), l.lock().unwrap().placed), (10, 10));
        assert_eq!(on(1, true), Err(NotPlaced::Budget));
    }

    #[test]
    fn heap_growth_counts_the_copies_placed_since_the_look() {
        // A target of 100 MB (a budget of 356 less its least margin of 256), none in use.
        let mb = 1u64 << 20;
        let f = figures(0, 356 * mb);
        assert_eq!(f.target(), 100 * mb);
        // 60 MB of copies and a heap of 64: past the target together, under it apart.
        assert!(!growth_fits(f, 60 * mb, 0, 64 * mb));
        assert!(growth_fits(f, 0, 0, 64 * mb));
        assert!(growth_fits(f, 36 * mb, 0, 64 * mb));
        assert!(!growth_fits(f, 36 * mb + 1, 0, 64 * mb));
        // The heaps' own growth since the look and the copies, each counted once.
        assert!(growth_fits(f, 20 * mb, 16 * mb, 64 * mb));
        assert!(!growth_fits(f, 20 * mb, 16 * mb + 1, 64 * mb));
        // Sums past 64 bits do not fit.
        assert!(!growth_fits(f, u64::MAX, 0, 1));
        assert!(!growth_fits(f, 0, u64::MAX, 1));
        assert!(!growth_fits(figures(u64::MAX, u64::MAX), 0, 0, 1));
    }
}

#[cfg(test)]
mod reserve_tests {
    use super::*;
    use crate::caps::Switch;

    const MB: u64 = 1 << 20;

    #[test]
    fn small_cards_reserve_by_default_and_larger_ones_do_not() {
        // An RX 5700 XT's budget, a 6 GB card's, a 10 GB card's (about 9 GiB), a launch's 7 GB.
        for budget in [7_300 * MB, 5_800 * MB, 9_300 * MB, 7_168 * MB] {
            assert!(reserve_for(Switch::Auto, false, budget), "{} MB", budget >> 20);
        }
        for budget in [10 << 30, 11_200 * MB, 31_000 * MB, 0] {
            assert!(!reserve_for(Switch::Auto, false, budget), "{} MB", budget >> 20);
        }
    }

    #[test]
    fn the_switch_turns_it_off_or_on_and_never_on_shared_memory() {
        assert!(!reserve_for(Switch::Off, false, 7_300 * MB));
        assert!(reserve_for(Switch::On, false, 31_000 * MB));
        assert!(reserve_for(Switch::On, false, 0));
        // A card whose memory is the PC's: never, whatever is asked.
        assert!(!reserve_for(Switch::Auto, true, 2_000 * MB));
        assert!(!reserve_for(Switch::On, true, 2_000 * MB));
    }

    #[test]
    fn the_target_is_the_budget_at_most_what_can_be_reserved() {
        assert_eq!(reserve_target(7_300 * MB, 0, 7_300 * MB), 7_300 * MB);
        assert_eq!(reserve_target(3_600 * MB, 0, 7_300 * MB), 3_600 * MB);
        // A launch's budget under the system's.
        assert_eq!(reserve_target(15_000 * MB, 0, 7_168 * MB), 7_168 * MB);
        // What is held already is not taken down by room counted net of it; still at most the budget.
        assert_eq!(reserve_target(100 * MB, 3_600 * MB, 7_300 * MB), 3_600 * MB);
        assert_eq!(reserve_target(100 * MB, 7_300 * MB, 7_000 * MB), 7_000 * MB);
        assert_eq!(reserve_target(0, 0, 7_300 * MB), 0);
    }

    #[test]
    fn it_is_set_again_on_a_change_of_64_mb_or_when_the_system_holds_less() {
        assert!(reserve_due(7_000 * MB, None, 0));
        // Nothing can be reserved: what is held stays.
        assert!(!reserve_due(0, None, 0));
        assert!(!reserve_due(0, Some(7_000 * MB), 7_000 * MB));
        // Small moves either way.
        assert!(!reserve_due(7_000 * MB, Some(7_000 * MB), 7_000 * MB));
        assert!(!reserve_due(7_063 * MB, Some(7_000 * MB), 7_000 * MB));
        assert!(!reserve_due(6_937 * MB, Some(7_000 * MB), 7_000 * MB));
        // 64 MB or more.
        assert!(reserve_due(7_064 * MB, Some(7_000 * MB), 7_000 * MB));
        assert!(reserve_due(6_936 * MB, Some(7_000 * MB), 7_000 * MB));
        // The system holds 64 MB less than the target.
        assert!(reserve_due(7_000 * MB, Some(7_000 * MB), 6_936 * MB));
        assert!(!reserve_due(7_000 * MB, Some(7_000 * MB), 6_937 * MB));
    }

    #[test]
    fn fixed_overheads_scale_by_budget_with_safe_floors() {
        const GIB: u64 = 1 << 30;
        // Unknown or large budget: the sizes there were.
        for budget in [0, 12 * GIB, 9 * GIB] {
            assert_eq!(table_arena_pages(budget, None), 8_192);
            assert_eq!(scratch_spare_bytes(budget, None), 128 << 20);
        }
        // A 6 GB card's budget (about 5.1 GiB in the log) and an 8 GB
        // card's (about 7.3 GiB): arena and spare halve, mesh records
        // do not move (the 64 MiB half was measured bad on a 5700 XT).
        for budget in [5_072 << 20, 7_300 << 20] {
            assert_eq!(table_arena_pages(budget, None), 4_096);
            assert_eq!(scratch_spare_bytes(budget, None), 64 << 20);
        }
        // A 4 GB card: arena 16 MiB (still 2.5x the logged peak), spare
        // 32 MiB. Mesh-record capacity is independent of the budget.
        let budget = 3_600 << 20;
        assert_eq!(table_arena_pages(budget, None), 2_048);
        assert_eq!(scratch_spare_bytes(budget, None), 32 << 20);
        // What was asked for wins, within bounds.
        assert_eq!(table_arena_pages(budget, Some(8_192)), 8_192);
        assert_eq!(table_arena_pages(budget, Some(1)), 512);
        assert_eq!(scratch_spare_bytes(budget, Some(128)), 128 << 20);
        assert_eq!(scratch_spare_bytes(budget, Some(0)), 4 << 20);
    }

    #[test]
    fn mesh_halves_do_not_shrink_unless_explicitly_selected() {
        assert_eq!(mesh_half_bytes(None), 128 << 20);
        assert_eq!(mesh_half_bytes(Some(64)), 64 << 20);
        assert_eq!(mesh_half_bytes(Some(0)), 16 << 20);
        assert_eq!(mesh_half_bytes(Some(u64::MAX)), 1024 << 20);

        // 256 vertices, 256 primitives, 60 vertex components. On the
        // tier-zero mesh path a 96 MiB half would require a second part;
        // 3,000 indirect records then exceed draw's 4,096-entry limit.
        let record_bytes = (4 + 256 + 60 * 256) * 4;
        let parts = |half: u64| 4096_u64.div_ceil(2 * half / record_bytes);
        assert_eq!(3_000 * parts(mesh_half_bytes(None)), 3_000);
        assert_eq!(3_000 * parts(96 << 20), 6_000);
    }

    #[test]
    fn the_layers_budget_is_the_launchs_where_lower() {
        assert_eq!(budget_of(7_300 * MB, 0), 7_300 * MB);
        assert_eq!(budget_of(31_000 * MB, 7_168 * MB), 7_168 * MB);
        assert_eq!(budget_of(7_300 * MB, 12_000 * MB), 7_300 * MB);
        assert_eq!(budget_of(0, 7_168 * MB), 7_168 * MB);
        assert_eq!(budget_of(0, 0), 0);
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn figures(budget: u64) -> Figures {
        Figures {
            budget,
            system: budget,
            used: 0,
        }
    }

    #[test]
    fn the_target_is_the_budget_less_a_sixteenth_with_a_floor() {
        // No budget, or one the least margin covers whole: no target.
        assert_eq!(figures(0).target(), 0);
        assert_eq!(figures(256 * MB).target(), 0);
        assert_eq!(figures(256 * MB + 1).target(), 1);
        // At 4 GiB a sixteenth is the least margin exactly.
        assert_eq!(figures(4 * GB).target(), 4 * GB - 256 * MB);
        // Past it the margin is a sixteenth, rounded down with the budget.
        assert_eq!(figures(4 * GB + 16).target(), 4 * GB + 16 - (256 * MB + 1));
        assert_eq!(figures(8 * GB).target(), 8 * GB - 512 * MB);
        assert_eq!(figures(16 * GB).target(), 15 * GB);
        assert_eq!(figures(u64::MAX).target(), u64::MAX - u64::MAX / 16);
    }

    #[test]
    fn the_reserve_is_a_sixteenth_between_its_bounds() {
        assert_eq!(figures(0).reserve(), RESERVE_LEAST);
        assert_eq!(figures(4 * GB).reserve(), 256 * MB);
        assert_eq!(figures(8 * GB).reserve(), 512 * MB);
        // At 16 GiB a sixteenth is the most; past it, no more.
        assert_eq!(figures(16 * GB).reserve(), RESERVE_MOST);
        assert_eq!(figures(32 * GB).reserve(), RESERVE_MOST);
        assert_eq!(figures(u64::MAX).reserve(), RESERVE_MOST);
    }

    #[test]
    fn target_and_reserve_stay_sane_at_every_budget() {
        let budgets = [
            0,
            1,
            MB,
            256 * MB,
            GB,
            4 * GB,
            5_072 * MB,
            7_300 * MB,
            10 * GB,
            16 * GB,
            64 * GB,
            u64::MAX,
        ];
        let mut last = 0;
        for budget in budgets {
            let f = figures(budget);
            assert!(f.target() <= budget, "budget {budget}");
            assert!(
                (RESERVE_LEAST..=RESERVE_MOST).contains(&f.reserve()),
                "budget {budget}"
            );
            assert!(f.target() >= last, "target falls at budget {budget}");
            last = f.target();
        }
    }

    #[test]
    fn the_room_is_rounded_down_and_its_count_wraps() {
        let word = AtomicU64::new(NO_FIGURES as u64);
        assert_eq!(read_room(&word), (0, None));
        // Under one unit is no room, never rounded up past the look.
        publish_room(&word, Some(ROOM_UNIT - 1));
        assert_eq!(read_room(&word), (1, Some(0)));
        publish_room(&word, Some(ROOM_UNIT + 123));
        assert_eq!(read_room(&word), (2, Some(ROOM_UNIT)));
        publish_room(&word, None);
        assert_eq!(read_room(&word), (3, None));
        // A room past the word's units is held at the last unit but one,
        // so it never reads as no figures.
        publish_room(&word, Some(u64::MAX));
        assert_eq!(
            read_room(&word),
            (4, Some(u64::from(NO_FIGURES - 1) * ROOM_UNIT))
        );
        // The count wraps at 32 bits; it is only compared for change.
        let word = AtomicU64::new(u64::from(u32::MAX) << 32 | u64::from(NO_FIGURES));
        publish_room(&word, Some(0));
        assert_eq!(read_room(&word), (0, Some(0)));
    }

    #[test]
    fn every_pool_has_its_class_and_the_classes_are_in_order() {
        use crate::hostmem::Pool;
        assert_eq!(class(Pool::Streamed), Class::TitleDemand);
        assert_eq!(class(Pool::Geometry), Class::TitleDemand);
        assert_eq!(class(Pool::Copies), Class::Placeable);
        assert_eq!(class(Pool::Bind), Class::Placeable);
        for pool in [
            Pool::Textures,
            Pool::FedHeap,
            Pool::RayTracing,
            Pool::FrameGen,
            Pool::Sharpen,
            Pool::Upload,
            Pool::ReadBack,
            Pool::Diagnostics,
            Pool::AliasPool,
        ] {
            assert_eq!(class(pool), Class::Required, "{pool:?}");
        }
        // No pool is a cache whole: the kept textures are counted apart.
        for pool in crate::hostmem::POOLS {
            assert_ne!(class(pool), Class::Cache, "{pool:?}");
        }
        // The line's classes are the enum's, in the order they give way.
        for (i, (c, _)) in CLASSES.iter().enumerate() {
            assert_eq!(*c as usize, i);
        }
    }

    #[test]
    fn a_launch_budget_equal_to_the_systems_changes_nothing() {
        assert_eq!(budget_of(7_300 * MB, 7_300 * MB), 7_300 * MB);
        assert_eq!(budget_of(7_300 * MB, 7_300 * MB - 1), 7_300 * MB - 1);
        assert_eq!(budget_of(1, u64::MAX), 1);
    }
}

#[cfg(test)]
mod pressure_tests {
    use super::*;

    const MB: u64 = 1 << 20;
    /// Person 1's shape: a 5,072 MB budget, target about 4,755 MB.
    fn figures(used_mb: u64, budget_mb: u64) -> Figures {
        Figures {
            budget: budget_mb * MB,
            system: budget_mb * MB,
            used: used_mb * MB,
        }
    }

    fn run(c: &mut Controller, used_mb: u64, budget_mb: u64, ms: u64) -> Stage {
        let mut stage = c.stage;
        for _ in 0..ms / 100 {
            stage = c.step(figures(used_mb, budget_mb), 100);
        }
        stage
    }

    #[test]
    fn a_spike_over_the_target_releases_nothing() {
        let mut c = Controller::NEW;
        assert_eq!(run(&mut c, 5_781, 5_072, 900), Stage::Calm);
        assert_eq!(run(&mut c, 4_000, 5_072, 5_000), Stage::Calm);
        // The integral still records the exposure.
        assert!(c.integral_mb_ms > 0);
    }

    #[test]
    fn sustained_over_target_releases_held_free_then_demotes() {
        let mut c = Controller::NEW;
        // Over the target but under the budget: held-free at 1 s, demotion at 3 s.
        assert_eq!(run(&mut c, 4_900, 5_072, 1_000), Stage::HeldFree);
        assert_eq!(run(&mut c, 4_900, 5_072, 1_900), Stage::HeldFree);
        assert_eq!(run(&mut c, 4_900, 5_072, 100), Stage::Demote);
    }

    #[test]
    fn past_the_budget_demotes_sooner() {
        let mut c = Controller::NEW;
        assert_eq!(run(&mut c, 5_781, 5_072, 1_000), Stage::Demote);
    }

    #[test]
    fn leaving_needs_the_exit_line_held() {
        let mut c = Controller::NEW;
        assert_eq!(run(&mut c, 5_781, 5_072, 1_000), Stage::Demote);
        // Under the target but above the demote exit line: stays.
        let target = figures(0, 5_072).target() / MB;
        assert_eq!(run(&mut c, target - 10, 5_072, 10_000), Stage::Demote);
        // Well under: one stage at a time, each held.
        assert_eq!(run(&mut c, 4_000, 5_072, 2_000), Stage::HeldFree);
        assert_eq!(run(&mut c, 4_000, 5_072, 2_000), Stage::Calm);
    }

    #[test]
    fn a_budget_shrink_while_over_shortens_the_grace() {
        let mut c = Controller::NEW;
        assert_eq!(run(&mut c, 4_900, 5_372, 100), Stage::Calm);
        // The budget falls 300 MB under the use (Person 1's session): the
        // held-free stage comes after the short grace, not the full one.
        assert_eq!(run(&mut c, 4_900, 5_072, 200), Stage::Calm);
        assert_eq!(run(&mut c, 4_900, 5_072, 100), Stage::HeldFree);
        assert!(c.shrink_debt >= shrink_least(5_072 * MB));
        // Demotion still waits its staged turn after held-free.
        assert_eq!(run(&mut c, 4_900, 5_072, 300), Stage::HeldFree);
        assert_eq!(run(&mut c, 4_900, 5_072, 2_700), Stage::Demote);
    }

    #[test]
    fn a_shrink_under_the_target_is_no_debt() {
        let mut c = Controller::NEW;
        assert_eq!(run(&mut c, 3_000, 5_372, 100), Stage::Calm);
        assert_eq!(run(&mut c, 3_000, 5_072, 5_000), Stage::Calm);
        assert_eq!(c.shrink_debt, 0);
    }

    #[test]
    fn admission_reserves_more_on_a_small_card() {
        // 5,072 MiB reserves a quarter: the limit is 3,804 MiB.
        assert_eq!(admit_limit(5_072 * MB), 5_072 * MB - 5_072 * MB / 4);
        // Mid-sized budgets reserve a flat 1,280 MiB.
        assert_eq!(admit_limit(6_000 * MB), 4_720 * MB);
        // At 7,050 MiB a fifth is already more than the plateau.
        assert_eq!(admit_limit(7_050 * MB), 7_050 * MB - 7_050 * MB / 5);
        // Large budgets keep four fifths; tiny ones reserve a rounded-down quarter.
        assert_eq!(admit_limit(16_000 * MB), 16_000 * MB - 16_000 * MB / 5);
        assert_eq!(admit_limit(30), 23);
        assert_eq!(admit_limit(0), 0);
    }

    #[test]
    fn the_demotion_cap_scales_and_bounds() {
        assert_eq!(demote_cap(5_072 * MB), 5_072 * MB / 256);
        assert_eq!(demote_cap(1 << 30), 8 * MB);
        assert_eq!(demote_cap(64 << 30), 32 * MB);
        let mut c = Controller::NEW;
        let now = Instant::now();
        let budget = 5_072 * MB;
        let cap = demote_cap(budget);
        assert_eq!(c.allowance_at(budget, now), cap);
        c.spend(10 * MB);
        assert_eq!(c.allowance_at(budget, now), cap - 10 * MB);
        c.spend(64 * MB);
        assert_eq!(c.allowance_at(budget, now), 0);
        assert_eq!(c.allowance_at(budget, now + Duration::from_secs(1)), 2 * cap);
        assert_eq!(c.allowance_at(budget, now + Duration::from_secs(365 * 86400)), 2 * cap);
    }

    #[test]
    fn automatic_quality_pressure_keeps_the_stock_thresholds() {
        let mut watch = Watch::default();
        for _ in 0..8 {
            assert!(matches!(watch.step(5172 * MB, 5072 * MB, 0, true, false), Act::Nothing));
        }
        let mut watch = Watch::default();
        for _ in 0..8 {
            assert!(matches!(watch.step(6860 * MB, 7050 * MB, 300, true, false), Act::Nothing));
        }
    }
}
