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
//! With `LARP_PIPELINE_HOLD=drawn` ([`hold_drawn`]) the title is held only
//! for the pipelines draws and dispatches of earlier runs asked for (the
//! drawn list, `LARP_KEEP_DRAWN`, and the dispatched list), queued ahead of
//! the rest ([`Queue`]'s first lane), those that take longest first
//! (`super::took`). The rest is made after the hold, beside the title, by
//! fewer workers at a lower priority ([`role`]), and before its end only
//! where it takes no processor from the last ones held for ([`rest_workers`]).

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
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
    /// The same of the base set ([`BASE_WAITING`]): 1, or 2 for its last part ([`SELDOM_WAITING`]).
    of_base: AtomicU8,
    /// Another state of a pipeline of the title's, made before the title does ([`late_forms`]).
    late: bool,
    /// It was made, or had its blob, before the world ([`finished`]).
    behind: AtomicBool,
    /// The title created it in play, and nothing had queued it before ([`created`]).
    created_late: AtomicBool,
    /// The milliseconds expected of it there ([`HELD_MS`]).
    first_ms: AtomicU32,
    /// The worker making it at the lowest priority, its index + 1 (the
    /// rest after a `drawn` hold); 0 otherwise ([`raise_maker`]).
    maker: AtomicUsize,
    /// Its draws go into the title's shadow maps ([`Pending::draws_shadows`]);
    /// found at the first look.
    shadow: OnceLock<bool>,
    /// A frame without its draws is only a frame without them ([`Pending::can_be_left_out`]);
    /// found at the first look.
    leavable: OnceLock<bool>,
    /// Its draws left out while it was made ([`leave_out_wait`]), or drawn with the ordinary
    /// pipeline in place of this variant ([`variant_ready`]).
    left: AtomicU64,
    /// A draw or dispatch in play found it not made, and it is not yet ([`super::notice`]).
    needed: AtomicBool,
    /// Not made because it has a blob ([`super::lost`]).
    passed: AtomicBool,
    /// How it was made last, for the lines of waits ([`Making`]).
    making: Making,
}

/// How a pipeline was made last: kept before it is answered, so whoever waited can say it.
#[derive(Default)]
struct Making {
    /// Microseconds in all, and in the graphics driver's calls.
    us: AtomicU64,
    driver_us: AtomicU64,
    /// 0: no call of the driver's; else [`super::lost::How`] + 1.
    how: AtomicU8,
}

impl Making {
    fn note(&self, took: Duration, driver_us: u64) {
        self.us.store(took.as_micros() as u64, Ordering::Relaxed);
        self.driver_us.store(driver_us, Ordering::Relaxed);
        self.how.store(super::lost::here_so_far().map_or(0, |how| how as u8 + 1), Ordering::Relaxed);
    }

    fn ms(&self) -> [u64; 2] {
        [&self.us, &self.driver_us].map(|us| us.load(Ordering::Relaxed) / 1000)
    }

    /// Whether the driver compiled it with no file of ours.
    fn compiled(&self) -> bool {
        self.how.load(Ordering::Relaxed) > super::lost::How::Blob as u8 + 1
    }

    fn how(&self) -> &'static str {
        const OF: [(super::lost::How, &str); 3] = [
            (super::lost::How::Blob, "from its file"),
            (super::lost::How::Refused, "compiled, its file refused"),
            (super::lost::How::New, "compiled, no file"),
        ];
        let how = self.how.load(Ordering::Relaxed);
        OF.iter().find(|(of, _)| *of as u8 + 1 == how).map_or("not made", |(_, text)| text)
    }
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

    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Pending::keyed(shaders, graphics, key)
    }

    /// [`Pending::new`] where the `key` of these ([`key_of`]) is known already.
    pub(crate) fn keyed(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>, key: String) -> Pending {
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
            of_base: AtomicU8::new(0),
            late: false,
            behind: AtomicBool::new(false),
            created_late: AtomicBool::new(false),
            first_ms: AtomicU32::new(0),
            maker: AtomicUsize::new(0),
            shadow: OnceLock::new(),
            leavable: OnceLock::new(),
            left: AtomicU64::new(0),
            needed: AtomicBool::new(false),
            passed: AtomicBool::new(false),
            making: Making::default(),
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
            of_base: AtomicU8::new(0),
            late: false,
            behind: AtomicBool::new(false),
            created_late: AtomicBool::new(false),
            first_ms: AtomicU32::new(0),
            maker: AtomicUsize::new(0),
            shadow: OnceLock::new(),
            leavable: OnceLock::new(),
            left: AtomicU64::new(0),
            needed: AtomicBool::new(false),
            passed: AtomicBool::new(false),
            making: Making::default(),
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
    ///
    /// A panic in the making is caught here: the pipeline stands as not made
    /// (unless it was answered before), its waiters are woken and the worker
    /// goes on. Uncaught it ended the worker, and whoever waited for the
    /// pipeline, a title thread at a dispatch among them, waited for good
    /// (after ka1qux, clancy-larp 13ba01b).
    fn make(&self) {
        self.guarded(|| self.make_unguarded());
    }

    /// Runs `make`, this pipeline's making, and answers for it if it panics.
    fn guarded(&self, make: impl FnOnce()) {
        let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)) else { return };
        let answered_now = {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            let now = self.made.set(None).is_ok();
            done.notify_all();
            now
        };
        tracing::error!(
            pipeline = %self.key,
            shaders = ?self.shaders,
            answered_now,
            why = super::panic_message(&*panic),
            "pipeline: making it panicked; it stands as not made"
        );
    }

    fn make_unguarded(&self) {
        if self.made.get().is_some() {
            return;
        }
        if let Some(why) = left_out(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            let _ = self.made.set(None);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
            return;
        }
        super::lost::here();
        let (began, driver) = (Instant::now(), super::blobs::creation_here_us());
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
        // asked for already ([`drawn_before`]); on a small card the most
        // recently drawn of them, the others as those nothing asked for
        // ([`kept_from_the_start`]).
        let drawn = !self.computes() && kept_from_the_start(&self.key);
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
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            made = host();
        }
        self.making.note(began.elapsed(), super::blobs::creation_here_us() - driver);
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
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            let _ = self.made.set(made.map(Box::new));
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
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
        let shipped = super::shipped::list();
        if self.computes() {
            let dispatched = dispatched_list();
            dispatched.is_empty() || dispatched.contains(&self.key)
        } else if let Some(base) = &self.base {
            // (one that may stand in holds up nothing: its place is in the base set)
            drawn_before(&self.key) || (!self.may_stand_in() && shipped.quads.contains(&base.key))
        } else {
            drawn_before(&self.key)
        }
    }

    /// Its place in the base set, if it is of it, where it is expected to take `ms`: first the
    /// shipped ones (`super::shipped`), then the parts found by what a pipeline is ([`Part`]), of
    /// each the longest first.
    fn base_place(&self, ms: u32) -> Option<u32> {
        if hold_none() {
            return None;
        }
        let shipped = super::shipped::list();
        if let Some(base) = &self.base {
            return shipped.quads.contains(&base.key).then(|| Part::Fades.place(ms));
        }
        if let Some(&place) = shipped.base.get(&self.key) {
            return Some(place);
        }
        let part = if self.late {
            Part::Scenes
        } else if self.shaders.iter().any(|s| s.name().is_some_and(|n| n.starts_with(RT_RESOLVE))) {
            Part::Seldom
        } else if self.family() != Family::World {
            Part::Scenes
        } else if ms >= HEAVY_MS {
            Part::Heavy
        } else {
            return None;
        };
        Some(part.place(ms))
    }

    /// What it is for, by its stages and the title's names for its programs.
    fn family(&self) -> Family {
        if let Some(base) = &self.base {
            return base.family();
        }
        if self.computes() {
            return Family::Compute;
        }
        let of = |stage: &str| self.shaders.iter().filter(|s| s.stage == stage).find_map(|s| s.name());
        family_of(of("mesh"), of("pixel").or_else(|| of("vertex")).unwrap_or_default())
    }

    /// Its place among those made ahead of the rest ([`Queue`]), if it has one: the quad mask
    /// variants a draw would wait for; the pipelines some players' draws waited for, the most
    /// players first (`super::shipped`); the variants whose draws go whole meanwhile, which hold
    /// up nothing. (By the times of 82 such waits in players' first runs: 37 pipelines are made
    /// before their draw so, 16 in the order created, 20 with all variants first.)
    fn next_place(&self) -> Option<u32> {
        let Some(base) = &self.base else {
            return super::shipped::list().next.get(&self.key).map(|place| 1 + place);
        };
        let asked = asked_quads().is_some_and(|asked| asked.contains(&base.key));
        asked.then(|| if self.may_stand_in() { u32::MAX } else { 0 })
    }

    /// The milliseconds the driver is expected to take for it (`super::took`).
    fn expected_ms(&self) -> u32 {
        if left_out(&self.shaders).is_some() {
            return 0;
        }
        let keys = std::iter::once(self).chain(self.base.as_deref()).map(Pending::key);
        let programs = self.shaders.iter().map(|s| (s.stage, s.container.bytes().len()));
        super::took::expected(keys, programs)
    }

    /// Where it is queued.
    fn lane(&self) -> Lane {
        if !hold_drawn() {
            return Lane::Rest;
        }
        let ms = self.expected_ms();
        if self.first_lane() {
            return Lane::First(ms);
        }
        if let Some(place) = self.base_place(ms) {
            return Lane::Base(place, ms);
        }
        self.next_place().map_or(Lane::Rest, Lane::Next)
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
            self.base.is_none() && !self.computes() && self.shaders.iter().any(|s| s.name().is_some_and(names_shadows))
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
                && !self.shaders.iter().any(|s| s.name().is_some_and(keeps_name))
        })
    }

    /// Whether draws with this quad mask variant may run with the ordinary pipeline while it is
    /// made, their fade at full cover for as long: where what they draw to is drawn anew each
    /// frame ([`Pending::can_be_left_out`]). Of the 638 pipelines two PCs' draws asked one of, 581
    /// are such: the G-buffer's, and what is blended over the lit scene. The others wait: depth
    /// alone (another program draws the colour behind the same mask, and would leave holes), the
    /// characters' effect targets, the foliage that shares its targets with the impostors, and
    /// the blended ones of the reflections' format. `LARP_QUAD_WAIT=1`: all wait.
    fn may_stand_in(&self) -> bool {
        !quad_wait() && self.base.as_ref().is_some_and(|base| base.can_be_left_out())
    }

    /// It is made: how many of its draws were left out meanwhile, or drawn without its fade (the
    /// first 16, of the latter [`said_each`], then at powers of two).
    fn say_left_out(&self) {
        let draws = self.left.swap(0, Ordering::Relaxed);
        if draws == 0 {
            return;
        }
        if self.base.is_some() {
            static SAID: AtomicU64 = AtomicU64::new(0);
            let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
            if said_each(nth) {
                let [making_ms, driver_ms] = self.making.ms();
                tracing::info!(
                    draws,
                    frames = crate::frame::current().saturating_sub(self.asked.load(Ordering::Relaxed)),
                    making_ms,
                    driver_ms,
                    how = self.making.how(),
                    pipeline = %self.key,
                    shaders = ?self.shaders,
                    nth,
                    "pipeline: a fading object's variant is made, it was drawn whole meanwhile (LARP_QUAD_WAIT=1 waits)"
                );
            }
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

    /// Its columns of the table of creations (`super::created`'s tests).
    #[cfg(test)]
    pub(super) fn table_columns(&self) -> String {
        let of = |f: &dyn Fn(&Shader) -> String| self.shaders.iter().map(|s| f(s)).collect::<Vec<_>>().join(" ");
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            quad_key(&self.key),
            self.graphics.as_ref().map_or_else(|| "-".to_owned(), |g| g.fields()),
            of(&|s| format!("{}:{}", s.stage, s.hash)),
            of(&|s| s.container.bytes().len().to_string()),
            of(&|s| s.name().unwrap_or("?").to_owned()),
            u8::from(self.can_be_left_out()),
        )
    }

    /// Its shaders with the title's names for them, from their containers.
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, s.name().unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What a pipeline is for ([`Pending::family`]). Of all but the last the title is held for every
/// one it creates: a cutscene, a menu or a video cut asks for many of them at once, few of their
/// waits are long enough for a log to name them, and most cost little once their program is there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    /// Menus, map, phone, the text and shapes of the interface, title cards and credits.
    Interface,
    /// Videos, and the footage and distortion effects laid over or cut into a scene.
    Video,
    /// All else drawn without a mesh program: the passes over the picture (depth of field, motion
    /// blur, bloom, exposure, film, fades), light, sky, particles, the map's ground.
    Picture,
    /// Every compute program: culling, light, skinning, hair, depth of field, reflections.
    Compute,
    /// Skin, eyes, hair and clothes, in all their passes.
    People,
    /// Depth, shadow, mask and velocity passes of everything.
    Passes,
    /// Materials of the world.
    World,
}

const FAMILIES: [Family; 7] =
    [Family::Interface, Family::Video, Family::Picture, Family::Compute, Family::People, Family::Passes, Family::World];

/// [`Pending::family`] by the names of a mesh program, if there is one, and of the pixel program
/// (without one of the program that places its triangles).
fn family_of(mesh: Option<&str>, name: &str) -> Family {
    const PEOPLE: [&str; 6] = ["Ped", "Hair", "Smh", "Eye", "Cloth", "Studio"];
    const PASSES: [&str; 18] = [
        "Shadow", "Cascade", "LinearDepth", "PositionOnly", "Prepass", "EntityMask", "VBuffer", "MotionBlur",
        "Transmission", "Stencil", "Resolve", "Imposter", "OctaSLOD", "Portal", "Minimap", "Interior", "FogColor",
        "Highlight",
    ];
    let any = |parts: &[&str], name: &str| parts.iter().any(|p| name.contains(p));
    let Some(mesh) = mesh else {
        let interface = name.strip_prefix(['F', 'V']).is_some_and(|n| n.starts_with(|c: char| c.is_ascii_uppercase()) && !n.starts_with("S_"));
        return if interface || name.starts_with("sga_") {
            Family::Interface
        } else if any(&["Bink", "Footage", "TurbulentDisplace", "Mosaic"], name) {
            Family::Video
        } else {
            Family::Picture
        };
    };
    let name = if name.is_empty() { mesh } else { name };
    if any(&PEOPLE, mesh) || any(&PEOPLE, name) {
        Family::People
    } else if any(&PASSES, name) || name.starts_with("ps_sky") {
        Family::Passes
    } else {
        Family::World
    }
}

/// For the count of a first start's hold: the lane, the family and the milliseconds expected.
#[cfg(test)]
pub(super) fn held_for(p: &Pending) -> (&'static str, String, u32) {
    let (lane, ms) = match p.lane() {
        Lane::First(ms) => ("0 first", ms),
        Lane::Base(place, ms) if Part::is_seldom(place) => ("2 seldom", ms),
        Lane::Base(_, ms) => ("1 base", ms),
        _ => ("3 later", p.expected_ms()),
    };
    (lane, format!("{:?}", p.family()), ms)
}

/// The base set's parts after the shipped one, in the order they are made.
#[derive(Clone, Copy)]
enum Part {
    /// All families but the world's materials ([`Family`]), and the forms the title creates only
    /// when it draws them ([`late_forms`]).
    Scenes = 1,
    /// The world's materials of [`HEAVY_MS`] or more.
    Heavy = 2,
    /// The variants of fading objects, whose draws go whole meanwhile.
    Fades = 3,
    /// The hit shading of ray-traced reflections: twenty minutes of a processor's time, and of
    /// 1,700 sessions one waited for one. Not made at all where the host has no ray queries.
    Seldom = 4,
}

impl Part {
    const SIZE: u32 = 1 << 24;

    /// The place of one expected to take `ms`: the longest first.
    fn place(self, ms: u32) -> u32 {
        self as u32 * Self::SIZE + (Self::SIZE - 2 - ms.min(Self::SIZE - 2))
    }

    /// `place` for one whose programs another brings: the last of its part, when they are there.
    fn repeat(place: u32) -> u32 {
        if place < Self::SIZE { place } else { place | (Self::SIZE - 1) }
    }

    fn is_seldom(place: u32) -> bool {
        place / Self::SIZE == Part::Seldom as u32
    }
}

/// A pipeline of this long in the graphics driver stops the picture for all to see: made before
/// the world, however few need it.
const HEAVY_MS: u32 = 500;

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
pub(super) fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = memchr::memmem::find(container, END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// Whether the title's name of the shader in `container` ([`entry_name`])
/// says it draws shadows (`MS_VS_CascadeShadows_draw`, `PS_CascadeShadows_fade`,
/// `MSNC_VS_Cable_LocalShadow`, ...).
#[cfg(test)]
fn shadow_named(container: &[u8]) -> bool {
    entry_name(container).is_some_and(names_shadows)
}

fn names_shadows(name: &str) -> bool {
    name.contains("Shadow")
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

/// This PC's `own` drawn pipelines with the shipped ones. One that draws ask the quad mask
/// variant of is drawn by them too: they stand for its
/// ordinary one until the variant is made, and draw with it where nothing fades. (Of the
/// shipped list's, a third have no line of their own: a PC's drawn list forgets what ten
/// sessions did not draw, its list of variants nothing.)
fn with_shipped(own: HashSet<String>, shipped: &super::shipped::Shipped) -> HashSet<String> {
    let mut all = own;
    all.extend(shipped.drawn.iter().chain(&shipped.quads).cloned());
    all
}

/// The keys of the graphics pipelines draws of earlier runs asked for
/// (empty with `LARP_KEEP_DRAWN` off), read once.
fn drawn_list() -> &'static HashSet<String> {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        if !keep_drawn() {
            return HashSet::new();
        }
        let (drawn, session) = super::created::drawn();
        tracing::info!(
            count = drawn.len(),
            session,
            "pipelines: those draws of earlier runs asked for are kept once made"
        );
        with_shipped(drawn, super::shipped::list())
    })
}

/// The most drawn pipelines kept from the start on a 6 GB card and on a 4 GB one. Each kept one
/// holds its driver code in the card's memory for the run, some 70 KB (`super::created`), and
/// players' 6 GB cards kept 3,200 to 5,900, median 3,800. A session draws some 1,300 to 1,700,
/// most of them at the world's entry.
const KEPT_6GB: usize = 2048;
const KEPT_4GB: usize = 1536;

/// How many drawn pipelines are kept from the start, for `LARP_DRAWN_CAP` `set` (a number; 0: all) and
/// the card's `size`; none: all.
fn kept_cap(set: Option<&str>, size: crate::cardmem::CardSize) -> Option<usize> {
    use crate::cardmem::CardSize;
    match set.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(0) => None,
        Some(n) => Some(n),
        None => match size {
            CardSize::Gb4 => Some(KEPT_4GB),
            CardSize::Gb6 => Some(KEPT_6GB),
            CardSize::Gb8 | CardSize::Larger => None,
        },
    }
}

/// The `cap` pipelines to keep of this PC's `own` (the most recently drawn first) and the shipped
/// ones, which fill what the own leave: those with variants first, then the slowest to compile.
fn kept_of(own: &[(String, u32)], shipped: &super::shipped::Shipped, cap: usize) -> HashSet<String> {
    let mut kept: HashSet<String> = own.iter().take(cap).map(|(key, _)| key.clone()).collect();
    let mut rest: Vec<&String> = shipped.drawn.union(&shipped.quads).filter(|key| !kept.contains(*key)).collect();
    rest.sort_unstable_by_key(|key| {
        let ms = shipped.ms.get(*key).copied().unwrap_or(0);
        (!shipped.quads.contains(*key), std::cmp::Reverse(ms), *key)
    });
    kept.extend(rest.into_iter().take(cap.saturating_sub(own.len())).cloned());
    kept
}

/// Whether the graphics pipeline with `key` is kept once made though nothing has asked for it: one
/// of [`drawn_before`], within the card's cap ([`kept_cap`]). One past the cap is made in the hold
/// all the same where its blob is not on disk, let go, and made from its blob at its first draw (1.6 to
/// 2 ms, once: from then on it is asked for, and stays).
fn kept_from_the_start(key: &str) -> bool {
    static KEPT: OnceLock<Option<HashSet<String>>> = OnceLock::new();
    let kept = KEPT.get_or_init(|| {
        let all = drawn_list().len();
        let cap = kept_cap(std::env::var("LARP_DRAWN_CAP").ok().as_deref(), crate::cardmem::card_size())?;
        if all <= cap {
            return None;
        }
        tracing::info!(
            cap,
            drawn = all,
            "pipelines: only the most recently drawn are kept from the start on this card, the others made again at \
             their first draw (LARP_DRAWN_CAP, 0 keeps all)"
        );
        Some(kept_of(super::created::drawn_by_age(), super::shipped::list(), cap))
    });
    match kept {
        Some(kept) => kept.contains(key),
        None => drawn_before(key),
    }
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
///   the graphics pipelines of the drawn list (about 2,200, at most 6,000),
///   the compute pipelines dispatches of earlier runs asked for (of
///   2,682; all of them while none is listed), the base set
///   ([`Pending::base_place`]: all but the world's lighter materials), and
///   what the title asks for meanwhile. The rest is made after the hold at a
///   lower priority: by every worker until the world starts and in the
///   title's menus, beside its play by a few ([`role`],
///   `LARP_PIPELINE_BACKGROUND_THREADS`). A draw with one of them not made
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
                background_workers = background_workers(),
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
            background_workers = background_workers(),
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

/// `LARP_PIPELINE_BACKGROUND_THREADS` (1 to 32; unset: a sixth of the
/// logical processors, 2 to 4): the workers that make the rest beside
/// play, after a `drawn` hold ([`role`]). Beside them one
/// worker makes only what the title waits for.
fn background_workers() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let asked = std::env::var("LARP_PIPELINE_BACKGROUND_THREADS").ok();
        parse_background_workers(asked.as_deref(), crate::threadpol::usable_processors())
    })
}

fn parse_background_workers(value: Option<&str>, processors: usize) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).map_or((processors / 6).clamp(2, 4), |n| n.clamp(1, 32))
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

/// What a pipeline worker makes ([`role`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// Anything queued.
    Any,
    /// What the title asks for, and the first lane: not the rest.
    Foreground,
    /// Nothing for now ([`PARKED`]).
    Parked,
}

/// What the title does, for the workers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// It is held for the first lane ([`holding_for_first`]), or by an `all` hold.
    Held,
    /// Its world is not there yet, or stands behind a menu, the map or a load.
    Waits,
    Play,
}

/// The title is in a menu, on its map or without a player ([`progress`] asks).
static IN_MENU: AtomicBool = AtomicBool::new(false);

fn stage() -> Stage {
    if !DRAWN_RELEASED.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed) {
        Stage::Held
    } else if !PHASES_DONE.load(Ordering::Relaxed) || IN_MENU.load(Ordering::Relaxed) {
        Stage::Waits
    } else {
        Stage::Play
    }
}

/// What worker `index` of `workers` makes: anything while the title is
/// held, and with an `all` hold. After a `drawn` hold worker
/// 0 makes only what the title asks for and the first lane, so a draw that
/// waits finds a worker free. The others make the rest too (at a
/// lower priority, `workers`) while the title waits for the player or loads; in play only
/// the next `background` do, up to [`MORE_ASKED`] more do as worker 0 (a
/// turn of the camera asks for several at once, and a draw left out meanwhile
/// is not made by the title's thread), and the others stand by. A single
/// worker makes anything.
fn role(index: usize, workers: usize, background: usize, stage: Stage) -> Role {
    if stage == Stage::Held || workers < 2 {
        return Role::Any;
    }
    match index {
        0 => Role::Foreground,
        _ if stage == Stage::Waits => Role::Any,
        i if i <= background => Role::Any,
        i if i <= background + MORE_ASKED => Role::Foreground,
        _ => Role::Parked,
    }
}

const MORE_ASKED: usize = 3;

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// `LARP_QUAD_WAIT=1`: a draw waits for its quad mask variant, as before ([`variant_ready`]).
fn quad_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_QUAD_WAIT").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "pipelines: whether a fading object's draw waits for its variant (LARP_QUAD_WAIT)");
        on
    })
}

/// The quad mask variant `p` if it is made. If not, it is asked for ahead of the queue, and
/// where the ordinary pipeline may draw meanwhile ([`Pending::may_stand_in`]) and is made, the
/// draw does not wait: `None`. (`whole` false: the mask leaves no pixel of the draw, which must
/// not show at all; it waits.)
///
/// The worker that has it is not raised ([`raise_maker`]): nothing stands for it.
pub(crate) fn variant_ready(p: &Arc<Pending>, whole: bool) -> Option<&HostPipeline> {
    if whole
        && p.made.get().is_none()
        && p.may_stand_in()
        && p.base.as_ref().is_some_and(|base| base.made_now().is_some())
    {
        // The queue's lock is taken by the first ask, not by each draw of each frame meanwhile:
        // an ask is seen by whoever makes it ([`Pending::make`]).
        let first = first_ask(p, crate::frame::current());
        if first || p.queue_state.load(Ordering::Relaxed) < REQUESTED {
            start(p, REQUESTED);
        }
        if p.made.get().is_none() {
            p.left.fetch_add(1, Ordering::Relaxed);
            DRAWN_WHOLE.fetch_add(1, Ordering::Relaxed);
            if first {
                note_first_draw(p, None);
            }
            return None;
        }
    }
    ready(p)
}

/// A draw or dispatch asks for `p` in `frame`: whether it is the first, which the lists for the
/// next start keep.
fn first_ask(p: &Pending, frame: u64) -> bool {
    let first = p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok();
    if first {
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
    first
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    let first = first_ask(p, frame);
    if p.made.get().is_none() {
        let asked = first.then(Instant::now);
        start(p, REQUESTED);
        raise_maker(p);
        note_needed(p);
        if let Some(budget) = leave_out_wait(p) {
            // Once: a compile of a second would cost every frame of it the wait.
            if p.asked.load(Ordering::Relaxed) == frame {
                wait_budgeted(p, frame, budget);
            }
            if p.made.get().is_none() {
                p.left.fetch_add(1, Ordering::Relaxed);
                super::notice::draw_left_out();
            }
        } else if waits_for_all() {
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
        note_made(p);
        if let Some(asked) = asked {
            note_first_draw(p, Some(asked.elapsed()));
        }
    } else if first {
        note_first_draw(p, None);
    }
    p.made.get()?.as_deref()
}

/// `p` is needed in play and not made: counted once, until it is ([`note_made`]).
fn note_needed(p: &Pending) {
    if !p.needed.load(Ordering::Relaxed) && in_play() && !p.needed.swap(true, Ordering::Relaxed) {
        super::notice::needed();
    }
}

/// `p` may be made: if it is, nothing waits for it any more. Asked by who made it and by who needed
/// it, as either can come last.
fn note_made(p: &Pending) {
    if p.made.get().is_some() && p.needed.swap(false, Ordering::Relaxed) {
        super::notice::no_longer_needed();
    }
}

/// First draws and dispatches in play ([`note_first_draw`]).
struct FirstDraws {
    asked: u64,
    /// Of them: made before the world; made since, before their draw.
    before: u64,
    since: u64,
    /// Those not made before the world, by [`FAMILIES`].
    not_before: [u64; FAMILIES.len()],
    /// Of those, the title created so many only in play.
    created_late: u64,
    /// [`FirstDraws::asked`] when it was last said, and when.
    said: (u64, Option<Instant>),
}

static FIRST_DRAWS: Mutex<FirstDraws> = Mutex::new(FirstDraws {
    asked: 0,
    before: 0,
    since: 0,
    not_before: [0; FAMILIES.len()],
    created_late: 0,
    said: (0, None),
});

/// The first draw or dispatch with `p`, which waited so long for it (`None`: it did not). Once the
/// world stands each that was not made before it is counted, and named if the title was held for
/// all of its family ([`Family`]): one play through a cutscene shows what the hold left out.
fn note_first_draw(p: &Pending, waited: Option<Duration>) {
    if !PHASES_DONE.load(Ordering::Relaxed) {
        return;
    }
    let mut draws = FIRST_DRAWS.lock().unwrap_or_else(|e| e.into_inner());
    draws.asked += 1;
    // (one made ahead is let go, and made from its blob at the draw)
    if p.behind.load(Ordering::Relaxed) {
        draws.before += 1;
        return;
    }
    let since = p.warmed.load(Ordering::Relaxed) || waited.is_none() && p.made.get().is_some();
    draws.since += u64::from(since);
    let family = p.family();
    draws.not_before[family as usize] += 1;
    let created_in_play = p.created_late.load(Ordering::Relaxed);
    draws.created_late += u64::from(created_in_play);
    drop(draws);
    if family == Family::World {
        return;
    }
    // (each family has its own count: the sun's shadows created with a load are hundreds)
    static SAID: [AtomicU64; FAMILIES.len()] = [const { AtomicU64::new(0) }; FAMILIES.len()];
    let nth = SAID[family as usize].fetch_add(1, Ordering::Relaxed) + 1;
    if said_each(nth) {
        let [making_ms, driver_ms] = p.making.ms();
        tracing::info!(
            ?family,
            created_in_play,
            made_since = since,
            waited_ms = waited.map(|w| w.as_micros() as f64 / 1000.0),
            making_ms,
            driver_ms,
            fade = p.base.is_some(),
            pipeline = %p.key,
            shaders = %p.named(),
            nth,
            "pipeline: drawn for the first time and not made before the world"
        );
    }
}

/// Says the first draws so far, if there were more, every 10 s at most.
fn say_first_draws() {
    let mut draws = FIRST_DRAWS.lock().unwrap_or_else(|e| e.into_inner());
    if draws.asked == draws.said.0 || draws.said.1.is_some_and(|at| at.elapsed() < Duration::from_secs(10)) {
        return;
    }
    draws.said = (draws.asked, Some(Instant::now()));
    let not_before: Vec<String> =
        FAMILIES.iter().zip(draws.not_before).filter(|&(_, n)| n != 0).map(|(family, n)| format!("{family:?} {n}")).collect();
    tracing::info!(
        asked = draws.asked,
        made_before_the_world = draws.before,
        made_since_before_their_draw = draws.since,
        not_before_the_world = %not_before.join(", "),
        created_in_play = draws.created_late,
        "pipelines: drawn or dispatched for the first time in play, so far"
    );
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

/// Two frames at 60: most pipelines the driver has the code of are made by then, and a frame
/// this late is hardly seen.
const AUTO_WAIT: Duration = Duration::from_millis(33);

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

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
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
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        // (In play sooner: a run that ends inside the wait has no other word of it.)
        let mut said = Duration::from_secs(if holding_input() { 60 } else { 10 });
        while p.made.get().is_none() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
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
        count_in_play(p, waited, here);
    }
    say_wait(p, waited, here, holding_input());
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

/// Says a wait in play of `waited` for `p` that is long enough: which pipeline a frame of the
/// world stood for, whether this thread made it, and how. Every one of [`NAMED_WAIT`] or more.
fn say_wait(p: &Pending, waited: Duration, here: bool, holding: bool) {
    if !long_in_play(waited, holding) {
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
    if !names_wait(nth, waited) {
        return;
    }
    let [making_ms, driver_ms] = p.making.ms();
    tracing::info!(
        ms = waited.as_millis() as u64,
        made_by_this_thread = here,
        compute = p.computes(),
        lasting = p.lasting(),
        shaders = ?p.shaders,
        nth,
        variant = p.base.is_some(),
        how = p.making.how(),
        making_ms,
        driver_ms,
        passed_over = p.passed.load(Ordering::Relaxed),
        pipeline = %p.key,
        "pipeline: a draw or dispatch waited for its pipeline in play"
    );
}

/// A wait in play that is always named, however many were before it.
const NAMED_WAIT: Duration = Duration::from_secs(1);

/// Whether the `nth` long wait in play, of `waited`, is named.
fn names_wait(nth: u64, waited: Duration) -> bool {
    waited >= NAMED_WAIT || said_each(nth)
}

/// Whether the `nth` line of a kind is said: each of the first 200 (a first hour's), then at
/// powers of two.
fn said_each(nth: u64) -> bool {
    nth <= 200 || nth.is_power_of_two()
}

/// Waits for pipelines in play since the last line, and when the first of them ended.
#[derive(Default)]
struct InPlay {
    waits: u64,
    /// Of them: made by the thread that waited; of 4 ms or more; quad mask variants, and their
    /// time; compiled with no file of ours, and their time.
    here: u64,
    of_4_ms: u64,
    variants: [u64; 2],
    compiled: [u64; 2],
    /// Microseconds, as those above.
    total: u64,
    longest: u64,
    since: Option<Instant>,
}

impl InPlay {
    fn add(&mut self, us: u64, here: bool, variant: bool, compiled: bool) {
        self.waits += 1;
        self.here += u64::from(here);
        self.of_4_ms += u64::from(us >= 4_000);
        self.total += us;
        self.longest = self.longest.max(us);
        for (is, of) in [(variant, &mut self.variants), (compiled, &mut self.compiled)] {
            of[0] += u64::from(is);
            of[1] += if is { us } else { 0 };
        }
    }

    /// The counts `now`, if they are due: 10 s after the first was counted.
    fn due(&mut self, now: Instant) -> Option<InPlay> {
        let since = *self.since.get_or_insert(now);
        (now.duration_since(since) >= Duration::from_secs(10)).then(|| std::mem::take(self))
    }
}

static IN_PLAY: Mutex<Option<InPlay>> = Mutex::new(None);

/// Draws made with the ordinary pipeline while their variant was made ([`variant_ready`]), since
/// the last line.
static DRAWN_WHOLE: AtomicU64 = AtomicU64::new(0);

/// Says the waits in play counted so far, 10 s after the first at the latest ([`feeder`]'s thread:
/// said by the next wait, a line came minutes after what it told of).
fn say_in_play() {
    say_first_draws();
    let mut held = IN_PLAY.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() && DRAWN_WHOLE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let Some(n) = held.get_or_insert_default().due(Instant::now()) else { return };
    *held = None;
    drop(held);
    tracing::info!(
        waits = n.waits,
        made_here = n.here,
        total_ms = n.total / 1000,
        longest_ms = n.longest as f64 / 1000.0,
        of_4_ms_or_more = n.of_4_ms,
        for_variants = n.variants[0],
        for_variants_ms = n.variants[1] / 1000,
        compiled = n.compiled[0],
        compiled_ms = n.compiled[1] / 1000,
        fading_drawn_whole = DRAWN_WHOLE.swap(0, Ordering::Relaxed),
        "pipelines: waits of draws and dispatches in play since the last line"
    );
}

/// Counts a wait in play ([`say_in_play`]). The waits too short for a line of
/// their own ([`LONG_WAIT`]) are the small hitches of a camera that turns to things not drawn
/// before: each a released pipeline made again (`Pending::make`).
fn count_in_play(p: &Pending, waited: Duration, here: bool) {
    let us = waited.as_micros() as u64;
    crate::stutter::add(crate::stutter::Work::Pipelines, us);
    let mut held = IN_PLAY.lock().unwrap_or_else(|e| e.into_inner());
    let n = held.get_or_insert_default();
    n.since.get_or_insert_with(Instant::now);
    n.add(us, here, p.base.is_some(), p.making.compiled());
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
            larp_core::stack::commit();
            let mut fed = false;
            let mut slow = crate::stall::SlowFrame::new(Instant::now());
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let slow_frame = slow.feeds(Instant::now()) && slow_frame_feeds();
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (queue_feeds()
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || CARD_WAITS.load(Ordering::Relaxed) != 0
                        || slow_frame
                        || feeds_always())
                {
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
                say_in_play();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// `LARP_SLOW_FRAME_FEED=0` leaves a slow frame to the title's watchdog ([`crate::stall::SlowFrame`]).
fn slow_frame_feeds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_SLOW_FRAME_FEED").is_ok_and(|v| v.trim() == "0"))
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

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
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
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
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

/// Makes `p`, and keeps what it took: for the next start's order, and for the line at the hold's
/// end (`super::took`).
fn make_timed(p: &Pending, of_rest: bool) {
    let (began, began_ms, driver) = (Instant::now(), held_ms(), super::blobs::creation_here_us());
    super::lost::here();
    p.make();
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
    if !HOLD.load(Ordering::Relaxed) && !AT_PHASES.load(Ordering::Relaxed) {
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
        make_here_named(p);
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

/// [`make_here`] in a frame's budget, which it can outlast by seconds: named then ([`say_wait`]).
fn make_here_named(p: &Pending) {
    let started = Instant::now();
    make_here(p);
    let waited = started.elapsed();
    if waited >= NAMED_WAIT {
        say_wait(p, waited, true, holding_input());
    }
}

/// Waits until `p` is made or `left` has passed; one of [`NAMED_WAIT`] or more is named.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    let waited = started.elapsed();
    if waited >= NAMED_WAIT {
        say_wait(p, waited, false, holding_input());
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
pub(super) fn quad_key(key: &str) -> String {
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
/// start makes it with its pipeline ([`ready`]). The draw does not wait for it where it can be
/// drawn whole meanwhile ([`variant_ready`]): the fade stands at full cover for that long, a
/// third of a second to two, where the picture stood still for it before.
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
    if p.warmed.load(Ordering::Relaxed) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// The pipelines whose quad mask variant is made ahead of its first draw: those a draw of an
/// earlier run asked one of, and the shipped list's. `None` with `LARP_QUAD_PRELOAD=targets`,
/// which goes by the targets ([`quad_preload_history`]). Read once.
fn asked_quads() -> Option<&'static HashSet<String>> {
    static ASKED: OnceLock<Option<HashSet<String>>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            quad_preload_history().then(|| {
                let mut quads = super::created::quads();
                quads.extend(super::shipped::list().quads.iter().cloned());
                quads
            })
        })
        .as_ref()
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers, and its quad mask variant if draws are known to ask for it
/// ([`asked_quads`]; a first run has no list of creations that would queue it,
/// [`listed`]). The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    if PHASES_DONE.load(Ordering::Relaxed)
        && p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
        && !p.warmed.load(Ordering::Relaxed)
        && p.made.get().is_none()
    {
        p.created_late.store(true, Ordering::Relaxed);
    }
    queue_with_variant(&p);
    queue_late_forms(&p);
    p
}

fn queue_with_variant(p: &Arc<Pending>) {
    queue(p);
    if !p.computes() && super::quad_variants() && asked_quads().is_some_and(|asked| asked.contains(&p.key)) {
        queue(&shared(Pending::quad_of(p)));
    }
}

/// The pipelines the title creates from the same shaders as `p` only when it first draws them, in
/// another state: tinted glass and hair (the colour behind times the program's second output,
/// which the driver compiles anew; in 1.0.11 a quarter of the time players' draws waited was for the
/// 19 pixel programs that have one), things drawn alone into a picture of their own, shadows with a
/// stencil. Nothing the title does before says that it will, so that no start could make them by
/// their keys: the shipped list has what changes.
pub(super) fn late_forms(p: &Pending, list: &super::shipped::Shipped) -> Vec<Pending> {
    let Some(graphics) = &p.graphics else { return Vec::new() };
    let of = |changes: &Vec<(u8, u32)>| Pending {
        late: true,
        ..Pending::new(p.shaders.clone(), Some(Box::new(graphics.patched(changes))))
    };
    list.late.get(&p.key).into_iter().flatten().map(of).collect()
}

fn queue_late_forms(p: &Pending) {
    for late in late_forms(p, super::shipped::list()) {
        queue_with_variant(&shared(late));
    }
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
        larp_core::stack::commit();
        let began = Instant::now();
        let bytes = super::created::container_bytes();
        let (list, mut stored, target_sets) = super::created::preload(&bytes);
        // The quad mask variants of the pipelines a draw of an earlier run asked one of, and
        // no others; another pipeline's is made at its first such draw ([`quad_preload_history`]).
        let asked_quads = asked_quads();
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
                && match asked_quads {
                    Some(asked) => graphics.is_some() && asked.contains(listed.key()),
                    None => graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set())),
                };
            let p = shared(Pending::keyed(shaders, graphics, listed.key().to_owned()));
            queue(&p);
            queue_late_forms(&p);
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
    let times: Vec<Option<u32>> = list.iter().map(|l| super::took::known(l.key())).collect();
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
        let p = shared(Pending::keyed(shaders, listed.graphics(), listed.key().to_owned()));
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
        drop(HostPipeline::new(&p.shaders, p.graphics.as_deref(), false));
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

/// A `drawn` hold is over ([`hold_drawn`]): the workers take their roles
/// after it ([`role`]).
static DRAWN_RELEASED: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued (less where there were any,
/// [`hold_over`]). The title's menu shows and its world does not start; the menu's own first
/// batch is created within 4 s of the first creation (58,003 graphics pipelines), far faster
/// than the workers make it, so a queue that long empty has no more coming before a button is
/// pressed. Held once: the pipelines the title creates later (the second batch of a first run,
/// with no list; tens in play) are made beside the title. With a `drawn` hold ([`hold_drawn`])
/// the first lane's queue is the one that has to stand empty.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// [`HOLD_EMPTY`] at a start whose list named the title's creations ([`hold_over`]).
const HOLD_LISTED: Duration = Duration::from_millis(500);

/// Whether the hold ends with the queue `empty` for so long since the listed pipelines were
/// queued, and the title's last creation of a pipeline so long ago (`quiet`). At a first start
/// only the title says what there is to make, and the queue may run empty between its batches.
/// With a list of earlier runs (`listed` of them) all of those were queued, made or not, and the
/// title need only be done creating: 3 of the 9 seconds such a start was held had nothing to make.
/// What it creates later is waited for before its world ([`wait_until_all_made`]), as ever.
fn hold_over(listed: u64, empty: Duration, quiet: Duration) -> bool {
    empty >= HOLD_EMPTY || (listed != 0 && empty >= HOLD_LISTED && quiet >= HOLD_LISTED)
}

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Whether the title has passed [`wait_until_all_made`] once: the world's
/// render phases are built ([`lasting_live_wait`]).
static PHASES_DONE: AtomicBool = AtomicBool::new(false);

/// Whether the title's render phases are built and it was let go on to its world.
pub(crate) fn phases_done() -> bool {
    PHASES_DONE.load(Ordering::Relaxed)
}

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
/// ([`FIRST_WAITING`]), and once the base set ([`BASE_UNTIL`]); the rest goes
/// on being made beside the world. At a
/// start that had to compile, a PC that was fast with it uses what is left of
/// [`HELD_AT_LEAST`] for what play is likely to ask for next.
pub fn wait_until_all_made() {
    let began = Instant::now();
    let drawn = hold_drawn();
    let counted = if drawn { &FIRST_WAITING } else { &WAITING };
    let waiting = counted.load(Ordering::Relaxed);
    feeder();
    AT_PHASES_SINCE.store(held_ms(), Ordering::Relaxed);
    AT_PHASES.store(true, Ordering::Relaxed);
    look_again();
    while counted.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    let first_ms = began.elapsed().as_millis() as u64;
    let menu_ms = MENU_HELD_MS.load(Ordering::Relaxed);
    while drawn && base_counts(menu_ms + began.elapsed().as_millis() as u64) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let [base_left, seldom_left] = [&BASE_WAITING, &SELDOM_WAITING].map(|n| n.load(Ordering::Relaxed));
    if drawn && base_left != 0 && !PHASES_DONE.load(Ordering::Relaxed) {
        tracing::warn!(
            left = base_left,
            after_s = BASE_UNTIL.as_secs(),
            "pipelines: the hold was given up with some of its set not made; they are made next, play may stop for them"
        );
    }
    if drawn && !PHASES_DONE.load(Ordering::Relaxed) {
        let made = FINISHED.load(Ordering::Relaxed);
        let from = Instant::now();
        let more = held_longer(menu_ms, began.elapsed());
        while from.elapsed() < more && ahead_of_the_rest() > 0 {
            MORE_MS[0].store((more - from.elapsed()).as_millis() as u64, Ordering::Relaxed);
            MORE_MS[1].store(more.as_millis() as u64, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
        }
        MORE_MS[0].store(0, Ordering::Relaxed);
        if !more.is_zero() {
            tracing::info!(
                ms = from.elapsed().as_millis() as u64,
                made = FINISHED.load(Ordering::Relaxed) - made,
                left_of_them = ahead_of_the_rest(),
                "pipelines: the hold went on for what play is likely to ask for next"
            );
        }
        super::took::say(menu_ms + began.elapsed().as_millis() as u64, WORKERS.load(Ordering::Relaxed));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    if !PHASES_DONE.swap(true, Ordering::Relaxed) {
        summary("the world's start");
    }
    if drawn {
        tracing::info!(
            queued_at_its_start = waiting,
            ms = began.elapsed().as_millis() as u64,
            for_the_first_lane_ms = first_ms,
            of_the_base_left = base_left,
            of_its_seldom_part_left = seldom_left,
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

/// How long the title was kept at its menu, in ms.
static MENU_HELD_MS: AtomicU64 = AtomicU64::new(0);

/// When it came to its render phases, in ms of the hold ([`held_ms`]).
static AT_PHASES_SINCE: AtomicU64 = AtomicU64::new(0);

/// The base set is waited for until the title was held this long in all, menu and render phases.
/// No PC the game runs on should need it (by estimate 4 cores take some 10 minutes): it is there
/// for one whose driver stands still. What is left of it then is said, and made next.
const BASE_UNTIL: Duration = Duration::from_secs(1800);

/// Until when its last part is ([`Part::Seldom`]).
const SELDOM_UNTIL: Duration = Duration::from_secs(600);

/// Pipelines of the base set ([`Pending::base_place`]) queued and not made yet, but for its last
/// part, and those of that.
static BASE_WAITING: AtomicU64 = AtomicU64::new(0);
static SELDOM_WAITING: AtomicU64 = AtomicU64::new(0);

/// Whether the title, held for `held` ms so far, waits for the base set: once, before its world
/// (it builds its render phases again when its graphics settings change).
fn base_counts(held: u64) -> bool {
    !PHASES_DONE.load(Ordering::Relaxed)
        && base_waits(held, BASE_WAITING.load(Ordering::Relaxed), SELDOM_WAITING.load(Ordering::Relaxed))
}

/// [`base_counts`] for so many of its parts.
fn base_waits(held: u64, base: u64, seldom: u64) -> bool {
    let held = Duration::from_millis(held);
    (base != 0 && held < BASE_UNTIL) || (seldom != 0 && held < SELDOM_UNTIL)
}

/// How long the title is held so far, in ms: without the time between the two places.
fn held_so_far() -> u64 {
    if AT_PHASES.load(Ordering::Relaxed) {
        MENU_HELD_MS.load(Ordering::Relaxed) + held_ms().saturating_sub(AT_PHASES_SINCE.load(Ordering::Relaxed))
    } else {
        held_ms()
    }
}

/// The pipelines the title waits for now ([`hold_drawn`]).
fn waited_for() -> u64 {
    let base = if base_counts(held_so_far()) {
        BASE_WAITING.load(Ordering::Relaxed) + SELDOM_WAITING.load(Ordering::Relaxed)
    } else {
        0
    };
    FIRST_WAITING.load(Ordering::Relaxed) + base
}

/// How long a start that has to compile is held in all, unless nothing worth it is left: the
/// longest waits in play are of programs few players need, some 1,000 s of driver time in all
/// (`super::shipped`), and a PC of 12 cores is done with the first lane in under two minutes.
const HELD_AT_LEAST: Duration = Duration::from_secs(150);

/// A menu's hold longer than this compiled; with its caches a start takes a fraction of it.
const COMPILED_FROM: Duration = Duration::from_secs(30);

/// How much longer the title is held after `menu_ms` at its menu and `phases` at its render
/// phases ([`HELD_AT_LEAST`]).
fn held_longer(menu_ms: u64, phases: Duration) -> Duration {
    let menu = Duration::from_millis(menu_ms);
    if menu < COMPILED_FROM { Duration::ZERO } else { HELD_AT_LEAST.saturating_sub(menu + phases) }
}

/// Of that, what is left and all of it, in ms ([`progress`] shows it).
static MORE_MS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Pipelines queued whose programs play is likely to need or that no other had yet ([`Queue`]).
fn ahead_of_the_rest() -> usize {
    let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    queue.base.len() + queue.next.len() + queue.fresh.len()
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// Of [`WAITING`]: those queued in the first lane ([`Queue::push`]) and not
/// made yet; and of [`FINISHED`], those of the first lane.
static FIRST_WAITING: AtomicU64 = AtomicU64::new(0);
static FIRST_FINISHED: AtomicU64 = AtomicU64::new(0);

/// The milliseconds expected of those waiting in the first lane, of those of the base set, of
/// those of both made, and of those waiting of its last part: a bar by their
/// number runs through thousands in seconds and then stands at the long ones.
static HELD_MS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Each counts as at least this much: 9 workers of 6 cores made 3,000 a second of those whose
/// programs were there.
const LEAST_MS: u32 = 2;

/// The counts of one that waits in the first lane (0), the base set (1) or its last part (2): the
/// milliseconds expected, and how many.
fn held_counts(of_base: u8) -> (&'static AtomicU64, &'static AtomicU64) {
    match of_base {
        0 => (&HELD_MS[0], &FIRST_WAITING),
        1 => (&HELD_MS[1], &BASE_WAITING),
        _ => (&HELD_MS[3], &SELDOM_WAITING),
    }
}

/// `p` left the queue made.
fn finished(p: &Pending) {
    note_made(p);
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if !PHASES_DONE.load(Ordering::Relaxed) {
        p.behind.store(true, Ordering::Relaxed);
    }
    let first = p.first.swap(false, Ordering::Relaxed);
    let of_base = if first { 0 } else { p.of_base.swap(0, Ordering::Relaxed) };
    if first || of_base != 0 {
        let held = HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed);
        FIRST_FINISHED.fetch_add(u64::from(first || held), Ordering::Relaxed);
        let ms = p.first_ms.load(Ordering::Relaxed).into();
        let (left, waiting) = held_counts(of_base);
        left.fetch_sub(ms, Ordering::Relaxed);
        HELD_MS[2].fetch_add(ms, Ordering::Relaxed);
        waiting.fetch_sub(1, Ordering::Relaxed);
        // (who may take what changes with the last of them, [`rest_workers`])
        if held && waited_for() < 64 {
            look_again();
        }
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// until play for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
/// In play the small notice tells of those the scene needs ([`super::notice`]).
///
/// With a `drawn` hold ([`hold_drawn`]) the count and the hold are those of
/// the first lane ([`FIRST_WAITING`]); what is made after it in the
/// background is not shown, and said in a line when it is all made.
fn progress() {
    /// A batch smaller than this between the hold and play is not shown: a handful
    /// would flash the bar.
    const SHOWN_FROM: u64 = 10;
    /// The rest after a `drawn` hold is mostly passed over in less than this at a warm start.
    const LET_GO_BESIDE: Duration = Duration::from_secs(20);
    let drawn = hold_drawn();
    let done = if drawn { &FIRST_FINISHED } else { &FINISHED };
    // (after the hold the base set's rest is of the background)
    let counted = move || match (drawn, HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed)) {
        (false, _) => WAITING.load(Ordering::Relaxed),
        (true, true) => waited_for(),
        (true, false) => FIRST_WAITING.load(Ordering::Relaxed),
    };
    let spawned = std::thread::Builder::new().name("larp-pipelines-progress".into()).spawn(move || {
        larp_core::stack::commit();
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = done.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<Shown> = None;
        // The driver's time expected of the batch, as made when it began, and when it did.
        let mut work_from = HELD_MS[2].load(Ordering::Relaxed);
        let mut batch_since = Instant::now();
        // After a `drawn` hold: when it ended, and all that was finished then.
        let mut background: Option<(Instant, u64)> = None;
        let mut idle_since: Option<Instant> = None;
        // The title's creations so far, and since when there were no more ([`hold_over`]).
        let mut creations = (0, Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let playing = in_play() && !AT_PHASES.load(Ordering::Relaxed);
            super::notice::look(playing, WAITING.load(Ordering::Relaxed));
            if drawn && PHASES_DONE.load(Ordering::Relaxed) {
                let menu = WAITING.load(Ordering::Relaxed) != 0 && crate::pager::in_menu();
                if IN_MENU.swap(menu, Ordering::Relaxed) != menu {
                    look_again();
                }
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
            if HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed) {
                idle_since = None;
            } else if background.is_some_and(|(since, _)| since.elapsed() >= LET_GO_BESIDE) {
                super::kept::idle();
            } else if WAITING.load(Ordering::Relaxed) != 0 {
                idle_since = None;
            } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= HOLD_EMPTY {
                super::kept::idle();
            }
            let created = CREATED.iter().map(|n| n.load(Ordering::Relaxed)).sum::<u64>();
            if creations.0 != created {
                creations = (created, Instant::now());
            }
            // (before the count: all the list had is in it then)
            let listed_queued = LISTED_QUEUED.load(Ordering::Relaxed);
            let waiting = counted();
            let made = done.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                if !listed_queued {
                    empty_since = None;
                }
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold
                    && listed_queued
                    && hold_over(LISTED.load(Ordering::Relaxed), since.elapsed(), creations.1.elapsed())
                {
                    MENU_HELD_MS.store(held_ms(), Ordering::Relaxed);
                    HOLD.store(false, Ordering::Relaxed);
                    if drawn {
                        {
                            // Under the queue's lock, then every worker
                            // looks at its role again ([`next`]).
                            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            DRAWN_RELEASED.store(true, Ordering::Relaxed);
                            AVAILABLE.notify_all();
                            PARKED.notify_all();
                        }
                        background = Some((Instant::now(), FINISHED.load(Ordering::Relaxed)));
                        tracing::info!(
                            made,
                            held_ms = held_ms(),
                            made_in_the_background = WAITING.load(Ordering::Relaxed),
                            background_workers = background_workers(),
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
                let [more, of_more] = [0, 1].map(|i| MORE_MS[i].load(Ordering::Relaxed));
                if more != 0 {
                    let now = Shown {
                        count: None,
                        filled: share(of_more.saturating_sub(more), of_more),
                        left: minutes(Duration::from_millis(more)),
                        compiles: true,
                    };
                    if shown.as_ref() != Some(&now) {
                        crate::overlay::show_at_top(progress_panel(&now));
                        shown = Some(now);
                    }
                    continue;
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = done.load(Ordering::Relaxed);
                    work_from = HELD_MS[2].load(Ordering::Relaxed);
                    batch_since = Instant::now();
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if playing && shown.take().is_some() {
                crate::overlay::hide_top();
            }
            if playing || !hold && of < SHOWN_FROM {
                continue;
            }
            let mut now = Shown { count: Some((made, of)), filled: share(made, of), left: None, compiles: false };
            if drawn {
                let [first, base, all, seldom] = [0, 1, 2, 3].map(|i| HELD_MS[i].load(Ordering::Relaxed));
                let work = all.saturating_sub(work_from);
                let held = Duration::from_millis(held_so_far());
                let [base, seldom] = if base_counts(held.as_millis() as u64) { [base, seldom] } else { [0; 2] };
                now.filled = share(work, work + first + base + seldom);
                let elapsed = batch_since.elapsed();
                if elapsed >= ESTIMATE_AFTER && waiting != 0 {
                    let time = |left| time_left(work, left, elapsed, WORKERS.load(Ordering::Relaxed));
                    let must = time(first + base).min(time(first).max(BASE_UNTIL.saturating_sub(held)));
                    let left = time(first + base + seldom).min(must.max(SELDOM_UNTIL.saturating_sub(held)));
                    now.left = minutes(left);
                    now.compiles = elapsed + left >= COMPILED_FROM;
                }
            }
            if shown.as_ref() != Some(&now) {
                crate::overlay::show_at_top(progress_panel(&now));
                shown = Some(now);
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        HOLD.store(false, Ordering::Relaxed);
        look_again();
    }
}

/// The remaining time is not said before this: the first ones say how fast this PC is.
const ESTIMATE_AFTER: Duration = Duration::from_secs(3);

/// What [`progress`] shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shown {
    /// Made, and of how many.
    count: Option<(u64, u64)>,
    /// Of [`u16::MAX`].
    filled: u16,
    /// Whole minutes left, 1 for less than one.
    left: Option<u64>,
    /// This start compiles: it says that the next one does not.
    compiles: bool,
}

fn share(part: u64, of: u64) -> u16 {
    if of == 0 { u16::MAX } else { (u128::from(part) * u128::from(u16::MAX) / u128::from(of)).min(u16::MAX.into()) as u16 }
}

fn minutes(left: Duration) -> Option<u64> {
    Some(left.as_secs().div_ceil(60).max(1))
}

/// The time left for pipelines expected to take `left` ms, by how fast those of `made` ms were
/// made in `elapsed`; at first by what so many `workers` do on a common PC, each about 0.45 of a
/// processor to itself.
fn time_left(made: u64, left: u64, elapsed: Duration, workers: u64) -> Duration {
    const TRUSTED: f64 = 5_000.0;
    let common = 0.45 * workers.max(1) as f64;
    let speed = (made as f64 + common * TRUSTED) / (elapsed.as_millis() as f64 + TRUSTED);
    Duration::from_millis((left as f64 / speed) as u64)
}

/// The progress panel: the count, a bar under it, the time left, and why it takes it.
fn progress_panel(shown: &Shown) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    use larp_core::i18n::{format, text};
    const COLUMNS: u16 = 68;
    let count = shown.count.map(|(made, of)| format!("{made} / {of}")).unwrap_or_default();
    let count_w = larp_core::i18n::display_width(&count) as u16;
    let line = |text: String| Row { band: Band::Plain, spans: vec![Span { column: 0, text: text.into(), tone: Tone::Dim }] };
    let mut rows = vec![
        Row {
            band: Band::Plain,
            spans: vec![
                Span { column: 0, text: text("overlay.compiling_pipelines").into(), tone: Tone::Text },
                Span { column: COLUMNS.saturating_sub(count_w), text: count, tone: Tone::Value },
            ],
        },
        Row { band: Band::Meter { parts: vec![(shown.filled, [120, 170, 255])], mark: None, thick: 4 }, spans: Vec::new() },
    ];
    match shown.left {
        None => rows.push(line(text("overlay.pipelines_continue").into())),
        Some(1) => rows.push(line(text("overlay.pipelines_left_short").into())),
        Some(n) => rows.push(line(format("overlay.pipelines_left", &[&n]))),
    }
    if shown.compiles {
        rows.push(line(text("overlay.pipelines_first_start").into()));
    }
    Panel { columns: COLUMNS, rows }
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
            make_here_named(p);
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
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// Where a pipeline nothing asks for yet is queued ([`Queue`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lane {
    /// The title is held for it ([`Pending::first_lane`]): the milliseconds it is expected to take.
    First(u32),
    /// So too for the base set, by this place ([`Pending::base_place`]); the
    /// milliseconds as there.
    Base(u32, u32),
    /// Of the rest, ahead of it, by this place ([`Pending::next_place`]).
    Next(u32),
    Rest,
}

/// The workers' queue: what a draw or dispatch asks for, then the first
/// lane (a `drawn` hold's, [`hold_drawn`]; empty with an `all` hold), the
/// longest first, then the base set, of the first lane's kind while the title is held and of the
/// rest after it, then the rest: what play is likely to ask for ([`Lane::Next`]),
/// by its place, then those with a mesh, pixel or compute program no other brought before, and
/// all else, each in the order queued. The driver's time is in the programs: the first pipeline
/// with a pixel program took it 350 ms, each later one 1 (medians of a first start), and of the
/// 98,852 pipelines the title creates 17,900 bring all of them.
///
/// The longest first because the title waits for the last to end: a compile
/// of a minute begun when most else is made holds it for all of that.
struct Queue {
    /// By the milliseconds expected (`super::took`), then in the order queued.
    first: BTreeMap<(Reverse<u32>, u64), Arc<Pending>>,
    /// By their place ([`Lane::Base`]), then in the order queued.
    base: BTreeMap<(u32, u64), Arc<Pending>>,
    /// Entries `first`, `base` and `next` have had.
    ordered: u64,
    /// By their place ([`Lane::Next`]), then in the order queued.
    next: BTreeMap<(u32, u64), Arc<Pending>>,
    /// Of the rest, those with a program not among `programs` when they were queued.
    fresh: VecDeque<Arc<Pending>>,
    /// The hashes of the programs queued so far, in any lane, and those the title is held for.
    programs: Option<HashSet<String>>,
    held: Option<HashSet<String>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

/// Whether `p` has a program the driver works long on that none of `programs` is; it is
/// counted from now on. (Not a quad mask variant, whose pixel program is another form.)
fn brings_a_program(programs: &mut Option<HashSet<String>>, p: &Pending) -> bool {
    if p.base.is_some() {
        return false;
    }
    let programs = programs.get_or_insert_default();
    let mut new = false;
    for s in p.shaders.iter().filter(|s| matches!(s.stage, "mesh" | "pixel" | "compute")) {
        if !programs.contains(&s.hash) {
            programs.insert(s.hash.clone());
            new = true;
        }
    }
    new
}

/// The first entry `lane` gives that still stands at `state`, taken off it.
fn take_at(mut lane: impl FnMut() -> Option<Arc<Pending>>, state: u8) -> Option<Arc<Pending>> {
    std::iter::from_fn(&mut lane).find(|p| p.queue_state.load(Ordering::Relaxed) == state)
}

impl Queue {
    const fn new() -> Self {
        Self {
            first: BTreeMap::new(),
            base: BTreeMap::new(),
            ordered: 0,
            next: BTreeMap::new(),
            fresh: VecDeque::new(),
            programs: None,
            held: None,
            queued: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues a pipeline in `lane` (the first counts it, [`Pending::first`]), or
    /// puts a queued one among those asked for. Returns whether it is new to the
    /// queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8, lane: Lane) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
            return Some(prev == NOT_QUEUED);
        }
        self.ordered += 1;
        let fresh = brings_a_program(&mut self.programs, p);
        let new = !matches!(lane, Lane::First(_) | Lane::Base(..)) || brings_a_program(&mut self.held, p);
        match lane {
            Lane::First(ms) => {
                p.first.store(true, Ordering::Relaxed);
                p.first_ms.store(ms.max(LEAST_MS), Ordering::Relaxed);
                self.first.insert((Reverse(ms), self.ordered), p.clone());
            }
            Lane::Base(place, ms) => {
                // The driver has its programs by then, or works at them.
                let repeat = !new && p.base.is_none() && place >= Part::SIZE && !p.late;
                let (place, ms) = if repeat { (Part::repeat(place), 0) } else { (place, ms) };
                p.of_base.store(1 + u8::from(Part::is_seldom(place)), Ordering::Relaxed);
                p.first_ms.store(ms.max(LEAST_MS), Ordering::Relaxed);
                self.base.insert((place, self.ordered), p.clone());
            }
            Lane::Next(place) => {
                self.next.insert((place, self.ordered), p.clone());
            }
            Lane::Rest if fresh => self.fresh.push_back(p.clone()),
            Lane::Rest => self.queued.push_back(p.clone()),
        }
        Some(prev == NOT_QUEUED)
    }

    /// The next to make, and whether it is of the rest (not asked for, not
    /// of the first lane, nor of the base set while the title is `held` for it); of the rest only
    /// if `rest`.
    fn pop(&mut self, rest: bool, held: bool) -> Option<(Arc<Pending>, bool)> {
        // A requested entry can have been claimed by a title thread ([`claim`]);
        // a queued one can have been asked for since, and claimed.
        let asked = take_at(|| self.requested.pop_front(), REQUESTED);
        let (p, of_rest) = match asked.or_else(|| take_at(|| self.first.pop_first().map(|(_, p)| p), QUEUED)) {
            Some(p) => (p, false),
            None if held && let Some(p) = take_at(|| self.base.pop_first().map(|(_, p)| p), QUEUED) => (p, false),
            None if rest => {
                let next = take_at(|| self.base.pop_first().map(|(_, p)| p), QUEUED);
                let next = next.or_else(|| take_at(|| self.next.pop_first().map(|(_, p)| p), QUEUED));
                let fresh = next.or_else(|| take_at(|| self.fresh.pop_front(), QUEUED));
                (fresh.or_else(|| take_at(|| self.queued.pop_front(), QUEUED))?, true)
            }
            None => return None,
        };
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some((p, of_rest))
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();
/// Where workers stand by that may make nothing now ([`Role::Parked`], [`has_room`]).
static PARKED: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let lane = if priority == QUEUED { p.lane() } else { Lane::Rest };
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority, lane) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            let ms = p.first_ms.load(Ordering::Relaxed).into();
            let of_base = p.of_base.load(Ordering::Relaxed);
            if of_base != 0 || p.first.load(Ordering::Relaxed) {
                let (left, waiting) = held_counts(of_base);
                left.fetch_add(ms, Ordering::Relaxed);
                waiting.fetch_add(1, Ordering::Relaxed);
            }
        }
        // After a `drawn` hold not every worker makes everything ([`role`]):
        // one woken that may not take this would leave it waiting.
        if DRAWN_RELEASED.load(Ordering::Relaxed) {
            AVAILABLE.notify_all();
        } else {
            AVAILABLE.notify_one();
        }
    }
}

/// Workers making one of the rest now.
static REST_MAKING: AtomicUsize = AtomicUsize::new(0);

/// Whether a `drawn` hold ([`hold_drawn`]) stands: at the title's menu, or where its render
/// phases are built ([`wait_until_all_made`]).
fn holding_for_first() -> bool {
    let menu = HOLD.load(Ordering::Relaxed) && !DRAWN_RELEASED.load(Ordering::Relaxed);
    (menu || AT_PHASES.load(Ordering::Relaxed)) && hold_drawn()
}

/// Whether a worker that found nothing the title is held for may take one of the rest (asked
/// under the queue's lock): during a `drawn` hold as many as [`rest_workers`] says. (At a start
/// with every cache warm those held for take milliseconds, and the rest goes on as fast beside
/// them.)
fn rest_now() -> bool {
    !holding_for_first()
        || REST_MAKING.load(Ordering::Relaxed)
            < rest_workers(waited_for(), crate::threadpol::usable_processors())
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
    PARKED.notify_all();
}

/// The next pipeline worker `index` of `workers` makes ([`role`]), and
/// whether it is of the rest.
fn next(index: usize, workers: usize) -> (Arc<Pending>, bool) {
    /// The PC's free memory changes without a word.
    const LOOK_AGAIN: Duration = Duration::from_secs(1);
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let role = role(index, workers, background_workers(), stage());
        if role == Role::Parked || !has_room(index) {
            // (one woken for a pipeline leaves it to another)
            AVAILABLE.notify_one();
            queue = PARKED.wait_timeout(queue, LOOK_AGAIN).unwrap_or_else(|e| e.into_inner()).0;
            continue;
        }
        if let Some(job) = queue.pop(role == Role::Any && rest_now(), holding_for_first() && base_counts(held_so_far())) {
            REST_MAKING.fetch_add(usize::from(job.1), Ordering::Relaxed);
            return job;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: all logical processors but one, 2 to 24;
/// on a PC of little memory some of them only while there is room
/// ([`has_room`]). In play most of them stand by ([`role`]). A worker is busy for the whole of a compile (the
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
    static STARTED: OnceLock<usize> = OnceLock::new();
    *STARTED.get_or_init(count_workers)
}

fn count_workers() -> usize {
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
        None => {
            let _ = WITHOUT_ASKING.set(workers_for_ram(installed_ram()));
            logical.saturating_sub(1).clamp(2, 24)
        }
    };
    let without_asking = WITHOUT_ASKING.get_or_init(|| usize::MAX);
    tracing::info!(workers, whatever_the_memory = workers.min(*without_asking), "host pipeline workers: started");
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

/// The workers that make pipelines whatever the free memory is ([`workers_for_ram`]); all with a
/// number asked for.
static WITHOUT_ASKING: OnceLock<usize> = OnceLock::new();

/// Whether worker `index` may make one now, as the PC's free memory and commit are.
fn has_room(index: usize) -> bool {
    let sure = WITHOUT_ASKING.get().copied().unwrap_or(usize::MAX);
    index < sure || crate::commitmem::free().is_none_or(|[physical, commit]| room_for(index - sure + 1, physical, commit))
}

/// Whether the `nth` worker past [`workers_for_ram`]'s has room with so much physical memory and
/// commit left, in bytes: 0.25 GB for each of them, past what the system and the title's load
/// need. (The process peaks at 3.4 GB in the hold with 4 workers and with 9, at 5.2 with 12.)
fn room_for(nth: usize, physical: u64, commit: u64) -> bool {
    const GIB: u64 = 1 << 30;
    let more = nth as u64 * (GIB / 4);
    physical >= 3 * GIB + more && commit >= 4 * GIB + more
}

/// The most workers a PC of `ram` bytes runs without a look at what is free ([`has_room`]): each
/// driver compile can hold hundreds of MB, and on a PC of 16 GB nine or more at
/// once at the first start (8 measured at 9.9 GB private then) paged hard or ran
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

    #[test]
    fn more_only_while_memory_and_commit_are_free() {
        use super::room_for;
        const GIB: u64 = 1 << 30;
        // 16 GB with the system and the layer's 3.4 in use: all of 8 to 12 processors.
        assert!((1..=7).all(|nth| room_for(nth, 8 * GIB, 12 * GIB)));
        // The world is loading, or another program holds the memory: none.
        assert!(!room_for(1, 3 * GIB, 12 * GIB) && !room_for(1, 8 * GIB, 4 * GIB));
        assert_eq!((1..=7).filter(|&nth| room_for(nth, 4 * GIB, 12 * GIB)).count(), 4);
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
                    larp_core::stack::commit();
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
                    // Lower still for the rest after a `drawn` hold, beside
                    // the title's world ([`hold_drawn`]); `None` once a title
                    // thread raised it ([`WORKER_RAISED`]).
                    let mut lowest = Some(false);
                    loop {
                        let asked = Instant::now();
                        let (p, of_rest) = next(i, workers);
                        // (nor from the last ones the title is held for)
                        let low = of_rest
                            && (stage() != Stage::Held
                                || (holding_for_first() && waited_for() != 0));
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
                        REST_MAKING.fetch_sub(usize::from(of_rest), Ordering::Relaxed);
                        BUSY.fetch_sub(1, Ordering::Relaxed);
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
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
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
        && shaders.iter().any(|s| s.stage == "compute" && s.name().is_some_and(|n| n.contains(NAME)))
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
            s.stage == "compute" && s.name().is_some_and(|n| RAYS.iter().any(|p| n.starts_with(p)))
        })
}

/// The screen probes' ray programs when our pass writes what the probes' filters wrote
/// (`crate::screenprobes`; `LARP_SCREEN_PROBES=title` keeps them).
fn screen_probe_rays_left_out(shaders: &[Arc<Shader>]) -> bool {
    crate::screenprobes::fast()
        && shaders.iter().any(|s| {
            s.stage == "compute"
                && s.name().is_some_and(|n| crate::screenprobes::LEFT_OUT.iter().any(|p| n.starts_with(p)))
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
        && shaders.iter().any(|s| s.stage == "mesh" && s.name().is_some_and(|n| n.contains(SKINNED)))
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
    static KEEP: OnceLock<bool> = OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("LARP_RT_RESOLVES").is_ok_and(|v| v.trim() == "1"))
        && !larp_shader::emit::host_ray_queries()
        && shaders.iter().any(|s| s.stage == "compute" && s.name().is_some_and(|n| n.starts_with(RT_RESOLVE)))
}

/// The hit shading of ray-traced reflections, a program for each material.
const RT_RESOLVE: &str = "CS_RaytracingResolve_";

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
            s.stage == "compute" && s.name().is_some_and(|n| SSR.iter().any(|p| n.starts_with(p)))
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
        && shaders.iter().any(|s| s.name().is_some_and(|n| n.starts_with(PROXY)))
}

fn named_left_out(shaders: &[Arc<Shader>]) -> bool {
    let parts = leave_out_named();
    !parts.is_empty()
        && shaders.iter().any(|s| {
            s.stage == "mesh" && s.name().is_some_and(|n| parts.iter().any(|p| n.contains(p.as_str())))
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
    say_left_out();
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in LARP_LEAVE_OUT");
    }
    if let Some(s) = shaders.iter().find(|s| amd_leave_out().iter().any(|h| s.hash.eq_ignore_ascii_case(h))) {
        return Some(amd_leave_out_why(&s.hash.to_ascii_lowercase()));
    }
    if named_left_out(shaders) {
        return Some("its mesh program's name holds a part LARP_LEAVE_OUT_NAMED names");
    }
    if amd_glass_left_out(shaders) {
        return Some("AMD amdxc64 breakable-glass prepass crash workaround (LARP_AMD_GLASS_PREPASS=1 keeps it)");
    }
    if mirror_prepass_left_out(shaders) {
        return Some("mirror stencil prepass on a host without mesh shaders: its records' page fault (LARP_MIRROR_PREPASS=1 keeps it)");
    }
    if probe_rays_left_out(shaders) {
        return Some("screen probe rays on a card without ray tracing: they all miss (LARP_SCREEN_PROBE_RAYS=1 keeps them)");
    }
    if screen_probe_rays_left_out(shaders) {
        return Some("screen probe rays on a card without ray tracing: our pass writes their filters' outputs (LARP_SCREEN_PROBES=title keeps them)");
    }
    if fog_local_lights_left_out(shaders) {
        return Some("the fog's local lights: 4.3 ms a frame for lamp glow in the fog (LARP_FOG_LOCAL_LIGHTS=1 keeps it)");
    }
    if decal_cut_left_out(shaders) {
        return Some("decal cut on a host without mesh shaders: its page fault (LARP_DECAL_CUT=1 keeps it)");
    }
    if learned_records_left_out(shaders) {
        return Some(
            "its mesh program run as records removed the device in an earlier run on this PC \
             (records-leave-out-learned.txt; LARP_RECORDS_LEARNED=0 keeps it)",
        );
    }
    if rt_resolve_left_out(shaders) {
        return Some(
            "a ray-traced reflection's hit shading on a host without ray tracing: there are no hits, it shaded the \
             stale hits of other scenes into reflections (LARP_RT_RESOLVES=1 keeps it)",
        );
    }
    if shadow_rays_left_out(shaders) {
        return Some(
            "the local lights' shadow rays on a host without ray tracing: every ray misses, and a miss \
             overwrote the shadow map's result as lit (LARP_SHADOW_RAYS=1 keeps it)",
        );
    }
    if ssr_left_out(shaders) {
        return Some(
            "screen-space reflections of opaque surfaces on a host without ray tracing: their raw hits made white \
             specks on floors indoors (LARP_SSR=1 keeps them)",
        );
    }
    if fog_volumes_left_out(shaders) {
        return Some(
            "the fog volumes' proxies on a host without ray tracing: the haze in houses lit up as if no wall held \r
             the sun back and a window in view turned the room white (LARP_FOG_VOLUMES=1 keeps them)",
        );
    }
    if skinned_left_out(shaders) {
        return Some(
            "skinned mesh program on a host without mesh shaders: its records' draw hung the GPU \
             (LARP_SKINNED_RECORDS=1 keeps it)",
        );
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
                name: OnceLock::new(),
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
        // The ordinary pipeline stands in for a variant by the same rule, and never for itself.
        assert!(Pending::quad_of(&car).may_stand_in() && !car.may_stand_in());
        for targets in [&[][..], &[3], &[26], &[29, 28, 34]] {
            let p = of("pixel", "0", b"", Some(GraphicsState::to_targets(targets)));
            assert!(!Pending::quad_of(&p).may_stand_in(), "{targets:?}");
        }
    }

    /// A variant is not asked for by a draw while the ordinary pipeline is missing too: that one
    /// is waited for first, by the draw's own look at it.
    #[test]
    fn a_first_ask_is_told_once() {
        let p = pending("compute", "asked once");
        assert!(first_ask(&p, 7) && !first_ask(&p, 8));
        assert_eq!(p.asked.load(Ordering::Relaxed), 7);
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

    /// Ten seconds after the first wait at the latest, whether or not another follows; then from
    /// nothing again.
    #[test]
    fn waits_in_play_are_said_on_time_and_by_kind() {
        let mut n = InPlay::default();
        let began = Instant::now();
        assert!(n.due(began).is_none());
        n.add(700_000, true, true, true);
        n.add(2_000, false, false, false);
        n.add(300_000, false, false, true);
        assert!(n.due(began + Duration::from_secs(9)).is_none());
        let said = n.due(began + Duration::from_secs(10)).unwrap();
        assert_eq!((said.waits, said.here, said.of_4_ms, said.total, said.longest), (3, 1, 2, 1_002_000, 700_000));
        assert_eq!((said.variants, said.compiled), ([1, 700_000], [2, 1_000_000]));
        assert!(n.waits == 0 && n.since.is_none());
    }

    #[test]
    fn a_wait_says_how_its_pipeline_was_made() {
        use super::super::lost::How;
        let m = Making::default();
        assert!(m.how() == "not made" && !m.compiled());
        for (how, text, compiled) in [
            (How::Blob, "from its file", false),
            (How::Refused, "compiled, its file refused", true),
            (How::New, "compiled, no file", true),
        ] {
            m.how.store(how as u8 + 1, Ordering::Relaxed);
            assert_eq!((m.how(), m.compiled()), (text, compiled));
        }
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn a_wait_of_a_second_is_named_however_many_were_before_it() {
        assert!(names_wait(1, LONG_WAIT) && names_wait(200, LONG_WAIT));
        assert!(!names_wait(201, NAMED_WAIT - Duration::from_millis(1)));
        assert!(names_wait(201, NAMED_WAIT) && names_wait(1_000_003, Duration::from_secs(16)));
    }

    /// A panic out of a pipeline's making answers it and wakes who waits for
    /// it, and the same thread makes the next one.
    #[test]
    fn a_panic_while_making_wakes_the_waiter_and_the_worker_goes_on() {
        let p = pending("compute", "panics while made");
        let (ready, waiting) = std::sync::mpsc::channel();
        let waiter = {
            let p = p.clone();
            std::thread::spawn(move || {
                let (lock, done) = &DONE;
                let held = lock.lock().unwrap_or_else(|e| e.into_inner());
                ready.send(()).unwrap();
                let (_held, late) = done
                    .wait_timeout_while(held, Duration::from_secs(30), |_| p.made.get().is_none())
                    .unwrap_or_else(|e| e.into_inner());
                !late.timed_out()
            })
        };
        waiting.recv().unwrap();
        let worker = {
            let p = p.clone();
            std::thread::spawn(move || {
                p.guarded(|| panic!("a translator bug"));
                let mut next = false;
                p.guarded(|| next = true);
                next
            })
        };
        assert!(worker.join().expect("the worker survives"));
        assert!(waiter.join().unwrap(), "the waiter was not told");
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn a_translator_panic_is_a_translation_error() {
        let failed = super::super::panic_as_error::<()>(|| panic!("index {} out of range", 7));
        assert_eq!(failed, Err("the translator panicked: index 7 out of range".to_owned()));
        assert_eq!(super::super::panic_as_error(|| Ok(3)), Ok(3));
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: super::super::kept::Container::new(&[]),
            name: OnceLock::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue, rest: bool) -> Vec<(String, bool)> {
        std::iter::from_fn(|| queue.pop(rest, false)).map(|(p, of_rest)| (p.shaders[0].hash.clone(), of_rest)).collect()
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
                name: OnceLock::new(),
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
    fn the_hold_ends_sooner_only_with_a_list_and_a_title_done_creating() {
        let ms = Duration::from_millis;
        // A first start: the queue may run empty between the title's batches.
        assert!(!hold_over(0, ms(2_999), ms(2_999)));
        assert!(hold_over(0, HOLD_EMPTY, ms(0)));
        // With a list: both have to stand still.
        assert!(hold_over(88_501, HOLD_LISTED, HOLD_LISTED));
        assert!(!hold_over(88_501, HOLD_LISTED, ms(499)));
        assert!(!hold_over(88_501, ms(499), ms(10_000)));
        // Never longer than without one.
        assert!(hold_over(88_501, HOLD_EMPTY, ms(0)));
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
        assert_eq!([4, 8, 12, 16, 24, 32].map(|n| parse_background_workers(None, n)), [2, 2, 2, 2, 4, 4]);
        assert_eq!(parse_background_workers(Some("x"), 12), 2);
        assert_eq!(parse_background_workers(Some(" 4 "), 12), 4);
        assert_eq!(parse_background_workers(Some("0"), 12), 1);
        assert_eq!(parse_background_workers(Some("99"), 12), 32);
    }

    #[test]
    fn workers_take_their_roles_only_after_a_drawn_hold() {
        // During any hold, and with an `all` hold, every worker makes anything.
        for i in 0..12 {
            assert_eq!(role(i, 12, 2, Stage::Held), Role::Any);
        }
        // After a `drawn` hold, in play: one for what the title waits for, two for
        // the rest as well, three more for what it asks for, the others stand by.
        use Role::{Any, Foreground, Parked};
        let play = [Foreground, Any, Any, Foreground, Foreground, Foreground, Parked, Parked, Parked, Parked, Parked, Parked];
        assert_eq!(std::array::from_fn(|i| role(i, 12, 2, Stage::Play)), play);
        // Before the world, in menus and loads: all but the one kept free.
        assert_eq!((0..12).filter(|&i| role(i, 12, 2, Stage::Waits) == Any).count(), 11);
        assert_eq!(role(0, 12, 2, Stage::Waits), Foreground);
        // A single worker makes anything; more asked than there are, all stay.
        assert_eq!(role(0, 1, 2, Stage::Play), Any);
        assert_eq!(role(1, 2, 5, Stage::Play), Any);
    }

    #[test]
    fn queue_makes_asked_then_first_lane_then_the_rest() {
        let mut queue = Queue::new();
        let [r1, f1, r2, f2] =
            [pending("vertex", "r1"), pending("compute", "f1"), pending("vertex", "r2"), pending("vertex", "f2")];
        assert_eq!(queue.push(&r1, QUEUED, Lane::Rest), Some(true));
        assert_eq!(queue.push(&f1, QUEUED, Lane::First(0)), Some(true));
        assert_eq!(queue.push(&r2, QUEUED, Lane::Rest), Some(true));
        assert_eq!(queue.push(&f2, QUEUED, Lane::First(0)), Some(true));
        assert!(f1.first.load(Ordering::Relaxed) && f2.first.load(Ordering::Relaxed));
        assert!(!r1.first.load(Ordering::Relaxed) && !r2.first.load(Ordering::Relaxed));
        // Queued again changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&r1, QUEUED, Lane::Rest), None);
        assert_eq!(queue.push(&r2, REQUESTED, Lane::Rest), Some(false));
        // A worker for the foreground takes no part of the rest.
        assert_eq!(drained(&mut queue, false), named(&[("r2", false), ("f1", false), ("f2", false)]));
        assert_eq!(drained(&mut queue, true), named(&[("r1", true)]));
        assert_eq!(r1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    /// Of the rest: by place, then as queued, all before those with none; never taken by a worker
    /// for the foreground, and not among what the title is held for.
    #[test]
    fn what_play_is_likely_to_ask_for_goes_ahead_of_the_rest() {
        let mut queue = Queue::new();
        let list = [("r1", Lane::Rest), ("n5", Lane::Next(5)), ("n1", Lane::Next(1)), ("f", Lane::First(0)), ("n1b", Lane::Next(1)), ("r2", Lane::Rest)];
        let held: Vec<_> = list
            .iter()
            .map(|&(name, lane)| {
                let p = pending("vertex", name);
                assert_eq!(queue.push(&p, QUEUED, lane), Some(true));
                p
            })
            .collect();
        assert_eq!(held.iter().filter(|p| p.first.load(Ordering::Relaxed)).count(), 1);
        assert_eq!(drained(&mut queue, false), named(&[("f", false)]));
        assert_eq!(drained(&mut queue, true), named(&[("n1", true), ("n1b", true), ("n5", true), ("r1", true), ("r2", true)]));
    }

    /// The first pipeline with a program goes ahead of the others with it, whatever lane it was
    /// first queued in; its variants and those of vertex programs alone stay with the others.
    #[test]
    fn of_the_rest_those_with_a_new_program_go_first() {
        let shader = |stage: &'static str, name: &str| {
            Arc::new(Shader {
                stage,
                hash: name.to_owned(),
                container: super::super::kept::Container::new(&[]),
                name: OnceLock::new(),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
            })
        };
        let of = |v: &str, p: &str| Arc::new(Pending::new(vec![shader("vertex", v), shader("pixel", p)], None));
        let mut queue = Queue::new();
        let list = [("a", "p1", Lane::First(9)), ("b", "p1", Lane::Rest), ("c", "p2", Lane::Rest), ("d", "p2", Lane::Rest), ("e", "p3", Lane::Rest)];
        let held: Vec<_> = list
            .iter()
            .map(|&(v, p, lane)| {
                let pending = of(v, p);
                queue.push(&pending, QUEUED, lane);
                pending
            })
            .collect();
        let variant = Arc::new(Pending::quad_of(&of("f", "p4")));
        queue.push(&variant, QUEUED, Lane::Rest);
        let order: Vec<String> = drained(&mut queue, true).into_iter().map(|(name, _)| name).collect();
        assert_eq!(order, ["a", "c", "e", "b", "d", "f"]);
        drop(held);
    }

    /// The base set comes after the first lane, by its place; while the title is held for it a
    /// worker takes it as that, after the hold only one that makes the rest.
    #[test]
    fn the_base_set_is_held_for_and_then_of_the_rest() {
        let fill = || {
            let mut queue = Queue::new();
            let list = [("n", Lane::Next(0)), ("b2", Lane::Base(2, 0)), ("r", Lane::Rest), ("b1", Lane::Base(1, 900)), ("f", Lane::First(0))];
            let held = list.map(|(name, lane)| {
                let p = pending("vertex", name);
                queue.push(&p, QUEUED, lane);
                p
            });
            assert_eq!(held.iter().filter(|p| p.of_base.load(Ordering::Relaxed) == 1).count(), 2);
            assert_eq!(held[3].first_ms.load(Ordering::Relaxed), 900);
            queue
        };
        let mut queue = fill();
        let of: Vec<_> = std::iter::from_fn(|| queue.pop(false, true)).map(|(p, rest)| (p.shaders[0].hash.clone(), rest)).collect();
        assert_eq!(of, named(&[("f", false), ("b1", false), ("b2", false)]));
        assert_eq!(drained(&mut queue, true), named(&[("n", true), ("r", true)]));
        let mut queue = fill();
        assert_eq!(drained(&mut queue, false), named(&[("f", false)]));
        assert_eq!(drained(&mut queue, true), named(&[("b1", true), ("b2", true), ("n", true), ("r", true)]));
    }

    /// Names as the title has them.
    #[test]
    fn what_a_pipeline_is_for_goes_by_its_names() {
        let flat = |name| family_of(None, name);
        let mesh = |name| family_of(Some("MS_VS_Textured_draw_1_Wrapped"), name);
        assert_eq!(["FTexTG_1_Wrapped", "VText_1", "sga_blit_1"].map(flat), [Family::Interface; 3]);
        assert_eq!(["PS_BinkNoAlpha_1", "PS_PostFXFootage_1"].map(flat), [Family::Video; 2]);
        assert_eq!(["PS_Bloom_1", "VS_Fog_1", "FS_x", ""].map(flat), [Family::Picture; 4]);
        assert_eq!(mesh("PS_DeferredPedTextured_1"), Family::People);
        assert_eq!(mesh("PS_LinearDepth_1"), Family::Passes);
        assert_eq!([mesh("PS_DeferredTextured_1"), mesh("")], [Family::World; 2]);
        assert_eq!(family_of(Some("MS_VS_CascadeShadows_draw_1"), ""), Family::Passes);
        assert_eq!(family_of(Some("MS_VS_TransformSkin_1"), "PS_DeferredTextured_1"), Family::World);
    }

    /// The shipped set, then the parts in their order, in each the longest first and last those
    /// whose programs another brings.
    #[test]
    fn the_base_set_goes_by_part_and_then_the_longest_first() {
        let order = [
            5,
            Part::Scenes.place(900),
            Part::Scenes.place(0),
            Part::repeat(Part::Scenes.place(900)),
            Part::Heavy.place(u32::MAX),
            Part::Heavy.place(500),
            Part::Fades.place(9),
            Part::Seldom.place(9),
            Part::repeat(Part::Seldom.place(9)),
        ];
        assert!(order.is_sorted_by(|a, b| a < b), "{order:?}");
        assert_eq!(Part::repeat(5), 5);
        assert_eq!(order.map(Part::is_seldom).iter().filter(|s| **s).count(), 2);
        let mut queue = Queue::new();
        let place = Part::Scenes.place(700);
        let two = [("a", 0), ("a", 1)].map(|(name, _)| {
            let p = pending("compute", name);
            queue.push(&p, QUEUED, Lane::Base(place, 700));
            p
        });
        assert_eq!(two.map(|p| p.first_ms.load(Ordering::Relaxed)), [700, LEAST_MS]);
    }

    #[test]
    fn the_hold_waits_for_the_whole_set_and_ten_minutes_for_its_last_part() {
        let min = |m: u64| m * 60_000;
        assert!(base_waits(min(12), 1, 0) && base_waits(min(9), 0, 1));
        assert!(!base_waits(min(1), 0, 0) && !base_waits(min(10), 0, 1) && !base_waits(min(30), 1, 1));
    }

    #[test]
    fn a_fast_pc_is_held_longer_only_at_a_start_that_compiles() {
        let s = Duration::from_secs;
        assert_eq!(held_longer(60_000, s(45)), s(45));
        assert_eq!(held_longer(101_000, s(82)), s(0));
        assert_eq!(held_longer(4_000, s(1)), s(0), "with its caches");
    }

    /// By the first estimate, then by what was made; and the bar by the work, not by the number.
    #[test]
    fn the_time_left_goes_by_the_work_made() {
        let s = Duration::from_secs;
        let first = time_left(0, 480_000, s(3), 11).as_secs();
        assert!((97..=160).contains(&first), "{first}");
        // Half the work in 100 s: 100 s more, and "2 minutes" said.
        let half = time_left(300_000, 300_000, s(100), 6);
        assert!((95..=105).contains(&half.as_secs()), "{half:?}");
        assert_eq!((minutes(half), minutes(s(60)), minutes(s(3))), (Some(2), Some(1), Some(1)));
        // With its caches: all of it expected to be long, and gone in seconds.
        assert!(time_left(400_000, 800_000, s(4), 11) < s(30));
        assert_eq!((share(0, 0), share(1, 2), share(3, 3)), (u16::MAX, u16::MAX / 2, u16::MAX));
    }

    #[test]
    fn the_panel_says_the_time_left() {
        let texts = |shown: &Shown| -> Vec<String> {
            progress_panel(shown).rows.iter().flat_map(|r| r.spans.iter().map(|s| s.text.to_string())).collect()
        };
        let mut shown = Shown { count: Some((12, 340)), filled: 9, left: Some(4), compiles: true };
        let of = texts(&shown);
        assert!(of.iter().any(|t| t == "12 / 340") && of.iter().any(|t| t.contains('4') && !t.contains('/')), "{of:?}");
        assert!(!of.iter().any(|t| t.contains("overlay.")), "{of:?}");
        shown.left = None;
        shown.compiles = false;
        assert_eq!(progress_panel(&shown).rows.len(), 3);
    }

    /// The base of a shipped `q` key counts as drawn.
    #[test]
    fn a_pipeline_with_a_shipped_variant_counts_as_drawn() {
        let set = |keys: &[&str]| keys.iter().map(|k| (*k).to_owned()).collect::<HashSet<_>>();
        let shipped = super::super::shipped::Shipped { drawn: set(&["g"]), quads: set(&["q", "g"]), ..Default::default() };
        assert_eq!(with_shipped(set(&["own"]), &shipped), set(&["own", "g", "q"]));
    }

    #[test]
    fn the_first_lane_goes_by_the_time_expected_then_as_queued() {
        let mut queue = Queue::new();
        let list = [("a", 0), ("b", 900), ("c", 110_000), ("d", 900), ("e", 0)];
        for (name, ms) in list {
            assert_eq!(queue.push(&pending("compute", name), QUEUED, Lane::First(ms)), Some(true));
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
            queue.push(&p, QUEUED, Lane::First(ms));
        }
        for i in 0..rest {
            queue.push(&pending("vertex", &format!("rest {i}")), QUEUED, Lane::Rest);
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
    fn queue_without_a_first_lane_keeps_the_order_queued() {
        let mut queue = Queue::new();
        let [a, b, c] = [pending("vertex", "a"), pending("compute", "b"), pending("vertex", "c")];
        for p in [&a, &b, &c] {
            assert_eq!(queue.push(p, QUEUED, Lane::Rest), Some(true));
        }
        assert_eq!(queue.push(&c, REQUESTED, Lane::Rest), Some(false));
        // A title thread claimed `a` meanwhile: passed over.
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue, true), named(&[("c", false), ("b", true)]));
    }
}

#[cfg(test)]
mod kept_cap_tests {
    use super::{KEPT_4GB, KEPT_6GB, kept_cap, kept_of};
    use crate::cardmem::CardSize::{Gb4, Gb6, Gb8, Larger};
    use std::collections::HashSet;

    #[test]
    fn small_cards_keep_fewer_unless_asked() {
        assert_eq!([Gb4, Gb6, Gb8, Larger].map(|s| kept_cap(None, s)), [Some(KEPT_4GB), Some(KEPT_6GB), None, None]);
        for size in [Gb4, Gb6, Gb8, Larger] {
            assert_eq!(kept_cap(Some("0"), size), None);
            assert_eq!(kept_cap(Some(" 900 "), size), Some(900));
            assert_eq!(kept_cap(Some("many"), size), kept_cap(None, size));
        }
    }

    #[test]
    fn the_latest_of_this_pc_come_first_then_the_shipped() {
        let set = |keys: &[&str]| keys.iter().map(|&k| k.to_owned()).collect::<HashSet<String>>();
        let own = [("new", 9), ("shared", 9), ("old", 3)].map(|(k, n)| (k.to_owned(), n));
        let shipped = crate::pipeline::shipped::Shipped {
            drawn: set(&["shared", "slow", "quick", "unknown"]),
            quads: set(&["fades"]),
            ms: [("slow".to_owned(), 900), ("quick".to_owned(), 5)].into(),
            ..Default::default()
        };
        assert_eq!(kept_of(&own, &shipped, 2), set(&["new", "shared"]));
        assert_eq!(kept_of(&own, &shipped, 3), set(&["new", "shared", "old"]));
        assert_eq!(kept_of(&own, &shipped, 5), set(&["new", "shared", "old", "fades", "slow"]));
        assert_eq!(kept_of(&own, &shipped, 100).len(), 7);
        // A first start, with nothing of its own.
        assert_eq!(kept_of(&[], &shipped, 2), set(&["fades", "slow"]));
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
