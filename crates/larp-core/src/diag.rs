//! Release diagnostics counters and frame-time statistics (PR-1 bundle).
//!
//! Findings G2-01, G5-01, G3-05, G4-25, G6-01/02, D1-25: a release log
//! could not attribute dropped indirect executions, no-host-pipeline
//! draws, descriptor publishes, missing texture bytes, allocation
//! failures, the pipeline queue, or the tail of the frame-time
//! distribution. This module is the shared, behaviour-neutral sink for
//! those counts: relaxed atomic increments at sites that already take
//! the branch, aggregated and printed once per five-second window by
//! the GPU side (`diag5s ...`). No per-frame logging by default.
//!
//! Overhead budget (to be proven by A/B on hardware, not claimed here):
//! counters alone <= 0.05 ms/frame; the opt-in per-frame CSV
//! (`LARP_DIAG_CSV=<path>`, sampled by `LARP_DIAG_SAMPLE=<n>`) and the
//! flight recorder (`LARP_FLIGHT=<path>`) <= 0.15 ms/frame. Both are
//! off unless their variable names a file. The flight recorder keeps a
//! fixed ring of the last [`FLIGHT_RING`] title frames and dumps it
//! (600 before, 120 after) when a frame exceeds twice the median of
//! the previous 31 frames by at least 25 ms; dumps are rate-limited
//! and written off the presenting thread.
//!
//! Definitions, shared with `tools/comparar_fps.py`: percentiles are
//! nearest-rank (`rank = ceil(p/100 * n)`); the 1% / 0.1% low is the
//! inverted mean frame time of the slowest `ceil(n * 0.01)` /
//! `ceil(n * 0.001)` frames. The percentile form (`1000 / p99`) is a
//! different number and is reported separately, never pooled with it.
//! Title frames, generated/shown pictures and display flips are three
//! clocks and are never pooled: this module keeps title intervals
//! (supplied by the presenter) and generated-picture intervals apart,
//! and has no flip clock at all.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

macro_rules! counters {
    ($($name:ident = $label:literal),+ $(,)?) => {
        /// One release counter. Increment with [`add`]; read-and-reset
        /// only from the five-second summary ([`take`]).
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(usize)]
        pub enum C {
            $($name),+
        }
        impl C {
            pub const ALL: &'static [C] = &[$(C::$name),+];
            pub fn label(self) -> &'static str {
                match self { $(C::$name => $label),+ }
            }
        }
        const N: usize = C::ALL.len();
    };
}

counters! {
    // Dropped indirect executions, by reason (G2-01). `IndMasked` is
    // not a drop: the execution ran empty by the title's own mask and
    // is counted apart so the drop reasons sum to the dropped total.
    IndPolicy = "ind_policy_switch",
    IndBuilder = "ind_builder",
    IndMasked = "ind_masked_out",
    IndNoHost = "ind_no_host_pipeline",
    IndMismatch = "ind_kind_mismatch",
    IndArgsOutside = "ind_args_outside",
    IndCountOutside = "ind_count_outside",
    IndNoSignature = "ind_no_host_signature",
    IndNotBounded = "ind_not_bounded",
    IndMeshRecords = "ind_mesh_records",
    IndPrepareFailed = "ind_prepare_failed",
    IndLayoutNone = "ind_layout_none",
    IndBadShape = "ind_bad_signature_shape",
    IndArgsNotBuffer = "ind_args_not_buffer",
    IndCountNotBuffer = "ind_count_not_buffer",
    IndOther = "ind_other",
    // Intentional-policy split of the old ind_no_host_pipeline bucket:
    // one per left_out() arm (counters helper taxonomy A gate 8).
    IndPolicyRtResolve = "ind_policy_rt_resolve",
    IndPolicyProbeRays = "ind_policy_probe_rays",
    IndPolicyShadowRays = "ind_policy_shadow_rays",
    IndPolicySsr = "ind_policy_ssr",
    IndPolicyFogVolumes = "ind_policy_fog_volumes",
    IndPolicyFogLocal = "ind_policy_fog_local",
    IndPolicyGlass = "ind_policy_glass",
    IndPolicyMirror = "ind_policy_mirror",
    IndPolicyDecalCut = "ind_policy_decal_cut",
    IndPolicyLearned = "ind_policy_learned",
    IndPolicyAmdMesh = "ind_policy_amd_mesh",
    IndPolicySkinned = "ind_policy_skinned",
    IndPolicyNamed = "ind_policy_named",
    IndLostBeingMade = "ind_lost_being_made",
    IndLostUntranslated = "ind_lost_untranslated",
    IndLostHostRefused = "ind_lost_host_refused",
    IndLostNoPipeline = "ind_lost_no_pipeline_set",
    IndMeshX = "ind_mesh_x_dropped",
    IndDroppedMaxRecords = "ind_dropped_max_records",
    // Draws/dispatches dropped for want of a host pipeline, by reason.
    NoHostNoneSet = "nohost_none_set",
    NoHostPolicy = "nohost_policy_switch",
    NoHostBuilder = "nohost_builder",
    NoHostBeingMade = "nohost_being_made",
    NoHostRefused = "nohost_refused_uncached",
    NoHostOther = "nohost_other",
    NoHostPolicyRtResolve = "nohost_policy_rt_resolve",
    NoHostPolicyProbeRays = "nohost_policy_probe_rays",
    NoHostPolicyShadowRays = "nohost_policy_shadow_rays",
    NoHostPolicySsr = "nohost_policy_ssr",
    NoHostPolicyFogVolumes = "nohost_policy_fog_volumes",
    NoHostPolicyFogLocal = "nohost_policy_fog_local",
    NoHostPolicyGlass = "nohost_policy_glass",
    NoHostPolicyMirror = "nohost_policy_mirror",
    NoHostPolicyDecalCut = "nohost_policy_decal_cut",
    NoHostPolicyLearned = "nohost_policy_learned",
    NoHostPolicyAmdMesh = "nohost_policy_amd_mesh",
    NoHostPolicySkinned = "nohost_policy_skinned",
    NoHostPolicyNamed = "nohost_policy_named",
    NoHostUntranslated = "nohost_untranslated",
    NoHostHostRefused = "nohost_host_refused",
    BindFail = "bind_fail",
    PrepareFail = "prepare_fail",
    // Descriptor publishes, by reason (G5-01). Mirrored from
    // tabledirect's PublishReason at its single publish() site (the
    // pr5 taxonomy), not classified again in persistent(): pub_other
    // therefore absorbs table/heap/layout changes (pr1-on-base put
    // those in pub_first), both transient reasons fold into
    // pub_transient, and pub_moved_only is the residue revalidation
    // left, not the base republish rate. The six reasons sum to
    // tabledirect's Published count. PubEntries duplicates its
    // EntriesLaid and the exception pair its Exc* split at coarser
    // grain, kept so the diag5s line is self-contained.
    PubFirst = "pub_first",
    PubMemberChanged = "pub_member_changed",
    PubMovedOnly = "pub_moved_only",
    PubBoth = "pub_both",
    PubTransient = "pub_transient",
    PubOther = "pub_other",
    PubWithExceptions = "pub_with_exceptions",
    PubExceptions = "pub_exceptions",
    PubEntries = "pub_entries_laid",
    PubTornRetry = "pub_torn_retry",
    // Texture streaming subset promoted from diagnostics (G4-25).
    TexMissingReads = "tex_missing_reads",
    TexMissingBytes = "tex_missing_bytes",
    TexNoMemoryViews = "tex_no_memory_views",
    TexRefused = "tex_refused",
    TexNotDetiled = "tex_not_detiled",
    TexDrains = "tex_drains",
    TexDrainUs = "tex_drain_us",
    TexDetileBytes = "tex_detile_bytes",
    KeptEntered = "kept_entered",
    KeptDropped = "kept_dropped",
    KeptHit = "kept_hit",
    KeptMiss = "kept_miss",
    // Allocation failures, count and bytes asked for.
    AllocFailures = "alloc_failures_counted_sites",
    AllocFailureBytes = "alloc_failure_bytes",
    // Pipeline queue flow (G6-01/02); the split itself is a snapshot.
    PipeQueuedNew = "pipe_queued_new",
    // Includes governor promotions of an already queued/prefetched
    // pipeline (PROMOTED_ASK in pipeline/make.rs is that subset),
    // not fresh requests alone.
    PipeRequested = "pipe_requested",
    PipeMade = "pipe_made",
    PipeLeftOut = "pipe_left_out_draws",
    // Card budget movement (G3-05).
    BudgetShrinkEvents = "budget_shrink_events",
    BudgetShrinkBytes = "budget_shrink_bytes",
    BudgetGrowEvents = "budget_grow_events",
    // DirectStorage / BCPack (release subset of dstorage stats).
    DstRequests = "dst_requests",
    DstStored = "dst_stored_hit",
    DstDecoded = "dst_decoded_miss",
    DstPlain = "dst_plain",
    DstFailed = "dst_failed",
    DstQueueUs = "dst_queue_us",
    DstQueueMaxUs = "dst_queue_max_us",
    DstStatusUs = "dst_status_us",
    DstStatusMaxUs = "dst_status_max_us",
    BcpackUs = "bcpack_us",
    BcpackBytes = "bcpack_bytes",
    BcpackCalls = "bcpack_calls",
    // Audio starvation (mirrors the XMA counts).
    AudioPasses = "audio_passes",
    AudioSlow = "audio_slow",
    AudioLate = "audio_late",
    AudioDry = "audio_dry_blocks",
    // Blocking fence waits on our threads.
    FenceWaits = "fence_waits",
    FenceWaitUs = "fence_wait_us",
    FenceWaitMaxUs = "fence_wait_max_us",
    // Thin-list settle and entry to first send.
    ThinSettles = "thin_settles",
    ThinSettleUs = "thin_settle_us",
    ThinSettleMaxUs = "thin_settle_max_us",
    ThinFirstSends = "thin_first_sends",
    ThinFirstSendUs = "thin_first_send_us",
    ThinFirstSendMaxUs = "thin_first_send_max_us",
    // Generated pictures (shown clock, never pooled with title).
    // GenDropped counts generated pictures only, at every drop site
    // (bulk clears count only Generated entries), so it does not
    // equal dlssfg's DROPPED delta, which includes kept pictures in
    // bulk clears. GenKeptDropped is the kept/real picture let go
    // unshown (pr2 drop-kept-under-overload; bulk clears included,
    // so it can exceed dlssfg's KEPT_DROPPED delta) -- not the
    // mips/texture KeptDropped above. GenLate is a kept picture
    // shown past its scheduled time (narrower than pr1-on-base:
    // every kept picture shown from catch-up).
    GenShown = "shown_pictures",
    GenDropped = "gen_dropped",
    GenKeptDropped = "gen_kept_dropped",
    GenLate = "gen_late_title",
    // Gauges read (not reset) by the memory census.
    MeshGroupsHighWater = "mesh_groups_high_water",
}

static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
/// Counters that are gauges/maxima: read without resetting, or reset
/// only where noted. Maxima reset each window; the high-water gauge
/// does not.
fn is_gauge(c: C) -> bool {
    matches!(c, C::MeshGroupsHighWater)
}
fn is_max(c: C) -> bool {
    matches!(
        c,
        C::DstQueueMaxUs
            | C::DstStatusMaxUs
            | C::FenceWaitMaxUs
            | C::ThinSettleMaxUs
            | C::ThinFirstSendMaxUs
    )
}

/// Adds `n` to counter `c`. One relaxed atomic add; callers sit on
/// branches already taken, so the release cost is the add itself.
#[inline]
pub fn add(c: C, n: u64) {
    if n != 0 {
        COUNTS[c as usize].fetch_add(n, Relaxed);
    }
}

/// Cached pipeline drop-reason codes (counters helper): set once on
/// the pipeline when it is left out or refused, read per drop — never
/// recomputed from shader names on a drop path. 0 = not cached yet.
pub mod reason {
    pub const RT_RESOLVE: u8 = 1;
    pub const PROBE_RAYS: u8 = 2;
    pub const SHADOW_RAYS: u8 = 3;
    pub const SSR: u8 = 4;
    pub const FOG_VOLUMES: u8 = 5;
    pub const FOG_LOCAL: u8 = 6;
    pub const GLASS: u8 = 7;
    pub const MIRROR: u8 = 8;
    pub const DECAL_CUT: u8 = 9;
    pub const LEARNED: u8 = 10;
    pub const AMD_MESH: u8 = 11;
    pub const SKINNED: u8 = 12;
    pub const NAMED: u8 = 13;
    pub const UNTRANSLATED: u8 = 20;
    pub const HOST_REFUSED: u8 = 21;
}

/// The counter for a cached reason code, in the indirect or direct
/// domain. `None` for 0/unknown (caller falls back to its *_other).
pub fn reason_counter(code: u8, indirect: bool) -> Option<C> {
    use reason::*;
    Some(match (code, indirect) {
        (RT_RESOLVE, true) => C::IndPolicyRtResolve,
        (PROBE_RAYS, true) => C::IndPolicyProbeRays,
        (SHADOW_RAYS, true) => C::IndPolicyShadowRays,
        (SSR, true) => C::IndPolicySsr,
        (FOG_VOLUMES, true) => C::IndPolicyFogVolumes,
        (FOG_LOCAL, true) => C::IndPolicyFogLocal,
        (GLASS, true) => C::IndPolicyGlass,
        (MIRROR, true) => C::IndPolicyMirror,
        (DECAL_CUT, true) => C::IndPolicyDecalCut,
        (LEARNED, true) => C::IndPolicyLearned,
        (AMD_MESH, true) => C::IndPolicyAmdMesh,
        (SKINNED, true) => C::IndPolicySkinned,
        (NAMED, true) => C::IndPolicyNamed,
        (UNTRANSLATED, true) => C::IndLostUntranslated,
        (HOST_REFUSED, true) => C::IndLostHostRefused,
        (RT_RESOLVE, false) => C::NoHostPolicyRtResolve,
        (PROBE_RAYS, false) => C::NoHostPolicyProbeRays,
        (SHADOW_RAYS, false) => C::NoHostPolicyShadowRays,
        (SSR, false) => C::NoHostPolicySsr,
        (FOG_VOLUMES, false) => C::NoHostPolicyFogVolumes,
        (FOG_LOCAL, false) => C::NoHostPolicyFogLocal,
        (GLASS, false) => C::NoHostPolicyGlass,
        (MIRROR, false) => C::NoHostPolicyMirror,
        (DECAL_CUT, false) => C::NoHostPolicyDecalCut,
        (LEARNED, false) => C::NoHostPolicyLearned,
        (AMD_MESH, false) => C::NoHostPolicyAmdMesh,
        (SKINNED, false) => C::NoHostPolicySkinned,
        (NAMED, false) => C::NoHostPolicyNamed,
        (UNTRANSLATED, false) => C::NoHostUntranslated,
        (HOST_REFUSED, false) => C::NoHostHostRefused,
        _ => return None,
    })
}

/// List-local plain counters for hot recording paths (indirect drops
/// ~750/frame, publishes ~13k/frame): one recording thread per list,
/// so an increment is a plain load/add/store on the list's own line,
/// settled into the global atomics at list close. Global fetch_add
/// per drop would ping-pong one cache line between recorders — the
/// observer effect PR-1 must not create (counters helper).
#[repr(align(64))]
pub struct Local {
    counts: [AtomicU64; N],
}

impl Default for Local {
    fn default() -> Self {
        Local { counts: [const { AtomicU64::new(0) }; N] }
    }
}

impl Local {
    #[inline]
    pub fn add(&self, c: C, n: u64) {
        let slot = &self.counts[c as usize];
        slot.store(slot.load(Relaxed).wrapping_add(n), Relaxed);
    }

    /// Adds every non-zero count to the globals and zeroes the local.
    pub fn settle(&self) {
        for (i, slot) in self.counts.iter().enumerate() {
            let n = slot.swap(0, Relaxed);
            if n != 0 {
                COUNTS[i].fetch_add(n, Relaxed);
            }
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        self.settle();
    }
}

/// Times one blocking fence/event wait into the fence counters.
/// Every direct `WaitForSingleObject` on a fence event in the GPU
/// crate goes through here (or `wait_card`, which times itself), so
/// `fence_wait` is a total, not a lower bound from one site.
pub fn fence_wait<T>(f: impl FnOnce() -> T) -> T {
    let began = Instant::now();
    let out = f();
    let us = began.elapsed().as_micros() as u64;
    add(C::FenceWaits, 1);
    add(C::FenceWaitUs, us);
    max(C::FenceWaitMaxUs, us);
    out
}

/// Records a duration/sample into a maximum counter.
#[inline]
pub fn max(c: C, n: u64) {
    COUNTS[c as usize].fetch_max(n, Relaxed);
}

/// Current value without resetting (gauges, CSV deltas).
pub fn get(c: C) -> u64 {
    COUNTS[c as usize].load(Relaxed)
}

// The CSV and summary sample this counter independently. Drain a window delta
// without resetting the lifetime value used for consecutive CSV-frame deltas.
fn window_delta(total: &AtomicU64, watermark: &AtomicU64) -> u64 {
    let now = total.load(Relaxed);
    now.saturating_sub(watermark.fetch_max(now, Relaxed))
}

static SHOWN_WINDOW_START: AtomicU64 = AtomicU64::new(0);

/// Takes every counter for one summary window: sums and maxima reset
/// to zero, gauges keep their value. Returns `(counter, value)` in
/// declaration order.
pub fn take() -> Vec<(C, u64)> {
    C::ALL
        .iter()
        .map(|&c| {
            let v = if c == C::GenShown {
                window_delta(&COUNTS[c as usize], &SHOWN_WINDOW_START)
            } else if is_gauge(c) {
                COUNTS[c as usize].load(Relaxed)
            } else {
                COUNTS[c as usize].swap(0, Relaxed)
            };
            (c, v)
        })
        .collect()
}

/// Nearest-rank percentile of `sorted` (ascending, microseconds),
/// returned in milliseconds. `p` in `(0, 100]`.
pub fn percentile_ms(sorted_us: &[u32], num: u64, den: u64) -> f64 {
    // One definition: `crate::frametime` (integer ceil rank, so
    // 999/1000 of n=1000 is rank 999 exactly).
    crate::frametime::percentile_sorted_frac(sorted_us, num, den).map_or(0.0, |us| f64::from(us) / 1e3)
}

/// The worst-`frac` low in fps: inverted mean of the slowest
/// `ceil(n * frac)` frames of `sorted` (ascending microseconds).
/// Also returns that `k`, so a reader can see when a 0.1% low rests
/// on three frames and is not a claim.
pub fn worst_low_fps(sorted_us: &[u32], den: u64) -> (f64, usize) {
    // One definition: `crate::frametime` (k = ceil(n/den), integer;
    // 1% low den=100, 0.1% den=1000).
    crate::frametime::worst_low_sorted(sorted_us, 1, den).map_or((0.0, 0), |(fps, k, _)| (fps, k))
}

/// Summary of one interval clock (title or generated, never pooled).
#[derive(Clone, Copy, Debug, Default)]
pub struct Intervals {
    pub n: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub p999_ms: f64,
    pub max_ms: f64,
    pub over_50ms: usize,
    pub under_8ms: usize,
    pub over_25ms: usize,
    pub low1_fps: f64,
    pub low1_k: usize,
    pub low01_fps: f64,
    pub low01_k: usize,
}

impl Intervals {
    /// From unsorted microsecond intervals; sorts a copy.
    pub fn of(intervals_us: &[u32]) -> Intervals {
        if intervals_us.is_empty() {
            return Intervals::default();
        }
        let mut sorted = intervals_us.to_vec();
        sorted.sort_unstable();
        let (low1_fps, low1_k) = worst_low_fps(&sorted, 100);
        let (low01_fps, low01_k) = worst_low_fps(&sorted, 1000);
        Intervals {
            n: sorted.len(),
            p50_ms: percentile_ms(&sorted, 1, 2),
            p95_ms: percentile_ms(&sorted, 19, 20),
            p99_ms: percentile_ms(&sorted, 99, 100),
            p999_ms: percentile_ms(&sorted, 999, 1000),
            max_ms: f64::from(*sorted.last().unwrap()) / 1e3,
            over_50ms: sorted.iter().filter(|&&t| t > 50_000).count(),
            under_8ms: sorted.iter().filter(|&&t| t < 8_000).count(),
            over_25ms: sorted.iter().filter(|&&t| t > 25_000).count(),
            low1_fps,
            low1_k,
            low01_fps,
            low01_k,
        }
    }

    fn render(&self, clock: &str) -> String {
        format!(
            "{clock}_ms n={} p50={:.1} p95={:.1} p99={:.1} p99.9={:.1} max={:.1} over50={} under8={} over25={} \
             low1_fps={:.1}(k={}) low0.1_fps={:.1}(k={}) pct_low1_fps={:.1}",
            self.n,
            self.p50_ms,
            self.p95_ms,
            self.p99_ms,
            self.p999_ms,
            self.max_ms,
            self.over_50ms,
            self.under_8ms,
            self.over_25ms,
            self.low1_fps,
            self.low1_k,
            self.low01_fps,
            self.low01_k,
            if self.p99_ms > 0.0 {
                1000.0 / self.p99_ms
            } else {
                0.0
            },
        )
    }
}

/// Compile-time histogram buckets, milliseconds: `<1, 1-10, 10-50,
/// 50-200, 200-1000, 1000-5000, >=5000`.
pub const COMPILE_BUCKETS: usize = 7;
static COMPILE_HIST: [AtomicU64; COMPILE_BUCKETS] = [const { AtomicU64::new(0) }; COMPILE_BUCKETS];
static COMPILE_US: AtomicU64 = AtomicU64::new(0);
static COMPILE_MAX_US: AtomicU64 = AtomicU64::new(0);

fn compile_bucket(us: u64) -> usize {
    match us {
        0..=999 => 0,
        1_000..=9_999 => 1,
        10_000..=49_999 => 2,
        50_000..=199_999 => 3,
        200_000..=999_999 => 4,
        1_000_000..=4_999_999 => 5,
        _ => 6,
    }
}

/// One pipeline make finished in `us` microseconds (translation plus
/// driver compile, as timed by the maker).
pub fn compile_done(us: u64) {
    COMPILE_HIST[compile_bucket(us)].fetch_add(1, Relaxed);
    COMPILE_US.fetch_add(us, Relaxed);
    COMPILE_MAX_US.fetch_max(us, Relaxed);
    add(C::PipeMade, 1);
}

fn take_compile() -> ([u64; COMPILE_BUCKETS], u64, u64) {
    (
        std::array::from_fn(|i| COMPILE_HIST[i].swap(0, Relaxed)),
        COMPILE_US.swap(0, Relaxed),
        COMPILE_MAX_US.swap(0, Relaxed),
    )
}

// ---- Generated-picture intervals (shown clock) ----

static GEN_LAST: Mutex<Option<Instant>> = Mutex::new(None);
static GEN_INTERVALS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Cap so a five-second window at any generated rate stays bounded;
/// past it intervals are counted (`gen_shown`) but not stored, and
/// the summary's `n` says how many were stored.
const GEN_CAP: usize = 100_000;

/// A picture was shown now by the frame-generation pacer: a generated
/// picture or the title's own kept picture. This is the *shown* clock,
/// labelled as such in the summary, never pooled with title frames.
/// Intervals over five seconds (pause, menu, FG toggle) are not stored.
pub fn generated_shown() {
    add(C::GenShown, 1);
    let now = Instant::now();
    let mut last = GEN_LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(before) = last.replace(now) {
        let us = (now - before).as_micros().min(u128::from(u32::MAX)) as u32;
        drop(last);
        let mut v = GEN_INTERVALS.lock().unwrap_or_else(|e| e.into_inner());
        if us <= 5_000_000 && v.len() < GEN_CAP {
            v.push(us);
        }
    }
}

fn take_generated() -> Vec<u32> {
    std::mem::take(&mut *GEN_INTERVALS.lock().unwrap_or_else(|e| e.into_inner()))
}

// ---- Card-time summary handed over by the card-zones report ----

/// `(graphics_ms_per_frame, compute_ms_per_frame, between_ms_per_frame,
/// frames)` from the last card-times report, if it ever ran. Card
/// timestamps stay opt-in (`LARP_CARD_TIMES`): forcing them on every
/// release run would perturb the lows this bundle exists to measure,
/// so the summary says `card_ms=unavailable` instead of inventing a
/// busy split.
static CARD: Mutex<Option<(f64, f64, f64, u64)>> = Mutex::new(None);

pub fn set_card_summary(graphics_ms: f64, compute_ms: f64, between_ms: f64, frames: u64) {
    *CARD.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((graphics_ms, compute_ms, between_ms, frames));
}

// ---- Opt-in per-frame CSV and flight recorder ----

/// Frames kept by the flight recorder ring.
pub const FLIGHT_RING: usize = 16_384;
const FLIGHT_PRE: usize = 600;
const FLIGHT_POST: usize = 120;

#[derive(Clone, Copy, Default)]
struct Row {
    frame: u64,
    t_us: u64,
    interval_us: u32,
    draws: u64,
    dropped_no_host: u64,
    dropped_indirect: u64,
    gen_shown: u64,
    queue_waiting: u64,
    making_now: u64,
}

const CSV_HEADER: &str = "frame,t_us,interval_us,draws,dropped_no_host,dropped_indirect,gen_shown,queue_waiting,making_now\n";

impl Row {
    fn csv(&self) -> String {
        format!(
            "{},{},{},{},{},{},{},{},{}\n",
            self.frame,
            self.t_us,
            self.interval_us,
            self.draws,
            self.dropped_no_host,
            self.dropped_indirect,
            self.gen_shown,
            self.queue_waiting,
            self.making_now
        )
    }
}

struct Capture {
    csv: Option<std::fs::File>,
    csv_buf: String,
    sample: u64,
    flight_path: Option<String>,
    ring: Vec<Row>,
    ring_at: usize,
    ring_len: usize,
    /// Frames still to collect after a trigger before dumping.
    post_left: Option<usize>,
    trigger_frame: u64,
    last_dump: Option<Instant>,
    dumps: u64,
    began: Instant,
    last_totals: Option<(u64, u64, u64, u64)>,
    pending: (u64, u64, u64, u64),
}

static CAPTURE: Mutex<Option<Capture>> = Mutex::new(None);
static CAPTURE_ON: AtomicBool = AtomicBool::new(false);
static CAPTURE_INIT: OnceLock<()> = OnceLock::new();

fn env_path(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && v != "0")
}

fn capture_init() {
    CAPTURE_INIT.get_or_init(|| {
        let csv_path = env_path("LARP_DIAG_CSV");
        let flight_path = env_path("LARP_FLIGHT");
        if csv_path.is_none() && flight_path.is_none() {
            return;
        }
        let sample = std::env::var("LARP_DIAG_SAMPLE")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        let csv = csv_path.and_then(|path| match std::fs::File::create(&path) {
            Ok(mut f) => {
                let _ = f.write_all(CSV_HEADER.as_bytes());
                tracing::info!(path, sample, "diag: per-frame CSV on (LARP_DIAG_CSV)");
                Some(f)
            }
            Err(e) => {
                tracing::warn!(path, error = %e, "diag: the CSV file was not made");
                None
            }
        });
        if let Some(path) = &flight_path {
            tracing::info!(path, "diag: flight recorder armed (LARP_FLIGHT)");
        }
        if csv.is_none() && flight_path.is_none() {
            return;
        }
        *CAPTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Capture {
            csv,
            csv_buf: String::new(),
            sample,
            flight_path,
            ring: vec![Row::default(); FLIGHT_RING],
            ring_at: 0,
            ring_len: 0,
            post_left: None,
            trigger_frame: 0,
            last_dump: None,
            dumps: 0,
            began: Instant::now(),
            last_totals: None,
            pending: (0, 0, 0, 0),
        });
        CAPTURE_ON.store(true, Relaxed);
    });
}

/// Whether CSV/flight capture is armed. One atomic load when off.
pub fn capture_on() -> bool {
    capture_init();
    CAPTURE_ON.load(Relaxed)
}

/// Median of the previous up-to-31 intervals, before inserting this frame.
fn recent_median(cap: &Capture) -> Option<u32> {
    if cap.ring_len < 8 {
        return None;
    }
    let mut times = [0; 31];
    let mut n = 0;
    for back in 0..cap.ring_len.min(times.len()) {
        let t = cap.ring[(cap.ring_at + FLIGHT_RING - 1 - back) % FLIGHT_RING].interval_us;
        if t != 0 {
            times[n] = t;
            n += 1;
        }
    }
    if n < 8 { return None; }
    let (_, middle, _) = times[..n].select_nth_unstable(n / 2);
    Some(*middle)
}

/// One title frame presented. `draws`, `dropped_no_host` and
/// `dropped_indirect` are cumulative totals; the row stores deltas.
/// No-op (one atomic load) unless capture is armed.
pub fn frame(
    frame: u64,
    interval_us: u32,
    draws: u64,
    dropped_no_host: u64,
    dropped_indirect: u64,
    queue_waiting: u64,
    making_now: u64,
) {
    if !capture_on() {
        return;
    }
    let mut guard = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cap) = guard.as_mut() else { return };
    let gen_total = get(C::GenShown);
    // All delta columns are deltas; the first row is zero-based, not
    // since process start. Sampled CSV rows carry the whole sample
    // window's deltas (pending), flight rows the single frame's.
    let (pd, pn, pi, pg) = cap
        .last_totals
        .unwrap_or((draws, dropped_no_host, dropped_indirect, gen_total));
    cap.last_totals = Some((draws, dropped_no_host, dropped_indirect, gen_total));
    let delta = (
        draws.saturating_sub(pd),
        dropped_no_host.saturating_sub(pn),
        dropped_indirect.saturating_sub(pi),
        gen_total.saturating_sub(pg),
    );
    cap.pending.0 += delta.0;
    cap.pending.1 += delta.1;
    cap.pending.2 += delta.2;
    cap.pending.3 += delta.3;
    let row = Row {
        frame,
        t_us: cap.began.elapsed().as_micros() as u64,
        interval_us,
        draws: delta.0,
        dropped_no_host: delta.1,
        dropped_indirect: delta.2,
        gen_shown: delta.3,
        queue_waiting,
        making_now,
    };
    if cap.csv.is_some() && frame % cap.sample == 0 {
        let sampled = Row {
            draws: cap.pending.0,
            dropped_no_host: cap.pending.1,
            dropped_indirect: cap.pending.2,
            gen_shown: cap.pending.3,
            ..row
        };
        cap.pending = (0, 0, 0, 0);
        cap.csv_buf.push_str(&sampled.csv());
        if cap.csv_buf.len() >= 16 << 10 {
            let buf = std::mem::take(&mut cap.csv_buf);
            if let Some(f) = cap.csv.as_mut() {
                let _ = f.write_all(buf.as_bytes());
            }
        }
    }
    if cap.flight_path.is_none() {
        return;
    }
    // Trigger judged against frames before this one.
    let trigger = interval_us > 25_000
        && cap.post_left.is_none()
        && recent_median(cap)
            .is_some_and(|m| interval_us > m.saturating_mul(2).saturating_add(25_000));
    cap.ring[cap.ring_at] = row;
    cap.ring_at = (cap.ring_at + 1) % FLIGHT_RING;
    cap.ring_len = (cap.ring_len + 1).min(FLIGHT_RING);
    if trigger {
        cap.post_left = Some(FLIGHT_POST);
        cap.trigger_frame = frame;
    } else if let Some(left) = cap.post_left {
        if left <= 1 {
            cap.post_left = None;
            dump_flight(cap);
        } else {
            cap.post_left = Some(left - 1);
        }
    }
}

fn dump_flight(cap: &mut Capture) {
    let Some(path) = cap.flight_path.clone() else {
        return;
    };
    // Rate limit: at most one dump per minute, 8 per run (csv helper).
    if cap.dumps >= 8
        || cap
            .last_dump
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60))
    {
        return;
    }
    cap.dumps += 1;
    cap.last_dump = Some(Instant::now());
    let want = (FLIGHT_PRE + 1 + FLIGHT_POST).min(cap.ring_len);
    let trigger = cap.trigger_frame;
    let number = cap.dumps;
    // Snapshot once under the lock; formatting hundreds of rows on the
    // presenting thread would introduce a hitch into the recording itself.
    let rows: Vec<_> = (0..want).rev()
        .map(|back| cap.ring[(cap.ring_at + FLIGHT_RING - 1 - back) % FLIGHT_RING])
        .collect();
    let _ = std::thread::Builder::new()
        .name("larp-diag-flight".into())
        .spawn(move || {
            let mut text = format!("# flight trigger_frame={trigger} dumps={number}\n");
            text.push_str(CSV_HEADER);
            for row in rows { text.push_str(&row.csv()); }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = f.write_all(text.as_bytes());
            }
        });
}

/// Flushes the CSV buffer (summary cadence, so a killed run keeps
/// most rows).
pub fn flush_capture() {
    if !CAPTURE_ON.load(Relaxed) {
        return;
    }
    let mut guard = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cap) = guard.as_mut()
        && !cap.csv_buf.is_empty()
    {
        let buf = std::mem::take(&mut cap.csv_buf);
        if let Some(f) = cap.csv.as_mut() {
            let _ = f.write_all(buf.as_bytes());
        }
    }
}

// ---- Five-second summary ----

fn group(taken: &[(C, u64)], frames: f64, cs: &[C]) -> String {
    let val = |c: C| taken.iter().find(|&&(k, _)| k == c).map_or(0, |&(_, v)| v);
    // Latency sums divide by their event count, not frames: ms per
    // request/wait/settle, with the count printed beside it.
    let per_event = |c: C| -> Option<C> {
        Some(match c {
            C::DstQueueUs | C::DstStatusUs => C::DstRequests,
            C::BcpackUs => C::BcpackCalls,
            C::FenceWaitUs => C::FenceWaits,
            C::ThinSettleUs => C::ThinSettles,
            C::ThinFirstSendUs => C::ThinFirstSends,
            C::TexDrainUs => C::TexDrains,
            _ => return None,
        })
    };
    cs.iter()
        .map(|&c| {
            let v = val(c);
            if is_max(c) {
                format!(
                    "{}_max={:.2}ms",
                    c.label().trim_end_matches("_max_us"),
                    v as f64 / 1e3
                )
            } else if let Some(events) = per_event(c) {
                let n = val(events).max(1);
                format!(
                    "{}={:.3}ms_per_event",
                    c.label().trim_end_matches("_us"),
                    v as f64 / 1e3 / n as f64
                )
            } else if c.label().ends_with("_bytes") {
                format!(
                    "{}={:.2}MB_total/{:.3}MB_per_frame",
                    c.label().trim_end_matches("_bytes"),
                    v as f64 / 1e6,
                    v as f64 / 1e6 / frames
                )
            } else {
                format!("{}={:.2}", c.label(), v as f64 / frames)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// VRAM attribution verdict (census helper): of the system's own-use
/// figure, how much the layer's pools plus measured rounding waste
/// name. `unnamed` is the residual after rounding — driver, swap
/// chain, upscaler internals, descriptor heaps, pipelines together,
/// never folded into a pool. Pass needs both >=95% named and unnamed
/// between 0 and 256 MiB (over-attribution or a huge hole is not a pass).
/// Pipeline byte estimates are not an input: estimates do not count
/// as measured attribution. Returns (attributed_pct, unnamed_bytes,
/// pass); None when the system figure is missing or zero.
pub fn attribution(own_used: u64, account_card: u64, rounding: u64) -> Option<(f64, i64, bool)> {
    if own_used == 0 {
        return None;
    }
    let named = i128::from(account_card) + i128::from(rounding);
    let pct = named as f64 / own_used as f64 * 100.0;
    let residual = i128::from(own_used) - named;
    let pass = named * 100 >= i128::from(own_used) * 95 && (0..=256 << 20).contains(&residual);
    Some((pct, residual.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64, pass))
}

/// Builds the `diag5s` summary line and resets the window counters.
/// `title_intervals_us` are this window's title-frame intervals
/// (present-return clock; the same numbers are the present intervals,
/// said once rather than dressed as two clocks). `extra` carries the
/// caller's snapshots (pipeline queue split, memory census figures)
/// already formatted. Per-frame figures divide by `frames`.
pub fn summary(
    frames: f64,
    title_intervals_us: &[u32],
    indirect_window_total: Option<u64>,
    extra: &str,
) -> String {
    let frames = frames.max(1.0);
    let taken = take();
    let title = Intervals::of(title_intervals_us);
    let generated = Intervals::of(&take_generated());
    let (hist, compile_us, compile_max) = take_compile();
    let made = hist.iter().sum::<u64>();
    let card = match CARD.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some((g, c, b, f)) => format!(
            "card_ms graphics={g:.2} compute={c:.2} between={b:.2} (over {f} frames, LARP_CARD_TIMES)"
        ),
        None => "card_ms=unavailable(set LARP_CARD_TIMES=1)".to_owned(),
    };
    flush_capture();
    let val = |c: C| taken.iter().find(|&&(k, _)| k == c).map_or(0, |&(_, v)| v);
    // Same-window reconciliation (G2-01, counters helper): reasons
    // sum to the totals; rollups are sums of the printed reasons,
    // never independently counted. Masked-out is excluded (not a
    // drop). `indirect_window_total` is the caller's independent
    // count (the frame line's INDIRECT total over this window); the
    // residual against it is printed even when zero — non-zero means
    // the taxonomy missed a drop path.
    let sum = |cs: &[C]| cs.iter().map(|&c| val(c)).sum::<u64>();
    let ind_policy: &[C] = &[
        C::IndPolicyRtResolve,
        C::IndPolicyProbeRays,
        C::IndPolicyShadowRays,
        C::IndPolicySsr,
        C::IndPolicyFogVolumes,
        C::IndPolicyFogLocal,
        C::IndPolicyGlass,
        C::IndPolicyMirror,
        C::IndPolicyDecalCut,
        C::IndPolicyLearned,
        C::IndPolicyAmdMesh,
        C::IndPolicySkinned,
        C::IndPolicyNamed,
    ];
    let ind_intentional = sum(ind_policy) + val(C::IndPolicy) + val(C::IndBuilder);
    let ind_lost_transient = val(C::IndLostBeingMade);
    let ind_lost_permanent = sum(&[
        C::IndLostUntranslated,
        C::IndLostHostRefused,
        C::IndLostNoPipeline,
        C::IndNoHost,
        C::IndMismatch,
        C::IndArgsOutside,
        C::IndCountOutside,
        C::IndNoSignature,
        C::IndNotBounded,
        C::IndMeshRecords,
        C::IndPrepareFailed,
        C::IndLayoutNone,
        C::IndBadShape,
        C::IndArgsNotBuffer,
        C::IndCountNotBuffer,
        C::IndMeshX,
    ]);
    let ind_unknown = val(C::IndOther);
    let indirect_total = ind_intentional + ind_lost_transient + ind_lost_permanent + ind_unknown;
    let ind_residual = indirect_window_total.map(|t| t as i64 - indirect_total as i64);
    let nh_policy: &[C] = &[
        C::NoHostPolicyRtResolve,
        C::NoHostPolicyProbeRays,
        C::NoHostPolicyShadowRays,
        C::NoHostPolicySsr,
        C::NoHostPolicyFogVolumes,
        C::NoHostPolicyFogLocal,
        C::NoHostPolicyGlass,
        C::NoHostPolicyMirror,
        C::NoHostPolicyDecalCut,
        C::NoHostPolicyLearned,
        C::NoHostPolicyAmdMesh,
        C::NoHostPolicySkinned,
        C::NoHostPolicyNamed,
    ];
    let nohost_total = sum(nh_policy)
        + sum(&[
            C::NoHostNoneSet,
            C::NoHostPolicy,
            C::NoHostBuilder,
            C::NoHostBeingMade,
            C::NoHostRefused,
            C::NoHostUntranslated,
            C::NoHostHostRefused,
            C::NoHostOther,
        ]);
    format!(
        "diag5s frames={frames:.0} {} {} {card} \
         drops_per_frame indirect_total={:.2} ind_intentional={:.2} ind_lost_transient={:.2} ind_lost_permanent={:.2} ind_unknown={:.2} ind_residual={} indirect[{}] nohost_total={:.2} no_host[{}] \
         publish_per_frame[{}] texture_per_frame[{}] alloc_per_frame[{}] \
         pipeline_per_frame[{} compile_hist_ms<1,1-10,10-50,50-200,200-1000,1000-5000,>=5000={hist:?} compile_mean_ms={:.1} compile_max_ms={:.1} made={made}] \
         budget[{}] io_per_frame[{}] audio_per_frame[{}] fence_per_frame[{}] thin_per_frame[{}] generated_per_frame[{}] {extra}",
        title.render("title"),
        generated.render("shown"),
        indirect_total as f64 / frames,
        ind_intentional as f64 / frames,
        ind_lost_transient as f64 / frames,
        ind_lost_permanent as f64 / frames,
        ind_unknown as f64 / frames,
        ind_residual.map_or_else(
            || "unknown".to_owned(),
            |r| format!("{:.2}", r as f64 / frames)
        ),
        group(
            &taken,
            frames,
            &[
                C::IndPolicy,
                C::IndBuilder,
                C::IndMasked,
                C::IndNoHost,
                C::IndPolicyRtResolve,
                C::IndPolicyProbeRays,
                C::IndPolicyShadowRays,
                C::IndPolicySsr,
                C::IndPolicyFogVolumes,
                C::IndPolicyFogLocal,
                C::IndPolicyGlass,
                C::IndPolicyMirror,
                C::IndPolicyDecalCut,
                C::IndPolicyLearned,
                C::IndPolicyAmdMesh,
                C::IndPolicySkinned,
                C::IndPolicyNamed,
                C::IndLostBeingMade,
                C::IndLostUntranslated,
                C::IndLostHostRefused,
                C::IndLostNoPipeline,
                C::IndMeshX,
                C::IndDroppedMaxRecords,
                C::IndMismatch,
                C::IndArgsOutside,
                C::IndCountOutside,
                C::IndNoSignature,
                C::IndNotBounded,
                C::IndMeshRecords,
                C::IndPrepareFailed,
                C::IndLayoutNone,
                C::IndBadShape,
                C::IndArgsNotBuffer,
                C::IndCountNotBuffer,
                C::IndOther,
            ]
        ),
        nohost_total as f64 / frames,
        group(
            &taken,
            frames,
            &[
                C::NoHostNoneSet,
                C::NoHostPolicy,
                C::NoHostBuilder,
                C::NoHostBeingMade,
                C::NoHostRefused,
                C::NoHostUntranslated,
                C::NoHostHostRefused,
                C::NoHostOther,
                C::NoHostPolicyRtResolve,
                C::NoHostPolicyProbeRays,
                C::NoHostPolicyShadowRays,
                C::NoHostPolicySsr,
                C::NoHostPolicyFogVolumes,
                C::NoHostPolicyFogLocal,
                C::NoHostPolicyGlass,
                C::NoHostPolicyMirror,
                C::NoHostPolicyDecalCut,
                C::NoHostPolicyLearned,
                C::NoHostPolicyAmdMesh,
                C::NoHostPolicySkinned,
                C::NoHostPolicyNamed,
                C::BindFail,
                C::PrepareFail,
            ]
        ),
        group(
            &taken,
            frames,
            &[
                C::PubFirst,
                C::PubMemberChanged,
                C::PubMovedOnly,
                C::PubBoth,
                C::PubTransient,
                C::PubOther,
                C::PubWithExceptions,
                C::PubExceptions,
                C::PubEntries,
                C::PubTornRetry,
            ]
        ),
        group(
            &taken,
            frames,
            &[
                C::TexMissingReads,
                C::TexMissingBytes,
                C::TexNoMemoryViews,
                C::TexRefused,
                C::TexNotDetiled,
                C::TexDrains,
                C::TexDrainUs,
                C::TexDetileBytes,
                C::KeptEntered,
                C::KeptDropped,
                C::KeptHit,
                C::KeptMiss,
            ]
        ),
        group(&taken, frames, &[C::AllocFailures, C::AllocFailureBytes]),
        group(
            &taken,
            frames,
            &[C::PipeQueuedNew, C::PipeRequested, C::PipeLeftOut]
        ),
        if made > 0 {
            compile_us as f64 / 1e3 / made as f64
        } else {
            0.0
        },
        compile_max as f64 / 1e3,
        group(
            &taken,
            frames,
            &[
                C::BudgetShrinkEvents,
                C::BudgetShrinkBytes,
                C::BudgetGrowEvents
            ]
        ),
        group(
            &taken,
            frames,
            &[
                C::DstRequests,
                C::DstStored,
                C::DstDecoded,
                C::DstPlain,
                C::DstFailed,
                C::DstQueueUs,
                C::DstQueueMaxUs,
                C::DstStatusUs,
                C::DstStatusMaxUs,
                C::BcpackCalls,
                C::BcpackUs,
                C::BcpackBytes,
            ]
        ),
        group(
            &taken,
            frames,
            &[C::AudioPasses, C::AudioSlow, C::AudioLate, C::AudioDry]
        ),
        group(
            &taken,
            frames,
            &[C::FenceWaits, C::FenceWaitUs, C::FenceWaitMaxUs]
        ),
        group(
            &taken,
            frames,
            &[
                C::ThinSettles,
                C::ThinSettleUs,
                C::ThinSettleMaxUs,
                C::ThinFirstSends,
                C::ThinFirstSendUs,
                C::ThinFirstSendMaxUs,
            ]
        ),
        group(
            &taken,
            frames,
            &[C::GenShown, C::GenDropped, C::GenKeptDropped, C::GenLate],
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_and_worst_k_lows() {
        // 1000 frames: 990 at 10 ms, 9 at 50 ms, 1 at 200 ms.
        let mut v = vec![10_000u32; 990];
        v.extend([50_000; 9]);
        v.push(200_000);
        let s = Intervals::of(&v);
        assert_eq!(s.n, 1000);
        assert_eq!(s.p50_ms, 10.0);
        assert_eq!(s.p95_ms, 10.0);
        assert_eq!(s.p99_ms, 10.0, "rank 990 of 1000 is still a 10 ms frame");
        assert_eq!(s.p999_ms, 50.0, "rank 999");
        assert_eq!(s.max_ms, 200.0);
        assert_eq!(s.over_50ms, 1);
        // Worst 1%: k=10, mean (9*50 + 200)/10 = 65 ms.
        assert_eq!(s.low1_k, 10);
        assert!((s.low1_fps - 1000.0 / 65.0).abs() < 1e-9);
        // Worst 0.1%: k=1, the single 200 ms frame; k is printed so
        // nobody mistakes it for a measured low.
        assert_eq!(s.low01_k, 1);
        assert!((s.low01_fps - 5.0).abs() < 1e-9);
        assert_eq!(Intervals::of(&[]).n, 0);
        assert_eq!(percentile_ms(&[42_000], 999, 1000), 42.0);
    }

    #[test]
    fn compile_buckets_at_boundaries() {
        assert_eq!(compile_bucket(999), 0);
        assert_eq!(compile_bucket(1_000), 1);
        assert_eq!(compile_bucket(49_999), 2);
        assert_eq!(compile_bucket(50_000), 3);
        assert_eq!(compile_bucket(4_999_999), 5);
        assert_eq!(compile_bucket(5_000_000), 6);
    }

    #[test]
    fn attribution_fixtures() {
        // Census-helper fixtures (MB): P1 5781/4972/201 -> 89.5%, 608
        // unnamed, fail; P2 6131/5197/223 -> 88.4%, 711, fail.
        let mb = 1u64 << 20;
        let (pct, unnamed, pass) = attribution(5781 * mb, 4972 * mb, 201 * mb).unwrap();
        assert!((pct - 89.5).abs() < 0.1 && unnamed == 608 * mb as i64 && !pass);
        let (pct, unnamed, pass) = attribution(6131 * mb, 5197 * mb, 223 * mb).unwrap();
        assert!((pct - 88.4).abs() < 0.1 && unnamed == 711 * mb as i64 && !pass);
        // >=95% but unnamed over 256 MB still fails; both met passes.
        assert!(!attribution(11433 * mb, 10900 * mb, 0).unwrap().2);
        assert!(attribution(6000 * mb, 5800 * mb, 100 * mb).unwrap().2);
        assert!(!attribution(1024 * mb, 2048 * mb, 0).unwrap().2);
        assert_eq!(attribution(1, u64::MAX, u64::MAX).unwrap().1, i64::MIN);
        assert!(!attribution(u64::MAX, u64::MAX, 1).unwrap().2);
        assert!(attribution(0, 0, 0).is_none());
    }

    #[test]
    fn window_read_preserves_csv_clock_and_does_not_double_count() {
        let total = AtomicU64::new(8);
        let watermark = AtomicU64::new(0);
        assert_eq!(window_delta(&total, &watermark), 8);
        let before = total.load(Relaxed);
        total.fetch_add(3, Relaxed);
        assert_eq!(window_delta(&total, &watermark), 3);
        assert_eq!(window_delta(&total, &watermark), 0);
        assert_eq!(total.load(Relaxed) - before, 3);
    }

    #[test]
    fn summary_resets_sums_but_keeps_gauge() {
        // Other tests share the statics; use a counter no other test
        // touches and check the delta behaviour around take().
        add(C::IndLayoutNone, 7);
        let first = summary(10.0, &[16_700; 10], Some(7), "extra=1");
        assert!(first.contains("diag5s frames=10"), "{first}");
        assert!(first.contains("title_ms n=10 p50=16.7"), "{first}");
        assert!(first.contains("extra=1"), "{first}");
        let second = summary(10.0, &[], None, "");
        assert!(second.contains("ind_layout_none=0.00"), "{second}");
        max(C::MeshGroupsHighWater, 1234);
        let _ = take();
        assert_eq!(get(C::MeshGroupsHighWater), 1234, "gauge survives take");
    }

    #[test]
    fn csv_row_schema_is_stable() {
        let row = Row {
            frame: 3,
            t_us: 100,
            interval_us: 16_700,
            draws: 5,
            ..Row::default()
        };
        assert_eq!(row.csv(), "3,100,16700,5,0,0,0,0,0\n");
        assert_eq!(CSV_HEADER.matches(',').count(), 8);
    }
}
