//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! A graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).
//!
//! The rest (not asked for, not of the first lane) is governed beside the
//! title ([`governor_allowance`]): on a host of eight logical processors or
//! fewer, in play, one worker at a time and at most about half of one
//! processor's time, the deferrable tiers (warm-known graphics, compute no
//! dispatch asked for in earlier runs) left for the menu; on sixteen or
//! more, four workers, so a backlog of thousands drains in minutes rather
//! than beside the whole session; at the menu and while loading, more
//! again. Within the rest, likelihood orders it ([`classify_rest`]): what a
//! bind or an ask points at first ([`promote`], siblings of asked
//! pipelines), then what earlier runs drew or dispatched, ordinary
//! graphics, and the deferrable tiers last, the longest expected compile
//! first within a tier. Stale entries (superseded in their lane, and
//! undispatched compute still queued after ten minutes in play) are
//! cancelled and counted, never made: a later bind, draw or dispatch
//! queues such a pipeline again, ahead of the rest, so cancelling costs
//! no picture, only the warming nobody used. What the title asks for is
//! never governed, deferred or cancelled.
//!
//! With `LARP_PIPELINE_HOLD=drawn` ([`hold_drawn`]) the title is held only
//! for the pipelines draws and dispatches of earlier runs asked for (the
//! drawn list, `LARP_KEEP_DRAWN`, and the dispatched list), queued ahead of
//! the rest ([`Queue`]'s first lane), those that take longest first
//! (`super::took`). The rest is made after the hold, beside the title, by
//! the governor's allowance of workers at a lower priority, and before its end only
//! where it takes no processor from the last ones held for ([`rest_workers`]).
//!
//! Cold first uses beside that queue (`LARP_PIPELINE_COLD_WAIT`, on unless
//! `off`): what a draw or dispatch asks for is made in likelihood order, not
//! the order asked ([`ask_rank`]: work whose loss lasts first, longest
//! expected first; then scene draws expected inside their leave-out budget,
//! shortest first; shadow and other kept work; slow leavable draws last,
//! shortest first). With an unbounded wait, a title thread waiting for a worker helps
//! make short asked-for graphics pipelines instead of idling
//! ([`help_while_waiting`]), a leavable draw whose pipeline was warmed and
//! released is made from its blob on the asking thread rather than queued
//! behind the rest, and a pipeline left out by design is cancelled where it
//! is queued instead of taking a worker and a place in the hold's count.
//! First-use waits are counted by class and length either way
//! ([`note_cold_wait`]), so the switch can be A/B'd from the log. This
//! orders and bounds waits only: no pipeline is dropped that was not
//! already left out, and no leave-out class is widened.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    // Most entries only warm a disk blob. Keep the full host state out of
    // those entries, but retain a stable address for pipelines used by draws.
    made: OnceLock<Option<Box<HostPipeline>>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// Queued in the first lane and not finished ([`FIRST_WAITING`]).
    first: AtomicBool,
    /// The worker making it at the lowest priority, its index + 1 (the
    /// rest after a `drawn` hold); 0 otherwise ([`raise_maker`]).
    maker: AtomicUsize,
    /// Its draws go into the title's shadow maps ([`Pending::draws_shadows`]);
    /// found at the first look.
    shadow: OnceLock<bool>,
    /// A frame without its draws is only a frame without them ([`Pending::can_be_left_out`]);
    /// found at the first look.
    leavable: OnceLock<bool>,
    /// Its draws left out while it was made ([`leave_out_wait`]).
    left: AtomicU64,
    /// Not made because it has a blob ([`super::lost`]).
    passed: AtomicBool,
    /// Milliseconds its making is expected to take ([`expected_ms`]), set
    /// when it is queued in the first lane or asked for; 0 until then.
    expected_ms: AtomicU32,
    /// Its rank among those asked for ([`ask_rank`]); set at the ask.
    ask_rank: AtomicU8,
    /// It was bumped to the front of those asked for ([`bump`]) since it
    /// was last queued from nothing.
    bumped: AtomicBool,
    /// Cached drop reason (`larp_core::diag::reason` code, PR-1):
    /// set once when left out or refused, read per dropped command.
    /// 0 = not cached (still being made, or made).
    reason: AtomicU8,
    /// Left out by design and cancelled where it was queued ([`queue`]):
    /// its answer stands in `made`, and it is queued no more.
    cancelled: AtomicBool,
    /// Left out by policy ([`left_out`]): no host pipeline is ever made
    /// for it in this run, so its draws and dispatches are already
    /// dropped. Set at one of two sites, whichever refuses it first:
    /// in [`Pending::make`], before `made` is set to `None` there, and
    /// in [`queue`]'s cancellation of a left-out pipeline, after its
    /// `made.set(None)` has succeeded (that pipeline never reaches
    /// `make`, so the verdict must be set where it is cancelled; and
    /// only after the set succeeds, so a racing make that produced a
    /// real pipeline is never fast-rejected). Read by the indirect
    /// fast path (`crate::indirectfast`). Never set for a pipeline
    /// that is merely refused, untranslated, or still being made:
    /// verdict true means left out by policy, no host pipeline this
    /// run.
    policy_left_out: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    /// Its host pipeline, if it is made.
    pub(crate) fn made_now(&self) -> Option<&HostPipeline> {
        self.made.get()?.as_deref()
    }

    /// Whether it was left out by policy ([`left_out`]), so no host
    /// pipeline will ever be made for it in this run. Set in
    /// [`Pending::make`] or in [`queue`]'s left-out cancellation,
    /// whichever refuses it first (see the field).
    pub(crate) fn policy_left_out(&self) -> bool {
        self.policy_left_out.load(Ordering::Relaxed)
    }

    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: None,
            first: AtomicBool::new(false),
            maker: AtomicUsize::new(0),
            shadow: OnceLock::new(),
            leavable: OnceLock::new(),
            left: AtomicU64::new(0),
            passed: AtomicBool::new(false),
            expected_ms: AtomicU32::new(0),
            ask_rank: AtomicU8::new(4),
            bumped: AtomicBool::new(false),
            reason: AtomicU8::new(0),
            cancelled: AtomicBool::new(false),
            policy_left_out: AtomicBool::new(false),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: Some(base.clone()),
            first: AtomicBool::new(false),
            maker: AtomicUsize::new(0),
            shadow: OnceLock::new(),
            leavable: OnceLock::new(),
            left: AtomicU64::new(0),
            passed: AtomicBool::new(false),
            expected_ms: AtomicU32::new(0),
            ask_rank: AtomicU8::new(4),
            bumped: AtomicBool::new(false),
            reason: AtomicU8::new(0),
            cancelled: AtomicBool::new(false),
            policy_left_out: AtomicBool::new(false),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        if self.made.get().is_some() {
            return;
        }
        if let Some((code, why)) = left_out_reason(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            self.reason.store(code, Ordering::Relaxed);
            // The verdict the indirect fast path reads: this decision is
            // a function of the run's switches and the host's caps, both
            // fixed for the run, so it cannot be unmade later.
            self.policy_left_out.store(true, Ordering::Relaxed);
            let _ = self.made.set(None);
            notify_completion(self);
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // One a draw of an earlier run asked for is made and kept, as if
        // asked for already ([`drawn_before`]).
        let drawn = !self.computes() && drawn_before(&self.key);
        let warming = !self.computes() && !drawn && self.asked.load(Ordering::Relaxed) == u64::MAX;
        // (while the driver has the code those blobs are for, `super::lost`)
        let (mut made, passed) = super::blobs::unless_on_disk(warming && super::lost::passes_over(), host);
        if passed {
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.passed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                    PASSED.fetch_add(1, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                notify_completion(self);
                return;
            }
            made = host();
        }
        let compute = made.is_some() && self.computes();
        if drawn && made.is_some() {
            KEPT_DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        let keep = made.is_none() || compute || drawn || {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
            if !asked {
                self.warmed.store(true, Ordering::Relaxed);
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            }
            asked
        };
        if keep {
            if made.is_none() {
                // Genuinely lost, split once: a shader that does not
                // translate vs the host refusing the pipeline.
                let untranslated = self
                    .shaders
                    .iter()
                    .any(|s| matches!(s.translated.get(), Some(None)));
                self.reason.store(
                    if untranslated {
                        larp_core::diag::reason::UNTRANSLATED
                    } else {
                        larp_core::diag::reason::HOST_REFUSED
                    },
                    Ordering::Relaxed,
                );
            }
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            let _ = self.made.set(made.map(Box::new));
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            notify_completion(self);
        }
        self.say_left_out();
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether a `drawn` hold makes it before the title gets its input
    /// ([`hold_drawn`]): a graphics pipeline draws of earlier runs asked
    /// for, a compute pipeline dispatches of earlier runs asked for, and
    /// every compute pipeline while no dispatch is listed (a list of the
    /// builds before this). A dispatch with a compute pipeline not made
    /// waits for it whatever it costs (what it writes is read by later
    /// passes and frames, [`Pending::lasting`]); with the list those are
    /// the few the earlier runs did not dispatch.
    fn first_lane(&self) -> bool {
        if hold_none() {
            return false;
        }
        if self.computes() {
            let dispatched = dispatched_list();
            dispatched.is_empty() || dispatched.contains(&self.key)
        } else {
            drawn_before(&self.key)
        }
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Whether its draws go into the title's shadow maps: one of its shaders
    /// has `Shadow` in its name ([`shadow_named`]). The far sun cascades and
    /// the cached lamp shadows are drawn once and kept, so a caster dropped
    /// while its pipeline is made stays missing until the map is drawn again;
    /// such a draw waits a while longer ([`wait_shadow`]). Not a compute
    /// pipeline (lasting already), nor a quad mask variant (its draw falls
    /// back to its base pipeline meanwhile).
    fn draws_shadows(&self) -> bool {
        *self.shadow.get_or_init(|| {
            self.base.is_none() && !self.computes() && self.shaders.iter().any(|s| shadow_named(&s.container.bytes()))
        })
    }

    /// Whether its draws can be left out while it is made ([`leave_out_wait`]): they go to
    /// targets each frame draws again ([`GraphicsState::draws_scene`]), and neither into a
    /// shadow map nor a reflection, some of which are kept over frames. A quad mask variant is
    /// as its base (whose pipeline draws meanwhile, if that is made).
    fn can_be_left_out(&self) -> bool {
        if let Some(base) = &self.base {
            return base.can_be_left_out();
        }
        *self.leavable.get_or_init(|| {
            !self.lasting()
                && self.graphics.as_ref().is_some_and(|g| g.draws_scene())
                && !self.shaders.iter().any(|s| entry_name(&s.container.bytes()).is_some_and(keeps_name))
        })
    }

    /// It is made: how many of its draws were left out meanwhile (the first 16, then at powers
    /// of two).
    fn say_left_out(&self) {
        let draws = self.left.swap(0, Ordering::Relaxed);
        if draws == 0 {
            return;
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            tracing::info!(
                draws,
                frames = crate::frame::current().saturating_sub(self.asked.load(Ordering::Relaxed)),
                shaders = ?self.shaders,
                nth,
                "pipeline: made in play, its draws were left out meanwhile (LARP_PIPELINE_WAIT_MS)"
            );
        }
    }

    /// Its shaders with the title's names for them, from their containers.
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container.bytes()).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it.
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// Whether the title's name of the shader in `container` ([`entry_name`])
/// says it draws shadows (`MS_VS_CascadeShadows_draw`, `PS_CascadeShadows_fade`,
/// `MSNC_VS_Cable_LocalShadow`, ...).
fn shadow_named(container: &[u8]) -> bool {
    entry_name(container).is_some_and(|n| n.contains("Shadow"))
}

/// Whether a shader of this name ([`entry_name`]) draws what may be kept over frames.
fn keeps_name(name: &str) -> bool {
    ["Shadow", "Reflection", "Mirror"].iter().any(|kept| name.contains(kept))
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Whether `p`'s host pipeline is made, being made, or refused: the
/// release drop-reason classification (G2-01), without the waiting
/// [`ready`] does and without allocating a reason string.
/// The cached drop-reason code (0 = none cached).
pub(crate) fn reason_code(p: &Pending) -> u8 {
    p.reason.load(Ordering::Relaxed)
}

pub(crate) fn made_state(p: &Pending) -> u8 {
    match p.made.get() {
        Some(Some(_)) => 0,
        None => 1,
        Some(None) => 2,
    }
}

/// Queue split snapshot for the five-second diagnostics summary
/// (G6-01/02): requested entries, first-lane entries, rest entries,
/// pipelines being made now, and the waiting total. Lane lengths can
/// include stale entries a title thread claimed (passed over by
/// [`Queue::pop`]); the waiting total is the exact count.
pub(crate) fn queue_snapshot() -> [u64; 5] {
    let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    [
        queue.requested.len() as u64,
        queue.first.len() as u64,
        queue.rest.len() as u64,
        making_now(),
        waiting(),
    ]
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Graphics pipelines kept for the draws that asked for them, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
/// Of [`KEPT_FOR_DRAWS`]: kept from their making on because a draw of an
/// earlier run asked for them ([`drawn_before`]).
static KEPT_DRAWN: AtomicU64 = AtomicU64::new(0);

/// `LARP_KEEP_DRAWN` (default on; `0` or `off` turns it off): the graphics
/// pipelines draws ask for are listed on disk (`super::created::note_drawn`),
/// and at the next start each listed one is kept once made instead of being
/// released for its blob. Released, the first draw with it makes it again
/// from the blob on the title's thread, 1.6 to 2 ms each, some 1,450 of
/// them at a world's entry and at scene cuts (larp issue #51). Kept, each
/// holds its driver code in memory for the run. Not part of the shader
/// cache's key: the translation does not change.
fn keep_drawn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_KEEP_DRAWN").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("off"));
        tracing::info!(on, "pipelines: the ones draws asked for in earlier runs kept once made (LARP_KEEP_DRAWN)");
        on
    })
}

/// Whether a draw of an earlier run asked for the graphics pipeline with
/// `key` (the list `super::created::drawn` reads once, at the first ask).
fn drawn_before(key: &str) -> bool {
    drawn_list().contains(key)
}

/// The keys of the graphics pipelines draws of earlier runs asked for
/// (empty with `LARP_KEEP_DRAWN` off), read once.
fn drawn_list() -> &'static HashSet<String> {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        if !keep_drawn() {
            return HashSet::new();
        }
        let (mut drawn, session) = super::created::drawn();
        tracing::info!(
            count = drawn.len(),
            session,
            "pipelines: those draws of earlier runs asked for are kept once made"
        );
        drawn.extend(super::shipped::list().drawn.iter().cloned());
        drawn
    })
}

/// The keys of the compute pipelines dispatches of earlier runs asked for
/// (empty with `LARP_KEEP_DRAWN` off), read once.
fn dispatched_list() -> &'static HashSet<String> {
    static DISPATCHED: OnceLock<HashSet<String>> = OnceLock::new();
    DISPATCHED.get_or_init(|| {
        if !keep_drawn() {
            return HashSet::new();
        }
        let mut dispatched = super::created::dispatched();
        // A list of the builds before the dispatched one (every compute pipeline is then made
        // first, [`Pending::first_lane`]) is told by its being empty: the shipped keys stand in.
        dispatched.extend(super::shipped::list().dispatched.iter().cloned());
        dispatched
    })
}

/// `LARP_PIPELINE_HOLD` (`all`, the default, or `drawn`): what the title is
/// held at its menu for ([`holding_input`]) and its render phases wait for
/// ([`wait_until_all_made`]).
///
/// - `all`: every queued pipeline, the whole listed set (102,515 in one
///   run): 27 to 74 s with every cache warm (graphics pipelines with a
///   blob on disk are passed over, [`Pending::make`]). With the driver's
///   own cache empty (a new driver, another exe name) the driver compiles
///   every compute pipeline and every graphics pipeline a draw asked for
///   before; after a change to the translation (no blob on disk) every
///   pipeline is made anew, 20 to 30 minutes.
/// - `drawn`: the pipelines of the first lane ([`Pending::first_lane`]):
///   the graphics pipelines of the drawn list (about 2,200, at most 6,000)
///   and the compute pipelines dispatches of earlier runs asked for (of
///   2,682; all of them while none is listed), and what the title asks for
///   meanwhile. The rest is made after the hold, beside the title,
///   under the governor ([`governor_allowance`],
///   `LARP_PIPELINE_BACKGROUND_THREADS` to fix its count). A draw with one of them not made
///   yet asks for it ahead of the rest and waits for it as with `all`
///   ([`ready`]); one that can be is left out for a frame instead where
///   `LARP_PIPELINE_WAIT_MS` asks for it ([`leave_out_wait`]).
///
/// `drawn` stands as `all` when the drawn list has fewer than
/// [`DRAWN_HOLD_MIN`] entries (a first run, `LARP_KEEP_DRAWN=0`): the world
/// would start with most of what it draws not made.
///
/// - `none` ([`hold_none`]): `drawn` with an empty first lane, whatever the
///   lists hold: the title is held for nothing, each draw and dispatch waits
///   for its own pipeline (asked ahead of the rest), and everything else is
///   made in the background. For a first run after a change to the
///   translation on a slow CPU: on an i3-10105 with an RX 5700 XT the
///   driver took 2.7 to 8 s a compute pipeline (mesh programs as records,
///   one of them 79 s), and `all` held the title on its loading screen for
///   over an hour.
fn hold_drawn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if hold_none() {
            tracing::info!(
                background_workers = ?background_workers(),
                "pipelines: the title is held for no pipeline, each draw and dispatch waits for its own, the rest is \
                 made in the background (LARP_PIPELINE_HOLD=none)"
            );
            return true;
        }
        if !parse_hold_drawn(std::env::var("LARP_PIPELINE_HOLD").ok().as_deref()) {
            tracing::info!("pipelines: the title is held until every queued pipeline is made (LARP_PIPELINE_HOLD=all)");
            return false;
        }
        let drawn = drawn_list().len();
        if drawn < DRAWN_HOLD_MIN {
            tracing::warn!(
                drawn,
                needed = DRAWN_HOLD_MIN,
                keep_drawn = keep_drawn(),
                "pipelines: LARP_PIPELINE_HOLD=drawn, but the drawn list is too short; the title is held until every \
                 queued pipeline is made"
            );
            return false;
        }
        let dispatched = dispatched_list().len();
        tracing::info!(
            drawn,
            dispatched,
            every_compute_pipeline = dispatched == 0,
            background_workers = ?background_workers(),
            "pipelines: the title is held for the pipelines draws and dispatches of earlier runs asked for, the \
             rest is made after it in the background (LARP_PIPELINE_HOLD=drawn)"
        );
        true
    })
}

/// Entries the drawn list needs for a `drawn` hold ([`hold_drawn`]).
const DRAWN_HOLD_MIN: usize = 200;

fn parse_hold_drawn(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("drawn"))
}

/// `LARP_PIPELINE_HOLD=none` (see [`hold_drawn`]).
fn hold_none() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_hold_none(std::env::var("LARP_PIPELINE_HOLD").ok().as_deref()))
}

fn parse_hold_none(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
}

/// `LARP_PIPELINE_BACKGROUND_THREADS` (1 to 32): how many workers may make
/// the rest at once, whatever the governor would allow
/// ([`governor_allowance`]). Unset, the governor chooses by the host's
/// logical processors and whether the title is in play; a fixed two was
/// wrong at both ends measured: on 4 cores/8 threads two lowest-priority
/// compilers still take SMT siblings, cache and driver locks from every
/// frame, and on 8 cores/16 threads two drained a 12,152-deep queue at
/// single-digit pipelines a second beside a whole session.
fn background_workers() -> Option<usize> {
    static COUNT: OnceLock<Option<usize>> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let asked = parse_background_workers(std::env::var("LARP_PIPELINE_BACKGROUND_THREADS").ok().as_deref());
        if let Some(n) = asked {
            tracing::info!(background_workers = n, "pipelines: the rest is made by this many workers at once, whatever the governor would allow (LARP_PIPELINE_BACKGROUND_THREADS)");
        }
        asked
    })
}

fn parse_background_workers(value: Option<&str>) -> Option<usize> {
    value.and_then(|v| v.trim().parse::<usize>().ok()).map(|n| n.clamp(1, 32))
}

/// The background workers of before the governor, and with it off
/// (`LARP_PIPELINE_GOVERNOR=off`, for an A/B on one PC).
const BACKGROUND_WORKERS: usize = 2;

/// Whether the drain governor stands (`LARP_PIPELINE_GOVERNOR=off` turns
/// the budgeting, the deferral and the stale cancellation off; the
/// ordering and the promotions stay, as they cost no processor).
fn governor_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_governor(std::env::var("LARP_PIPELINE_GOVERNOR").ok().as_deref());
        tracing::info!(on, processors = crate::threadpol::usable_processors(), "pipelines: the background drain governor (LARP_PIPELINE_GOVERNOR=off: the fixed background workers of before)");
        on
    })
}

fn parse_governor(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "no"))
}

/// What the governor allows the rest now: how many workers may make it at
/// once, the share of one processor it may take over time (permille;
/// `None`: no time budget beyond the concurrency), and whether the
/// deferrable tiers ([`DEFER_TIER`]) may be taken at all.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Allowance {
    concurrency: usize,
    duty_permille: Option<u32>,
    deferrable: bool,
}

/// The allowance for a host of `processors` logical processors, in play or
/// at its menu/loading (`in_play` false, [`in_play`]), held at its menu
/// for the queue or not (`holding`), with the explicit `asked` worker
/// count if one was given. Asked-for and first-lane work is never under
/// this: any worker takes it at once, so a draw that waits still finds
/// the whole pool, and the workers no longer end after a hold only to be
/// wanted again at a menu.
fn governor_allowance(processors: usize, in_play: bool, holding: bool, asked: Option<usize>, on: bool) -> Allowance {
    if holding {
        // Held at the menu for these pipelines: every worker, as before.
        // Beside a `drawn` hold's last held-for, [`rest_now`] still says
        // how much of the rest runs.
        return Allowance { concurrency: 32, duty_permille: None, deferrable: true };
    }
    if let Some(n) = asked {
        return Allowance { concurrency: n, duty_permille: None, deferrable: true };
    }
    if !on {
        return Allowance { concurrency: BACKGROUND_WORKERS, duty_permille: None, deferrable: true };
    }
    if !in_play {
        // The menu and loading: the title has little to do, drain hard.
        // Capped where the driver's compiles start to slow each other.
        return Allowance { concurrency: (processors / 2).clamp(4, 8), duty_permille: None, deferrable: true };
    }
    match processors {
        // 4 cores/8 threads and under: one compiler, about half of one
        // processor over time, and nothing deferrable. The rest waits
        // for a menu; what play actually asks for jumps it.
        ..=8 => Allowance { concurrency: 1, duty_permille: Some(500), deferrable: false },
        9..=15 => Allowance { concurrency: 2, duty_permille: None, deferrable: true },
        // 8 cores/16 threads and over: spare processors exist; using
        // them ends the contention window instead of stretching it.
        _ => Allowance { concurrency: 4, duty_permille: None, deferrable: true },
    }
}

/// The allowance now, by the host and the title's phase.
fn allowance_now() -> Allowance {
    governor_allowance(crate::threadpol::usable_processors(), in_play(), holding_input(), background_workers(), governor_on())
}

/// The governor's time budget as a debt: a rest compile charges what it
/// took, the debt is forgiven at the duty rate, and no rest compile
/// starts while debt stands. Charged on completion, so a pass-over that
/// took nothing costs nothing; capped, so one compile of a minute does
/// not pause the rest for two.
struct Governor {
    debt_ms: f64,
    at: Option<Instant>,
    /// The last allowance said in the log, with the phase it was of.
    said: Option<(Allowance, bool)>,
}

static GOVERNOR: Mutex<Governor> = Mutex::new(Governor { debt_ms: 0.0, at: None, said: None });

/// The most debt one compile may leave (ms): at half a processor, a
/// pause of about four seconds after the longest compiles.
const GOVERNOR_DEBT_CAP_MS: f64 = 2_000.0;
/// The most credit idleness may bank (ms of debt below zero), so a long
/// menu does not buy a burst in play.
const GOVERNOR_CREDIT_CAP_MS: f64 = 500.0;

impl Governor {
    /// Forgives debt for the time since it was last looked at, at
    /// `duty_permille` of one processor.
    fn forgive(&mut self, now: Instant, duty_permille: u32) {
        if let Some(at) = self.at {
            let ms = now.duration_since(at).as_secs_f64() * 1000.0;
            self.debt_ms = (self.debt_ms - ms * f64::from(duty_permille) / 1000.0).max(-GOVERNOR_CREDIT_CAP_MS);
        }
        self.at = Some(now);
    }

    fn may_start(&mut self, now: Instant, allowance: Allowance) -> bool {
        match allowance.duty_permille {
            None => true,
            Some(duty) => {
                self.forgive(now, duty);
                self.debt_ms <= 0.0
            }
        }
    }

    fn charge(&mut self, now: Instant, allowance: Allowance, took: Duration) {
        if let Some(duty) = allowance.duty_permille {
            self.forgive(now, duty);
            self.debt_ms = (self.debt_ms + took.as_secs_f64() * 1000.0).min(GOVERNOR_DEBT_CAP_MS);
        }
    }
}

/// Whether a rest compile may start now under the time budget, saying a
/// change of allowance in the log (the queue's depth then).
fn governor_may_start(allowance: Allowance) -> bool {
    let mut governor = GOVERNOR.lock().unwrap_or_else(|e| e.into_inner());
    let phase = (allowance, in_play());
    if governor.said != Some(phase) {
        governor.said = Some(phase);
        tracing::info!(
            processors = crate::threadpol::usable_processors(),
            in_play = phase.1,
            rest_workers_at_once = allowance.concurrency,
            duty_permille = ?allowance.duty_permille,
            deferrable = allowance.deferrable,
            queued = waiting(),
            "pipelines: the background drain governor's allowance"
        );
    }
    governor.may_start(Instant::now(), allowance)
}

/// A rest compile took `took`: charged to the time budget where one stands.
fn governor_charge(took: Duration) {
    let allowance = allowance_now();
    if allowance.duty_permille.is_some() {
        GOVERNOR.lock().unwrap_or_else(|e| e.into_inner()).charge(Instant::now(), allowance, took);
    }
}

/// Each worker's own thread handle (`OpenThread`, as a number; 0: none),
/// by its index, never closed: a handle closed and its number taken again
/// would raise another thread ([`raise_maker`]).
static WORKER_THREADS: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];

/// A title thread raised the worker ([`raise_maker`]): it sets its own
/// priority again before its next pipeline.
static WORKER_RAISED: [AtomicBool; 32] = [const { AtomicBool::new(false) }; 32];

/// Workers raised for a title thread that waited ([`raise_maker`]).
static RAISED: AtomicU64 = AtomicU64::new(0);

/// A draw or dispatch asks for `p`, not made yet: a worker that makes it at
/// the lowest priority (one of the rest after a `drawn` hold, taken before
/// anything asked) is raised to normal, the title thread's own, so the
/// wait is not left to the time the title's threads leave over. What is
/// asked for is never taken at the lowest priority ([`workers`]); this is
/// for what was taken before the ask. The worker may have gone on to its
/// next pipeline meanwhile, which then has the raise; it sets its own
/// priority again before the one after ([`WORKER_RAISED`]).
fn raise_maker(p: &Pending) {
    let maker = p.maker.load(Ordering::Relaxed);
    let Some(i) = maker.checked_sub(1) else { return };
    let Some(handle) = WORKER_THREADS.get(i).map(|h| h.load(Ordering::Relaxed)).filter(|&h| h != 0) else {
        return;
    };
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
    // SAFETY: a worker's thread handle, open for the process's life; a
    // thread that has ended is not changed by it.
    let _ = unsafe { SetThreadPriority(HANDLE(handle as *mut _), THREAD_PRIORITY_NORMAL) };
    // Marked after the raise: a worker that looked at its mark just before
    // keeps the raise for one pipeline more, never for good.
    if let Some(raised) = WORKER_RAISED.get(i) {
        raised.store(true, Ordering::Relaxed);
    }
    if RAISED.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::debug!(
            worker = i,
            "pipelines: a draw or dispatch asked for one a background worker was making, the worker raised \
             (the first)"
        );
    }
}

// Pending is stable in its Arc. Shared stripes keep completion signalling
// bounded in memory, without waking every unrelated pipeline waiter.
type Completion = (Mutex<()>, Condvar);
const COMPLETION_STRIPES: usize = 64;
static DONE: [Completion; COMPLETION_STRIPES] =
    [const { (Mutex::new(()), Condvar::new()) }; COMPLETION_STRIPES];

fn completion(p: &Pending) -> &'static Completion {
    let addr = std::ptr::from_ref(p).addr();
    &DONE[((addr >> 5) ^ (addr >> 12)) % COMPLETION_STRIPES]
}

fn notify_completion(p: &Pending) {
    let (lock, done) = completion(p);
    // A waiter checks made while holding the same mutex before it parks.
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    done.notify_all();
}

/// The next reason for a required waiter to run without a notification.
/// Only an uncapped waiter may help other jobs. Otherwise the deadline
/// and the existing long-wait report are its only timers.
fn next_wait(elapsed: Duration, max: Option<Duration>, next_report: Duration, poll_help: bool) -> Duration {
    let until = max.map_or(next_report, |cap| cap.min(next_report));
    let left = until.saturating_sub(elapsed);
    if poll_help { left.min(Duration::from_millis(5)) } else { left }
}

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The governor's counts, said in its log line and at the drain's end:
/// rest pipelines made by workers and their time, stale entries cancelled
/// in their lane, undispatched compute cancelled after standing queued in
/// play, and promotions (at a bind, of a sibling, by an ask).
static REST_MADE: AtomicU64 = AtomicU64::new(0);
static REST_MS: AtomicU64 = AtomicU64::new(0);
static CANCELLED_STALE: AtomicU64 = AtomicU64::new(0);
static CANCELLED_AGED: AtomicU64 = AtomicU64::new(0);
static PROMOTED_BIND: AtomicU64 = AtomicU64::new(0);
static PROMOTED_SIBLING: AtomicU64 = AtomicU64::new(0);
static PROMOTED_ASK: AtomicU64 = AtomicU64::new(0);

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    let first_ask = p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok();
    if first_ask {
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
        // The next start keeps it once made ([`drawn_before`]); a `drawn`
        // hold makes it first ([`Pending::first_lane`]).
        if keep_drawn() {
            if p.computes() {
                super::created::note_dispatched(&p.key);
            } else {
                super::created::note_drawn(&p.key);
            }
        }
    }
    if p.made.get().is_none() {
        let began = Instant::now();
        let state = p.queue_state.load(Ordering::Relaxed);
        start(p, REQUESTED);
        raise_maker(p);
        if first_ask {
            // What shares its pixel, mesh or compute program is likely
            // asked soon (a camera turn, the next material): ahead of
            // the rest, behind everything actually asked for.
            promote_siblings(p, SIBLINGS_PROMOTED);
            say_not_left_out(p);
        }
        if let Some(budget) = leave_out_wait(p) {
            // Once: a compile of a second would cost every frame of it the wait.
            if p.asked.load(Ordering::Relaxed) == frame {
                // Warmed and released, it is made again from its blob in
                // milliseconds: on this thread, not behind the queue for a
                // worker the budget may not outlast. One a worker has
                // taken already is waited for as before.
                if !(cold_wait_on()
                    && !p.computes()
                    && (p.warmed.load(Ordering::Relaxed) || p.passed.load(Ordering::Relaxed))
                    && claim(p))
                {
                    wait_budgeted(p, frame, budget);
                } else {
                    CLAIMED_WARM.fetch_add(1, Ordering::Relaxed);
                    make_here(p);
                }
            }
            if p.made.get().is_none() {
                p.left.fetch_add(1, Ordering::Relaxed);
                larp_core::diag::add(larp_core::diag::C::PipeLeftOut, 1);
            }
        } else if waits_for_all() || !p.can_be_left_out() {
            // Required compute and persistent writes cannot be recovered by redrawing next frame.
            wait_for(p, frame);
        } else if let Some(cap) = lasting_live_wait(p, frame) {
            wait_live(p, frame, cap);
        } else {
            wait(p, frame);
            if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                wait_lasting(p, frame);
            } else if p.made.get().is_none() && p.draws_shadows() {
                wait_shadow(p, frame);
            }
        }
        let waited = began.elapsed();
        if waited >= Duration::from_millis(1) && in_play() {
            note_cold_wait(p, waited, p.made.get().is_some(), state);
        }
    }
    p.made.get()?.as_deref()
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// `LARP_PIPELINE_WAIT_MS`: how long a frame in play waits for the new pipelines of draws that
/// can be left out ([`Pending::can_be_left_out`]), before it goes on without them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LeaveOut {
    /// `auto`: [`AUTO_WAIT`] where the driver's compiles are slow (`super::lost::slow`), else
    /// every draw waits for its pipeline.
    Auto,
    /// Unset or `0`: every draw waits, however long.
    Never,
    After(Duration),
}

fn parse_leave_out(raw: Option<&str>) -> LeaveOut {
    match raw.map(str::trim) {
        Some(v) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => {
            parse_wait_budget(raw).map_or(LeaveOut::Never, LeaveOut::After)
        }
        Some(v) if v.eq_ignore_ascii_case("auto") => LeaveOut::Auto,
        _ => LeaveOut::Never,
    }
}

impl LeaveOut {
    fn budget(self, slow: bool) -> Option<Duration> {
        match self {
            LeaveOut::Auto => slow.then_some(AUTO_WAIT),
            LeaveOut::Never => None,
            LeaveOut::After(wait) => Some(wait),
        }
    }
}

/// One frame at 60, about a third of one at the frame rates the RDNA1
/// logs show: most pipelines the driver has the code of are made by then,
/// and a draw left out past it is drawn again next frame. (It was two
/// frames; a hand-set 8 ms in one log lost no frame to it.)
const AUTO_WAIT: Duration = Duration::from_millis(16);

/// What `LARP_PIPELINE_WAIT_MS` asks for. Read once.
fn wait_asked() -> LeaveOut {
    static ASKED: OnceLock<LeaveOut> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = parse_leave_out(std::env::var("LARP_PIPELINE_WAIT_MS").ok().as_deref());
        tracing::info!(?asked, "pipelines: whether draws are left out while their pipeline is made (LARP_PIPELINE_WAIT_MS)");
        asked
    })
}

/// The frame's wait for draws that can be left out, or none: every draw waits.
fn pipeline_wait_budget() -> Option<Duration> {
    wait_asked().budget(super::lost::slow())
}

/// Whether draws are left out once the driver's compiles are known to be slow.
pub(super) fn leaves_out_where_slow() -> bool {
    wait_asked() == LeaveOut::Auto
}

/// How long the draw that asks for `p` waits before it is left out; `None` if it is not to be.
/// Only in play: the first frames of a world set up what later ones keep ([`waits_for_all`]).
fn leave_out_wait(p: &Pending) -> Option<Duration> {
    let budget = pipeline_wait_budget()?;
    (in_play() && p.can_be_left_out()).then_some(budget)
}

/// A first ask in play for a pipeline whose draws cannot be left out,
/// where a wait budget stands for those that can: said (the first few,
/// then at powers of two), and waited for as before. There is no
/// quality-preserving fallback to bound this wait with: dropping a
/// dispatch, a shadow caster, a reflection or a bake loses work later
/// frames read and do not redraw, so the bound applies only where the
/// fallback is the same draw next frame ([`Pending::can_be_left_out`]).
/// What bounds these instead is that they are asked for ahead of the
/// whole rest, their maker is raised, and their siblings were promoted
/// at the bind and the ask ([`promote`], [`promote_siblings`]), so the
/// compile is usually already running or done.
fn say_not_left_out(p: &Pending) {
    if pipeline_wait_budget().is_none() || !in_play() || p.can_be_left_out() {
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
    if nth <= 16 || nth.is_power_of_two() {
        tracing::info!(
            compute = p.computes(),
            lasting = p.lasting(),
            shadows = p.draws_shadows(),
            queued = waiting(),
            nth,
            "pipeline: first asked in play and not left out (dropping it would lose work later frames \
             read); queued ahead of the rest and waited for"
        );
    }
}

/// A list first binds `p` (`super::bound`): ahead of the rest it goes,
/// behind everything a draw or dispatch actually asked for, and its
/// siblings with it ([`promote_siblings`]). A bind is usually a draw in
/// the same list or an earlier pass (shadow, depth, cull), so the compile
/// gets that much of a head start instead of beginning at the draw that
/// blocks on it; a pipeline bound and never drawn costs one compile the
/// rest would have done anyway. Once per pipeline (the caller's first
/// bind), and a single atomic check where it is made already.
pub(crate) fn promote(p: &Arc<Pending>) {
    if p.made.get().is_some() || p.shaders.is_empty() || super::skipped_shader(&p.shaders).is_some() {
        return;
    }
    let before = p.queue_state.load(Ordering::Relaxed);
    // Not one of the first lane: it stands ahead of the rest already, and
    // promoting it would put it under the governor with the rest.
    if (before == QUEUED && !p.first.load(Ordering::Relaxed)) || before == NOT_QUEUED {
        start(p, PREFETCH);
        if p.queue_state.load(Ordering::Relaxed) == PREFETCH {
            PROMOTED_BIND.fetch_add(1, Ordering::Relaxed);
        }
    }
    // Fewer than at an ask: a bind is a weaker word, and a scene cut
    // binds hundreds in a frame.
    promote_siblings(p, 2);
}

/// The rest by the pixel, mesh or compute program it shares: what an ask
/// or a bind promotes beside itself ([`promote_siblings`]). Weak, and
/// only of the rest: a pipeline of the first lane needs no promotion.
/// The vertex program is left out: half the title shares a handful, and
/// they say nothing about what is drawn next.
struct Siblings {
    list: Vec<std::sync::Weak<Pending>>,
    /// Where the next look starts, so a program shared by thousands is
    /// walked over successive asks, not rescanned from the top each time.
    cursor: usize,
}

static SIBLINGS: Mutex<Option<HashMap<String, Siblings>>> = Mutex::new(None);

/// The programs of `p` that name its siblings.
fn sibling_programs(p: &Pending) -> impl Iterator<Item = &str> {
    p.shaders.iter().filter(|s| matches!(s.stage, "pixel" | "mesh" | "compute")).map(|s| s.hash.as_str())
}

/// `p` joined the rest: remembered under its programs for promotion.
fn index_sibling(p: &Arc<Pending>) {
    let mut held = SIBLINGS.lock().unwrap_or_else(|e| e.into_inner());
    let by_program = held.get_or_insert_with(HashMap::new);
    for hash in sibling_programs(p) {
        by_program
            .entry(hash.to_owned())
            .or_insert_with(|| Siblings { list: Vec::new(), cursor: 0 })
            .list
            .push(Arc::downgrade(p));
    }
}

/// How many siblings one ask or bind promotes, and how many entries of a
/// program's list it looks at to find them: a camera turn asks for
/// several pipelines at once, each promoting a few, and no recording
/// thread walks a list of thousands.
const SIBLINGS_PROMOTED: usize = 8;
const SIBLINGS_LOOKED_AT: usize = 128;

/// Promotes up to `cap` of the rest that share a program with `p` ahead
/// of the rest ([`PREFETCH`]), behind everything asked for.
fn promote_siblings(p: &Arc<Pending>, cap: usize) {
    let mut candidates: Vec<Arc<Pending>> = Vec::new();
    {
        let mut held = SIBLINGS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(by_program) = held.as_mut() else { return };
        for hash in sibling_programs(p) {
            let Some(siblings) = by_program.get_mut(hash) else { continue };
            let len = siblings.list.len();
            if len == 0 {
                continue;
            }
            let mut looked = 0;
            while looked < SIBLINGS_LOOKED_AT.min(len) && candidates.len() < cap {
                let at = siblings.cursor % len;
                siblings.cursor = at + 1;
                looked += 1;
                if let Some(sibling) = siblings.list[at].upgrade()
                    && !Arc::ptr_eq(&sibling, p)
                    && sibling.queue_state.load(Ordering::Relaxed) == QUEUED
                    && sibling.made.get().is_none()
                    && !candidates.iter().any(|c| Arc::ptr_eq(c, &sibling))
                {
                    candidates.push(sibling);
                }
            }
            if candidates.len() >= cap {
                break;
            }
        }
    }
    for sibling in candidates {
        start(&sibling, PREFETCH);
        if sibling.queue_state.load(Ordering::Relaxed) == PREFETCH {
            PROMOTED_SIBLING.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// `LARP_PIPELINE_COLD_WAIT`: the cold first-use ordering, helping and
/// cancellation at the head of this module. On unless `off`/`0`; off is the
/// order asked, waits that only wait, and left-out pipelines queued to be
/// refused by a worker. The wait counts ([`note_cold_wait`]) are kept
/// either way, for the A/B.
fn cold_wait_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_cold_wait(std::env::var("LARP_PIPELINE_COLD_WAIT").ok().as_deref());
        tracing::info!(on, "pipelines: cold first-use ordering and helping (LARP_PIPELINE_COLD_WAIT=off: as before)");
        on
    })
}

fn parse_cold_wait(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// A leavable draw expected inside this is a quick win among those asked
/// for: made before shadow and other kept work, it is drawn this frame for
/// a delay no kept pipeline can feel (about the leave-out budget).
const QUICK_LEAVABLE_MS: u32 = 32;

/// Where `p`, asked for now and expected to take `expected` ms, stands
/// among those asked for ([`Queue::push`]), likeliest to matter first:
///
/// 1. lasting work (a dispatch, the bake): dropped, its loss is kept by
///    later frames, so it is never left to wait behind a draw that can be
///    left out for a frame; longest expected first, so the tail of a cold
///    burst is begun while the other workers clear the short ones.
/// 2. leavable scene draws expected within [`QUICK_LEAVABLE_MS`], shortest
///    first: the most of them drawn inside the frame's leave-out budget.
/// 3. shadow draws (a caster dropped stays missing from a kept map), then
/// 4. other kept work (reflections and the like), longest first as 1.
/// 5. slow leavable draws, shortest first: they are left out meanwhile,
///    which a frame redraws, and shortest first ends the pop-in of the
///    most of them soonest once the kept work is made.
fn ask_rank(p: &Pending, expected: u32) -> u8 {
    rank_of(p.lasting(), p.draws_shadows(), p.can_be_left_out(), expected)
}

fn rank_of(lasting: bool, shadow: bool, leavable: bool, expected: u32) -> u8 {
    match (lasting, shadow, leavable) {
        (true, _, _) => 1,
        (_, _, true) if expected <= QUICK_LEAVABLE_MS => 2,
        (_, true, _) => 3,
        (_, _, true) => 5,
        _ => 4,
    }
}

/// Whether those of `rank` go longest expected first ([`ask_rank`]); the
/// leavable ranks go shortest first.
fn longest_first(rank: u8) -> bool {
    matches!(rank, 1 | 3 | 4)
}

/// First-use waits in play by class (lasting, shadow, leavable, other) and
/// length (<4, <16, <50, <250, <1000 ms, longer), their milliseconds, and
/// those that ended with the pipeline still not made; the queue state the
/// pipeline stood in when first asked for; and what the cold-wait work did:
/// pipelines a waiting thread helped make and their milliseconds, leavable
/// pipelines made from their blob on the asking thread, pipelines left out
/// by design cancelled where queued, and stale queue entries passed over.
static COLD_WAITS: [AtomicU64; 24] = [const { AtomicU64::new(0) }; 24];
static COLD_MS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static COLD_LEFT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static COLD_STATE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static HELPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static CLAIMED_WARM: AtomicU64 = AtomicU64::new(0);
static CANCELLED_LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static STALE_ENTRIES: AtomicU64 = AtomicU64::new(0);

fn cold_class(p: &Pending) -> usize {
    if p.lasting() {
        0
    } else if p.draws_shadows() {
        1
    } else if p.can_be_left_out() {
        2
    } else {
        3
    }
}

fn cold_bucket(waited: Duration) -> usize {
    [4, 16, 50, 250, 1000].iter().position(|&ms| waited < Duration::from_millis(ms)).unwrap_or(5)
}

/// Counts a first-use wait in play ([`ready`]) and says the counts at most
/// every 30 s while they grow: the cold cohort's waits by what could not be
/// dropped, which the queue-depth lines alone do not say.
fn note_cold_wait(p: &Pending, waited: Duration, made: bool, state: u8) {
    let class = cold_class(p);
    COLD_WAITS[class * 6 + cold_bucket(waited)].fetch_add(1, Ordering::Relaxed);
    COLD_MS[class].fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
    if !made {
        COLD_LEFT[class].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(at) = COLD_STATE.get(usize::from(state)) {
        at.fetch_add(1, Ordering::Relaxed);
    }
    static SAID: Mutex<Option<Instant>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(30) {
        return;
    }
    *said = Some(Instant::now());
    drop(said);
    let by_class = |counts: &[AtomicU64; 24]| {
        ["lasting", "shadow", "leavable", "other"]
            .iter()
            .enumerate()
            .map(|(c, name)| {
                let buckets: Vec<String> =
                    counts[c * 6..c * 6 + 6].iter().map(|n| n.load(Ordering::Relaxed).to_string()).collect();
                format!("{name} [{}] {} ms, {} left", buckets.join("/"), COLD_MS[c].load(Ordering::Relaxed), COLD_LEFT[c].load(Ordering::Relaxed))
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    tracing::info!(
        waits = %by_class(&COLD_WAITS),
        state_at_ask = format_args!(
            "not queued {}/queued {}/prefetch {}/asked {}/making {}",
            COLD_STATE[0].load(Ordering::Relaxed),
            COLD_STATE[1].load(Ordering::Relaxed),
            COLD_STATE[2].load(Ordering::Relaxed),
            COLD_STATE[3].load(Ordering::Relaxed),
            COLD_STATE[4].load(Ordering::Relaxed)
        ),
        helped = HELPED[0].load(Ordering::Relaxed),
        helped_ms = HELPED[1].load(Ordering::Relaxed),
        claimed_warm = CLAIMED_WARM.load(Ordering::Relaxed),
        cancelled_left_out = CANCELLED_LEFT_OUT.load(Ordering::Relaxed),
        stale_entries = STALE_ENTRIES.load(Ordering::Relaxed),
        being_made = waiting(),
        "pipelines: cold first-use waits in play by class and length (<4/<16/<50/<250/<1000/longer ms), since the start"
    );
}

/// Whether the world runs: its render phases are built (where this build's are known) and the
/// title has its input.
pub(super) fn in_play() -> bool {
    !holding_input() && (PHASES_DONE.load(Ordering::Relaxed) || HEARTBEAT.load(Ordering::Relaxed) == 0)
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`LARP_D3D12_GBV` with the debug layer; `crate::host`). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LARP_D3D12_DEBUG").is_some()
            && std::env::var_os("LARP_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Wait for a required pipeline, feeding the watchdog when available. With
/// a configured deadline only pool workers enter the driver. With no cap
/// the requester may claim the target, or help another short graphics job
/// instead of idling behind the worker compiling its target.
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let mut said = Duration::from_secs(60);
        let mut helps = 0;
        while p.made.get().is_none() {
            if wait_over(started.elapsed(), pipeline_wait_max()) {
                // Recheck after the clock: normal completion at the deadline
                // wins. No synthetic PSO and no silent loss of required work.
                if p.made.get().is_some() {
                    break;
                }
                crate::host::fail_pipeline(format_args!(
                    "pipeline {} is still pending after {} s; ending the run rather than omitting its draw or dispatch",
                    p.key, started.elapsed().as_secs()
                ));
            }
            // A worker is making it and this thread would only idle, in a
            // cold burst for seconds: make short asked-for graphics
            // pipelines meanwhile ([`help_while_waiting`]), checking for
            // this one between each. Never while the workers are held
            // back for the driver probe ([`Alone`]), whose few makes must
            // stand alone, and never a compute pipeline, whose compile
            // could hold this thread long past this pipeline's making.
            if cold_wait_on()
                && helps < HELP_MOST
                && started.elapsed() >= HELP_AFTER
                && !HOLD_BACK.load(Ordering::Relaxed)
                && help_while_waiting(p)
            {
                helps += 1;
                continue;
            }
            let cap = pipeline_wait_max();
            let poll_help = cap.is_none() && cold_wait_on() && helps < HELP_MOST;
            until_made(p, next_wait(started.elapsed(), cap, said, poll_help));
            if p.made.get().is_none() && started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    if !holding_input() {
        count_in_play(waited, here);
    }
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            tracing::info!(
                ms = waited.as_millis() as u64,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait this long with a worker making the pipeline is a cold one worth
/// helping in; shorter, the worker is nearly done and the queue's own order
/// should stand. One wait helps at most [`HELP_MOST`] pipelines, each
/// expected within [`HELP_EXPECTED_MS`], so helping cannot turn one wait
/// into an unbounded compile shift on a title thread.
const HELP_AFTER: Duration = Duration::from_millis(25);
const HELP_MOST: u32 = 32;
const HELP_EXPECTED_MS: u32 = 250;

/// Makes one short asked-for or first-lane graphics pipeline on this
/// waiting thread ([`Queue::pop_help`]); whether there was one. What it
/// makes is work a draw or dispatch already asked for or the hold is for,
/// so it is likelier needed soon than anything of the rest, and every one
/// made is one fewer cold wait behind this one.
fn help_while_waiting(target: &Arc<Pending>) -> bool {
    if !inline_compiles_allowed(pipeline_wait_max()) {
        return false;
    }
    let job = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.pop_help(target)
    };
    let Some(job) = job else { return false };
    let began = Instant::now();
    make_here(&job);
    HELPED[0].fetch_add(1, Ordering::Relaxed);
    HELPED[1].fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
    true
}

/// Waits for pipelines in play since the last line: how many, how many the waiting thread made
/// itself, their time in all and the longest (us), and how many took 4 ms or more.
static IN_PLAY: Mutex<([u64; 5], Option<Instant>)> = Mutex::new(([0; 5], None));

/// Counts a wait in play, and says the count at most every 10 s. The waits too short for a line of
/// their own ([`LONG_WAIT`]) are the small hitches of a camera that turns to things not drawn
/// before: each a released pipeline made again (`Pending::make`).
fn count_in_play(waited: Duration, here: bool) {
    let us = waited.as_micros() as u64;
    crate::stutter::add(crate::stutter::Work::Pipelines, us);
    let mut held = IN_PLAY.lock().unwrap_or_else(|e| e.into_inner());
    let (counts, said) = &mut *held;
    counts[0] += 1;
    counts[1] += u64::from(here);
    counts[2] += us;
    counts[3] = counts[3].max(us);
    counts[4] += u64::from(us >= 4_000);
    if said.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(10) {
        return;
    }
    let [waits, made_here, total, longest, of_4_ms] = std::mem::take(counts);
    *said = Some(Instant::now());
    drop(held);
    tracing::info!(
        waits,
        made_here,
        total_ms = total / 1000,
        longest_ms = longest as f64 / 1000.0,
        of_4_ms_or_more = of_4_ms,
        "pipelines: waits of draws and dispatches in play since the last line"
    );
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            // When pipelines last finished being made, for the stall
            // bound below: feeding while nothing finishes masks a hung
            // compiler or driver for good.
            let mut progress = FINISHED.load(Ordering::Relaxed) + made_so_far();
            let mut progressed = Instant::now();
            let mut stall_said = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                let now_progress = FINISHED.load(Ordering::Relaxed) + made_so_far();
                if now_progress != progress {
                    progress = now_progress;
                    progressed = Instant::now();
                    stall_said = false;
                }
                // A card wait has its own bound (`host::wait_card`) and
                // validation frames say nothing the watchdog should
                // judge; those feed regardless. Queue and pipeline
                // waits feed only while pipelines finish: past the
                // bound (and a minute's grace for the bounded waits
                // themselves to give up) the watchdog is left to end a
                // run whose compiles are hung, said once.
                let always = CARD_WAITS.load(Ordering::Relaxed) != 0 || feeds_always();
                let for_pipelines = queue_feeds()
                    || IN_WAIT.load(Ordering::Relaxed) != 0
                    || AT_PHASES.load(Ordering::Relaxed);
                if !for_pipelines {
                    progressed = Instant::now();
                }
                let stalled = for_pipelines && !always && feed_stalled(progressed.elapsed(), pipeline_wait_max());
                if stalled && !stall_said {
                    stall_said = true;
                    tracing::error!(
                        s = progressed.elapsed().as_secs(),
                        being_made = waiting(),
                        "title's watchdog: no pipeline has finished in this long; it is no \
                         longer fed for the queue (LARP_PIPELINE_WAIT_MAX_S=0 feeds however long)"
                    );
                }
                if at != 0 && (always || (for_pipelines && !stalled)) {
                    // SAFETY: the heartbeat of this build of the title
                    // (`larp_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// Waits for the card ([`card_wait_feeds`]) that feed the watchdog now ([`feeder`]).
static CARD_WAITS: AtomicU64 = AtomicU64::new(0);

/// The watchdog is fed while this lives ([`card_wait_feeds`]).
pub(crate) struct CardWaitFeed(());

impl Drop for CardWaitFeed {
    fn drop(&mut self) {
        CARD_WAITS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Feeds the title's watchdog while a long wait for the card lasts (`host::wait_card`);
/// `None` where its heartbeat is not known for this build, or with
/// `LARP_CARD_WAIT_FEED=0`.
///
/// The title's thread waits for a fence the relay signals once the card ends a
/// submission; while the card is held up the title stands still with no call of ours
/// slow. On an 8 GB card at its memory budget one submission took 33 s and the card then
/// went on, but the title's 30 s watchdog had ended the run (ka1qux/clancy-larp
/// a317932, their #1008). A hung card is still reset by Windows at its GPU timeout, and
/// the removed device ends the run with its own report; `host::wait_card` feeds for a
/// bounded time only.
pub(crate) fn card_wait_feeds() -> Option<CardWaitFeed> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| !std::env::var("LARP_CARD_WAIT_FEED").is_ok_and(|v| v.trim() == "0"));
    if !on || HEARTBEAT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    CARD_WAITS.fetch_add(1, Ordering::Relaxed);
    feeder();
    Some(CardWaitFeed(()))
}

/// Whether the queue feeds the watchdog ([`feeder`]): while anything is
/// queued or being made; after a `drawn` hold ([`hold_drawn`]) while the
/// first lane has any, not for the rest: that is made beside a world that
/// advances, for minutes in which a title that stalls would not be ended
/// by its watchdog (a title thread that waits for one of the rest feeds it,
/// [`IN_WAIT`]).
fn queue_feeds() -> bool {
    if DRAWN_RELEASED.load(Ordering::Relaxed) {
        FIRST_WAITING.load(Ordering::Relaxed) != 0
    } else {
        WAITING.load(Ordering::Relaxed) != 0
    }
}

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the
/// queue: once for this queueing. A lasting or shadow wait asks again
/// every frame its pipeline is not made, and each ask used to queue
/// another duplicate at the front: the lane grew without bound behind a
/// slow compile, every pop scanned the stale entries, and the last
/// bumped went first. The entry further back is passed over (and counted
/// stale, [`STALE_ENTRIES`]) once a worker has taken the front one.
fn bump(p: &Arc<Pending>) {
    if p.bumped.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        // `bumped` was claimed above, so the queue inserts unconditionally.
        queue.bump(p, false);
    } else {
        p.bumped.store(false, Ordering::Relaxed);
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    if !inline_compiles_allowed(pipeline_wait_max()) {
        return false;
    }
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != PREFETCH && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    make_timed(p, false);
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished(p);
}

/// With a deadline all compiles run on the worker pool. Rust cannot
/// interrupt a synchronous driver call; the deadline bounds the caller's
/// wait, not the driver's compile or the subsequent failure reporting.
fn inline_compiles_allowed(max: Option<Duration>) -> bool {
    max.is_none()
}

/// Maximum wait for a required pipeline and maximum period without worker
/// progress during preload. An explicit zero selects unbounded waits.
fn parse_pipeline_wait_max(value: Option<&str>) -> Option<Duration> {
    match value.map(str::trim) {
        None | Some("") => Some(Duration::from_secs(300)),
        Some("0") => None,
        Some(v) => v
            .parse::<u64>()
            .ok()
            .map(|s| Duration::from_secs(s.max(10)))
            .or(Some(Duration::from_secs(300))),
    }
}

fn pipeline_wait_max() -> Option<Duration> {
    static MAX: OnceLock<Option<Duration>> = OnceLock::new();
    *MAX.get_or_init(|| parse_pipeline_wait_max(std::env::var("LARP_PIPELINE_WAIT_MAX_S").ok().as_deref()))
}

/// Whether a pipeline wait that has lasted `elapsed` is over its bound
/// ([`parse_pipeline_wait_max`]); no bound, never.
fn wait_over(elapsed: Duration, max: Option<Duration>) -> bool {
    max.is_some_and(|max| elapsed >= max)
}

/// Whether the watchdog has been fed for pipelines for `elapsed` with
/// nothing finishing, past the bound and a minute's grace for the
/// bounded waits to give up first ([`feeder`]).
fn feed_stalled(elapsed: Duration, max: Option<Duration>) -> bool {
    max.is_some_and(|max| elapsed >= max.saturating_add(Duration::from_secs(60)))
}

/// A panic's message, for the line that says a pipeline was not made.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s
    } else {
        "no message"
    }
}

/// Pipelines whose making panicked and was contained ([`make_timed`]).
static PANICKED: AtomicU64 = AtomicU64::new(0);

/// Makes `p`, and keeps what it took: for the next start's order, and for the line at the hold's
/// end (`super::took`).
///
/// A panic in the making (the translator, the host's creation) is
/// contained here, where every making passes: uncontained it killed
/// the worker (or the title thread that claimed the pipeline), left
/// `made` unset and the queue state at making for good, and every
/// draw that waited for it stood in [`wait_for`] with the watchdog
/// fed for it — a hang nothing said. Contained, the pipeline stands
/// as not made, as a host refusal does: its draws and dispatches are
/// dropped, said here with the panic, the worker goes on to the next
/// pipeline, and no placeholder is drawn in its place. (A hang inside
/// the driver's compile is not a panic; the bounded waits and the
/// feeder's stall bound report it; they cannot interrupt the driver.)
fn make_timed(p: &Pending, of_rest: bool) {
    let (began, began_ms, driver) = (Instant::now(), held_ms(), super::blobs::creation_here_us());
    super::lost::here();
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.make())) {
        PANICKED.fetch_add(1, Ordering::Relaxed);
        tracing::error!(
            pipeline = %p.key,
            panic = panic_message(&*payload),
            shaders = ?p.shaders,
            "pipeline: its making panicked; it stands as not made and its draws and \
             dispatches are dropped"
        );
        // The diag drop-reason cache: a panicked making is a refusal,
        // not an unnamed one.
        p.reason.store(larp_core::diag::reason::HOST_REFUSED, Ordering::Relaxed);
        if p.made.get().is_none() {
            let _ = p.made.set(None);
        }
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        notify_completion(p);
    }
    larp_core::diag::compile_done(began.elapsed().as_micros() as u64);
    let us = super::blobs::creation_here_us() - driver;
    if let Some(how) = super::lost::here() {
        let from_blob = how == super::lost::How::Blob;
        // (its time of before this one)
        if from_blob
            && super::lost::makes_all()
            && let Some(ms) = super::took::known(&p.key)
        {
            super::lost::again(ms, Duration::from_micros(us));
        }
        super::took::note(&p.key, us, from_blob);
    }
    if !HOLD.load(Ordering::Relaxed) {
        return;
    }
    if p.first.load(Ordering::Relaxed) {
        super::took::held_for(us, began_ms, || p.named());
    } else if of_rest {
        super::took::rest(began.elapsed().as_micros() as u64);
    }
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `larp-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = completion(p);
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Whether the start makes only the quad mask variants earlier runs' draws asked for
/// (`history`, the default), not those of every pipeline that draws to the same targets
/// as one of them (`LARP_QUAD_PRELOAD=targets`). Read once.
///
/// Why: fewer than one in ten of the pipelines that draw to such targets are ever asked for a
/// variant, and each variant is a pixel program of its own for the driver to compile.
///
/// A draw that asks for a variant not made has it made then, ahead of the queue, and the next
/// start makes it with its pipeline ([`ready`]). The draw waits for it, so a fade is never drawn
/// wrong, only late by one compile. Where draws do not wait ([`leave_out_wait`], or a build
/// of the title whose watchdog is not known) it is drawn whole until the variant is made
/// (`crate::draw::State::quad_pipeline`): the fade stands at full cover for that long.
fn quad_preload_history() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = quad_history_of(std::env::var("LARP_QUAD_PRELOAD").ok().as_deref());
        if on {
            tracing::info!("pipelines: only the quad mask variants draws of earlier runs asked for are made at the start (LARP_QUAD_PRELOAD=targets: those of every pipeline drawing to the same targets)");
        } else {
            tracing::info!("pipelines: the quad mask variants of every pipeline drawing to the targets of an asked one are made at the start (LARP_QUAD_PRELOAD=targets)");
        }
        on
    })
}

/// What `LARP_QUAD_PRELOAD`'s value asks for: all but `targets` is `history`.
fn quad_history_of(value: Option<&str>) -> bool {
    !value.is_some_and(|v| v.trim().eq_ignore_ascii_case("targets"))
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`LARP_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) || p.cancelled.load(Ordering::Relaxed) {
        return;
    }
    // Left out by design (the ray-traced reflections on a card without ray
    // queries, the fog's local lights, a crash workaround: about a
    // thousand pipelines): cancelled here, where it is queued, with the
    // same answer a worker would have given it. It takes no worker, no
    // place in the hold's count and no wait at its first draw, and nothing
    // that would have been drawn is lost: it was never going to be made.
    if cold_wait_on()
        && p.made.get().is_none()
        && p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
        && let Some((code, why)) = left_out_cached(p)
    {
        if p.made.set(None).is_ok() {
            // The verdict the indirect fast path reads: cancelled here,
            // `make` will never run to set it. After the set succeeds,
            // not before, so a racing make that produced a real
            // pipeline cannot be fast-rejected in the window.
            p.policy_left_out.store(true, Ordering::Relaxed);
            // The diag drop-reason cache too: `make` will never run to
            // set it, and cancelled drops must split by arm, not land
            // in the refused-without-reason bucket.
            p.reason.store(code, Ordering::Relaxed);
            p.cancelled.store(true, Ordering::Relaxed);
            let nth = CANCELLED_LEFT_OUT.fetch_add(1, Ordering::Relaxed) + 1;
            if nth <= 16 || nth.is_power_of_two() {
                tracing::info!(pipeline = %p.key, reason = why, nth, "pipeline: left out, cancelled where queued");
            }
            notify_completion(p);
        }
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// [`left_out`] by shader, remembered: every pipeline the title creates
/// and the list names is asked at [`queue`], on the creating and listing
/// threads, and pipelines share their shaders many times over, so the
/// name scans in [`left_out`] are done once a shader, not once a pipeline.
/// Every reason there is a property of one shader, so asking shader by
/// shader gives the same answer.
fn left_out_cached(p: &Pending) -> Option<(u8, &'static str)> {
    static CACHE: RwLock<Option<HashMap<String, Option<(u8, &'static str)>>>> = RwLock::new(None);
    for shader in &p.shaders {
        let key = format!("{} {}", shader.stage, shader.hash);
        let known = CACHE.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|c| c.get(&key).copied());
        let why = match known {
            Some(why) => why,
            None => {
                let why = left_out_reason(std::slice::from_ref(shader));
                CACHE
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert_with(HashMap::new)
                    .insert(key, why);
                why
            }
        };
        if why.is_some() {
            return why;
        }
    }
    None
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    queue(&p);
    p
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// With each listed pipeline the quad mask variant ([`Pending::quad_of`])
/// if a draw of an earlier run asked for it ([`quad_preload_history`]), or
/// with `LARP_QUAD_PRELOAD=targets` if it draws to a target set a variant
/// was drawn with. The title sets a
/// quad sample mask for the fading draws of its G-buffer draw lists, LOD
/// cross-fades and entity alpha, and one title pipeline serves its masked
/// and unmasked draws:
/// which pipelines fade is said only at the draw, but a creation
/// says what it draws to. In one run 382 of the 451 pipelines with a
/// variant drew to the two six-target sets, which 6,924 of the listed
/// creations do.
fn listed() {
    // What the hold is for, settled before anything is queued: a creation
    // queues in the first lane or behind it by it ([`start`]).
    hold_drawn();
    let _ = HELD_FROM.set(Instant::now());
    HOLD.store(true, Ordering::Relaxed);
    super::lost::begin();
    let spawned = std::thread::Builder::new().name("larp-pipelines-listed".into()).stack_size(WORKER_STACK).spawn(|| {
        let began = Instant::now();
        let bytes = super::created::container_bytes();
        let (list, mut stored, target_sets) = super::created::preload(&bytes);
        // The quad mask variants of the pipelines a draw of an earlier run asked one of, and
        // no others; another pipeline's is made at its first such draw ([`quad_preload_history`]).
        let asked_quads = quad_preload_history().then(|| {
            let mut quads = super::created::quads();
            quads.extend(super::shipped::list().quads.iter().cloned());
            quads
        });
        probe_driver(&list, &mut stored);
        let [mut queued, mut variants, mut without_shader] = [0u64; 3];
        for listed in &list {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(stage, hash)| stored.resolve(stage, hash))
                .collect();
            let Some(shaders) = shaders else {
                without_shader += 1;
                continue;
            };
            let graphics = listed.graphics();
            let variant = super::quad_variants()
                && match &asked_quads {
                    Some(asked) => graphics.is_some() && asked.contains(&listed.key()),
                    None => graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set())),
                };
            let p = shared(Pending::new(shaders, graphics));
            queue(&p);
            queued += 1;
            if variant {
                queue(&shared(Pending::quad_of(&p)));
                variants += 1;
            }
        }
        tracing::info!(
            listed = list.len(),
            queued,
            quad_mask_variants = variants,
            their_target_sets = target_sets.len(),
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        LISTED.store(list.len() as u64, Ordering::Relaxed);
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// Whether the workers hold back ([`Alone`]).
static HOLD_BACK: AtomicBool = AtomicBool::new(false);

/// While it lives the workers begin no pipeline.
struct Alone;

impl Alone {
    /// Holds them back, and waits a while for those they are at.
    fn new() -> Alone {
        HOLD_BACK.store(true, Ordering::Relaxed);
        let since = Instant::now();
        while making_now() != 0 && since.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Alone
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        HOLD_BACK.store(false, Ordering::Relaxed);
    }
}

/// Which of the listed pipelines with a compile time of this PC's (ms) are tried, in order:
/// those of about a second, far above what one with its code there takes and soon made if not.
fn probe_order(times: &[Option<u32>]) -> Vec<(usize, u32)> {
    let mut order: Vec<(usize, u32)> = times.iter().enumerate().filter_map(|(i, ms)| Some((i, (*ms)?))).collect();
    order.sort_by_key(|&(_, ms)| ms.max(1000) * 1000 / ms.clamp(1, 1000));
    order
}

/// Makes a few of the listed pipelines on this thread, before the rest is queued, to see whether
/// the driver still has its compiled shaders (`super::lost`). The workers hold back for the few
/// milliseconds that takes; if two had to be compiled they go on, there is work for them all.
fn probe_driver(list: &[super::created::Listed], stored: &mut super::created::ListedShaders<'_>) {
    /// Pipelines made for it at most: some have no blob, others the driver had to compile.
    const TRIES: u32 = 8;
    let began = Instant::now();
    let times: Vec<Option<u32>> = list.iter().map(|l| super::took::known(&l.key())).collect();
    let mut alone = None;
    let mut programs = std::collections::HashSet::new();
    let mut tries = 0;
    for (i, ms) in probe_order(&times) {
        if tries == TRIES {
            break;
        }
        let listed = &list[i];
        // The driver may find a program it compiled for one before.
        if listed.shaders.iter().any(|s| programs.contains(&s.1)) {
            continue;
        }
        let shaders: Option<Vec<Arc<Shader>>> = listed.shaders.iter().map(|(stage, hash)| stored.resolve(stage, hash)).collect();
        let Some(shaders) = shaders else { continue };
        if shaders.is_empty() || super::skipped_shader(&shaders).is_some() || left_out(&shaders).is_some() {
            continue;
        }
        let p = shared(Pending::new(shaders, listed.graphics()));
        // (one the title has created is made or about to be)
        if p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED || p.made.get().is_some() {
            continue;
        }
        programs.extend(listed.shaders.iter().map(|s| s.1.clone()));
        if tries == 0 {
            alone = Some(Alone::new());
        }
        tries += 1;
        let driver = super::blobs::creation_here_us();
        super::lost::here();
        drop(HostPipeline::probe(&p.shaders, p.graphics.as_deref()));
        let took = Duration::from_micros(super::blobs::creation_here_us() - driver);
        // Only what the driver has seen before says something.
        if super::lost::here().is_some_and(|how| how != super::lost::How::New) && super::lost::tried(ms, took) {
            break;
        }
        // (the first may have waited for the driver to open its cache)
        if super::lost::tried_anew() >= 2 {
            alone = None;
        }
    }
    drop(alone);
    super::lost::tried_all(began.elapsed());
}

/// Pipelines passed over since [`make_passed_over`] last looked for them.
static PASSED: AtomicU64 = AtomicU64::new(0);

/// Queues what was passed over, to be made after all (`super::lost`): how many.
fn make_passed_over() -> usize {
    if PASSED.swap(0, Ordering::Relaxed) == 0 {
        return 0;
    }
    let passed: Vec<Arc<Pending>> = {
        let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        shared.iter().flat_map(|s| s.values()).filter(|p| p.passed.load(Ordering::Relaxed)).cloned().collect()
    };
    for p in &passed {
        p.passed.store(false, Ordering::Relaxed);
        p.warmed.store(false, Ordering::Relaxed);
        queue(p);
    }
    passed.len()
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// The pipelines [`listed`] found in the list of earlier runs' creations.
static LISTED: AtomicU64 = AtomicU64::new(0);

/// All threads' own time in `HostPipeline::new`: less translations and the host's creation
/// calls, in ns ([`host_time`]).
static HOST_NS: AtomicU64 = AtomicU64::new(0);

/// Adds the time of one `HostPipeline::new` (`took`) less what was translation and the host's
/// creation calls on its thread.
pub(super) fn host_time(took: Duration, translating_ns: u64, creating_us: u64) {
    let ns = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
    HOST_NS.fetch_add(ns.saturating_sub(translating_ns).saturating_sub(creating_us * 1000), Ordering::Relaxed);
}

/// The line of what the start's pipelines took, `at` the title's input or its world's start:
/// pipelines listed and made, the host's creation calls, and the time of all threads in
/// translations, the preparation of pipelines and those calls.
fn summary(at: &str) {
    let s = |ns: u64| format!("{:.1}", ns as f64 / 1e9);
    let (calls, creating_us) = super::blobs::creation_us();
    tracing::info!(
        at,
        listed = LISTED.load(Ordering::Relaxed),
        made = FINISHED.load(Ordering::Relaxed),
        driver_calls = calls,
        translating_s = %s(super::TRANSLATION_NS[0].load(Ordering::Relaxed)),
        waiting_for_translations_s = %s(super::TRANSLATION_NS[1].load(Ordering::Relaxed)),
        host_preparation_s = %s(HOST_NS.load(Ordering::Relaxed)),
        driver_creation_s = %s(creating_us * 1000),
        "pipelines: listed and made, the host's creation calls, and the time of all threads in translations, \
         preparation and those calls"
    );
}

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// When the hold began (the title's first creation of a pipeline).
static HELD_FROM: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since the hold began.
fn held_ms() -> u64 {
    HELD_FROM.get().map_or(0, |at| at.elapsed().as_millis() as u64)
}

/// A `drawn` hold is over ([`hold_drawn`]): the governor's in-play
/// allowance stands after it, once the world runs ([`in_play`]).
static DRAWN_RELEASED: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title. With a `drawn` hold ([`hold_drawn`]) the
/// first lane's queue is the one that has to stand empty.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Whether the title has passed [`wait_until_all_made`] once: the world's
/// render phases are built ([`lasting_live_wait`]).
static PHASES_DONE: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
///
/// With a `drawn` hold ([`hold_drawn`]) only the first lane is waited for
/// ([`FIRST_WAITING`]); the rest goes on being made beside the world.
pub fn wait_until_all_made() {
    let began = Instant::now();
    let drawn = hold_drawn();
    let counted = if drawn { &FIRST_WAITING } else { &WAITING };
    let waiting = counted.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    // Bounded by progress, not by the queue's size: a batch of tens of
    // thousands finishes some every second, so standing this long with
    // nothing finishing is a hung compiler, not a big batch. Giving up
    // is said; draws then wait for their pipelines boundedly
    // ([`wait_for`]); a required draw is not lost to a preload timeout.
    let mut preload_timed_out = false;
    let mut progress = FINISHED.load(Ordering::Relaxed);
    let mut progressed = Instant::now();
    while counted.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
        let now = FINISHED.load(Ordering::Relaxed);
        if now != progress {
            progress = now;
            progressed = Instant::now();
        } else if wait_over(progressed.elapsed(), pipeline_wait_max()) {
            tracing::error!(
                s = progressed.elapsed().as_secs(),
                still_queued = counted.load(Ordering::Relaxed),
                "pipelines: nothing has finished in this long; the title is no longer held \
                 for them (LARP_PIPELINE_WAIT_MAX_S=0 waits however long)"
            );
            preload_timed_out = true;
            break;
        }
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    if !PHASES_DONE.swap(true, Ordering::Relaxed) {
        summary("the world's start");
    }
    if preload_timed_out {
        return; // already reported above; do not announce a completed preload
    }
    if drawn {
        tracing::info!(
            queued_at_its_start = waiting,
            ms = began.elapsed().as_millis() as u64,
            still_made_in_the_background = WAITING.load(Ordering::Relaxed),
            "pipelines: the title's render phases are built, it was held until those drawn and dispatched before \
             were made (LARP_PIPELINE_HOLD=drawn)"
        );
        return;
    }
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// Of [`WAITING`]: those queued in the first lane ([`Queue::push`]) and not
/// made yet; and of [`FINISHED`], those of the first lane.
static FIRST_WAITING: AtomicU64 = AtomicU64::new(0);
static FIRST_FINISHED: AtomicU64 = AtomicU64::new(0);

/// `p` left the queue made.
fn finished(p: &Pending) {
    p.bumped.store(false, Ordering::Relaxed);
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if p.first.swap(false, Ordering::Relaxed) {
        FIRST_FINISHED.fetch_add(1, Ordering::Relaxed);
        FIRST_WAITING.fetch_sub(1, Ordering::Relaxed);
        if HOLD.load(Ordering::Relaxed) {
            look_again();
        }
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// The governor's line, on the progress thread's timer: the queue's depth
/// by lane and tier, the drain since the last line, and the cancelled
/// and promoted counts. A backlog's depth alone said nothing of whether
/// it was draining, what it was made of, or what play actually asked
/// for out of it.
fn say_governor(since: &mut (Instant, u64)) {
    let (at, finished) = *since;
    let now = Instant::now();
    let made = FINISHED.load(Ordering::Relaxed);
    *since = (now, made);
    if WAITING.load(Ordering::Relaxed) == 0 && made == finished {
        return;
    }
    let (requested, first, tiers) = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).depths();
    let allowance = allowance_now();
    let [records_cs_created, records_cs_reused] = super::host::records_cs_reuse_counts();
    let secs = now.duration_since(at).as_secs_f64();
    tracing::info!(
        queued = WAITING.load(Ordering::Relaxed),
        requested,
        first_lane = first,
        rest_prefetch = tiers[usize::from(TIER_PREFETCH)],
        rest_likely = tiers[usize::from(TIER_LIKELY)],
        rest_graphics = tiers[usize::from(TIER_GRAPHICS)],
        rest_warm_known = tiers[usize::from(TIER_WARM_KNOWN)],
        rest_undispatched_compute = tiers[usize::from(TIER_UNDISPATCHED_COMPUTE)],
        rest_making = REST_MAKING.load(Ordering::Relaxed),
        rest_workers_at_once = allowance.concurrency,
        duty_permille = ?allowance.duty_permille,
        deferrable = allowance.deferrable,
        in_play = in_play(),
        records_cs_created,
        records_cs_reused,
        drain_per_s = %format!("{:.1}", made.saturating_sub(finished) as f64 / secs.max(0.001)),
        rest_made = REST_MADE.load(Ordering::Relaxed),
        rest_worker_s = %format!("{:.1}", REST_MS.load(Ordering::Relaxed) as f64 / 1000.0),
        cancelled_stale = CANCELLED_STALE.load(Ordering::Relaxed),
        cancelled_aged = CANCELLED_AGED.load(Ordering::Relaxed),
        promoted_at_bind = PROMOTED_BIND.load(Ordering::Relaxed),
        promoted_siblings = PROMOTED_SIBLING.load(Ordering::Relaxed),
        promoted_by_ask = PROMOTED_ASK.load(Ordering::Relaxed),
        "pipelines: the background drain governor"
    );
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
///
/// With a `drawn` hold ([`hold_drawn`]) the count and the hold are those of
/// the first lane ([`FIRST_WAITING`]); what is made after it in the
/// background is not shown, and said in a line when it is all made.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    /// The rest after a `drawn` hold is mostly passed over in less than this at a warm start.
    const LET_GO_BESIDE: Duration = Duration::from_secs(20);
    let drawn = hold_drawn();
    let (counted, done) = if drawn { (&FIRST_WAITING, &FIRST_FINISHED) } else { (&WAITING, &FINISHED) };
    let spawned = std::thread::Builder::new().name("larp-pipelines-progress".into()).spawn(move || {
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = done.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64)> = None;
        // After a `drawn` hold: when it ended, and all that was finished then.
        let mut background: Option<(Instant, u64)> = None;
        let mut idle_since: Option<Instant> = None;
        // The governor's line and stale sweep, every half minute.
        let mut governor_since = (Instant::now(), FINISHED.load(Ordering::Relaxed));
        loop {
            std::thread::sleep(Duration::from_millis(250));
            if governor_since.0.elapsed() >= Duration::from_secs(30) {
                cancel_stale();
                say_governor(&mut governor_since);
            }
            // Before the hold can end: with an `all` hold what the driver lost is waited for too.
            let settled = WAITING.load(Ordering::Relaxed) == 0 && LISTED_QUEUED.load(Ordering::Relaxed);
            if (!super::lost::makes_all() || make_passed_over() == 0) && settled {
                super::lost::all_made();
            }
            if let Some((since, from)) = background
                && WAITING.load(Ordering::Relaxed) == 0
            {
                background = None;
                tracing::info!(
                    made = FINISHED.load(Ordering::Relaxed).saturating_sub(from),
                    s = since.elapsed().as_secs(),
                    workers_raised_for_waits = RAISED.load(Ordering::Relaxed),
                    "pipelines: the rest is made, in the background since the title got its input \
                     (LARP_PIPELINE_HOLD=drawn)"
                );
            }
            // Nothing queued for a while: what making them needed is let go. Not kept either while
            // the rest is made beside the title, for minutes: a pipeline of the rest reads what it
            // needs back in a fraction of its compile.
            if HOLD.load(Ordering::Relaxed) {
                idle_since = None;
            } else if background.is_some_and(|(since, _)| since.elapsed() >= LET_GO_BESIDE) {
                super::kept::idle();
            } else if WAITING.load(Ordering::Relaxed) != 0 {
                idle_since = None;
            } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= HOLD_EMPTY {
                super::kept::idle();
            }
            let waiting = counted.load(Ordering::Relaxed);
            let made = done.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold && LISTED_QUEUED.load(Ordering::Relaxed) && since.elapsed() >= HOLD_EMPTY {
                    HOLD.store(false, Ordering::Relaxed);
                    if drawn {
                        {
                            // Under the queue's lock, then every worker
                            // looks at the governor allowance again ([`next`]).
                            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            DRAWN_RELEASED.store(true, Ordering::Relaxed);
                            AVAILABLE.notify_all();
                        }
                        background = Some((Instant::now(), FINISHED.load(Ordering::Relaxed)));
                        tracing::info!(
                            made,
                            held_ms = held_ms(),
                            made_in_the_background = WAITING.load(Ordering::Relaxed),
                            background_workers = ?background_workers(),
                            "pipelines: those drawn and dispatched before are made, the title gets its input \
                             (LARP_PIPELINE_HOLD=drawn)"
                        );
                        super::took::say(held_ms(), WORKERS.load(Ordering::Relaxed));
                        summary("the title's input");
                    } else {
                        tracing::info!(
                            made,
                            held_ms = held_ms(),
                            "pipelines: every queued one is made, the title gets its input"
                        );
                        summary("the title's input");
                    }
                    crate::shader_cache::drain_soon("the pipeline hold ended");
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = done.load(Ordering::Relaxed);
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if (hold || of >= SHOWN_FROM) && shown != Some((made, of)) {
                shown = Some((made, of));
                crate::overlay::show_at_top(progress_panel(made, of));
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        HOLD.store(false, Ordering::Relaxed);
        look_again();
    }
}

/// The progress panel: the count, a bar under it, and what to do meanwhile.
fn progress_panel(made: u64, of: u64) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    const COLUMNS: u16 = 50;
    let title = larp_core::i18n::text("overlay.compiling_pipelines");
    const HINT: &str = "You can continue once the pipelines are compiled.";
    let count = format!("{made} / {of}");
    let count_w = larp_core::i18n::display_width(&count) as u16;
    let filled = if of == 0 { u16::MAX } else { (made * u64::from(u16::MAX) / of) as u16 };
    Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: title.into(), tone: Tone::Text },
                    Span { column: COLUMNS.saturating_sub(count_w), text: count, tone: Tone::Value },
                ],
            },
            Row { band: Band::Meter { parts: vec![(filled, [120, 170, 255])], mark: None, thick: 4 }, spans: Vec::new() },
            Row { band: Band::Plain, spans: vec![Span { column: 0, text: HINT.into(), tone: Tone::Dim }] },
        ],
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
/// `LARP_LASTING_LIVE_WAIT_MS=<ms>`: in the world, what a frame waits for compute
/// pipelines not made yet, all of them together, instead of [`WAIT_BUDGET`] and then
/// [`LASTING_FRAME`]; past it the dispatch is left out until a worker has made the
/// pipeline. AMD's compiler takes seconds for some compute pipelines, and on Polaris and
/// RDNA1 cards the world froze 0.5 to 4.5 s for each (bymsec/victory-rx580 533901a,
/// `@lasting_wait`; kazin1898/Larp-Navi 277c37d). Culling programs ([`culls`]) and the
/// first [`LIVE_WAIT_AFTER`] frames after the render phases are built keep the full wait.
/// Unset or `0`: off.
fn lasting_live_wait(p: &Pending, frame: u64) -> Option<Duration> {
    static CAP: OnceLock<Option<Duration>> = OnceLock::new();
    let cap = (*CAP.get_or_init(|| {
        let cap = parse_wait_budget(std::env::var("LARP_LASTING_LIVE_WAIT_MS").ok().as_deref())?;
        tracing::info!(
            ms = cap.as_millis() as u64,
            "pipelines (LARP_LASTING_LIVE_WAIT_MS): a frame in the world waits this long for compute pipelines not made yet"
        );
        Some(cap)
    }))?;
    if !p.computes() || !PHASES_DONE.load(Ordering::Relaxed) || culls(p) {
        return None;
    }
    static WORLD: AtomicU64 = AtomicU64::new(u64::MAX);
    let first = match WORLD.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => frame,
        Err(first) => first,
    };
    (frame >= first.saturating_add(LIVE_WAIT_AFTER)).then_some(cap)
}

/// Frames from the first [`lasting_live_wait`] ask in the world with the full wait.
const LIVE_WAIT_AFTER: u64 = 180;

/// Names in a container that keep a compute pipeline's full wait under
/// [`lasting_live_wait`]: the title's culling programs (a dropped one leaves stale counts,
/// and trees and objects go), and the ambient light's probe and irradiance programs.
const FULL_WAIT_NAMES: [&[u8]; 9] = [
    b"BatchCull",
    b"CullMeshlets",
    b"DepthPyramid",
    b"HiZ",
    b"Hzb",
    b"ResetCount",
    b"IrradianceCache",
    b"Probe",
    b"Ambient",
];

/// Whether a container holds one of [`FULL_WAIT_NAMES`].
fn full_wait_container(container: &[u8]) -> bool {
    FULL_WAIT_NAMES.iter().any(|n| container.windows(n.len()).any(|w| w == *n))
}

/// Whether one of `p`'s shaders is one [`full_wait_container`] keeps waited for.
fn culls(p: &Pending) -> bool {
    p.shaders.iter().any(|s| full_wait_container(&s.container.bytes()))
}

/// Waits for `p` while frame `frame` has `cap` left of [`lasting_live_wait`]'s budget.
fn wait_live(p: &Arc<Pending>, frame: u64, cap: Duration) {
    let _zone = larp_tracy::zone!("pipeline: world compute wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, cap, frame, |left| {
        bump(p);
        until_made(p, left);
    });
}

#[cfg(test)]
mod lasting_live_wait_tests {
    use super::full_wait_container;

    #[test]
    fn culling_and_ambient_programs_keep_the_full_wait() {
        assert!(full_wait_container(b"..CS_Foliage_BatchCull.."));
        assert!(full_wait_container(b"xxCS_BatchCullMeshletsxx"));
        assert!(full_wait_container(b"..IrradianceCache_GatherVBuffer_WithFar.."));
        assert!(!full_wait_container(b"..CS_PostFX_Bloom.."));
        assert!(!full_wait_container(b""));
    }
}

fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let waited = started.elapsed().min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

fn wait(p: &Pending, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

/// What a frame waits for the pipelines of shadow draws ([`Pending::draws_shadows`])
/// past the frame's other waits, all threads together: where the title's
/// watchdog is not fed (where it is, they wait for their pipeline however
/// long, [`waits_for_all`]). Past
/// it the draw is dropped, as any other; its pipeline stays first in the
/// workers' queue and the next frame's shadow draws wait again.
const SHADOW_WAIT: Duration = Duration::from_millis(250);

/// Waits past the frame's other waits for shadow draws ([`wait_shadow`]) that
/// ended with the pipeline made, and those that did not; and their
/// milliseconds (the "host pipelines: all made" line).
static SHADOW_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static SHADOW_WAIT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits for a worker to make `p`, whose draw goes into a shadow map, within
/// what is left of frame `frame`'s [`SHADOW_WAIT`]; never made on the title's
/// thread, so a slow compile holds the frame no longer than that.
fn wait_shadow(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: shadow draw wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    let started = Instant::now();
    run_with_frame_budget(&SPENT, SHADOW_WAIT, frame, |left| {
        bump(p);
        until_made(p, left);
    });
    SHADOW_WAITS[usize::from(p.made.get().is_none())].fetch_add(1, Ordering::Relaxed);
    SHADOW_WAIT_MS.fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = larp_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet: of the
/// first lane or of the rest ([`Queue`]).
const QUEUED: u8 = 1;
/// A bind, or an ask for a sibling, points at it ([`promote`]): ahead of
/// the rest, behind everything asked for.
const PREFETCH: u8 = 2;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 3;
const MAKING: u8 = 4;

/// The rest's tiers, likeliest first ([`classify_rest`]): promoted at a
/// bind or beside an ask; drawn or dispatched in earlier runs (with a
/// `none` hold, where there is no first lane) and quad mask variants
/// queued because a draw asked for one; ordinary graphics; graphics a
/// compile time is known for, which a blob on disk most likely passes
/// over; and compute no dispatch asked for in earlier runs. From
/// [`DEFER_TIER`] the governor may leave a tier for the menu in play.
const TIER_PREFETCH: u8 = 0;
const TIER_LIKELY: u8 = 1;
const TIER_GRAPHICS: u8 = 2;
const TIER_WARM_KNOWN: u8 = 3;
const TIER_UNDISPATCHED_COMPUTE: u8 = 4;
const DEFER_TIER: u8 = TIER_WARM_KNOWN;
const TIERS: usize = 5;

/// How long undispatched compute may stand queued in play before it is
/// cancelled as stale ([`cancel_stale`]): a dispatch that has not come
/// in ten minutes is not coming soon, and if it comes it queues the
/// pipeline again ahead of the rest.
const STALE_AFTER: Duration = Duration::from_secs(600);

/// The workers' queue: what a draw or dispatch asks for, in likelihood
/// order ([`ask_rank`]; the order asked where that is off), then the first
/// lane (a `drawn` hold's, [`hold_drawn`]; empty with an `all` hold), the
/// longest first, then the rest by likelihood tier and, within a tier,
/// the longest expected first. It was the rest in the order queued: a
/// queue of 12,152 at a session's end drained its head whatever it was,
/// undispatched compute at seconds each and pass-overs included, while
/// what a camera turn was about to need waited behind all of it.
///
/// The longest first within a tier because a compile begun late holds
/// its first draw for all of it, and begun early it is ready.
struct Queue {
    /// By the milliseconds expected (`super::took`), then in the order queued.
    first: BTreeMap<(Reverse<u32>, u64), Arc<Pending>>,
    /// Entries `first` has had.
    firsts: u64,
    /// The rest: by tier, then the milliseconds expected, then the order
    /// queued; and when it was queued, for the stale sweep. An entry
    /// whose pipeline has since been promoted or claimed is stale and is
    /// cancelled as a worker passes it ([`Queue::pop`]).
    rest: BTreeMap<(u8, Reverse<u32>, u64), (Arc<Pending>, Instant)>,
    /// Entries `rest` has had.
    rests: u64,
    /// Those asked for: by rank ([`ask_rank`], 0 for a bumped one), then
    /// the milliseconds expected (longest or shortest first by rank,
    /// [`longest_first`]), then in the order asked.
    requested: BTreeMap<(u8, i64, u64), Arc<Pending>>,
    /// Entries `requested` has had.
    requests: u64,
}

/// The first entry `lane` gives that still stands at `state`, taken off
/// it; the stale ones before it (claimed by a title thread, superseded by
/// a bump or a promotion) are cancelled and counted, in both the
/// governor's and the cold-wait counts, which name the same pass-overs.
fn take_at(mut lane: impl FnMut() -> Option<Arc<Pending>>, state: u8) -> Option<Arc<Pending>> {
    std::iter::from_fn(&mut lane).find(|p| {
        let stands = p.queue_state.load(Ordering::Relaxed) == state;
        if !stands {
            CANCELLED_STALE.fetch_add(1, Ordering::Relaxed);
            STALE_ENTRIES.fetch_add(1, Ordering::Relaxed);
        }
        stands
    })
}

impl Queue {
    const fn new() -> Self {
        Self {
            first: BTreeMap::new(),
            firsts: 0,
            rest: BTreeMap::new(),
            rests: 0,
            requested: BTreeMap::new(),
            requests: 0,
        }
    }

    /// Queues a pipeline (in the first lane if `first`, the milliseconds
    /// it is expected to take, and counted in it then:
    /// [`Pending::first`]; in the rest at `rest`'s tier and expected
    /// time), or puts a queued one among those promoted or asked for.
    /// Returns whether it is new to the queue, or `None` if nothing
    /// changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8, first: Option<u32>, rest: Option<(u8, u32)>) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        if prev == NOT_QUEUED {
            p.bumped.store(false, Ordering::Relaxed);
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requests += 1;
            let rank = p.ask_rank.load(Ordering::Relaxed);
            let expected = i64::from(p.expected_ms.load(Ordering::Relaxed));
            let order = if longest_first(rank) { -expected } else { expected };
            self.requested.insert((rank, order, self.requests), p.clone());
        } else if let Some(ms) = first {
            p.expected_ms.store(ms, Ordering::Relaxed);
            p.first.store(true, Ordering::Relaxed);
            self.firsts += 1;
            self.first.insert((Reverse(ms), self.firsts), p.clone());
        } else {
            let (tier, ms) = rest.unwrap_or((TIER_GRAPHICS, 0));
            self.rests += 1;
            self.rest.insert((tier, Reverse(ms), self.rests), (p.clone(), Instant::now()));
        }
        Some(prev == NOT_QUEUED)
    }

    /// The next to make, and whether it is of the rest (not asked for, not
    /// of the first lane); of the rest only if `rest`, and of its
    /// deferrable tiers only if `deferrable` too.
    fn pop(&mut self, rest: bool, deferrable: bool) -> Option<(Arc<Pending>, bool)> {
        // A requested entry can have been claimed by a title thread
        // ([`claim`]); a queued one can have been asked for since, and
        // claimed. Stale entries are cancelled as they are passed.
        let asked = take_at(|| self.requested.pop_first().map(|(_, p)| p), REQUESTED);
        let first = asked.or_else(|| take_at(|| self.first.pop_first().map(|(_, p)| p), QUEUED));
        let (p, of_rest) = match first {
            Some(p) => (p, false),
            None if rest => (self.pop_rest(deferrable)?, true),
            None => return None,
        };
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.bumped.store(false, Ordering::Relaxed);
        Some((p, of_rest))
    }

    /// The head of the rest a worker may take now, cancelling the stale
    /// entries before it. Tiers sort first, so where the head stands in a
    /// deferrable tier and those may not be taken, nothing behind it may
    /// either.
    fn pop_rest(&mut self, deferrable: bool) -> Option<Arc<Pending>> {
        loop {
            let (&(tier, _, _), _) = self.rest.first_key_value()?;
            if tier >= DEFER_TIER && !deferrable {
                return None;
            }
            let (_, (p, _)) = self.rest.pop_first()?;
            if matches!(p.queue_state.load(Ordering::Relaxed), QUEUED | PREFETCH) {
                return Some(p);
            }
            CANCELLED_STALE.fetch_add(1, Ordering::Relaxed);
            STALE_ENTRIES.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Cancels undispatched compute queued since before `now - age`:
    /// taken off the rest and stood as not queued and warmed, so its
    /// creation queues it no more and a bind, draw or dispatch queues it
    /// again ahead of the rest ([`promote`], [`ready`]). What was
    /// cancelled, for the counts. Under the queue's lock, where an ask
    /// queues, so the two cannot pass each other.
    fn cancel_aged(&mut self, now: Instant, age: Duration) -> Vec<Arc<Pending>> {
        // The tier sorts first. Do not walk unrelated graphics/prefetch
        // entries holding the same queue lock that a first-use ask needs.
        let tier = TIER_UNDISPATCHED_COMPUTE;
        let stale: Vec<(u8, Reverse<u32>, u64)> = self
            .rest
            .range((tier, Reverse(u32::MAX), 0)..=(tier, Reverse(0), u64::MAX))
            .filter(|(_, (p, queued))| {
                p.queue_state.load(Ordering::Relaxed) == QUEUED && now.duration_since(*queued) >= age
            })
            .map(|(key, _)| *key)
            .collect();
        stale
            .into_iter()
            .filter_map(|key| self.rest.remove(&key).map(|(p, _)| p))
            .inspect(|p| {
                p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                p.warmed.store(true, Ordering::Relaxed);
                p.bumped.store(false, Ordering::Relaxed);
            })
            .collect()
    }

    /// How deep each lane and tier stands, stale entries included: for
    /// the governor's log line.
    fn depths(&self) -> (usize, usize, [usize; TIERS]) {
        let mut tiers = [0; TIERS];
        for (tier, _, _) in self.rest.keys() {
            if let Some(depth) = tiers.get_mut(usize::from(*tier)) {
                *depth += 1;
            }
        }
        (self.requested.len(), self.first.len(), tiers)
    }

    /// Puts `p` ahead of everything asked for ([`bump`]); with `once`, only
    /// the first bump of a queueing inserts an entry.
    fn bump(&mut self, p: &Arc<Pending>, once: bool) {
        if once && p.bumped.swap(true, Ordering::Relaxed) {
            return;
        }
        self.requests += 1;
        let order = -i64::from(p.expected_ms.load(Ordering::Relaxed));
        self.requested.insert((0, order, self.requests), p.clone());
    }

    /// The next short graphics pipeline a waiting title thread may help
    /// make ([`help_while_waiting`]): asked for first, then of the first
    /// lane, in each lane's order, skipping compute pipelines and those
    /// expected to take over [`HELP_EXPECTED_MS`] (they stay for the
    /// workers, whose wait they cannot lengthen), and never `target`
    /// itself, which a worker is making. The scan is capped, so a lane of
    /// thousands is not walked on a title thread.
    fn pop_help(&mut self, target: &Arc<Pending>) -> Option<Arc<Pending>> {
        const SCAN: usize = 128;
        let helpable = |p: &Arc<Pending>| {
            !Arc::ptr_eq(p, target)
                && !p.computes()
                && p.expected_ms.load(Ordering::Relaxed) <= HELP_EXPECTED_MS
        };
        let key = self
            .requested
            .iter()
            .take(SCAN)
            .find(|(_, p)| p.queue_state.load(Ordering::Relaxed) == REQUESTED && helpable(p))
            .map(|(key, _)| *key);
        if let Some(key) = key {
            let p = self.requested.remove(&key)?;
            p.queue_state.store(MAKING, Ordering::Relaxed);
            return Some(p);
        }
        let key = self
            .first
            .iter()
            .take(SCAN)
            .find(|(_, p)| p.queue_state.load(Ordering::Relaxed) == QUEUED && helpable(p))
            .map(|(key, _)| *key)?;
        let p = self.first.remove(&key)?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// The milliseconds `p` is expected to take (`super::took`), its own or
/// its base pipeline's time where one is known.
fn expected_ms(p: &Pending) -> u32 {
    let keys = std::iter::once(p).chain(p.base.as_deref()).map(Pending::key);
    super::took::expected(keys, p.shaders.iter().map(|s| (s.stage, s.container.bytes().len())))
}

/// Where `p` stands in the rest, and the milliseconds it is expected to
/// take: its likelihood of being asked for, by what earlier runs drew
/// and dispatched and what is known of its compile. A quad mask variant
/// is queued only where a draw asked for one or its targets say one is
/// likely; compute no dispatch asked for is the slowest warming there
/// is, kept for ever once made, and the likeliest never to be used.
fn classify_rest(p: &Pending) -> (u8, u32) {
    let tier = if p.base.is_some() {
        TIER_LIKELY
    } else if p.computes() {
        if dispatched_list().contains(&p.key) { TIER_LIKELY } else { TIER_UNDISPATCHED_COMPUTE }
    } else if drawn_before(&p.key) {
        TIER_LIKELY
    } else if super::took::known_or_shipped(&p.key).is_some() {
        TIER_WARM_KNOWN
    } else {
        TIER_GRAPHICS
    };
    (tier, expected_ms(p))
}

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if !inline_compiles_allowed(pipeline_wait_max()) {
            crate::host::fail_pipeline(format_args!("no pipeline compiler worker could start; a bounded wait cannot safely compile inline"));
        }
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            make_timed(p, false);
        }
        return;
    }
    let first = (priority == QUEUED && hold_drawn() && p.first_lane()).then(|| expected_ms(p));
    let rest = match (priority, first) {
        (QUEUED, None) => Some(classify_rest(p)),
        (PREFETCH, _) => Some((TIER_PREFETCH, expected_ms(p))),
        _ => None,
    };
    let (changed, index) = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let before = p.queue_state.load(Ordering::Relaxed);
        if priority == REQUESTED && before < REQUESTED {
            // Ranked once, at the ask ([`ask_rank`]), under the queue's
            // lock so a second ask cannot re-rank an entry already in
            // the lane; where the cold-wait work is off, every ask ranks
            // alike and the order asked stands.
            if cold_wait_on() {
                let expected = expected_ms(p);
                p.expected_ms.store(expected, Ordering::Relaxed);
                p.ask_rank.store(ask_rank(p, expected), Ordering::Relaxed);
            } else {
                p.expected_ms.store(0, Ordering::Relaxed);
                p.ask_rank.store(1, Ordering::Relaxed);
            }
        }
        let changed = queue.push(p, priority, first, rest);
        // Publish the accounting before an already-awake worker can claim
        // and finish this entry (finished clears p.first and decrements both).
        if changed == Some(true) {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            if p.first.load(Ordering::Relaxed) {
                FIRST_WAITING.fetch_add(1, Ordering::Relaxed);
            }
        }
        if changed.is_some() && priority == REQUESTED && matches!(before, QUEUED | PREFETCH) {
            PROMOTED_ASK.fetch_add(1, Ordering::Relaxed);
        }
        // Of the rest and new to it: remembered for sibling promotion.
        let index = changed == Some(true) && priority == QUEUED && first.is_none();
        (changed, index)
    };
    if let Some(new) = changed {
        if priority == REQUESTED {
            // Includes promotions of an already queued/prefetched
            // pipeline (PROMOTED_ASK above is that subset).
            larp_core::diag::add(larp_core::diag::C::PipeRequested, 1);
        }
        if new {
            larp_core::diag::add(larp_core::diag::C::PipeQueuedNew, 1);
        }
        // After a `drawn` hold not every worker may take the rest (the
        // governor): one woken that may not would leave this waiting.
        // The workers also look again on a timer ([`next`]), for the
        // allowance's changes.
        if DRAWN_RELEASED.load(Ordering::Relaxed) {
            AVAILABLE.notify_all();
        } else {
            AVAILABLE.notify_one();
        }
    }
    if index {
        index_sibling(p);
    }
}

/// Cancels the stale rest ([`Queue::cancel_aged`]) where the governor
/// stands and the title is in play, and counts it: how many. Called on
/// the progress thread's timer, not on a recording thread.
fn cancel_stale() -> usize {
    if !governor_on() || background_workers().is_some() || !in_play() {
        return 0;
    }
    let cancelled = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.cancel_aged(Instant::now(), STALE_AFTER)
    };
    let count = cancelled.len();
    if count > 0 {
        CANCELLED_AGED.fetch_add(count as u64, Ordering::Relaxed);
        for _ in &cancelled {
            if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                say_drained();
            }
        }
        tracing::info!(
            cancelled = count,
            queued = waiting(),
            "pipelines: undispatched compute stood queued in play past its stale age and is cancelled; \
             a dispatch queues it again ahead of the rest"
        );
    }
    count
}

/// Workers making one of the rest now.
static REST_MAKING: AtomicUsize = AtomicUsize::new(0);

/// Whether a `drawn` hold ([`hold_drawn`]) stands.
fn holding_for_first() -> bool {
    HOLD.load(Ordering::Relaxed) && !DRAWN_RELEASED.load(Ordering::Relaxed) && hold_drawn()
}

/// Whether a worker that found nothing the title is held for may take one of the rest (asked
/// under the queue's lock): during a `drawn` hold as many as [`rest_workers`] says. (At a start
/// with every cache warm those held for take milliseconds, and the rest goes on as fast beside
/// them.)
fn rest_now() -> bool {
    !holding_for_first()
        || REST_MAKING.load(Ordering::Relaxed)
            < rest_workers(FIRST_WAITING.load(Ordering::Relaxed), crate::threadpol::usable_processors())
}

/// The workers that make the rest while the last `held` pipelines the title is held for are being
/// made: a core for each of those (half the logical `processors`), the rest on what is left, at
/// least one. None being made: all.
fn rest_workers(held: u64, processors: usize) -> usize {
    match usize::try_from(held).unwrap_or(usize::MAX) {
        0 => usize::MAX,
        held => (processors / 2).saturating_sub(held).max(1),
    }
}

/// Has every worker look for work again: what it may take has changed ([`rest_now`]).
fn look_again() {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    AVAILABLE.notify_all();
}

/// The next pipeline a worker makes, and whether it is of the rest.
/// Asked-for and first-lane work any worker takes at once; the rest only
/// as the governor allows ([`governor_allowance`]: how many at once, the
/// time budget, the deferrable tiers), and during a `drawn` hold only as
/// [`rest_now`] allows beside the last held for. The workers stay for
/// the run, parked where the governor allows them nothing: they used to
/// end after a hold, which left a menu later in the session, and a host
/// with processors to spare, with the fixed few. They look again on a
/// timer, as the allowance changes with the title's phase and the time
/// budget refills with no queue change to wake them.
fn next() -> (Arc<Pending>, bool) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let allowance = allowance_now();
        let rest = REST_MAKING.load(Ordering::Relaxed) < allowance.concurrency
            && rest_now()
            && governor_may_start(allowance);
        if let Some(job) = queue.pop(rest, allowance.deferrable) {
            REST_MAKING.fetch_add(usize::from(job.1), Ordering::Relaxed);
            return job;
        }
        queue = AVAILABLE
            .wait_timeout(queue, Duration::from_millis(250))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24, and no more than the PC's memory allows
/// ([`workers_for_ram`]). A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
fn worker_count() -> usize {
    let logical = crate::threadpol::usable_processors();
    let env_val = std::env::var("LARP_PRELOAD_THREADS")
        .or_else(|_| std::env::var("LARP_PRELOAD_CPU"))
        .ok();
    let workers = match env_val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => (logical / 4).max(1),
        Some("medium" | "med") => (logical / 2).max(2),
        Some("high") => (logical * 3 / 4).clamp(2, 24),
        Some("max" | "full") => logical.clamp(2, 32),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, 32)).unwrap_or((logical * 3 / 4).clamp(2, 24)),
        None => (logical * 3 / 4).clamp(2, 24).min(workers_for_ram(installed_ram())),
    };
    tracing::info!(workers, "host pipeline workers: started");
    workers
}

/// The PC's installed memory in bytes, from `GlobalMemoryStatusEx`.
fn installed_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}

/// The most workers a PC of `ram` bytes runs unless asked otherwise: each
/// driver compile holds hundreds of MB, and on a PC of 16 GB nine or more at
/// once at the first start (8 measured at 9.9 GB private) paged hard or ran
/// out of commit. 4 at 16 GB or less, 6 at 24 GB or less, 12 at 32 GB or
/// less, no cap above
/// (vodka 79a6612b / bf5d8e6c, larp-hawttawtyprincess 4ab35744, larp-amd
/// 3b762b7 for the same failure). Not known: no cap.
fn workers_for_ram(ram: Option<u64>) -> usize {
    const GIB: u64 = 1 << 30;
    match ram {
        // A PC of 16 GB shows a little less than 16 GiB as installed.
        Some(r) if r <= 17 * GIB => 4,
        Some(r) if r <= 25 * GIB => 6,
        Some(r) if r <= 33 * GIB => 12,
        _ => usize::MAX,
    }
}

#[cfg(test)]
mod workers_for_ram_tests {
    use super::workers_for_ram;

    #[test]
    fn small_pcs_get_fewer_compile_workers() {
        const GIB: u64 = 1 << 30;
        assert_eq!(workers_for_ram(Some(8 * GIB)), 4);
        assert_eq!(workers_for_ram(Some(16 * GIB - (300 << 20))), 4);
        assert_eq!(workers_for_ram(Some(24 * GIB)), 6);
        assert_eq!(workers_for_ram(Some(32 * GIB)), 12);
        assert_eq!(workers_for_ram(Some(64 * GIB)), usize::MAX);
        assert_eq!(workers_for_ram(None), usize::MAX);
    }
}

/// The stack of the threads that translate and make pipelines: 8 MiB, not
/// Windows' 2 MiB. The translator's structuring (`Bools::forget` in
/// `larp_shader::structure`) recurses over its decision diagram and went past
/// 2 MiB on one of the title's programs in a fork of the same translator
/// (ka1qux/clancy-larp 1f64afc, some 650,000 nodes). The standard library
/// makes the thread with `STACK_SIZE_PARAM_IS_A_RESERVATION`: this is address
/// space, and memory only for the pages a stack reaches.
const WORKER_STACK: usize = 8 << 20;

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        for i in 0..workers {
            let spawned = std::thread::Builder::new()
                .name(format!("larp-pipelines-{i}"))
                .stack_size(WORKER_STACK)
                .spawn(move || {
                    use windows::Win32::System::Threading::{
                        GetCurrentThread, GetCurrentThreadId, OpenThread, SetThreadPriority,
                        THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_LOWEST, THREAD_SET_LIMITED_INFORMATION,
                    };
                    // Below the title's own threads (loading, recording).
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    // A handle a title thread that waits can raise this one
                    // by ([`raise_maker`]); kept open for the process's life.
                    if let Some(slot) = WORKER_THREADS.get(i) {
                        // SAFETY: this thread's own id.
                        let own = unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, false, GetCurrentThreadId()) };
                        if let Ok(h) = own {
                            slot.store(h.0 as usize, Ordering::Relaxed);
                        }
                    }
                    // Lower still for the rest in play, beside the
                    // title's world; at the menu it drains at below
                    // normal, as the first lane does. `None` once a title
                    // thread raised it ([`WORKER_RAISED`]).
                    let mut lowest = Some(false);
                    loop {
                        let asked = Instant::now();
                        let (p, of_rest) = next();
                        // (nor from the last ones the title is held for)
                        let low = of_rest
                            && (in_play() || (holding_for_first() && FIRST_WAITING.load(Ordering::Relaxed) != 0));
                        if WORKER_RAISED.get(i).is_some_and(|r| r.swap(false, Ordering::Relaxed)) {
                            lowest = None;
                        }
                        if lowest != Some(low) {
                            lowest = Some(low);
                            let priority = if low { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                            // SAFETY: as above.
                            unsafe {
                                let _ = SetThreadPriority(GetCurrentThread(), priority);
                            }
                        }
                        if low {
                            p.maker.store(i + 1, Ordering::Relaxed);
                        }
                        while HOLD_BACK.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        let began = Instant::now();
                        BUSY.fetch_add(1, Ordering::Relaxed);
                        make_timed(&p, of_rest);
                        if of_rest {
                            REST_MADE.fetch_add(1, Ordering::Relaxed);
                            REST_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                            governor_charge(began.elapsed());
                        }
                        REST_MAKING.fetch_sub(usize::from(of_rest), Ordering::Relaxed);
                        BUSY.fetch_sub(1, Ordering::Relaxed);
                        if of_rest {
                            // A governor slot stands free: a parked
                            // worker may take the next of the rest now,
                            // not on its timer.
                            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            AVAILABLE.notify_one();
                        }
                        p.maker.store(0, Ordering::Relaxed);
                        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                        finished(&p);
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                WORKERS.fetch_add(1, Ordering::Relaxed);
                running = true;
            }
        }
        running
    })
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_drawn_before = KEPT_DRAWN.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            shadow_waits_kept = SHADOW_WAITS[0].load(Ordering::Relaxed),
            shadow_waits_lost = SHADOW_WAITS[1].load(Ordering::Relaxed),
            shadow_wait_ms = SHADOW_WAIT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            helped_by_waiting_threads = HELPED[0].load(Ordering::Relaxed),
            helped_ms = HELPED[1].load(Ordering::Relaxed),
            claimed_warm = CLAIMED_WARM.load(Ordering::Relaxed),
            cancelled_left_out = CANCELLED_LEFT_OUT.load(Ordering::Relaxed),
            stale_entries = STALE_ENTRIES.load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            rest_made = REST_MADE.load(Ordering::Relaxed),
            cancelled_stale = CANCELLED_STALE.load(Ordering::Relaxed),
            cancelled_aged = CANCELLED_AGED.load(Ordering::Relaxed),
            promoted_at_bind = PROMOTED_BIND.load(Ordering::Relaxed),
            promoted_siblings = PROMOTED_SIBLING.load(Ordering::Relaxed),
            promoted_by_ask = PROMOTED_ASK.load(Ordering::Relaxed),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
        crate::shader_cache::say_summary();
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 3/4). Skipped automatically
/// on AMD GPUs unless `LARP_AMD_GLASS_PREPASS=1`.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// Shader hashes whose pipelines are skipped via `LARP_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        std::env::var("LARP_LEAVE_OUT")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect()
    })
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_AMD_GLASS_PREPASS").is_some_and(|v| v == "1")) {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    is_amd && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

/// Mesh program at whose `DispatchMesh` AMD's RX 9000 driver loses the device
/// (page fault, 0x887A0006): every GPU crash record with breadcrumbs from an
/// RX 9000 card that stopped at one of two programs stopped at this one or at
/// [`AMD_MESH_ASKED`] (larp-amd #65 on an RX 9060 XT, play logs 18 and 20 at the
/// gun shop; wizardslop #10, the zoom-in at the bachelor party). Left out by
/// default on an RX 9000 card ([`amd_leave_out`]).
const AMD_MESH_RX9000: &str = "06a8af4c912176a2";

/// The other mesh program such records stopped at (larp-amd #68 on an RX 9070 XT,
/// play log 17). Fewer reports: left out only when `LARP_AMD_LEAVE_OUT` names it.
const AMD_MESH_ASKED: &str = "4cc64e0e379e2541";

/// Whether an AMD card's PCI device id is an RX 9000 card (RDNA 4: Navi 48
/// 0x7550, Navi 44 0x7590), by the id and not by its driver.
fn amd_rx9000(device_id: u32) -> bool {
    device_id & 0xff00 == 0x7500
}

/// The programs `LARP_AMD_LEAVE_OUT` leaves out on an AMD card: unset or
/// `default`, [`AMD_MESH_RX9000`] on an RX 9000 card and none on others; `off`
/// (or `0`, `none`), none; else a list of `default`, `on` (or `1`: that
/// program on any AMD card, an RX 7000 too) and 16-digit hashes, as
/// `default,4cc64e0e379e2541`. A list without `default` replaces it.
fn amd_leave_out_list(value: Option<&str>, rx9000: bool) -> Vec<String> {
    let value = value.map(str::trim).filter(|v| !v.is_empty()).unwrap_or("default");
    if matches!(value.to_ascii_lowercase().as_str(), "off" | "0" | "none") {
        return Vec::new();
    }
    let mut list = Vec::new();
    for token in value.split(',').map(|t| t.trim().to_ascii_lowercase()) {
        let add = match token.as_str() {
            "default" if rx9000 => AMD_MESH_RX9000.to_owned(),
            "default" => continue,
            "on" | "1" => AMD_MESH_RX9000.to_owned(),
            h if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) => token,
            _ => continue,
        };
        if !list.contains(&add) {
            list.push(add);
        }
    }
    list
}

/// [`amd_leave_out_list`] for this host: none on a card that is not AMD's.
fn amd_leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let ids = crate::host::host().and_then(|h| h.adapter_ids());
        match ids {
            Some((0x1002, device)) => {
                amd_leave_out_list(std::env::var("LARP_AMD_LEAVE_OUT").ok().as_deref(), amd_rx9000(device))
            }
            _ => Vec::new(),
        }
    })
}

/// Why [`amd_leave_out`] leaves `hash` out, for the log.
fn amd_leave_out_why(hash: &str) -> &'static str {
    match hash {
        AMD_MESH_RX9000 => {
            "AMD RX 9000: the driver loses the device at this mesh program's dispatch (LARP_AMD_LEAVE_OUT=off draws it)"
        }
        AMD_MESH_ASKED => "AMD: named in LARP_AMD_LEAVE_OUT (mesh program of a second crash record)",
        _ => "AMD: named in LARP_AMD_LEAVE_OUT",
    }
}

/// CS_ProjDecalCut, which cuts projected decals against the meshes they lie on. On a host that
/// runs mesh programs as records (no mesh shaders: AMD RDNA 1, `super::mesh_records_on`) its
/// dispatches read memory the card had unmapped and the device was removed: a page fault 20 s
/// to 10 minutes into the world, in six runs on an RX 5700 XT, each time with its dispatches
/// alone in flight; with it left out the fault was gone. Left out there unless
/// `LARP_DECAL_CUT=1` (the decals it cuts are not drawn).
const DECAL_CUT: &str = "3e28ebd6128bd351";

/// The fog's local-light raymarch (`CS_GatherRaymarchedLocalLightsClassified*`). It only adds lamp
/// glow to the fog, which we couldn't see a difference from, and costs about 4.3 ms a frame on an
/// RX 5700 XT. `LARP_FOG_LOCAL_LIGHTS=1` keeps it.
fn fog_local_lights_left_out(shaders: &[Arc<Shader>]) -> bool {
    const NAME: &str = "CS_GatherRaymarchedLocalLightsClassified";
    static KEEP: OnceLock<bool> = OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("LARP_FOG_LOCAL_LIGHTS").is_ok_and(|v| v.trim() == "1"))
        && shaders.iter().any(|s| s.stage == "compute" && entry_name(&s.container.bytes()).is_some_and(|n| n.contains(NAME)))
}

/// The screen probes' ray work on a card without ray queries. Every probe ray misses there and
/// brings back sky light, which also leaks into rooms. The temporal resolve is replaced by clears
/// (`crate::ambient::probe_rays_off`). `LARP_SCREEN_PROBE_RAYS=1` keeps them.
fn probe_rays_left_out(shaders: &[Arc<Shader>]) -> bool {
    const RAYS: [&str; 10] = [
        "CS_ScreenProbes_ActivateRays",
        "CS_ScreenProbes_EvaluateRayRequests",
        "CS_ScreenProbes_TraceRays",
        "CS_ScreenProbes_GenerateShaderBins",
        "CS_ScreenProbe_RayMiss",
        "CS_ScreenProbes_Inject",
        "CS_ScreenProbes_RadianceSpatialFilter",
        "CS_ScreenProbes_ResponsivenessSpatialFilter",
        "CS_ScreenProbes_PrefilterRadianceMips",
        "CS_FinalGather_0_",
    ];
    crate::ambient::probe_rays_off()
        && shaders.iter().any(|s| {
            s.stage == "compute" && entry_name(&s.container.bytes()).is_some_and(|n| RAYS.iter().any(|p| n.starts_with(p)))
        })
}

/// The screen probes' ray programs when our pass writes what the probes' filters wrote
/// (`crate::screenprobes`; `LARP_SCREEN_PROBES=title` keeps them).
fn screen_probe_rays_left_out(shaders: &[Arc<Shader>]) -> bool {
    crate::screenprobes::fast()
        && shaders.iter().any(|s| {
            s.stage == "compute"
                && entry_name(&s.container.bytes()).is_some_and(|n| crate::screenprobes::LEFT_OUT.iter().any(|p| n.starts_with(p)))
        })
}

fn decal_cut_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_DECAL_CUT").is_some_and(|v| v == "1")) {
        return false;
    }
    shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(DECAL_CUT)) && super::mesh_records_on()
}

/// The stencil prepass of a mirror's reflection, `MS_VS_TransformD_PositionOnly` with
/// `PS_Prepass_StencilCulling`: on a host that runs mesh programs as records (no mesh shaders:
/// AMD RDNA 1, `super::mesh_records_on`) its batched compute pass reads at addresses no memory
/// holds and the device is removed: a player's RX 5700 at a trailer in the first mission (issue
/// 11), the RX 5700 XT entering Jason's bathroom (2026-12-11: four removals, reproduced; not
/// card memory, a heap slot reused early, a texture read as a buffer, the roots or the card's
/// lag behind the title). Left out there unless `LARP_MIRROR_PREPASS=1` (what the prepass marks
/// in the mirror's stencil is not drawn; nothing was seen missing).
const MIRROR_PREPASS: &str = "95a773fcf109943d";

fn mirror_prepass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_MIRROR_PREPASS").is_some_and(|v| v == "1")) {
        return false;
    }
    super::mesh_records_on()
        && shaders.iter().any(|s| s.stage == "mesh" && s.hash.eq_ignore_ascii_case(MIRROR_PREPASS))
}

/// Whether the mesh programs an earlier run on this PC lost the device at, run as records, are
/// left out (`LARP_RECORDS_LEARNED`: unset or anything but `0`/`off`).
fn records_learned_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_records_learned(std::env::var("LARP_RECORDS_LEARNED").ok().as_deref()))
}

fn parse_records_learned(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// A pipeline whose mesh program an earlier run on this PC lost the device at, run as records
/// (`crate::records_learned`, from the device-removed data of that run:
/// `host::in_flight`). On a host without mesh shaders it is left out, its compute pass and its
/// draw both: a player's RX 5700 lost the device three times at an interior's stencil prepass
/// (`95a773fcf109943d`, `MS_VS_TransformD_PositionOnly`, 11/12/2026), reading at an address
/// terabytes past any memory, each time in the batch's clamp or compute pass. What the pipeline
/// draws is missing there from then on; `LARP_RECORDS_LEARNED=0` draws it again, and deleting
/// the line in the cache's `shaders\records-leave-out-learned.txt` forgets it.
fn learned_records_left_out(shaders: &[Arc<Shader>]) -> bool {
    let learned = crate::records_learned::learned();
    !learned.is_empty()
        && records_learned_on()
        && super::mesh_records_on()
        && shaders.iter().any(|s| {
            s.stage == "mesh" && u64::from_str_radix(&s.hash, 16).is_ok_and(|h| learned.binary_search(&h).is_ok())
        })
}

/// The part of a mesh program's title name that marks it skinned: peds and vehicles
/// (`MS_VS_PedTransformPreSkinD`, `MSR_VS_TransformSkinD`, `MSNC_VS_TransformSkin`), 3,867 of the
/// title's 8,811 mesh programs.
const SKINNED: &str = "Skin";

/// Skinned mesh programs on a host that runs mesh programs as records (no mesh shaders: AMD
/// RDNA 1, `super::mesh_records_on`), with `LARP_SKINNED_RECORDS=0`: then peds and vehicles are
/// not drawn. On an RX 5700 XT draws of mesh records, skinned or not, hung the GPU (DEVICE_HUNG,
/// no page fault) seconds to minutes into the world: AMD's waterfall loops for their pixel
/// programs' non-uniform heap indices, which RDNA 1 hosts now read as one value for the wave
/// (`larp_shader::emit::ps_nonuniform_first_lane`; `docs/rx5700xt-records-hang.md`). With that a
/// run drew them for 22 minutes, so they are kept by default; `0` is the way back.
fn skinned_left_out(shaders: &[Arc<Shader>]) -> bool {
    skinned_mode() == Skinned::LeftOut && skinned_records(shaders)
}

/// What becomes of skinned mesh programs run as records (`LARP_SKINNED_RECORDS`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Skinned {
    /// `0`: their pipelines are left out ([`skinned_left_out`]).
    LeftOut,
    /// Unset or `1`: they run as every other mesh program does.
    Kept,
    /// `compute` (a test switch): their compute pass writes the records, and the draw of them
    /// is skipped ([`skinned_draw_skipped`]): whether the device is removed by the translated
    /// program or by the draw of its records (our vertex shader and the title's pixel program).
    ComputeOnly,
    /// `nops` (a test switch): their records are drawn with no pixel stage (depth only): whether
    /// the device is removed by the rasterizing of their records' triangles or by the title's
    /// pixel program ([`skinned_pixel_dropped`]).
    NoPixel,
    /// `ps` (a test switch): their records are drawn with the pixel program (a DXIL container)
    /// in the file `LARP_SKINNED_PS` names in place of the title's ([`skinned_own_pixel`]), as
    /// a debug shader that paints the values the title's would read.
    OwnPixel,
}

fn parse_skinned(v: Option<&std::ffi::OsStr>) -> Skinned {
    match v.and_then(|v| v.to_str()) {
        Some("0") => Skinned::LeftOut,
        Some(v) if v.eq_ignore_ascii_case("compute") => Skinned::ComputeOnly,
        Some(v) if v.eq_ignore_ascii_case("nops") => Skinned::NoPixel,
        Some(v) if v.eq_ignore_ascii_case("ps") => Skinned::OwnPixel,
        _ => Skinned::Kept,
    }
}

fn skinned_mode() -> Skinned {
    static MODE: OnceLock<Skinned> = OnceLock::new();
    *MODE.get_or_init(|| parse_skinned(std::env::var_os("LARP_SKINNED_RECORDS").as_deref()))
}

/// A pipeline of a skinned mesh program (its entry name holds [`SKINNED`]) on a host that runs
/// mesh programs as records.
fn skinned_records(shaders: &[Arc<Shader>]) -> bool {
    super::mesh_records_on()
        && shaders.iter().any(|s| s.stage == "mesh" && entry_name(&s.container.bytes()).is_some_and(|n| n.contains(SKINNED)))
}

/// `LARP_SKINNED_RECORDS=compute`: the draw of this pipeline's records is skipped (its compute
/// pass still runs).
pub(super) fn skinned_draw_skipped(shaders: &[Arc<Shader>]) -> bool {
    skinned_mode() == Skinned::ComputeOnly && skinned_records(shaders)
}

/// `LARP_SKINNED_RECORDS=nops`: this pipeline's records are drawn without its pixel program.
pub(super) fn skinned_pixel_dropped(shaders: &[Arc<Shader>]) -> bool {
    match skinned_mode() {
        Skinned::NoPixel => skinned_records(shaders),
        Skinned::OwnPixel => skinned_records(shaders) && skinned_own_pixel(shaders).is_none(),
        _ => false,
    }
}

/// `LARP_SKINNED_RECORDS=ps`: the pixel program (a DXIL container, read once from the file
/// `LARP_SKINNED_PS` names) this pipeline's records are drawn with in place of the title's.
/// None in other modes, for other pipelines, or when the file cannot be read (then the
/// pipeline's records are drawn with no pixel stage).
pub(super) fn skinned_own_pixel(shaders: &[Arc<Shader>]) -> Option<&'static [u8]> {
    static PS: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    if skinned_mode() != Skinned::OwnPixel || !skinned_records(shaders) {
        return None;
    }
    PS.get_or_init(|| {
        let path = std::env::var_os("LARP_SKINNED_PS")?;
        match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                tracing::warn!(?path, error = %e, "pipelines: LARP_SKINNED_PS cannot be read");
                None
            }
        }
    })
    .as_deref()
}

/// `LARP_LEAVE_OUT_NAMED=<part>[,<part>...]` (a test switch): the parts of mesh programs' title
/// names (`MSNC_VS_TransformSkinD_9e3a1555_Wrapped`) whose pipelines are left out, as
/// `LARP_LEAVE_OUT` leaves out programs by hash; a part such as `TransformSkin` names thousands.
fn leave_out_named() -> &'static [String] {
    static PARTS: OnceLock<Vec<String>> = OnceLock::new();
    PARTS.get_or_init(|| {
        std::env::var("LARP_LEAVE_OUT_NAMED")
            .unwrap_or_default()
            .split(',')
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect()
    })
}

/// The programs that shade the hits of the title's ray-traced reflections
/// (`CS_RaytracingResolve_<material>`, one for each kind of material its
/// shader binning sorts hits into), on a host without ray queries: every
/// walk there is a walk of an empty structure (`larp_shader` `empty_walks`),
/// so no ray hits, and the hit buffers keep what earlier frames' screen-space
/// passes left in them (a car's interior in an office, a beach in a pair of
/// glasses, sparkles in eyes). Left out, the reflections are the screen-space
/// pass's and the misses' (`CS_RayMiss`, `CS_ResolveScreenSpace`), and the
/// colour they write is cleared behind its filter each frame
/// (`crate::ambient`). `LARP_RT_RESOLVES=1` keeps them.
fn rt_resolve_left_out(shaders: &[Arc<Shader>]) -> bool {
    const RESOLVE: &str = "CS_RaytracingResolve_";
    static KEEP: OnceLock<bool> = OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("LARP_RT_RESOLVES").is_ok_and(|v| v.trim() == "1"))
        && !larp_shader::emit::host_ray_queries()
        && shaders.iter().any(|s| s.stage == "compute" && entry_name(&s.container.bytes()).is_some_and(|n| n.starts_with(RESOLVE)))
}

/// The local lights' shadow rays (`CS_TraceShadowRays_Checkerboard`), on a host without
/// ray queries. The shadow masks first store each 8x8 block's shadow-map result, then list
/// some blocks of some lights for this pass, which rewrites them from its rays alone. With
/// nothing to hit every ray misses, so a listed block lost its light's shadow as lit, and
/// which blocks were listed moved with the camera. Left out, those blocks keep the
/// shadow-map result. `LARP_SHADOW_RAYS=1` keeps it.
fn shadow_rays_left_out(shaders: &[Arc<Shader>]) -> bool {
    const SHADOW_RAYS: &str = "559d9f0184e15fe3";
    static KEEP: OnceLock<bool> = OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("LARP_SHADOW_RAYS").is_ok_and(|v| v.trim() == "1"))
        && !larp_shader::emit::host_ray_queries()
        && shaders.iter().any(|s| s.stage == "compute" && s.hash.eq_ignore_ascii_case(SHADOW_RAYS))
}

/// Whether the screen-space reflections of opaque surfaces (`CS_RayPrePass_Opaque_SSR`,
/// its rays, and `CS_ResolveScreenSpace_GBufferSSR`, which adds their hits) are
/// left out on a host without ray queries (`LARP_SSR=0`; kept by default). Without
/// the lighting set the reflections' filtered colour is cleared there behind its
/// filter (`crate::ambient`), and the resolve adds the screen-space hits raw,
/// unfiltered: a bright window can make white specks along a wooden floor indoors.
/// Water keeps its own (`CS_RayPrePass_Water_SSR`).
fn ssr_left_out(shaders: &[Arc<Shader>]) -> bool {
    const SSR: [&str; 2] = ["CS_RayPrePass_Opaque_SSR", "CS_ResolveScreenSpace_GBufferSSR"];
    static KEEP: OnceLock<bool> = OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("LARP_SSR").map_or(true, |v| !matches!(v.trim(), "0" | "off")))
        && !larp_shader::emit::host_ray_queries()
        && shaders.iter().any(|s| {
            s.stage == "compute" && entry_name(&s.container.bytes()).is_some_and(|n| SSR.iter().any(|p| n.starts_with(p)))
        })
}

/// The fog volumes' proxies (`PS_FogVolumeProxy`: each of the title's local
/// fog volumes put into the froxel grid the scattering volume lights), on a
/// host without ray queries: the haze the title puts inside houses lit up as
/// if no wall held the sun back, and facing a window or a door the sun came
/// through the whole room went white (play63-play72, RX 5700 XT). Left out
/// alone the white was gone and the world's fog stayed (play73); the bloom,
/// glare, flares, volumetric light and in-scattering left out did not take
/// it away. Why the volume lights it so is not known. `LARP_FOG_VOLUMES=1`
/// keeps them.
fn fog_volumes_left_out(shaders: &[Arc<Shader>]) -> bool {
    const PROXY: &str = "PS_FogVolumeProxy";
    static KEEP: OnceLock<bool> = OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("LARP_FOG_VOLUMES").is_ok_and(|v| v.trim() == "1"))
        && !larp_shader::emit::host_ray_queries()
        && shaders.iter().any(|s| entry_name(&s.container.bytes()).is_some_and(|n| n.starts_with(PROXY)))
}

fn named_left_out(shaders: &[Arc<Shader>]) -> bool {
    let parts = leave_out_named();
    !parts.is_empty()
        && shaders.iter().any(|s| {
            s.stage == "mesh" && entry_name(&s.container.bytes()).is_some_and(|n| parts.iter().any(|p| n.contains(p.as_str())))
        })
}

/// Says once, at the first pipeline the host makes (at the start), which
/// programs' pipelines this run leaves out and why.
fn say_left_out() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            "the sun cascades' min/max pyramid (52a86f2c41d1882b): point samples at texel edges {} (LARP_CASCADE_POINT)",
            if larp_shader::emit::cascade_point() { "moved 1/512 of a texel" } else { "as the title's" }
        );
        let mut out: Vec<String> = Vec::new();
        for h in leave_out() {
            out.push(format!("{h} (named in LARP_LEAVE_OUT)"));
        }
        for h in amd_leave_out() {
            if !leave_out().contains(h) {
                out.push(format!("{h} ({})", amd_leave_out_why(h)));
            }
        }
        if super::mesh_records_on() && records_learned_on() {
            for h in crate::records_learned::learned() {
                out.push(format!(
                    "{h:016x} (mesh program run as records that removed the device in an earlier run on this PC: \
                     records-leave-out-learned.txt; LARP_RECORDS_LEARNED=0 keeps it)"
                ));
            }
        }
        if super::mesh_records_on() && skinned_mode() == Skinned::LeftOut {
            out.push(format!(
                "mesh programs named *{SKINNED}* (peds, vehicles: LARP_SKINNED_RECORDS=0 leaves them out on a host \
                 without mesh shaders)"
            ));
        }
        if super::mesh_records_on() && skinned_mode() == Skinned::ComputeOnly {
            tracing::info!(
                "pipelines: mesh programs named *{SKINNED}* run their compute pass, and the draw of their records is \
                 skipped (LARP_SKINNED_RECORDS=compute)"
            );
        }
        if super::mesh_records_on() && skinned_mode() == Skinned::NoPixel {
            tracing::info!(
                "pipelines: mesh programs named *{SKINNED}* draw their records with no pixel stage, depth only \
                 (LARP_SKINNED_RECORDS=nops)"
            );
        }
        if super::mesh_records_on() && skinned_mode() == Skinned::OwnPixel {
            tracing::info!(
                path = ?std::env::var_os("LARP_SKINNED_PS"),
                "pipelines: mesh programs named *{SKINNED}* draw their records with the pixel program in \
                 LARP_SKINNED_PS (LARP_SKINNED_RECORDS=ps)"
            );
        }
        let glass_kept = std::env::var_os("LARP_AMD_GLASS_PREPASS").is_some_and(|v| v == "1");
        if crate::host::host().is_some_and(|h| h.is_amd()) && !glass_kept {
            out.push(format!(
                "{AMD_GLASS_PREPASS} (AMD amdxc64 breakable-glass prepass crash workaround, LARP_AMD_GLASS_PREPASS=1 keeps it)"
            ));
        }
        if out.is_empty() {
            tracing::info!("pipelines left out: none");
        } else {
            tracing::info!(
                count = out.len(),
                "pipelines left out (their draws and dispatches are skipped): {}",
                out.join("; ")
            );
        }
    });
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    left_out_reason(shaders).map(|(_, why)| why)
}

/// As [`left_out`], with the cached reason code for the drop counters
/// (PR-1): one code per arm, so dropped indirect splits intentional
/// policy from lost work by name.
fn left_out_reason(shaders: &[Arc<Shader>]) -> Option<(u8, &'static str)> {
    use larp_core::diag::reason;
    say_left_out();
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some((reason::NAMED, "named in LARP_LEAVE_OUT"));
    }
    if let Some(s) = shaders.iter().find(|s| amd_leave_out().iter().any(|h| s.hash.eq_ignore_ascii_case(h))) {
        return Some((reason::AMD_MESH, amd_leave_out_why(&s.hash.to_ascii_lowercase())));
    }
    if named_left_out(shaders) {
        return Some((reason::NAMED, "its mesh program's name holds a part LARP_LEAVE_OUT_NAMED names"));
    }
    if amd_glass_left_out(shaders) {
        return Some((reason::GLASS, "AMD amdxc64 breakable-glass prepass crash workaround (LARP_AMD_GLASS_PREPASS=1 keeps it)"));
    }
    if mirror_prepass_left_out(shaders) {
        return Some((reason::MIRROR, "mirror stencil prepass on a host without mesh shaders: its records' page fault (LARP_MIRROR_PREPASS=1 keeps it)"));
    }
    if probe_rays_left_out(shaders) {
        return Some((reason::PROBE_RAYS, "screen probe rays on a card without ray tracing: they all miss (LARP_SCREEN_PROBE_RAYS=1 keeps them)"));
    }
    if screen_probe_rays_left_out(shaders) {
        return Some((reason::PROBE_RAYS, "screen probe rays on a card without ray tracing: our pass writes their filters' outputs (LARP_SCREEN_PROBES=title keeps them)"));
    }
    if fog_local_lights_left_out(shaders) {
        return Some((reason::FOG_LOCAL, "the fog's local lights: 4.3 ms a frame for lamp glow in the fog (LARP_FOG_LOCAL_LIGHTS=1 keeps it)"));
    }
    if decal_cut_left_out(shaders) {
        return Some((reason::DECAL_CUT, "decal cut on a host without mesh shaders: its page fault (LARP_DECAL_CUT=1 keeps it)"));
    }
    if learned_records_left_out(shaders) {
        return Some((reason::LEARNED,
            "its mesh program run as records removed the device in an earlier run on this PC \
             (records-leave-out-learned.txt; LARP_RECORDS_LEARNED=0 keeps it)",
        ));
    }
    if rt_resolve_left_out(shaders) {
        return Some((reason::RT_RESOLVE,
            "a ray-traced reflection's hit shading on a host without ray tracing: there are no hits, it shaded the \
             stale hits of other scenes into reflections (LARP_RT_RESOLVES=1 keeps it)",
        ));
    }
    if shadow_rays_left_out(shaders) {
        return Some((reason::SHADOW_RAYS,
            "the local lights' shadow rays on a host without ray tracing: every ray misses, and a miss \
             overwrote the shadow map's result as lit (LARP_SHADOW_RAYS=1 keeps it)",
        ));
    }
    if ssr_left_out(shaders) {
        return Some((reason::SSR,
            "screen-space reflections of opaque surfaces on a host without ray tracing: their raw hits made white \
             specks on floors indoors (LARP_SSR=1 keeps them)",
        ));
    }
    if fog_volumes_left_out(shaders) {
        return Some((reason::FOG_VOLUMES,
            "the fog volumes' proxies on a host without ray tracing: the haze in houses lit up as if no wall held \r
             the sun back and a window in view turned the room white (LARP_FOG_VOLUMES=1 keeps them)",
        ));
    }
    if skinned_left_out(shaders) {
        return Some((reason::SKINNED,
            "skinned mesh program on a host without mesh shaders: its records' draw hung the GPU \
             (LARP_SKINNED_RECORDS=1 keeps it)",
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skinned_modes() {
        use std::ffi::OsStr;
        assert_eq!(parse_skinned(None), Skinned::Kept);
        assert_eq!(parse_skinned(Some(OsStr::new("1"))), Skinned::Kept);
        assert_eq!(parse_skinned(Some(OsStr::new("compute"))), Skinned::ComputeOnly);
        assert_eq!(parse_skinned(Some(OsStr::new("COMPUTE"))), Skinned::ComputeOnly);
        assert_eq!(parse_skinned(Some(OsStr::new("nops"))), Skinned::NoPixel);
        assert_eq!(parse_skinned(Some(OsStr::new("ps"))), Skinned::OwnPixel);
        assert_eq!(parse_skinned(Some(OsStr::new("0"))), Skinned::LeftOut);
    }

    #[test]
    fn records_learned_is_on_unless_turned_off() {
        assert!(parse_records_learned(None));
        assert!(parse_records_learned(Some("1")));
        assert!(parse_records_learned(Some("")));
        assert!(!parse_records_learned(Some("0")));
        assert!(!parse_records_learned(Some(" OFF ")));
    }

    #[test]
    fn hold_none_is_its_own_value() {
        assert!(parse_hold_none(Some("none")));
        assert!(parse_hold_none(Some(" NONE ")));
        assert!(!parse_hold_none(Some("drawn")));
        assert!(!parse_hold_none(Some("all")));
        assert!(!parse_hold_none(None));
        assert!(!parse_hold_drawn(Some("none")));
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn draws_wait_unless_asked_otherwise() {
        let ms = Duration::from_millis;
        for never in [None, Some(""), Some("0"), Some("-5"), Some("x")] {
            assert_eq!(parse_leave_out(never), LeaveOut::Never, "{never:?}");
        }
        assert_eq!(parse_leave_out(Some(" Auto ")), LeaveOut::Auto);
        assert_eq!(LeaveOut::Auto.budget(false), None);
        assert_eq!(LeaveOut::Auto.budget(true), Some(AUTO_WAIT));
        assert_eq!(parse_leave_out(Some(" 0 ")), LeaveOut::Never);
        assert_eq!(LeaveOut::Never.budget(true), None);
        assert_eq!(parse_leave_out(Some("8")).budget(false), Some(ms(8)));
    }

    /// Only the scene's own draws, by their targets; not those whose names say shadow or
    /// reflection, not a bake, no dispatch.
    #[test]
    fn what_can_be_left_out() {
        let of = |stage: &'static str, hash: &str, name: &[u8], graphics: Option<GraphicsState>| {
            let shader = Arc::new(Shader {
                stage,
                hash: hash.to_owned(),
                container: super::super::kept::Container::new(name),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
            });
            Arc::new(Pending::new(vec![shader], graphics.map(Box::new)))
        };
        let scene = || Some(GraphicsState::of_the_gbuffer());
        let car = of("pixel", "0", b"\0PS_Vehicle_Paint_0123abcd_Wrapped\0", scene());
        assert!(car.can_be_left_out());
        assert!(Pending::quad_of(&car).can_be_left_out());
        assert!(of("pixel", "0", b"", scene()).can_be_left_out());
        for name in [&b"MS_VS_CascadeShadows_draw_f6ce4799_Wrapped"[..], b"PS_MirrorReflection_0123_Wrapped"] {
            let p = of("mesh", "0", name, scene());
            assert!(!p.can_be_left_out() && !Pending::quad_of(&p).can_be_left_out());
        }
        assert!(!of("pixel", crate::draw::BAKE_PIXEL_SHADERS[0], b"", scene()).can_be_left_out());
        assert!(!of("pixel", "0", b"", Some(GraphicsState::default())).can_be_left_out());
        assert!(!of("compute", "0", b"", None).can_be_left_out());
    }

    #[test]
    fn rx9000_by_device_id() {
        assert!(amd_rx9000(0x7550)); // RX 9070 XT, 9070 (Navi 48)
        assert!(amd_rx9000(0x7590)); // RX 9060 XT (Navi 44)
        assert!(!amd_rx9000(0x744c)); // RX 7900 XTX (Navi 31)
        assert!(!amd_rx9000(0x747e)); // RX 7800 XT (Navi 32)
        assert!(!amd_rx9000(0x73df)); // RX 6700 XT (Navi 22)
        assert!(!amd_rx9000(0x73bf)); // RX 6800 XT (Navi 21)
    }

    #[test]
    fn amd_leave_out_defaults_and_switch() {
        let rx9000 = |v: Option<&str>| amd_leave_out_list(v, true);
        let other = |v: Option<&str>| amd_leave_out_list(v, false);
        // Unset or default: the RX 9000 program on an RX 9000 card, none elsewhere.
        assert_eq!(rx9000(None), vec![AMD_MESH_RX9000]);
        assert_eq!(rx9000(Some("")), vec![AMD_MESH_RX9000]);
        assert_eq!(rx9000(Some("default")), vec![AMD_MESH_RX9000]);
        assert!(other(None).is_empty());
        assert!(other(Some("default")).is_empty());
        // off draws it.
        assert!(rx9000(Some("off")).is_empty());
        assert!(rx9000(Some(" 0 ")).is_empty());
        assert!(rx9000(Some("None")).is_empty());
        // on: the program on any AMD card (an RX 7000 tester).
        assert_eq!(other(Some("on")), vec![AMD_MESH_RX9000]);
        assert_eq!(other(Some("1")), vec![AMD_MESH_RX9000]);
        // The second program only when named, added to the default or alone.
        assert_eq!(rx9000(Some("default,4cc64e0e379e2541")), vec![AMD_MESH_RX9000, AMD_MESH_ASKED]);
        assert_eq!(other(Some("default,4CC64E0E379E2541")), vec![AMD_MESH_ASKED]);
        assert_eq!(rx9000(Some("4cc64e0e379e2541")), vec![AMD_MESH_ASKED]);
        assert_eq!(other(Some("on,4cc64e0e379e2541")), vec![AMD_MESH_RX9000, AMD_MESH_ASKED]);
        // Duplicates once; words and short hashes not understood are passed over.
        assert_eq!(rx9000(Some("default,on,06a8af4c912176a2,xyz,1234")), vec![AMD_MESH_RX9000]);
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: super::super::kept::Container::new(&[]),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue, rest: bool) -> Vec<(String, bool)> {
        std::iter::from_fn(|| queue.pop(rest, true)).map(|(p, of_rest)| (p.shaders[0].hash.clone(), of_rest)).collect()
    }

    fn named(list: &[(&str, bool)]) -> Vec<(String, bool)> {
        list.iter().map(|&(name, of_rest)| (name.to_owned(), of_rest)).collect()
    }

    /// Shadow draws by their shaders' names; a compute pipeline and a quad
    /// mask variant are not among them.
    #[test]
    fn shadow_draws_are_found_by_name() {
        assert!(shadow_named(b"\0\x07MS_VS_CascadeShadows_draw_f6ce4799_Wrapped\0rest"));
        assert!(shadow_named(b"MSNC_VS_Cable_LocalShadow_bfd6df04_Wrapped"));
        assert!(!shadow_named(b"\0PS_DeferredLighting_0123abcd_Wrapped\0Shadow"));
        assert!(!shadow_named(b"no name: Shadow"));
        let with = |stage: &'static str, container: &[u8]| {
            let shader = Arc::new(Shader {
                stage,
                hash: "0123456789abcdef".to_owned(),
                container: super::super::kept::Container::new(container),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
            });
            Arc::new(Pending::new(vec![shader], None))
        };
        let cascade = with("mesh", b"MS_VS_CascadeShadows_draw_f6ce4799_Wrapped");
        assert!(cascade.draws_shadows());
        assert!(!cascade.lasting(), "lasting stays as it was");
        assert!(!Pending::quad_of(&cascade).draws_shadows());
        assert!(!with("pixel", b"PS_DeferredLighting_0123abcd_Wrapped").draws_shadows());
        assert!(!with("compute", b"CS_ShadowMask_0123abcd_Wrapped").draws_shadows());
    }

    /// A shadow draw's wait ends within the frame's bound when no worker makes
    /// its pipeline, and a second in the same frame finds the bound spent;
    /// both are counted as lost.
    #[test]
    fn a_shadow_wait_is_bounded_by_the_frame() {
        let p = pending("mesh", "shadow wait");
        let frame = u64::MAX - 7;
        let lost = SHADOW_WAITS[1].load(Ordering::Relaxed);
        let started = Instant::now();
        wait_shadow(&p, frame);
        let first = started.elapsed();
        assert!(first >= SHADOW_WAIT - Duration::from_millis(5) && first < SHADOW_WAIT * 4, "{first:?}");
        let started = Instant::now();
        wait_shadow(&p, frame);
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(SHADOW_WAITS[1].load(Ordering::Relaxed) >= lost + 2);
    }

    #[test]
    fn hold_switch_parses() {
        assert!(!parse_hold_drawn(None));
        assert!(!parse_hold_drawn(Some("all")));
        assert!(!parse_hold_drawn(Some("")));
        assert!(!parse_hold_drawn(Some("1")));
        assert!(parse_hold_drawn(Some("drawn")));
        assert!(parse_hold_drawn(Some(" Drawn ")));
    }

    #[test]
    fn background_workers_parse_within_1_to_32() {
        // Unset or unreadable: no count asked for, the governor chooses.
        assert_eq!(parse_background_workers(None), None);
        assert_eq!(parse_background_workers(Some("x")), None);
        assert_eq!(parse_background_workers(Some(" 4 ")), Some(4));
        assert_eq!(parse_background_workers(Some("0")), Some(1));
        assert_eq!(parse_background_workers(Some("99")), Some(32));
    }

    #[test]
    fn the_governor_budgets_small_hosts_in_play_and_drains_on_big_ones() {
        let of = |processors, in_play| governor_allowance(processors, in_play, false, None, true);
        // 4 cores/8 threads in play: one at a time, half a processor,
        // nothing deferrable. The i3 log's two compilers beside play go.
        assert_eq!(of(8, true), Allowance { concurrency: 1, duty_permille: Some(500), deferrable: false });
        assert_eq!(of(4, true).concurrency, 1);
        // Between: two, deferrable last but taken.
        assert_eq!(of(12, true), Allowance { concurrency: 2, duty_permille: None, deferrable: true });
        // 8 cores/16 threads in play: four, so a five-figure backlog
        // drains in minutes instead of beside the session.
        assert_eq!(of(16, true), Allowance { concurrency: 4, duty_permille: None, deferrable: true });
        assert_eq!(of(32, true).concurrency, 4);
        // The menu and loading drain harder on every host, capped where
        // the driver's compiles slow each other.
        assert_eq!(of(8, false).concurrency, 4);
        assert_eq!(of(16, false).concurrency, 8);
        assert_eq!(of(64, false).concurrency, 8);
        assert!(of(8, false).deferrable && of(8, false).duty_permille.is_none());
        // An asked-for count and the governor off both stand as asked.
        assert_eq!(governor_allowance(8, true, false, Some(3), true).concurrency, 3);
        assert_eq!(
            governor_allowance(16, true, false, None, false),
            Allowance { concurrency: BACKGROUND_WORKERS, duty_permille: None, deferrable: true }
        );
        // Held at the menu, every worker makes the rest, as before.
        assert_eq!(governor_allowance(8, false, true, None, true).concurrency, 32);
        assert!(!parse_governor(Some("off")) && !parse_governor(Some("0")));
        assert!(parse_governor(None) && parse_governor(Some("on")));
    }

    #[test]
    fn the_time_budget_pauses_the_rest_and_a_pass_over_costs_nothing() {
        let allowance = governor_allowance(8, true, false, None, true);
        let t0 = Instant::now();
        let mut governor = Governor { debt_ms: 0.0, at: None, said: None };
        assert!(governor.may_start(t0, allowance));
        // A 400 ms compile at half a processor: no next start for about
        // 800 ms, then one stands.
        governor.charge(t0, allowance, Duration::from_millis(400));
        assert!(!governor.may_start(t0 + Duration::from_millis(400), allowance));
        assert!(governor.may_start(t0 + Duration::from_millis(801), allowance));
        // A pass-over charges nothing worth pausing for.
        governor.charge(t0 + Duration::from_millis(801), allowance, Duration::ZERO);
        assert!(governor.may_start(t0 + Duration::from_millis(801), allowance));
        // The longest compile leaves only the capped debt.
        governor.charge(t0 + Duration::from_millis(801), allowance, Duration::from_secs(79));
        assert!(!governor.may_start(t0 + Duration::from_millis(801 + 3_999), allowance));
        assert!(governor.may_start(t0 + Duration::from_millis(801 + 4_001), allowance));
        // Idleness banks only the capped credit: no burst after a menu.
        let later = t0 + Duration::from_secs(3600);
        assert!(governor.may_start(later, allowance));
        assert!(governor.debt_ms >= -GOVERNOR_CREDIT_CAP_MS);
    }

    #[test]
    fn required_wait_preserves_the_deadline_reports_and_uncapped_help() {
        let ms = Duration::from_millis;
        assert_eq!(next_wait(ms(10), Some(ms(1000)), ms(60_000), false), ms(990));
        assert_eq!(next_wait(ms(995), Some(ms(1000)), ms(60_000), false), ms(5));
        assert_eq!(next_wait(ms(1000), Some(ms(1000)), ms(60_000), false), ms(0));
        assert_eq!(next_wait(ms(59_995), Some(ms(120_000)), ms(60_000), false), ms(5));
        assert_eq!(next_wait(ms(10), None, ms(60_000), true), ms(5));
        assert_eq!(next_wait(ms(10), None, ms(60_000), false), ms(59_990));
    }

    #[test]
    fn queue_makes_asked_then_first_lane_then_the_rest() {
        let mut queue = Queue::new();
        let [r1, f1, r2, f2] =
            [pending("vertex", "r1"), pending("compute", "f1"), pending("vertex", "r2"), pending("vertex", "f2")];
        assert_eq!(queue.push(&r1, QUEUED, None, None), Some(true));
        assert_eq!(queue.push(&f1, QUEUED, Some(0), None), Some(true));
        assert_eq!(queue.push(&r2, QUEUED, None, None), Some(true));
        assert_eq!(queue.push(&f2, QUEUED, Some(0), None), Some(true));
        assert!(f1.first.load(Ordering::Relaxed) && f2.first.load(Ordering::Relaxed));
        assert!(!r1.first.load(Ordering::Relaxed) && !r2.first.load(Ordering::Relaxed));
        // Queued again changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&r1, QUEUED, None, None), None);
        assert_eq!(queue.push(&r2, REQUESTED, None, None), Some(false));
        // A worker for the foreground takes no part of the rest.
        assert_eq!(drained(&mut queue, false), named(&[("r2", false), ("f1", false), ("f2", false)]));
        assert_eq!(drained(&mut queue, true), named(&[("r1", true)]));
        assert_eq!(r1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn the_first_lane_goes_by_the_time_expected_then_as_queued() {
        let mut queue = Queue::new();
        let list = [("a", 0), ("b", 900), ("c", 110_000), ("d", 900), ("e", 0)];
        for (name, ms) in list {
            assert_eq!(queue.push(&pending("compute", name), QUEUED, Some(ms), None), Some(true));
        }
        let order: Vec<String> = drained(&mut queue, false).into_iter().map(|(name, _)| name).collect();
        assert_eq!(order, ["c", "b", "d", "a", "e"]);
    }

    #[test]
    fn the_rest_leaves_a_core_to_each_of_the_last_held_for() {
        // 6 cores: none beside a full house but one, more as they end, then all.
        assert_eq!([8, 6, 5, 2, 1].map(|held| rest_workers(held, 12)), [1, 1, 1, 4, 5]);
        assert_eq!(rest_workers(0, 12), usize::MAX);
        assert_eq!((rest_workers(3, 32), rest_workers(1, 2), rest_workers(u64::MAX, 12)), (13, 1, 1));
    }

    /// The hold of a first start in seconds, its pipelines made by `workers` that take what the
    /// queue gives them, and how many of the rest were made by its end.
    /// `list`: each held-for one's seconds and the milliseconds expected.
    fn first_start(list: &[(f64, u32)], rest: usize, workers: usize, limit: impl Fn(u64) -> usize) -> (f64, usize) {
        let mut queue = Queue::new();
        let mut seconds = HashMap::new();
        for (i, &(s, ms)) in list.iter().enumerate() {
            let p = pending("compute", &format!("held {i}"));
            seconds.insert(p.key.clone(), s);
            queue.push(&p, QUEUED, Some(ms), None);
        }
        for i in 0..rest {
            queue.push(&pending("vertex", &format!("rest {i}")), QUEUED, None, None);
        }
        // When each worker is done, and whether with one of the rest; those with nothing to take
        // look again whenever one is done.
        let mut busy: Vec<Option<(f64, bool)>> = vec![None; workers];
        let (mut now, mut held, mut made) = (0.0, list.len() as u64, 0);
        while held > 0 {
            for w in 0..workers {
                let of_rest = busy.iter().flatten().filter(|b| b.1).count();
                if busy[w].is_none()
                    && let Some((p, rest)) = queue.pop(of_rest < limit(held), true)
                {
                    busy[w] = Some((now + seconds.get(&p.key).copied().unwrap_or(0.0019), rest));
                }
            }
            let next = (0..workers).filter(|&w| busy[w].is_some()).min_by(|&a, &b| busy[a].unwrap().0.total_cmp(&busy[b].unwrap().0));
            let (at, rest) = busy[next.unwrap()].take().unwrap();
            now = at;
            if rest { made += 1 } else { held -= 1 }
        }
        (now, made)
    }

    /// A first start on a card whose driver compiles slowly, with 12 threads: two compiles of 113 s
    /// among many short ones, begun late in the order queued. Then the same start with those two
    /// short (`larp_shader`'s `KEPT_LOOPS`).
    #[test]
    fn the_longest_first_takes_the_tail_off_a_first_start() {
        // Shares of a sum, most of it in few: the squares of a fixed sequence.
        let spread = |n: u32, sum: f64| {
            let of: Vec<f64> = (0..n).map(|i| f64::from(i * 7919 % 1009 + 1).powi(4)).collect();
            let all: f64 = of.iter().sum();
            of.into_iter().map(move |x| x / all * sum).collect::<Vec<_>>()
        };
        let mut times = spread(1400, 84.5 * 9.0);
        times.extend([113.0, 113.0]);
        times.extend(spread(600, 41.5 * 7.0));
        let ordered = |expected: &dyn Fn(usize, f64) -> u32| -> Vec<(f64, u32)> {
            times.iter().enumerate().map(|(i, &s)| (s, expected(i, s))).collect()
        };
        let cores = |held| rest_workers(held, 12);
        let (before, rest_before) = first_start(&ordered(&|_, _| 0), 47_000, 9, |_| usize::MAX);
        assert!((195.0..203.0).contains(&before), "{before}");
        assert_eq!(rest_before, 47_000);
        for workers in [8, 9] {
            let (before, _) = first_start(&ordered(&|_, _| 0), 47_000, workers, |_| usize::MAX);
            let (known, rest) = first_start(&ordered(&|_, s| (s * 1000.0) as u32), 47_000, workers, cores);
            // Each wrong by up to 3 times either way, the longest two known.
            let wrong = |i: usize, s: f64| if s > 100.0 { 110_000 } else { (s * 1000.0 * 3f64.powf((i * 31 % 21) as f64 / 10.0 - 1.0)) as u32 };
            let (guessed, _) = first_start(&ordered(&wrong), 47_000, workers, cores);
            println!("{workers} workers: {before:.0} s in the order queued, {known:.0} s with the longest first ({rest} of the rest meanwhile), {guessed:.0} s with times known by a third");
            assert!(before - known > 30.0 && before - guessed > 30.0, "{before} {known} {guessed}");
            let short: Vec<(f64, u32)> =
                ordered(&wrong).into_iter().map(|(s, ms)| if s > 100.0 { (0.1, 100) } else { (s, ms) }).collect();
            let (now, rest) = first_start(&short, 47_000, workers, cores);
            println!("{workers} workers: {now:.0} s with the two short ({rest} of the rest meanwhile)");
            assert!(now < guessed - 15.0, "{now} {guessed}");
        }
    }

    #[test]
    fn those_of_about_a_second_are_tried_first() {
        let order = probe_order(&[Some(250), None, Some(20_000), Some(1100), Some(900), Some(4000)]);
        assert_eq!(order.iter().map(|o| o.0).collect::<Vec<_>>(), [3, 4, 0, 5, 2]);
        assert!(probe_order(&[None, None]).is_empty());
    }

    #[test]
    fn the_rest_goes_by_likelihood_then_the_longest_expected() {
        let mut queue = Queue::new();
        // Queued in the worst order: undispatched compute first, as the
        // title's creations and the list gave them.
        let rest = [
            ("compute-never", TIER_UNDISPATCHED_COMPUTE, 9_000),
            ("warm", TIER_WARM_KNOWN, 9_000),
            ("graphics-short", TIER_GRAPHICS, 10),
            ("graphics-long", TIER_GRAPHICS, 5_000),
            ("likely", TIER_LIKELY, 10),
            ("bound", TIER_PREFETCH, 10),
        ];
        for (name, tier, ms) in rest {
            let priority = if tier == TIER_PREFETCH { PREFETCH } else { QUEUED };
            assert_eq!(queue.push(&pending("pixel", name), priority, None, Some((tier, ms))), Some(true));
        }
        assert_eq!(queue.depths(), (0, 0, [1, 1, 2, 1, 1]));
        // In play on a small host the deferrable tiers are left standing.
        let mut order = Vec::new();
        while let Some((p, of_rest)) = queue.pop(true, false) {
            assert!(of_rest);
            order.push(p.shaders[0].hash.clone());
        }
        assert_eq!(order, ["bound", "likely", "graphics-long", "graphics-short"]);
        assert_eq!(queue.depths().2, [0, 0, 0, 1, 1]);
        // At the menu they drain, warm-known before undispatched compute.
        let order: Vec<String> = drained(&mut queue, true).into_iter().map(|(name, _)| name).collect();
        assert_eq!(order, ["warm", "compute-never"]);
    }

    #[test]
    fn a_promotion_overtakes_the_rest_but_not_an_ask() {
        let mut queue = Queue::new();
        let [rest, bound, asked] = [pending("pixel", "rest"), pending("pixel", "bound"), pending("pixel", "asked")];
        for p in [&rest, &bound, &asked] {
            assert_eq!(queue.push(p, QUEUED, None, Some((TIER_GRAPHICS, 0))), Some(true));
        }
        // Bound: ahead of the rest. Asked: ahead of the bound. The stale
        // rest entries of both are cancelled as a worker passes them.
        assert_eq!(queue.push(&bound, PREFETCH, None, Some((TIER_PREFETCH, 0))), Some(false));
        assert_eq!(queue.push(&asked, REQUESTED, None, None), Some(false));
        let stale = CANCELLED_STALE.load(Ordering::Relaxed);
        assert_eq!(
            drained(&mut queue, true),
            named(&[("asked", false), ("bound", true), ("rest", true)])
        );
        assert!(CANCELLED_STALE.load(Ordering::Relaxed) >= stale + 2);
    }

    #[test]
    fn stale_undispatched_compute_is_cancelled_and_queues_again_on_an_ask() {
        let mut queue = Queue::new();
        let [compute, graphics] = [pending("compute", "never"), pending("pixel", "scene")];
        assert_eq!(
            queue.push(&compute, QUEUED, None, Some((TIER_UNDISPATCHED_COMPUTE, 9_000))),
            Some(true)
        );
        assert_eq!(queue.push(&graphics, QUEUED, None, Some((TIER_WARM_KNOWN, 9_000))), Some(true));
        // Not yet stale, then stale: only the undispatched compute goes,
        // stood as warmed so a creation queues it no more.
        assert!(queue.cancel_aged(Instant::now(), STALE_AFTER).is_empty());
        let cancelled = queue.cancel_aged(Instant::now() + STALE_AFTER, STALE_AFTER);
        assert_eq!(cancelled.len(), 1);
        assert!(Arc::ptr_eq(&cancelled[0], &compute));
        assert_eq!(compute.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert!(compute.warmed.load(Ordering::Relaxed));
        assert_eq!(queue.depths().2, [0, 0, 0, 1, 0]);
        // A dispatch queues it again, ahead of the rest, as new.
        assert_eq!(queue.push(&compute, REQUESTED, None, None), Some(true));
        assert_eq!(drained(&mut queue, true), named(&[("never", false), ("scene", true)]));
    }

    #[test]
    fn stale_sweep_tier_bounds_cover_both_extreme_duration_keys() {
        let mut q = Queue::new();
        let lower = pending("pixel", "still wanted");
        let zero = pending("compute", "zero");
        let long = pending("compute", "long");
        let asked = pending("compute", "actually requested");
        q.push(&lower, QUEUED, None, Some((TIER_WARM_KNOWN, 0)));
        for (p, ms) in [(&zero, 0), (&long, u32::MAX), (&asked, 1)] {
            q.push(p, QUEUED, None, Some((TIER_UNDISPATCHED_COMPUTE, ms)));
        }
        q.push(&asked, REQUESTED, None, None);
        let gone = q.cancel_aged(Instant::now(), Duration::ZERO);
        assert_eq!(gone.len(), 2);
        assert!(gone.iter().any(|p| Arc::ptr_eq(p, &zero)));
        assert!(gone.iter().any(|p| Arc::ptr_eq(p, &long)));
        assert_eq!(drained(&mut q, true), named(&[("actually requested", false), ("still wanted", true)]));
    }

    #[test]
    fn cold_wait_is_on_unless_turned_off() {
        for value in [None, Some(""), Some("1"), Some("on")] {
            assert!(parse_cold_wait(value), "{value:?}");
        }
        for value in [Some("0"), Some("off"), Some(" OFF ")] {
            assert!(!parse_cold_wait(value), "{value:?}");
        }
    }

    #[test]
    fn asked_for_work_ranks_by_what_its_loss_keeps() {
        // Lasting first whatever it is expected to take; a quick leavable
        // draw before shadow and other kept work; a slow one after them.
        assert_eq!(rank_of(true, false, false, 5_000), 1);
        assert_eq!(rank_of(false, false, true, QUICK_LEAVABLE_MS), 2);
        assert_eq!(rank_of(false, true, false, 100), 3);
        assert_eq!(rank_of(false, false, false, 100), 4);
        assert_eq!(rank_of(false, false, true, QUICK_LEAVABLE_MS + 1), 5);
        assert!(longest_first(1) && longest_first(3) && longest_first(4));
        assert!(!longest_first(2) && !longest_first(5));
        assert_eq!([1, 4, 16, 50, 250, 2_300].map(|ms| cold_bucket(Duration::from_millis(ms))), [0, 1, 2, 3, 4, 5]);
    }

    /// A cold burst asked in the worst order is made in likelihood order:
    /// lasting longest first, quick leavable shortest first, then shadow,
    /// other kept, slow leavable shortest first. A bump goes ahead of all,
    /// once.
    #[test]
    fn asked_for_pipelines_are_made_in_likelihood_order() {
        let mut queue = Queue::new();
        let asked = |queue: &mut Queue, name: &str, rank: u8, expected: u32| {
            let p = pending("vertex", name);
            p.ask_rank.store(rank, Ordering::Relaxed);
            p.expected_ms.store(expected, Ordering::Relaxed);
            assert_eq!(queue.push(&p, REQUESTED, None, None), Some(true));
            p
        };
        asked(&mut queue, "slow leavable 900", 5, 900);
        asked(&mut queue, "other kept 100", 4, 100);
        asked(&mut queue, "quick leavable 30", 2, 30);
        let lasting_short = asked(&mut queue, "lasting 100", 1, 100);
        asked(&mut queue, "shadow 50", 3, 50);
        asked(&mut queue, "lasting 5000", 1, 5_000);
        asked(&mut queue, "quick leavable 5", 2, 5);
        asked(&mut queue, "slow leavable 100", 5, 100);
        queue.bump(&lasting_short, true);
        queue.bump(&lasting_short, true);
        let order: Vec<String> = drained(&mut queue, false).into_iter().map(|(name, _)| name).collect();
        assert_eq!(
            order,
            [
                "lasting 100",
                "lasting 5000",
                "quick leavable 5",
                "quick leavable 30",
                "shadow 50",
                "other kept 100",
                "slow leavable 100",
                "slow leavable 900",
            ]
        );
    }

    /// A waiting thread helps with short asked-for graphics only: not the
    /// pipeline it waits for, no compute, nothing expected long.
    #[test]
    fn helping_takes_short_graphics_only() {
        let mut queue = Queue::new();
        let target = pending("compute", "target");
        let asked = |queue: &mut Queue, stage: &'static str, name: &str, expected: u32| {
            let p = pending(stage, name);
            p.ask_rank.store(if stage == "compute" { 1 } else { 4 }, Ordering::Relaxed);
            p.expected_ms.store(expected, Ordering::Relaxed);
            queue.push(&p, REQUESTED, None, None);
            p
        };
        asked(&mut queue, "compute", "compute 10", 10);
        asked(&mut queue, "vertex", "graphics 5000", 5_000);
        let short = asked(&mut queue, "vertex", "graphics 100", 100);
        let helped = queue.pop_help(&target).expect("a short graphics pipeline");
        assert!(Arc::ptr_eq(&helped, &short));
        assert_eq!(helped.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(queue.pop_help(&target).is_none());
        // The rest stays for the workers, in rank order.
        let order: Vec<String> = drained(&mut queue, false).into_iter().map(|(name, _)| name).collect();
        assert_eq!(order, ["compute 10", "graphics 5000"]);
    }

    #[test]
    fn queue_without_a_first_lane_keeps_the_order_queued() {
        let mut queue = Queue::new();
        let [a, b, c] = [pending("vertex", "a"), pending("compute", "b"), pending("vertex", "c")];
        for p in [&a, &b, &c] {
            assert_eq!(queue.push(p, QUEUED, None, None), Some(true));
        }
        assert_eq!(queue.push(&c, REQUESTED, None, None), Some(false));
        // A title thread claimed `a` meanwhile: passed over.
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue, true), named(&[("c", false), ("b", true)]));
    }
}

#[cfg(test)]
mod wait_bound_tests {
    use super::*;

    #[test]
    fn only_uncapped_waits_may_enter_the_driver_inline() {
        assert!(!inline_compiles_allowed(Some(Duration::from_secs(300))));
        assert!(!inline_compiles_allowed(Some(Duration::ZERO)));
        assert!(inline_compiles_allowed(None));
        assert!(!feed_stalled(Duration::from_secs(30), Some(Duration::MAX)));
    }

    #[test]
    fn the_pipeline_wait_bound_is_long_by_default_and_off_only_by_name() {
        assert_eq!(parse_pipeline_wait_max(None), Some(Duration::from_secs(300)));
        assert_eq!(parse_pipeline_wait_max(Some("")), Some(Duration::from_secs(300)));
        assert_eq!(parse_pipeline_wait_max(Some("0")), None);
        assert_eq!(parse_pipeline_wait_max(Some(" 120 ")), Some(Duration::from_secs(120)));
        assert_eq!(parse_pipeline_wait_max(Some("1")), Some(Duration::from_secs(10)));
        assert_eq!(parse_pipeline_wait_max(Some("soon")), Some(Duration::from_secs(300)));
        // The slowest single compile seen, and a cold wait, are waited out.
        assert!(!wait_over(Duration::from_secs(79), parse_pipeline_wait_max(None)));
        assert!(wait_over(Duration::from_secs(300), parse_pipeline_wait_max(None)));
        assert!(!wait_over(Duration::from_secs(86_400), None));
        // The feeder gives the bounded waits a minute to give up first.
        assert!(!feed_stalled(Duration::from_secs(300), parse_pipeline_wait_max(None)));
        assert!(feed_stalled(Duration::from_secs(360), parse_pipeline_wait_max(None)));
        assert!(!feed_stalled(Duration::from_secs(86_400), None));
    }

    #[test]
    fn a_contained_panics_message_is_said() {
        let payload: Box<dyn std::any::Any + Send> = Box::new("the translator stood still");
        assert_eq!(panic_message(&*payload), "the translator stood still");
        let payload: Box<dyn std::any::Any + Send> = Box::new(String::from("host creation"));
        assert_eq!(panic_message(&*payload), "host creation");
        let payload: Box<dyn std::any::Any + Send> = Box::new(7_u32);
        assert_eq!(panic_message(&*payload), "no message");
    }
}

#[cfg(test)]
mod quad_preload_tests {
    use super::*;

    #[test]
    fn quad_variants_follow_the_history_unless_the_old_way_is_asked_for() {
        for value in [None, Some(""), Some("history"), Some("1")] {
            assert!(quad_history_of(value), "{value:?}");
        }
        assert!(!quad_history_of(Some("targets")));
        assert!(!quad_history_of(Some(" Targets ")));
    }
}
