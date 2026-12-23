//! One light store for the room and the phone (`LARP_PROBE_WORLD_CACHE`, on wherever the lighting set runs; `0` or
//! `off` leaves it out).
//!
//! Without ray queries the title's own trace of the screen probes is left out, and with it the light its world
//! irradiance cache holds indoors: the adaptive emitters (the phone's screen) that read that light at their own place
//! fall to their floor, and our probes' rays that reach nothing on screen take a room's level that does not follow
//! the room they are in.
//!
//! With the switch:
//! - **the store**: at the end of our trace, every cell of the title's cache window (its levels and cells, from the
//!   cache's constants as `SampleIrradianceCache` binds them) that is on screen near one of our probes inside a room
//!   takes that probe's texels as an L2 SH (`screenprobes_cache.hlsli`), blended into what its slot holds
//!   (`WC_BLEND`). A slot for each cell at the cell's world index wrapped, tagged with the world cell and the frame
//!   it was last written in: a cell off screen keeps its light, for `WC_LIFE` frames (30 s), then holds nothing, so
//!   light from before a change (a lamp, the hour, a term of the pass) is not replayed for ever. The store's units are
//!   the title's cache's: the scene's radiance / 8 (the shading writes x 1/8, the integration reads x 8 and writes
//!   x 1/8, the emitters read x 8); ours is the scene's x 1/k, so store = ours x k / 8 (k and 1/8 from the 16-byte
//!   buffer our trace reads).
//! - **the probes' rays** (only with `LARP_PROBE_KEPT_LIGHT=0`; else [`super::kept`] serves them): the trace's rays of probes inside that reach nothing on screen read the store along them
//!   (`wc_ray`) in place of the room's level: the last cell holding light before the first solid cell of the
//!   occupancy grid, times the room's mean colour. The room's openings' fill is not added (the store carries what the
//!   room's surfaces send back), and a ray inside leaves the room only through an opening (the openings' lights, with
//!   their plane test, and the exits on screen), not through the grid's open cells.
//! - **the emitters**: after `LightMixOutputCS_Scene_Emitters`, each adaptive emitter (mode bit 0x100) inside a room is
//!   given the W the title's own rule gives the light the store holds at its place (`cache_emitters`): the title's
//!   curve (b81a6353 0x1d60-0x1e48) ported whole, with the pass's own constants and exposure texel. The title's cache
//!   is not written: its SH, virtual table and activation are the title's own.
//! - The store needs the camera's world position (the title's frame constants, kept with the switch).
//!
//! Why the room cannot brighten round the loop probe -> store -> probe: the store only answers rays that reached
//! nothing on screen, and a texel it answers takes rho x the mean light at the cell, rho <= 0.8 (the room's mean
//! colour, held as the lamps' level holds it), so each turn of the loop passes on at most rho of what it got; with m
//! the share of a probe's rays the store answers, a cell's light L goes to (1 - m) H + m (rho L + O) (H the hits, O
//! the openings added on top), whose fixed point (1 - m) H + m O over (1 - m rho) is bounded by H + O over 1 - rho and is
//! reached geometrically (rate m rho) from above or below; the card test `the_store_loop_converges` runs it.
//!
//! `LARP_PROBE_WORLD_CACHE_LOG=1` says once a second what the store holds and answered and how many emitters it lit.
//! Without the switch nothing is watched or recorded, and the pass's text (so every program of it) is as before.

use super::*;

/// `CS_LightMixer_SampleIrradianceCache`: the cache's constants (t0+20), the store's window.
pub(super) const SAMPLE_CACHE: &str = "b957ea3d24638c72";
/// `LightMixOutputCS_Scene_Emitters`: the emitters' records, counts, tables, constants and exposure.
pub(super) const EMITTERS: &str = "6a62009bc6a4146e";

/// The root parameter of u7, which the trace no longer reads: the store in the trace, set A's table at the emitters.
pub(super) const P_TARGET: u32 = 12;
/// The cache's constants: as many bytes as its programs read (to 0x734).
const CONSTS_BYTES: u64 = 0x740;
/// Where the log's counts are in our sky buffer (`WC_AT` of the shader), and how many bytes.
const COUNTS_AT: u64 = 256;
const COUNTS_BYTES: u64 = 68;
/// The counts set to zero each second: the words from byte 20 of them on.
const COUNTS_ZEROED: u32 = 12;
/// Where the emitters' light L is in our sky buffer (`WC_EMITTED`): 64 floats a set.
pub(super) const EMITTED_AT: u64 = 1024;
/// The emitters of a set the program looks at (one group of 64; the title's sets hold 14 and 55).
const EMITTERS_MOST: u64 = 64;
/// An emitter's record and table entry.
const RECORD: u64 = 128;
const ENTRY: u64 = 16;

/// The store's slots (one for each of the title's 32 x 32 x 32 x 5 cells), their bytes, and the levels after them
/// (`WC_SLOTS`, `WC_SLOT`, `WC_HEAD` of the shader).
const STORE_SLOTS: u64 = 163_840;
const STORE_SLOT: u64 = 64;
pub(super) const STORE_BYTES: u64 = STORE_SLOTS * STORE_SLOT + 512;
/// The bits of the trace's constant 21 (`screenprobes_cache_trace.hlsli`): the store is bound and the camera's world
/// position known; the log counts the rays the store answers.
pub(super) const WC_READ: u32 = 1;
const WC_COUNT_RAYS: u32 = 2;

/// Whether `value` of the store's switch leaves it on: on unless `0` or `off`.
fn store_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim(), "0" | "off"))
}

/// Whether `value` turns the log on.
fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// The switch alone (the pass's text follows it).
pub(super) fn switched() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| store_on(std::env::var("LARP_PROBE_WORLD_CACHE").ok().as_deref()))
}

/// Whether the store is fed: the switch, with our trace of the probes.
pub(crate) fn on() -> bool {
    static SAID: std::sync::Once = std::sync::Once::new();
    let on = switched() && fast() && trace();
    if on {
        SAID.call_once(|| tracing::info!("screen probes: one light store for the probes' rays and the adaptive emitters (LARP_PROBE_WORLD_CACHE)"));
    }
    on
}

fn log_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    on() && *ON.get_or_init(|| switch_on(std::env::var("LARP_PROBE_WORLD_CACHE_LOG").ok().as_deref()))
}

/// Whether the views of a dispatch of `hash` are noted, for `on`.
fn wanted(on: bool, hash: &str) -> bool {
    on && hash == SAMPLE_CACHE
}

pub(super) fn watched(hash: &str) -> bool {
    wanted(on(), hash)
}

/// Whether the adaptive emitters are given their W after a dispatch of `hash`, for `on`.
fn emitters_for(on: bool, hash: &str) -> bool {
    on && hash == EMITTERS
}

pub(crate) fn emitters_wanted(hash: &str) -> bool {
    emitters_for(on(), hash)
}

/// Our store of the light (`screenprobes_cache.hlsli`), made once with the switch: zeroed, so no slot holds light
/// until a probe of ours gives it some.
pub(super) fn store(device: &ID3D12Device) -> Option<&'static ID3D12Resource> {
    static STORE: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            if !switched() {
                return None;
            }
            buffer(device, STORE_BYTES)
                .map_err(|e| tracing::warn!(error = %e, "screen probes: the light store could not be made; its cells are not kept (LARP_PROBE_WORLD_CACHE)"))
                .ok()
        })
        .as_ref()
}

/// The trace's constant 21: with the switch, the store bound where it was made and the camera's world position is
/// known (`eye`, the title's frame constants), and the rays counted with the log; 0 without the switch.
pub(super) fn trace_bits(device: &ID3D12Device, eye: bool) -> u32 {
    if !on() {
        return 0;
    }
    let read = eye && store(device).is_some();
    (if read { WC_READ } else { 0 }) | if read && log_on() { WC_COUNT_RAYS } else { 0 }
}

/// The trace's text with its rays that reach nothing inside reading the store (`wc_ray`, declared at the text's head
/// by `screenprobes_cache_trace.hlsli`): the group's two counts zeroed, the store's answer in place of the probe's
/// hits' mean, then the room's level only where the store gave none, and the counts added at the probe's end. Where
/// the store is read, the openings' fill is not added to the room's level, and a ray inside does not leave the room
/// through the grid's open cells. Each place is found once in the text (the test says so), else the text is left as
/// it is; the lines are joined as the text's are.
pub(super) fn trace_part(text: &str) -> String {
    let (mut out, nl) = super::splice_input(text);
    let lines = |l: &[&str]| l.join(nl);
    let places: [(String, String); 7] = [
        (
            "    if (gi == 0) probe_albedo = active && !inside && (g4_flags & G4_SKY) != 0 ? local_albedo(pixel) : 0;".to_owned(),
            lines(&[
                "    if (gi == 0) probe_albedo = active && !inside && (g4_flags & G4_SKY) != 0 ? local_albedo(pixel) : 0;",
                "    if (gi == 0) { wc_rays[0] = 0; wc_rays[1] = 0; }",
            ]),
        ),
        ("    if (refilled) {".to_owned(), lines(&["    bool from_cache = false;", "    if (refilled) {"])),
        (
            lines(&["            light = hit_mean;", "        } else if (dir.z > -0.05) {"]),
            lines(&[
                "            light = hit_mean;",
                "            // The world cache's store: the light kept where the ray goes, in place of the room's level.",
                "            [branch] if ((wc_store_bits & WC_READ) != 0) from_cache = wc_ray(origin, dir, inv_k, light);",
                "            if ((wc_store_bits & WC_COUNT_RAYS) != 0) InterlockedAdd(wc_rays[from_cache ? 0 : 1], 1);",
                "        } else if (dir.z > -0.05) {",
            ]),
        ),
        (
            "        if (!exited && inside) light = lamp_term_miss(light, inside, own, inv_k, ground_level);".to_owned(),
            "        if (!exited && inside && !from_cache) light = lamp_term_miss(light, inside, own, inv_k, ground_level);".to_owned(),
        ),
        (
            "        flags.InterlockedOr((p / 2) * 4, 8u << shift, old);".to_owned(),
            lines(&[
                "        flags.InterlockedOr((p / 2) * 4, 8u << shift, old);",
                "        if ((wc_store_bits & WC_COUNT_RAYS) != 0) { sky.InterlockedAdd(WC_RAYS_CACHE, wc_rays[0]); sky.InterlockedAdd(WC_RAYS_OLD, wc_rays[1]); }",
            ]),
        ),
        // The openings' fill (a level calibrated to stand in for the light the room's surfaces send each other) is
        // what the store now carries.
        (
            "    if (inside && open_level_on()) {".to_owned(),
            "    if (inside && open_level_on() && (wc_store_bits & WC_READ) == 0) {".to_owned(),
        ),
        // A ray inside that the grid lets through 16 steps of empty or past its window is not out of the room: the
        // room's openings are its ways out (`openings_light`, with what hangs at them), and the exits on screen.
        (
            "    if (inside && occ_open(o, n, d, true)) {".to_owned(),
            "    if (inside && (wc_store_bits & WC_READ) == 0 && occ_open(o, n, d, true)) {".to_owned(),
        ),
    ];
    for (from, to) in &places {
        if out.matches(from.as_str()).count() != 1 {
            tracing::error!(place = %from.lines().next().unwrap_or_default(), "screen probes: the light store's place in the trace is not found once; the trace does not read the store");
            return text.to_owned();
        }
        out = out.replacen(from.as_str(), to, 1);
    }
    out
}

/// The cache's constants `SampleIrradianceCache` bound this frame (the store's window).
struct Cache {
    consts: Words,
    frame: u64,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// The views of `SampleIrradianceCache` ([`watched`]).
pub(super) fn noted(_hash: &str, views: &Views) {
    let consts = words(views, 0, 20, false).filter(|w| w.len >= CONSTS_BYTES);
    let mut kept = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if consts.is_none() {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 4 {
            tracing::warn!("screen probes: the world cache's constants not found at its sampling; the store is not fed this frame (LARP_PROBE_WORLD_CACHE)");
        }
    }
    *kept = consts.map(|consts| Cache { consts, frame: crate::frame::current() });
}

/// The title's frame constants as ActivateProbes last bound them, for the camera's world position at the emitters.
/// Kept apart from what the trace takes (`SEEN`, taken at our trace, which runs before the emitters in the frame: read
/// from there the emitters found it only on the rare frames the trace had not taken it yet).
static GLOBALS: Mutex<Option<Words>> = Mutex::new(None);

/// ActivateProbes' frame constants ([`GLOBALS`]), with the switch.
pub(super) fn note_globals(globals: &Option<Words>) {
    if on() && globals.is_some() {
        *GLOBALS.lock().unwrap_or_else(|e| e.into_inner()) = globals.clone();
    }
}

/// The pass's constants of the emitters (their t1+9, 32 bytes, read from title memory): white, toe, floor, gain,
/// s40; None where they cannot be read or are not the curve's (a floor and s40 above 0, all finite).
fn emitter_constants(views: &Views) -> Option<[f32; 5]> {
    let Some(View::Constant(address, size)) = view(views, 1, 9) else { return None };
    if *address == 0 || *size < 20 {
        return None;
    }
    let from = crate::pieces::readable(*address, 20, crate::pieces::Reader::Constants);
    let mut b = [0u8; 20];
    if !crate::safecopy::copy_known(from as *const u8, b.as_mut_ptr(), 20) {
        return None;
    }
    let c: [f32; 5] = std::array::from_fn(|k| f32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap_or_default()));
    (c.iter().all(|v| v.is_finite()) && c[2] > 0.0 && c[4] > 0.0).then_some(c)
}

/// After a dispatch of `LightMixOutputCS_Scene_Emitters` ([`emitters_wanted`]): each adaptive emitter inside a room
/// given the W of the light the store holds at its place (`cache_emitters`), over the W the title wrote in its table
/// (t1+6 for the set at t1+2, t1+5 for t1+4). Whether anything was recorded (the caller then sets the title's state
/// again).
pub(crate) fn emitters(list: &HostList, views: &Views) -> bool {
    let _light = crate::lighting::hold();
    let Some(globals) = GLOBALS.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return false };
    let Some(eye) = eye_of(&globals) else { return false };
    let Some(s) = emitter_constants(views) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("screen probes: the emitters' constants could not be read; their W is the title's (LARP_PROBE_WORLD_CACHE)"));
        return false;
    };
    let Some(counts) = words(views, 1, 3, false).filter(|w| w.len >= 8) else { return false };
    let Some((exposure, exposure_copy)) = texture(views, 0, 98) else { return false };
    let sets = [(words(views, 1, 2, false), words(views, 1, 6, true)), (words(views, 1, 4, false), words(views, 1, 5, true))];
    // The emitters each set's views hold (records and table, the fewer); a set not bound holds none.
    let most = |r: &Option<Words>, t: &Option<Words>| match (r, t) {
        (Some(r), Some(t)) => (r.len / RECORD).min(t.len / ENTRY).min(EMITTERS_MOST) as u32,
        _ => 0,
    };
    let held = [most(&sets[0].0, &sets[0].1), most(&sets[1].0, &sets[1].1)];
    if held == [0, 0] {
        return false;
    }
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let Some(cache) = pass.cache.as_ref() else { return false };
    let Some(store) = store(&host.device) else { return false };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return false };
    // SAFETY: a live resource.
    let d = unsafe { exposure_copy.texture.GetDesc() };
    let Some(format) = score::float_view(d.Format).filter(|_| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D) else { return false };
    let mut constants = [0u32; CONSTANTS as usize];
    constants[0] = crate::frame::current() as u32;
    constants[1] = held[0];
    constants[2] = held[1];
    for k in 0..5 {
        constants[4 + k] = s[k].to_bits();
    }
    for k in 0..3 {
        constants[12 + k] = eye[k].to_bits();
    }
    constants[20] = u32::from(log_on());
    constants[21] = WC_READ;
    let (cpu, t) = pass.table(&host.device);
    crate::list::uses(list, exposure, 0x40);
    // SAFETY: a slot of our heap (t5); a live texture.
    unsafe {
        host.device.CreateShaderResourceView(
            &exposure_copy.texture,
            Some(&srv(format, 0)),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (2 * pass.step) as usize },
        );
    }
    list.keep(&exposure_copy.texture);
    // A set not bound reads set A's views in their place, never past its count of 0.
    let first = sets[0].0.as_ref().or(sets[1].0.as_ref()).cloned();
    let first_table = sets[0].1.as_ref().or(sets[1].1.as_ref()).cloned();
    let (Some(first), Some(first_table)) = (first, first_table) else { return false };
    let records = [sets[0].0.clone().unwrap_or_else(|| first.clone()), sets[1].0.clone().unwrap_or_else(|| first.clone())];
    let tables = [sets[0].1.clone().unwrap_or_else(|| first_table.clone()), sets[1].1.clone().unwrap_or_else(|| first_table.clone())];
    crate::cardzones::own(list, "layer: screen probes, adaptive emitters from the light store");
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: our live buffers.
    let (sky, store_at) = unsafe { (pass.sky_mean.GetGPUVirtualAddress(), store.GetGPUVirtualAddress()) };
    let l = &list.list();
    // SAFETY: an open list; slots of our heap; live buffers the list holds; our heap, root signature and pipeline.
    unsafe {
        bind(
            l,
            pass,
            t,
            &[
                (P_LAMPS, records[0].gpu()),
                (P_COLOURS, records[1].gpu()),
                (P_K_BEFORE, counts.gpu()),
                (P_TARGET, tables[0].gpu()),
                (P_FLAGS, tables[1].gpu()),
                (P_WORDS, store_at),
                (P_SKY, sky),
            ],
        );
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetPipelineState(&cache[3]);
        l.Dispatch(2, 1, 1);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    for (k, table) in tables.iter().enumerate() {
        if held[k] > 0 {
            table.shadow.gpu_writes(list, table.address, table.len);
        }
    }
    for w in records.iter().chain(tables.iter()).chain([&counts]) {
        list.hold_copy(&w.shadow);
    }
    list.keep(store);
    list.keep(&pass.spare);
    list.keep(&pass.sky_mean);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(set_a = held[0], set_b = held[1], white = s[0], toe = s[1], floor = s[2], gain = s[3], s40 = s[4], "screen probes: the adaptive emitters lit from the light store (LARP_PROBE_WORLD_CACHE)"));
    true
}

/// At the end of our trace (`traced_pass`, its views and constants still bound): the store written from this
/// trace's probes, where `SampleIrradianceCache` of this frame was seen.
pub(super) fn fill(list: &HostList, pass: &Pass, list7: &ID3D12GraphicsCommandList7) {
    if !on() {
        return;
    }
    let Some(cache) = pass.cache.as_ref() else { return };
    let Some(host) = crate::host::host() else { return };
    let Some(store) = store(&host.device) else { return };
    let now = crate::frame::current();
    let Some(c) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|c| now.saturating_sub(c.frame) <= 1) else {
        static MISSED: AtomicU64 = AtomicU64::new(0);
        if MISSED.fetch_add(1, Relaxed) == 300 {
            tracing::warn!("screen probes: no world cache sampled in 300 traces; the store is not fed (LARP_PROBE_WORLD_CACHE)");
        }
        return;
    };
    let cells = STORE_SLOTS as u32;
    let spare = [u32::from(log_on())];
    crate::cardzones::own(list, "layer: screen probes, light store fill");
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    let l = &list.list();
    // SAFETY: an open list with our root signature, table and the trace's views bound; live buffers the list holds;
    // our pipelines.
    unsafe {
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 1, spare.as_ptr().cast(), 20);
        // Our store at u0 (the filter's buffer before, which nothing reads after it): the trace's constant 21 says
        // whether it is bound (`trace_bits`), and the trace bound the same store at u7.
        l.SetComputeRootUnorderedAccessView(P_WORDS, store.GetGPUVirtualAddress());
        l.SetComputeRootShaderResourceView(P_COLOURS, c.consts.gpu());
        l.SetPipelineState(&cache[0]);
        l.Dispatch(1, 1, 1);
    }
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: as above.
    unsafe {
        l.SetPipelineState(&cache[1]);
        l.Dispatch(cells.div_ceil(64), 1, 1);
    }
    list.keep(store);
    list.hold_copy(&c.consts.shadow);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(cells, "screen probes: the light store written from our probes (LARP_PROBE_WORLD_CACHE)"));
    if log_on() {
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        counts(list, pass, list7, &cache[2]);
    }
}

/// The log (`LARP_PROBE_WORLD_CACHE_LOG=1`): once a second the counts the card kept are copied back and set to zero;
/// the copy before is read and said.
fn counts(list: &HostList, pass: &Pass, list7: &ID3D12GraphicsCommandList7, zero: &ID3D12PipelineState) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    static PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static BACK: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if last.is_some_and(|t| now.duration_since(t).as_secs_f32() < 1.0) {
            return;
        }
        *last = Some(now);
    }
    let Some(host) = crate::host::host() else { return };
    let Some(back) = BACK.get_or_init(|| readback(&host.device)).as_ref() else { return };
    if PENDING.swap(false, Relaxed) {
        let mut w = [0u32; (COUNTS_BYTES / 4) as usize];
        // SAFETY: our readback buffer, its copy finished a second ago; `w` holds its bytes.
        unsafe {
            let mut data = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: COUNTS_BYTES as usize };
            if back.Map(0, Some(&range), Some(&mut data)).is_ok() && !data.is_null() {
                std::ptr::copy_nonoverlapping(data.cast::<u32>(), w.as_mut_ptr(), w.len());
                back.Unmap(0, Some(&D3D12_RANGE::default()));
            }
        }
        let f = |k: usize| f32::from_bits(w[k]);
        tracing::info!(
            from_probes = w[7],
            held = w[15],
            mean_l0 = if w[7] > 0 { w[9] as f32 / 16.0 / w[7] as f32 } else { 0.0 },
            rays_from_store = w[13],
            rays_as_before = w[14],
            emitters_lit = w[16],
            room = format_args!("{:.3} {:.3} {:.3}", f(0), f(1), f(2)),
            inside = w[3],
            probes = w[4],
            k = f(10),
            "screen probes: light store (LARP_PROBE_WORLD_CACHE_LOG): cells written from a probe (blended into the light \
             kept), cells whose slot holds light (written within its lifetime), their mean L0 (the store's units), rays of \
             probes inside that reached nothing answered from the store and as before, adaptive emitters given a W, the \
             room's mean light, probes inside and counted, k"
        );
    }
    let to_copy = global(D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COPY);
    let group = |g: &D3D12_GLOBAL_BARRIER| D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: g } };
    let to_copy = D3D12_GLOBAL_BARRIER { AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE, ..to_copy };
    let back_again = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    };
    let l = &list.list();
    // SAFETY: an open list; our live buffers, which the list holds; groups pointing at live barriers; our pipeline.
    unsafe {
        list7.Barrier(&[group(&to_copy)]);
        l.CopyBufferRegion(back, 0, &pass.sky_mean, COUNTS_AT, COUNTS_BYTES);
        list7.Barrier(&[group(&back_again)]);
        // The counts (the fill's, the trace's and the emitters', from byte 20 on) set to zero for the next second.
        let constants = [0u32, COUNTS_ZEROED];
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 2, constants.as_ptr().cast(), 0);
        l.SetComputeRootUnorderedAccessView(P_WORDS, pass.sky_mean.GetGPUVirtualAddress() + COUNTS_AT + 20);
        l.SetPipelineState(zero);
        l.Dispatch(1, 1, 1);
    }
    list.keep(back);
    list.keep(&pass.sky_mean);
    PENDING.store(true, Relaxed);
}

fn readback(device: &ID3D12Device) -> Option<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the out pointer is ours.
    let result = unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut made,
        )
    };
    result.map_err(|e| tracing::warn!(error = %e, "screen probes: the light store log's readback could not be made")).ok()?;
    made
}

/// The pipelines of the room's mean, the fill, the log's zeroing and the emitters, from the pass's text with the
/// store's part (made only with the switch).
pub(super) fn pipelines(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<[ID3D12PipelineState; 4]> {
    use windows::core::s;
    if !switched() {
        return None;
    }
    let made = || -> windows::core::Result<[ID3D12PipelineState; 4]> {
        let codes = crate::ours::codes(source(), &[s!("cache_room"), s!("cache_fill"), s!("fill"), s!("cache_emitters")], s!("cs_5_1"))?;
        let made = |code: &[u8]| crate::pipeline::ours_compute(device, root, root_bytes, code);
        Ok([made(&codes[0])?, made(&codes[1])?, made(&codes[2])?, made(&codes[3])?])
    };
    made().map_err(|e| tracing::error!("screen probes: the light store's programs could not be made ({e}); not fed")).ok()
}

/// The title's curve of an adaptive emitter (`wc_curve` of the shader, b81a6353 0x1d60-0x1e20), on the CPU for the
/// tests: luminance `l`, exposure `e`, constants `s` (white, toe, floor, gain, s40).
#[cfg(test)]
fn curve(l: f32, e: f32, s: [f32; 5]) -> f32 {
    let x = l / (l * 0.999_999_94 * e + 1.0);
    let a = (s[0] / s[4]).clamp(0.0, 1.0);
    let b = (x / s[4]).clamp(0.0, 1.0);
    let toe = s[1] * (a - b);
    let f = if b < a { b * a / (toe + b) } else { (b - 1.0) * (1.0 - a) / (f32::from_bits(0x3f80_0008) - b - toe) + 1.0 };
    f.clamp(0.0, 1.0)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use windows::core::s;

    /// The store is on unless set to 0 or off (the log: on only with 1). Off: no dispatch is watched or has anything
    /// recorded after it, and the pass's text is the file's as before (so are its programs and the names they are kept
    /// under).
    #[test]
    fn off_watches_records_and_changes_nothing() {
        for v in [None, Some(""), Some("0"), Some("2"), Some("on")] {
            assert!(!switch_on(v), "{v:?}");
        }
        assert!(switch_on(Some("1")) && switch_on(Some(" 1 ")));
        assert!(store_on(None) && store_on(Some("")) && store_on(Some("1")) && !store_on(Some("0")) && !store_on(Some(" off ")));
        for hash in [SAMPLE_CACHE, EMITTERS, "741447eb077ae6d3", "8cb27ccf2d50c606", ""] {
            assert!(!wanted(false, hash), "{hash} watched while off");
            assert!(!emitters_for(false, hash), "{hash} hooked while off");
        }
        assert!(wanted(true, SAMPLE_CACHE) && !wanted(true, EMITTERS));
        assert!(emitters_for(true, EMITTERS) && !emitters_for(true, SAMPLE_CACHE));
        let off = super::super::source_with(false, false, &[]);
        assert!(!off.contains("cache_fill") && !off.contains("wc_target") && !off.contains("WORLD_CACHE"));
        assert!(!off.contains("wc_ray") && !off.contains("from_cache") && !off.contains("wc_store"));
        let on = super::super::source_with(false, false, &["WORLD_CACHE"]);
        assert!(on.starts_with("#define WORLD_CACHE 1\r\n") && on.contains("void cache_fill") && on.contains("void cache_emitters"));
        // Every place of the trace's part is found once: the store answers the rays, the room's level only where it
        // did not, the rays are counted, the openings' fill is left out and a ray inside leaves only by an opening.
        for part in [
            "if ((wc_store_bits & WC_READ) != 0) from_cache = wc_ray(origin, dir, inv_k, light);",
            "if (!exited && inside && !from_cache) light = lamp_term_miss",
            "bool from_cache = false;",
            "wc_rays[0] = 0; wc_rays[1] = 0;",
            "sky.InterlockedAdd(WC_RAYS_CACHE, wc_rays[0]);",
            "if (inside && open_level_on() && (wc_store_bits & WC_READ) == 0) {",
            "if (inside && (wc_store_bits & WC_READ) == 0 && occ_open(o, n, d, true)) {",
        ] {
            assert_eq!(on.matches(part).count(), 1, "{part}");
        }
        assert_eq!(on.matches("if (!exited && inside) light = lamp_term_miss").count(), 0);
        assert_eq!(on.matches("    if (inside && occ_open(o, n, d, true)) {").count(), 0);
        // The same with the text's lines ended by a line feed alone.
        let lf = trace_part(&off.replace("\r\n", "\n"));
        assert!(lf.contains("from_cache = wc_ray(origin, dir, inv_k, light);\n"));
    }

    /// With the store's part the entries compile, and the pass's own programs but the trace are the code they were
    /// without it (the trace's rays that reach nothing inside read the store).
    #[test]
    fn the_cache_part_compiles_and_leaves_the_pass_alone() {
        let off = super::super::source_with(false, false, &[]);
        let on = super::super::source_with(false, false, &["WORLD_CACHE"]);
        for entry in [s!("cache_room"), s!("cache_fill"), s!("cache_emitters"), s!("cache_curve"), s!("trace")] {
            crate::host::compile(&on, entry, s!("cs_5_1")).expect("the store's entry compiles");
        }
        for entry in [s!("filter"), s!("place"), s!("fill"), s!("lamp_level"), s!("keep_view")] {
            let a = crate::host::compile(&off, entry, s!("cs_5_1")).expect("compiles");
            let b = crate::host::compile(&on, entry, s!("cs_5_1")).expect("compiles");
            assert_eq!(a, b, "the store's part changed a program of the pass");
        }
    }

    /// The title's curve on the CPU against the checks by hand of the title's code with the luminance forced to 50:
    /// 0.0227 with no exposure, 0.0162 at 0.022, 0.00117 at 1.0; a light low enough falls to the floor. It rises with
    /// the light, to 1 with no exposure; with an exposure E the light's x = L / (L E + 1) stays under 1 / E, so the
    /// curve stays under its value there (about white / s40 = 0.0227 at E 0.0215).
    #[test]
    fn the_curve_is_the_titles() {
        let s = TITLE;
        for (e, want) in [(0.0f32, 0.0227f32), (0.022, 0.0162), (1.0, 0.00117)] {
            let f = curve(50.0, e, s);
            assert!((f - want).abs() <= 0.01 * want, "L 50, E {e}: f {f}, want {want}");
        }
        assert!(s[3] * curve(0.001, 0.0215, s) < s[2], "a light this low is not at the floor");
        // Rising with the light, to 1.
        for e in [0.0f32, 0.0215] {
            let mut last = 0.0;
            for i in 0..300 {
                let f = curve(0.01 * 1.1f32.powi(i), e, s);
                // Rounding of L E near x = 1 / E aside (a light past 1e7).
                assert!(f >= last * (1.0 - 1e-5), "the curve fell at step {i}, E {e}");
                last = f;
            }
            let most = curve(1e12, e, s);
            assert!(if e > 0.0 { most < 0.0228 } else { most > 0.999 }, "E {e}: the top {most}");
            assert!((last - most).abs() <= 0.01 * most, "E {e}: the curve's top {last}, want {most}");
        }
    }

    /// A float as a half, back.
    fn half_to(h: u16) -> f32 {
        let (s, e, m) = ((h >> 15) as u32, ((h >> 10) & 31) as i32, (h & 1023) as f32);
        let v = if e == 0 { m * 2f32.powi(-24) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
        if s == 1 { -v } else { v }
    }

    const W: u32 = 256;
    const H: u32 = 128;
    const NXY: u32 = 32;
    const NZ: u32 = 32;
    const LEVELS: u32 = 2;
    pub(in crate::screenprobes) const CELLS: u32 = NXY * NXY * NZ * LEVELS;

    /// The camera: forward +y, right +x, up +z; 0.7 across and 0.4 up per unit of depth.
    fn rows() -> [[f32; 3]; 3] {
        [[0.7, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.4, 0.0]]
    }
    fn at_pixel(px: f32, py: f32, z: f32) -> [f32; 3] {
        let (nx, ny) = (2.0 * (px + 0.5) / W as f32 - 1.0, 1.0 - 2.0 * (py + 0.5) / H as f32);
        let r = rows();
        std::array::from_fn(|i| z * (r[i][0] * nx + r[i][1] * ny + r[i][2]))
    }
    /// The cache's constants: two levels centred on the camera, of half sizes 16 and 32 m.
    pub(in crate::screenprobes) fn consts() -> Vec<u8> {
        let mut b = vec![0u8; 2048];
        let put = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut b, 0x58c, NXY);
        put(&mut b, 0x590, NZ);
        put(&mut b, 0x730, LEVELS);
        for (l, h) in [16.0f32, 32.0].iter().enumerate() {
            put(&mut b, 0x594 + 16 * l + 12, h.to_bits());
            put(&mut b, 0x5e4 + 16 * l + 12, h.to_bits());
            put(&mut b, 0x634 + 16 * l + 12, (1.0 / h).to_bits());
            put(&mut b, 0x690 + 16 * l, (1.0 / h).to_bits());
        }
        b
    }
    /// A device, our pass and a list for the store's card tests, with the buffers and textures they make.
    pub(in crate::screenprobes) struct Card {
        pub(in crate::screenprobes) device: ID3D12Device,
        pub(in crate::screenprobes) pass: Pass,
        pub(in crate::screenprobes) queue: ID3D12CommandQueue,
        alloc: ID3D12CommandAllocator,
        pub(in crate::screenprobes) list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        value: std::cell::Cell<u64>,
    }

    /// The bench gives its device back with all it made, and has one that no other bench shares.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored the_bench_gives"]
    fn the_bench_gives_everything_back() {
        // How many hold `device`, its objects among them.
        let holders = |device: &ID3D12Device| {
            // SAFETY: a reference taken and given back.
            unsafe {
                let table = &windows::core::Interface::vtable(device).base__.base__;
                (table.AddRef)(windows::core::Interface::as_raw(device));
                (table.Release)(windows::core::Interface::as_raw(device))
            }
        };
        let (device, other) = (Card::fast(), Card::fast());
        assert_ne!(windows::core::Interface::as_raw(&device), windows::core::Interface::as_raw(&other), "a device of its own");
        let round = || {
            let card = Card::of(device.clone());
            drop(card.read(&card.buffer(&[1; 512]), 0, 512));
            drop(card.texture(64, 64, DXGI_FORMAT_R32_UINT, 4, &[0; 64 * 64 * 4], true));
            drop(card.pso(source(), s!("fill")));
            card.pass.table(&card.device);
        };
        let before = holders(&device);
        round();
        let first = holders(&device);
        for _ in 0..4 {
            round();
        }
        println!("holders: {before}, after one bench {first}, after five {}", holders(&device));
        assert!(holders(&device) <= first, "each bench leaves something");
    }

    impl Card {
        pub(in crate::screenprobes) fn new() -> Card {
            Card::of(Card::fast())
        }

        /// A device of its own on the fast card (the system's first one is another in a remote session, one that may lack
        /// what the layer needs). `D3D12CreateDevice` hands every caller of the process the same one: a test that lost it
        /// would take every test beside and after it along.
        pub(in crate::screenprobes) fn fast() -> ID3D12Device {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
            // SAFETY: plain creations.
            unsafe {
                let fast = windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<windows::Win32::Graphics::Dxgi::IDXGIFactory6>()
                    .and_then(|f| f.EnumAdapterByGpuPreference::<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>(0, windows::Win32::Graphics::Dxgi::DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE))
                    .and_then(|a| a.cast::<windows::core::IUnknown>())
                    .ok();
                let mut device: Option<ID3D12Device> = None;
                let mut factory: Option<ID3D12DeviceFactory> = None;
                let own = D3D12GetInterface(&CLSID_D3D12DeviceFactory, &mut factory)
                    .and_then(|()| factory.ok_or_else(windows::core::Error::empty)?.CreateDevice(fast.as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device));
                if own.is_err() {
                    D3D12CreateDevice(fast.as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
                }
                device.expect("a device")
            }
        }

        /// On the system's software device: a program that never ends there takes no card with it.
        pub(in crate::screenprobes) fn software() -> Card {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
            use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
            // SAFETY: plain creations.
            unsafe {
                let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("a factory");
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("the software adapter");
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).expect("a device");
                Card::of(device.expect("a device"))
            }
        }

        fn of(device: ID3D12Device) -> Card {
            // SAFETY: plain creations.
            unsafe {
                let pass = Pass::new(&device).expect("the pass");
                let queue: ID3D12CommandQueue =
                    device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("a list");
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
                Card { device, pass, queue, alloc, list, fence, value: std::cell::Cell::new(0) }
            }
        }

        pub(in crate::screenprobes) fn pso(&self, text: &str, entry: windows::core::PCSTR) -> ID3D12PipelineState {
            let code = crate::host::compile(text, entry, s!("cs_5_1")).expect("compiles");
            // SAFETY: our root signature and code.
            unsafe {
                self.device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&self.pass.root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })
                    .expect("a pipeline")
            }
        }

        pub(in crate::screenprobes) fn made(&self, kind: D3D12_HEAP_TYPE, len: u64, uav: bool, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: a plain creation.
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: len.max(256),
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut r,
                    )
                    .expect("a buffer");
            }
            r.expect("a buffer")
        }

        /// A buffer of the card's own holding `bytes` (copied in on the next run).
        pub(in crate::screenprobes) fn buffer(&self, bytes: &[u8]) -> ID3D12Resource {
            let up = self.made(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, false, D3D12_RESOURCE_STATE_GENERIC_READ);
            let target = self.made(D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, true, D3D12_RESOURCE_STATE_COMMON);
            // SAFETY: an upload buffer of at least `bytes`; an open list.
            unsafe {
                let mut p = std::ptr::null_mut();
                up.Map(0, None, Some(&mut p)).expect("mapped");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
                up.Unmap(0, None);
                self.list.CopyBufferRegion(&target, 0, &up, 0, bytes.len() as u64);
            }
            self.run();
            target
        }

        /// An upload buffer read in place (root views of inputs).
        pub(in crate::screenprobes) fn input(&self, bytes: &[u8]) -> ID3D12Resource {
            let r = self.made(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, false, D3D12_RESOURCE_STATE_GENERIC_READ);
            // SAFETY: an upload buffer of at least `bytes`.
            unsafe {
                let mut p = std::ptr::null_mut();
                r.Map(0, None, Some(&mut p)).expect("mapped");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
                r.Unmap(0, None);
            }
            r
        }

        /// A 2D texture of `format` holding `texels` (`pixel` bytes each), readable by shaders, or written by them.
        pub(in crate::screenprobes) fn texture(&self, w: u32, h: u32, format: DXGI_FORMAT, pixel: u32, texels: &[u8], uav: bool) -> ID3D12Resource {
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: plain creations and a copy on an open list.
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(w),
                            Height: h,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: format,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut r,
                    )
                    .expect("a texture");
                let t = r.expect("a texture");
                let pitch = (w * pixel).div_ceil(256) * 256;
                let mut rows = vec![0u8; (pitch * h) as usize];
                for y in 0..h as usize {
                    let n = (w * pixel) as usize;
                    rows[y * pitch as usize..y * pitch as usize + n].copy_from_slice(&texels[y * n..y * n + n]);
                }
                let up = self.input(&rows);
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&t),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&up),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                self.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                let after = if uav { D3D12_RESOURCE_STATE_UNORDERED_ACCESS } else { D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE };
                self.list.ResourceBarrier(&[crate::host::transition(&t, D3D12_RESOURCE_STATE_COPY_DEST, after)]);
                self.run();
                drop(up);
                t
            }
        }

        pub(in crate::screenprobes) fn run(&self) {
            assert!(self.run_within(std::time::Duration::MAX), "the list ends");
        }

        /// Runs the list; whether it ended within `most` (if not, nothing of the card's may be used any more).
        pub(in crate::screenprobes) fn run_within(&self, most: std::time::Duration) -> bool {
            let started = std::time::Instant::now();
            // SAFETY: our list, queue and fence; waited for.
            unsafe {
                self.list.Close().expect("closed");
                self.queue.ExecuteCommandLists(&[Some(self.list.cast().expect("a list"))]);
                let value = self.value.get() + 1;
                self.value.set(value);
                self.queue.Signal(&self.fence, value).expect("signalled");
                while self.fence.GetCompletedValue() < value {
                    assert!(self.device.GetDeviceRemovedReason().is_ok(), "the device stays");
                    if started.elapsed() > most {
                        return false;
                    }
                    std::thread::yield_now();
                }
                self.alloc.Reset().expect("reset");
                self.list.Reset(&self.alloc, None).expect("reset");
            }
            true
        }

        /// `n` bytes of `b` from byte `at`, read back.
        pub(in crate::screenprobes) fn read(&self, b: &ID3D12Resource, at: u64, n: u64) -> Vec<u8> {
            let back = self.made(D3D12_HEAP_TYPE_READBACK, n, false, D3D12_RESOURCE_STATE_COPY_DEST);
            // SAFETY: an open list; buffers of at least the bytes copied; mapped after the run.
            unsafe {
                self.list.CopyBufferRegion(&back, 0, b, at, n);
                self.run();
                let mut p = std::ptr::null_mut();
                back.Map(0, None, Some(&mut p)).expect("mapped");
                let v = std::slice::from_raw_parts(p.cast::<u8>(), n as usize).to_vec();
                back.Unmap(0, None);
                v
            }
        }

        pub(in crate::screenprobes) fn uav_barrier(&self) {
            // SAFETY: an open list.
            unsafe {
                self.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }) },
                }]);
            }
        }

        /// Binds our pass with `views` and `c`, and dispatches `pso` over `groups`, then a barrier.
        fn go(&self, table: u64, views: &[(u32, u64)], c: &[u32], pso: &ID3D12PipelineState, groups: u32) {
            // SAFETY: an open list; our heap, root signature and live buffers.
            unsafe {
                bind(&self.list, &self.pass, table, views);
                self.list.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                self.list.SetPipelineState(pso);
                self.list.Dispatch(groups, 1, 1);
            }
            self.uav_barrier();
        }
    }

    pub(in crate::screenprobes) fn bytes32(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|v| v.to_le_bytes()).collect()
    }
    fn halves(b: &[u8]) -> Vec<f32> {
        b.chunks_exact(2).map(|c| half_to(u16::from_le_bytes([c[0], c[1]]))).collect()
    }
    /// The camera's world position the store's tests put in the frame constants, and those constants.
    const EYE: [f32; 3] = [100.3, -40.6, 2.1];
    fn globals() -> Vec<u8> {
        let mut g = vec![0u8; 1024];
        for (i, v) in EYE.iter().enumerate() {
            g[944 + 4 * i..948 + 4 * i].copy_from_slice(&v.to_bits().to_le_bytes());
        }
        g
    }
    fn camera_of(rows: [[f32; 3]; 3], depth_terms: [f32; 2]) -> Vec<u8> {
        let mut camera = vec![0u32; 72];
        camera[2] = depth_terms[0].to_bits();
        camera[3] = depth_terms[1].to_bits();
        for (i, v) in rows.iter().flatten().enumerate() {
            camera[4 + i] = v.to_bits();
        }
        camera[17] = (W as f32).to_bits();
        camera[18] = (H as f32).to_bits();
        bytes32(&camera)
    }
    /// The base probes at the tiles' centres of `grid` at depth `z`, normal `normal` (bytes), the other sets none.
    fn base_records(z: f32, normal: u32, (tile, sets): (u32, u32)) -> (Vec<u32>, u32, u32) {
        let across = W.div_ceil(tile);
        let tiles = across * H.div_ceil(tile);
        let probes = tiles * sets;
        let mut records = vec![0u32; (probes * 3) as usize];
        for p in 0..probes {
            let at = (p * 3) as usize;
            if p < tiles {
                records[at] = ((p % across) * tile + tile / 2) | (((p / across) * tile + tile / 2) << 13);
                records[at + 1] = z.to_bits();
                records[at + 2] = normal;
            } else {
                records[at + 1] = (-1.0f32).to_bits();
            }
        }
        (records, tiles, probes)
    }

    /// The emitters' constants as the title's pass binds them (white, toe, floor, gain, s40).
    const TITLE: [f32; 5] = [50.0, 0.36754, 0.0002, 2.2, 2200.0];

    /// The store's slot and tag of the world point `w` at level 0 (cells of 1 m, 32 x 32 x 32), as `wc_world`.
    fn world_slot(w: [f32; 3]) -> (usize, [u32; 2]) {
        let c = w.map(|v| v.floor() as i32);
        let u = c.map(|v| v.rem_euclid(32) as usize);
        let slot = u[2] + 32 * u[1] + 1024 * u[0];
        (slot, [(c[0] as u32 & 0xffff) | ((c[1] as u32) << 16), (c[2] as u32 & 0xffff) | 1 << 16])
    }
    /// The L00 of a store slot, its tag and its frame.
    fn slot_of(store: &[u8], slot: usize) -> ([f32; 3], [u32; 2], u32) {
        let b = &store[slot * STORE_SLOT as usize..(slot + 1) * STORE_SLOT as usize];
        let h = halves(&b[..6]);
        let w = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        ([h[0], h[1], h[2]], [w(56), w(60) & 0x1ffff], w(60) >> 17)
    }
    /// The store's head as the fill writes it from `consts()`: two levels about the camera, of half sizes 16 and 32.
    fn store_head(store: &mut [u8]) {
        let head = (STORE_SLOTS * STORE_SLOT) as usize;
        let put = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(store, head, NXY);
        put(store, head + 4, NZ);
        put(store, head + 8, LEVELS);
        put(store, head + 12, 1);
        for (l, h) in [16.0f32, 32.0].iter().enumerate() {
            put(store, head + 16 + 32 * l + 12, h.to_bits());
            put(store, head + 32 + 32 * l, h.to_bits());
        }
    }

    /// On the card with synthetic data, the store keeps a cell's light off screen for its lifetime. A wall 3 m ahead,
    /// our probes on it inside a room, every texel one colour. Seen, the cell at a probe takes that light, tagged with
    /// its world cell and the frame. With the camera turned away it keeps that light; seen again in another colour,
    /// the kept light moves a tenth of the way to it. Turned away past its lifetime (WC_LIFE frames), it holds
    /// nothing.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored worldcache"]
    fn the_store_keeps_a_cell_off_screen() {
        for grid in super::super::GRIDS {
            println!("grid {grid:?}");
            keeps_a_cell(grid);
        }
    }

    fn keeps_a_cell(grid: (u32, u32)) {
        let text = super::super::source_with(false, false, &["WORLD_CACHE"]);
        let card = Card::new();
        let [room, fill, clear] = [s!("cache_room"), s!("cache_fill"), s!("clear")].map(|e| card.pso(&text, e));
        let (records, tiles, probes) = base_records(3.0, 127 | (127 << 16), grid);
        let (k, eighth) = (2.0f32, 0.125f32);
        let colour = [1.0f32, 0.5, 0.25];
        let colour_word = 256u32 | 128 << 9 | 64 << 18 | 16 << 27; // (1, 0.5, 0.25)
        let colour2 = [0.25f32, 0.5, 1.0];
        let colour2_word = 64u32 | 128 << 9 | 256 << 18 | 16 << 27; // (0.25, 0.5, 1)
        let grey_word = 64u32 | 64 << 9 | 64 << 18 | 16 << 27; // (0.25, 0.25, 0.25)
        // The world cell of the probe at the first tile's centre.
        let p = at_pixel(16.0, 16.0, 3.0);
        let (slot, tag) = world_slot(std::array::from_fn(|i| EYE[i] + p[i]));
        let to_cache = k * eighth * 4.0 * std::f32::consts::PI * 0.282095;
        let want = |c: [f32; 3]| c.map(|v| v * to_cache);

        let store = card.buffer(&vec![0u8; STORE_BYTES as usize]);
        let records_d = card.buffer(&bytes32(&records));
        let means_d = card.buffer(&bytes32(&vec![grey_word; probes as usize]));
        let sky_d = card.buffer(&vec![0u8; SKY_BYTES as usize]);
        let stencil: Vec<u8> = bytes32(&(0..W * H).flat_map(|_| [0u32, INTERIOR_BITS]).collect::<Vec<u32>>());
        let stencil_t = card.texture(W, H, DXGI_FORMAT_R32G32_UINT, 8, &stencil, false);
        let image_w = 256u32;
        let image_h = (probes / (image_w / 8)) * 8;
        let image_t = card.texture(image_w, image_h, DXGI_FORMAT_R32_UINT, 4, &vec![0u8; (image_w * image_h * 4) as usize], true);
        let k_b = card.input(&bytes32(&[k.to_bits(), (1.0 / k).to_bits(), 8.0f32.to_bits(), eighth.to_bits()]));
        let consts_b = card.input(&consts());
        let globals_b = card.input(&globals());
        let forward = card.input(&camera_of(rows(), [0.0, 0.0]));
        let back_rows = [[-0.7, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 0.4, 0.0]];
        let turned = card.input(&camera_of(back_rows, [0.0, 0.0]));
        let (cpu, table) = card.pass.table(&card.device);
        let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * card.pass.step) as usize };
        // SAFETY: slots of our heap; live textures.
        unsafe {
            card.device.CreateShaderResourceView(&stencil_t, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            card.device.CreateUnorderedAccessView(&image_t, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
        }
        let mut c = [0u32; CONSTANTS as usize];
        c[2] = W;
        c[3] = H;
        c[4] = probes;
        c[5] = tiles;
        c[16] = grid.0;
        c[23] = grid.1;
        c[7] = 1;
        c[12] = INTERIOR_BITS;
        c[21] = WC_READ;
        // SAFETY: live buffers.
        let gpu = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
        // One frame `now`: the image one colour, the room's mean, the fill, with `camera`; the cell's slot after.
        let frame = |camera: &ID3D12Resource, word: u32, now: u32| {
            let views = [
                (P_CAMERA, gpu(camera)),
                (P_K_NOW, gpu(&k_b)),
                (P_RECORDS, gpu(&records_d)),
                (P_MEANS, gpu(&means_d)),
                (P_SKY, gpu(&sky_d)),
                (P_COLOURS, gpu(&consts_b)),
                (P_GLOBALS, gpu(&globals_b)),
                (P_WORDS, gpu(&store)),
            ];
            let mut cc = c;
            cc[0] = word;
            cc[2] = image_w;
            cc[3] = image_h;
            // SAFETY: as `go`'s; the image's own size for the clear, in two dimensions.
            unsafe {
                bind(&card.list, &card.pass, table, &views);
                card.list.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, cc.as_ptr().cast(), 0);
                card.list.SetPipelineState(&clear);
                card.list.Dispatch(image_w.div_ceil(8), image_h.div_ceil(8), 1);
            }
            card.uav_barrier();
            let mut cf = c;
            cf[0] = now;
            card.go(table, &views, &cf, &room, 1);
            card.go(table, &views, &cf, &fill, CELLS.div_ceil(64));
            card.run();
            slot_of(&card.read(&store, 0, STORE_BYTES), slot)
        };
        let near = |a: [f32; 3], b: [f32; 3], tol: f32| (0..3).all(|i| (a[i] - b[i]).abs() <= tol * b[i].abs().max(1e-3));

        let one = frame(&forward, colour_word, 10);
        println!("seen: {one:?}, want {:?} tag {tag:?}", want(colour));
        assert!(near(one.0, want(colour), 0.01) && one.1 == tag && one.2 == 10, "seen: {one:?}");
        let two = frame(&turned, colour2_word, 20);
        println!("off screen: {two:?}");
        assert!(near(two.0, want(colour), 0.01) && two.1 == tag && two.2 == 10, "kept: {two:?}");
        let three = frame(&forward, colour2_word, 30);
        let blended: [f32; 3] = std::array::from_fn(|i| 0.9 * want(colour)[i] + 0.1 * want(colour2)[i]);
        println!("seen again: {three:?}, want {blended:?}");
        assert!(near(three.0, blended, 0.01) && three.2 == 30, "blended: {three:?}");
        let held = frame(&turned, colour2_word, 30 + 900);
        assert!(held.1 == tag, "dropped within its lifetime: {held:?}");
        let gone = frame(&turned, colour2_word, 30 + 901);
        println!("past its lifetime: {gone:?}");
        assert!(gone.1 != tag, "held past its lifetime: {gone:?}");
    }

    /// On the card: the placement keeps to the title's grid. Each quarter of a tile of 32 lies at its own depth, none of
    /// them the base probe's: a grid of four probes a tile gets three more at the first quarters' centres, one of two
    /// gets one, one of a probe a tile (of 8 pixels) none, and nothing is written past the grid's probes.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored placement"]
    fn the_placement_keeps_to_the_grid() {
        let text = super::super::source_with(false, false, &[]);
        let card = Card::new();
        let place = card.pso(&text, s!("place"));
        let depth: Vec<u8> = (0..W * H)
            .flat_map(|i| {
                let quarter = (i % W % 32) / 16 + 2 * ((i / W % 32) / 16);
                (1.0 - 1.5f32 / (6.0 + 3.0 * quarter as f32)).to_le_bytes()
            })
            .collect();
        let depth_t = card.texture(W, H, DXGI_FORMAT_R32_FLOAT, 4, &depth, false);
        let camera = card.input(&camera_of(rows(), [1.5, 0.0]));
        const GUARD: u32 = 0x5a5a_5a5a;
        for (tile, sets) in super::super::GRIDS {
            let (mut records, tiles, probes) = base_records(3.0, 127 | (127 << 16), (tile, sets));
            let before = records.clone();
            records.extend([GUARD; 3 * 1024]);
            let records_d = card.buffer(&bytes32(&records));
            let (cpu, table) = card.pass.table(&card.device);
            // SAFETY: a slot of our heap; a live texture.
            unsafe { card.device.CreateShaderResourceView(&depth_t, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu }) };
            let mut c = [0u32; CONSTANTS as usize];
            c[2] = W;
            c[3] = H;
            c[4] = probes;
            c[5] = tiles;
            c[16] = tile;
            c[23] = sets;
            // SAFETY: live buffers.
            let gpu = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
            card.go(table, &[(P_CAMERA, gpu(&camera)), (P_RECORDS, gpu(&records_d))], &c, &place, tiles.div_ceil(64));
            card.run();
            let after: Vec<u32> = card.read(&records_d, 0, 4 * records.len() as u64).chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
            let across = W.div_ceil(tile);
            for p in 0..probes {
                let at = 3 * p as usize;
                let (t, set) = (p % tiles, p / tiles);
                if set == 0 {
                    assert_eq!(after[at], before[at] | 0x8000_0000, "grid {tile}/{sets}: base probe {p}");
                    assert_eq!(after[at + 1..at + 3], before[at + 1..at + 3], "grid {tile}/{sets}: base probe {p}");
                    continue;
                }
                let k = set - 1;
                let want = [(t % across) * 32 + 8 + (k & 1) * 16, (t / across) * 32 + 8 + (k >> 1) * 16];
                assert_eq!([after[at] & 0x1fff, (after[at] >> 13) & 0x1fff], want, "grid {tile}/{sets}: probe {p}");
                assert!((f32::from_bits(after[at + 1]) - (6.0 + 3.0 * k as f32)).abs() < 0.01, "grid {tile}/{sets}: probe {p}'s depth {}", f32::from_bits(after[at + 1]));
            }
            assert!(after[3 * probes as usize..].iter().all(|w| *w == GUARD), "grid {tile}/{sets}: written past its probes");
        }
    }

    /// The luminance that makes the title's curve give `w` at base `base` (exposure `e`), by bisection.
    fn light_for(w: f32, base: f32, e: f32) -> f32 {
        let f = w / (base * TITLE[3]);
        let (mut lo, mut hi) = (1e-4f32.ln(), 1e7f32.ln());
        for _ in 0..100 {
            let mid = 0.5 * (lo + hi);
            if curve(mid.exp(), e, TITLE) < f { lo = mid } else { hi = mid }
        }
        (0.5 * (lo + hi)).exp()
    }

    /// On the card: the title's curve (`cache_curve`) gives the checks by hand at luminance 50 (0.0227, 0.0162 and
    /// 0.00117 at exposures 0, 0.022 and 1) and the CPU's values, the floor for a low light, and W 0.70 at base 50 for
    /// the light that makes it; W 2.66 at base 50 is past the most any light gives at exposure 0.0215 (the curve's
    /// top), and is reached at a lower exposure. Then the emitters' program on a store of two
    /// held cells: an adaptive emitter of the direct form at one takes the other's light, two cells off (L00 x Y00 x 8),
    /// not its own cell's (left out: its own screen and the hand); one of the
    /// record form where no cell is held the room's mean (as irradiance, L00 x pi Y00 x 8), each its W by the curve
    /// times the title's W over its floor; one not adaptive and one whose W the title lit itself keep theirs; outside,
    /// all keep theirs. The W is written on each of 8 frames in a row with the store unchanged.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored worldcache"]
    fn the_emitters_take_the_titles_curve_of_the_store() {
        let text = super::super::source_with(false, false, &["WORLD_CACHE"]);
        let card = Card::new();
        let [curve_p, emit_p] = [s!("cache_curve"), s!("cache_emitters")].map(|e| card.pso(&text, e));
        let e = 0.0215f32;
        let l07 = light_for(0.70, 50.0, e);
        let top = 50.0 * TITLE[3] * curve(1e12, e, TITLE);
        // The exposure under which W 2.66 is reached (bisection on E), and the light then.
        let (mut lo, mut hi) = (0.0f32, e);
        for _ in 0..60 {
            let mid = 0.5 * (lo + hi);
            if 50.0 * TITLE[3] * curve(1e12, mid, TITLE) >= 2.66 { lo = mid } else { hi = mid }
        }
        let l266 = light_for(2.66, 50.0, 0.5 * lo);
        println!(
            "at exposure {e}, base 50: W 0.70 takes L {l07:.4}, the reference W 0.25246 L {:.4}; the most W is {top:.4} (W 2.66 not reached); W 2.66 needs exposure under {lo:.5} (at half that, L {l266:.3})",
            light_for(0.25246, 50.0, e)
        );
        assert!(top < 2.66 && top > 0.70, "the curve's top at base 50: {top}");
        let pairs = [(50.0f32, 0.0f32), (50.0, 0.022), (50.0, 1.0), (0.001, e), (l07, e), (l266, 0.5 * lo), (1.0, e), (1e12, e)];
        let pairs_b = card.buffer(&bytes32(&pairs.iter().flat_map(|(l, x)| [l.to_bits(), x.to_bits()]).collect::<Vec<u32>>()));
        let out_b = card.buffer(&vec![0u8; 256]);
        let (_, table) = card.pass.table(&card.device);
        // SAFETY: live buffers.
        let gpu = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
        let mut c = [0u32; CONSTANTS as usize];
        c[1] = pairs.len() as u32;
        for k in 0..5 {
            c[4 + k] = TITLE[k].to_bits();
        }
        card.go(table, &[(P_RECORDS, gpu(&pairs_b)), (P_MEANS, gpu(&out_b))], &c, &curve_p, 1);
        card.run();
        let got: Vec<f32> = card.read(&out_b, 0, pairs.len() as u64 * 4).chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        println!("the curve on the card: {got:?}");
        for (i, &(l, x)) in pairs.iter().enumerate() {
            let want = curve(l, x, TITLE);
            assert!((got[i] - want).abs() <= 1e-4 * want.max(1e-3), "L {l}, E {x}: card {}, CPU {want}", got[i]);
        }
        for (i, want) in [0.0227f32, 0.0162, 0.00117].iter().enumerate() {
            assert!((got[i] - want).abs() <= 0.01 * want, "the check by hand {i}: {} against {want}", got[i]);
        }
        assert!(TITLE[3] * got[3] < TITLE[2], "the low light is not at the floor");
        for (i, w) in [(4usize, 0.70f32), (5, 2.66)] {
            let back = 50.0 * TITLE[2].max(TITLE[3] * got[i]);
            assert!((back - w).abs() <= 0.005 * w, "W {w} not reached: {back}");
        }

        // The emitters' program. Set A: 0 adaptive direct form at a held cell, 1 adaptive record form where none is
        // held, 2 not adaptive, 3 adaptive but lit by the title; set B none.
        let (k, room) = (2.0f32, [0.05f32, 0.04, 0.03]);
        let held_l00 = [0.6f32, 0.5, 0.4];
        let at_held = [101.5f32, -36.5, 1.5];
        let elsewhere = [95.5f32, -45.5, 3.5];
        let base = 50.0f32;
        let floor_w = base * TITLE[2];
        let mut records = vec![0u8; 4 * 128];
        let mut put = |i: usize, at: usize, v: u32| records[i * 128 + at..i * 128 + at + 4].copy_from_slice(&v.to_le_bytes());
        for (i, (pos, mode, sel)) in [(at_held, 0x320u32, -1i32), (elsewhere, 0x386, 1), (at_held, 0x220, -1), (elsewhere, 0x320, -1)].iter().enumerate() {
            for j in 0..3 {
                put(i, 4 * j, pos[j].to_bits());
            }
            put(i, 0x2c, base.to_bits());
            put(i, 0x40, *mode);
            put(i, 0x44, *sel as u32);
        }
        let title_w = [floor_w, floor_w, 7.0, 0.5];
        let table_words: Vec<u32> = title_w.iter().flat_map(|w| [1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits(), w.to_bits()]).collect();
        let mut store_bytes = vec![0u8; STORE_BYTES as usize];
        store_head(&mut store_bytes);
        // The emitter's own cell holds a bright light (its own screen and the hand: left out), the ring two cells off
        // the light the emitter takes.
        let ring = [at_held[0] + 2.0, at_held[1], at_held[2]];
        for (place, l00) in [(at_held, [6.0f32, 5.0, 4.0]), (ring, held_l00)] {
            let (slot, tag) = world_slot(place);
            let h = |v: f32| u32::from(half_bits(v));
            let sb = slot * STORE_SLOT as usize;
            store_bytes[sb..sb + 4].copy_from_slice(&(h(l00[0]) | h(l00[1]) << 16).to_le_bytes());
            store_bytes[sb + 4..sb + 8].copy_from_slice(&h(l00[2]).to_le_bytes());
            store_bytes[sb + 56..sb + 60].copy_from_slice(&tag[0].to_le_bytes());
            store_bytes[sb + 60..sb + 64].copy_from_slice(&(tag[1] | 5 << 17).to_le_bytes());
        }
        let sky_with = |counted: u32| {
            let mut s = vec![0u8; SKY_BYTES as usize];
            let words = [room[0].to_bits(), room[1].to_bits(), room[2].to_bits(), 100, counted];
            for (i, w) in words.iter().enumerate() {
                s[256 + 4 * i..260 + 4 * i].copy_from_slice(&w.to_le_bytes());
            }
            s[256 + 72..256 + 76].copy_from_slice(&k.to_bits().to_le_bytes());
            s
        };
        let exposure_t = card.texture(1, 1, DXGI_FORMAT_R32_FLOAT, 4, &e.to_le_bytes(), false);
        let records_b = card.input(&records);
        let counts_b = card.input(&bytes32(&[4, 0]));
        let store = card.buffer(&store_bytes);
        let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let mut ce = [0u32; CONSTANTS as usize];
        ce[0] = 10;
        ce[1] = 4;
        ce[2] = 0;
        for k in 0..5 {
            ce[4 + k] = TITLE[k].to_bits();
        }
        for k in 0..3 {
            ce[12 + k] = EYE[k].to_bits();
        }
        ce[21] = WC_READ;
        let run = |counted: u32, frame: u32| -> (Vec<f32>, Vec<f32>) {
            let mut ce = ce;
            ce[0] = frame;
            let table_a = card.buffer(&bytes32(&table_words));
            let table_b = card.buffer(&vec![0u8; 256]);
            let sky = card.buffer(&sky_with(counted));
            let (cpu, t) = card.pass.table(&card.device);
            // SAFETY: a slot of our heap; a live texture.
            unsafe {
                card.device.CreateShaderResourceView(&exposure_t, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (2 * card.pass.step) as usize });
            }
            let views = [
                (P_LAMPS, gpu(&records_b)),
                (P_COLOURS, gpu(&records_b)),
                (P_K_BEFORE, gpu(&counts_b)),
                (P_TARGET, gpu(&table_a)),
                (P_FLAGS, gpu(&table_b)),
                (P_WORDS, gpu(&store)),
                (P_SKY, gpu(&sky)),
            ];
            card.go(t, &views, &ce, &emit_p, 2);
            card.run();
            let floats = |b: Vec<u8>| b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect::<Vec<f32>>();
            (floats(card.read(&table_a, 0, 64)), floats(card.read(&sky, EMITTED_AT, 16)))
        };
        let (w, l) = run(150, 10);
        let l0 = lum(held_l00) * 0.282095 * 8.0;
        let l1 = lum(room) * k * 0.125 * 4.0 * std::f32::consts::PI * 0.282095 * 0.886227 * 8.0;
        let w_of = |l: f32| floor_w / TITLE[2] * TITLE[2].max(TITLE[3] * curve(l, e, TITLE));
        println!("inside: W {:?}, L {l:?}; want L {l0:.5} {l1:.5}, W {:.5} {:.5}", [w[3], w[7], w[11], w[15]], w_of(l0), w_of(l1));
        assert!((l[0] - l0).abs() <= 0.005 * l0 && (l[1] - l1).abs() <= 0.005 * l1, "L {l:?}");
        assert!((w[3] - w_of(l0)).abs() <= 0.005 * w_of(l0), "the direct form's W {}", w[3]);
        assert!((w[7] - w_of(l1)).abs() <= 0.005 * w_of(l1), "the record form's W {}", w[7]);
        assert!(w[11] == 7.0 && w[15] == 0.5, "a W not ours changed: {w:?}");
        assert!(w[0] == 1.0 && w[1] == 2.0 && w[2] == 3.0, "the other components changed: {w:?}");
        // Every one of 8 frames in a row, the title's table written afresh each frame, the store as it is.
        for frame in 11..19 {
            let (w, _) = run(150, frame);
            assert!((w[3] - w_of(l0)).abs() <= 0.005 * w_of(l0) && (w[7] - w_of(l1)).abs() <= 0.005 * w_of(l1), "frame {frame}: W {w:?}");
        }
        let (w, l) = run(300, 19);
        println!("outside: W {:?}, L {l:?}", [w[3], w[7], w[11], w[15]]);
        assert!(w[3] == floor_w && w[7] == floor_w && w[11] == 7.0 && w[15] == 0.5, "outside a W changed: {w:?}");
        assert!(l[0] == -1.0 && l[1] == -1.0, "outside L {l:?}");
    }

    /// On the card with synthetic data, the loop probe -> store -> probe converges and brightens nothing: a wall 3 m
    /// ahead lit one colour (last frame's light), our probes 1.5 m ahead facing it inside a room, so some of their rays
    /// reach the wall and the rest leave the screen and are answered from the store. Frame after frame the stored light
    /// settles: from above (the first frame takes the probes' hits' mean for every ray) it falls, never past where it
    /// started, by smaller and smaller steps, to a level under the wall's; lit four times as bright it rises to about four
    /// times that level and never past the wall's light.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored worldcache"]
    fn the_store_loop_converges() {
        let text = super::super::source_with(false, false, &["WORLD_CACHE"]);
        let card = Card::new();
        let [trace_p, room, fill] = [s!("trace"), s!("cache_room"), s!("cache_fill")].map(|e| card.pso(&text, e));
        // Probes 1.5 m ahead, normal +y (away from the camera, toward the wall).
        let (records, tiles, probes) = base_records(1.5, 127 | (255 << 8) | (127 << 16), (32, 4));
        let (k, eighth) = (2.0f32, 0.125f32);
        let cells0 = NXY * NXY * NZ;
        let sh_probes = cells0;
        let sh = card.buffer(&vec![0u8; (sh_probes * 56) as usize]);
        let store = card.buffer(&vec![0u8; STORE_BYTES as usize]);
        let records_d = card.buffer(&bytes32(&records));
        let means_d = card.buffer(&vec![0u8; (probes * 4) as usize]);
        let flags_d = card.buffer(&vec![0u8; (probes * 4) as usize]);
        let sky_d = card.buffer(&vec![0u8; SKY_BYTES as usize]);
        let stencil: Vec<u8> = bytes32(&(0..W * H).flat_map(|_| [0u32, INTERIOR_BITS]).collect::<Vec<u32>>());
        let stencil_t = card.texture(W, H, DXGI_FORMAT_R32G32_UINT, 8, &stencil, false);
        // The wall: depth 0.5 everywhere, 3 m with depth terms (1.5, 0).
        let depth: Vec<u8> = (0..W * H).flat_map(|_| 0.5f32.to_le_bytes()).collect();
        let depth_t = card.texture(W, H, DXGI_FORMAT_R32_FLOAT, 4, &depth, false);
        let image_w = 256u32;
        let image_h = (probes / (image_w / 8)) * 8;
        let image_t = card.texture(image_w, image_h, DXGI_FORMAT_R32_UINT, 4, &vec![0u8; (image_w * image_h * 4) as usize], true);
        let (hw, hh) = (W / 2, H / 2);
        let lit = |c: f32| -> ID3D12Resource {
            let h = |v: f32| half_bits(v).to_le_bytes();
            let texel: Vec<u8> = [h(c), h(0.8 * c), h(0.6 * c), h(1.0)].concat();
            card.texture(hw, hh, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &texel.repeat((hw * hh) as usize), true)
        };
        let k_b = card.input(&bytes32(&[k.to_bits(), (1.0 / k).to_bits(), 8.0f32.to_bits(), eighth.to_bits()]));
        let consts_b = card.input(&consts());
        let globals_b = card.input(&globals());
        let camera_b = card.input(&camera_of(rows(), [1.5, 0.0]));
        // Every cell of the finest level has a probe of the title's.
        let mut vt = vec![u32::MAX; CELLS as usize];
        for (cell, v) in vt.iter_mut().enumerate().take(cells0 as usize) {
            *v = cell as u32;
        }
        let vt_b = card.input(&bytes32(&vt));
        let (cpu, table) = card.pass.table(&card.device);
        let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * card.pass.step) as usize };
        let mut history = lit(1.0);
        // SAFETY: slots of our heap; live textures.
        let views_of = |history: &ID3D12Resource| unsafe {
            card.device.CreateShaderResourceView(&depth_t, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
            card.device.CreateShaderResourceView(&stencil_t, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            card.device.CreateUnorderedAccessView(&image_t, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
            card.device.CreateUnorderedAccessView(history, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
        };
        views_of(&history);
        let mut c = [0u32; CONSTANTS as usize];
        c[2] = W;
        c[3] = H;
        c[4] = probes;
        c[5] = tiles;
        c[16] = 32;
        c[23] = 4;
        c[6] = 1;
        c[7] = 1;
        c[8] = 16;
        c[9] = 6.0f32.to_bits();
        c[10] = hw;
        c[11] = hh;
        c[12] = INTERIOR_BITS;
        c[18] = CELLS;
        c[19] = sh_probes;
        c[21] = WC_READ;
        // SAFETY: live buffers.
        let gpu = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
        let common = [
            (P_CAMERA, gpu(&camera_b)),
            (P_K_NOW, gpu(&k_b)),
            (P_K_BEFORE, gpu(&k_b)),
            (P_RECORDS, gpu(&records_d)),
            (P_MEANS, gpu(&means_d)),
            (P_FLAGS, gpu(&flags_d)),
            (P_SKY, gpu(&sky_d)),
            (P_LAMPS, gpu(&vt_b)),
            (P_COLOURS, gpu(&consts_b)),
            (P_GLOBALS, gpu(&globals_b)),
        ];
        let mut traced = common.to_vec();
        traced.push((P_TARGET, gpu(&store)));
        let mut filled = common.to_vec();
        filled.push((P_WORDS, gpu(&store)));
        filled.push((P_TARGET, gpu(&sh)));
        // The store's light: the mean luminance of the L00 of the slots that hold light, and the largest.
        let level = || -> (f32, f32, usize) {
            let b = card.read(&store, 0, u64::from(cells0) * STORE_SLOT);
            let (mut sum, mut most, mut n) = (0f32, 0f32, 0usize);
            for slot in b.chunks_exact(STORE_SLOT as usize) {
                if (u32::from_le_bytes([slot[60], slot[61], slot[62], slot[63]]) >> 16) & 1 == 0 {
                    continue;
                }
                let h = halves(&slot[..6]);
                let l = 0.2126 * h[0] + 0.7152 * h[1] + 0.0722 * h[2];
                sum += l;
                most = most.max(l);
                n += 1;
            }
            (if n > 0 { sum / n as f32 } else { 0.0 }, most, n)
        };
        let frames = |n: u32| {
            for _ in 0..n {
                card.go(table, &traced, &c, &trace_p, probes);
                card.go(table, &filled, &c, &room, 1);
                card.go(table, &filled, &c, &fill, CELLS.div_ceil(64));
            }
            card.run();
        };
        // The wall's light in the cache's units (L00 of a constant radiance of the wall's luminance).
        let wall = |c: f32| (0.2126 + 0.7152 * 0.8 + 0.0722 * 0.6) * c * k * eighth * 4.0 * std::f32::consts::PI * 0.282095;
        let mut seen = Vec::new();
        frames(1);
        seen.push(level());
        for _ in 0..15 {
            frames(20);
            seen.push(level());
        }
        println!("from above, every 20 frames (mean, largest, slots): {seen:?}; the wall's {}", wall(1.0));
        let start = seen[0].0;
        assert!(seen[0].2 > 0, "slots hold light");
        for w in seen.windows(2) {
            assert!(w[1].0 <= w[0].0 * 1.002, "it rose: {w:?}");
            assert!(w[1].1 <= seen[0].1 * 1.002, "a slot passed the start: {w:?}");
        }
        let steps: Vec<f32> = seen.windows(2).map(|w| (w[0].0 - w[1].0).abs()).collect();
        assert!(steps[steps.len() - 1] <= 0.25 * steps[0] + 1e-4, "it does not settle: {steps:?}");
        assert!(steps[steps.len() - 1] <= 0.01 * seen[seen.len() - 1].0 + 1e-4, "not settled: {steps:?}");
        let settled = seen[seen.len() - 1].0;
        assert!(settled < start && settled <= wall(1.0) * 1.01, "settled at {settled}, the wall's {}", wall(1.0));

        // Lit four times as bright: it rises to about four times, never past the wall's.
        history = lit(4.0);
        views_of(&history);
        let mut up = vec![level()];
        for _ in 0..15 {
            frames(20);
            up.push(level());
        }
        println!("from below, every 20 frames: {up:?}; the wall's {}", wall(4.0));
        for w in up.windows(2) {
            assert!(w[1].0 >= w[0].0 * 0.998, "it fell: {w:?}");
            assert!(w[1].1 <= wall(4.0) * 1.01, "past the wall's light: {w:?}");
        }
        let high = up[up.len() - 1].0;
        assert!((high / settled - 4.0).abs() <= 0.1, "four times: {high} against {settled}");
    }

    /// A float as a half's bits (for the test's textures; values well inside the half's range).
    pub(in crate::screenprobes) fn half_bits(v: f32) -> u16 {
        let b = v.to_bits();
        let sign = ((b >> 16) & 0x8000) as u16;
        let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
        if v == 0.0 {
            return sign;
        }
        let m = ((b >> 13) & 0x3ff) as u16;
        sign | ((e as u16) << 10) | m
    }

    /// The history fill's rounds over `w` x `h` images; what the last `fill` works out for each pixel (light,
    /// count) and what the images hold after the last `back`.
    fn history_filled(card: &Card, w: u32, h: u32, light: &[u8], counts: &[u8], depth: &[u8], far: bool, rooms: Option<&[u8]>) -> (Vec<u8>, Vec<u8>) {
        let text = format!("{}\n{}", super::super::histfill::SOURCE, r#"
            [numthreads(8, 8, 1)]
            void inspect(uint3 id : SV_DispatchThreadID) {
                if (id.x < width && id.y < height) words.Store2((id.y * width + id.x) * 8, uint2(light[id.xy], counts[id.xy]));
            }"#);
        let (fill, back, inspect) = (card.pso(&text, s!("fill")), card.pso(&text, s!("back")), card.pso(&text, s!("inspect")));
        let light = card.texture(w, h, DXGI_FORMAT_R32_UINT, 4, light, true);
        let counts = card.texture(w, h, DXGI_FORMAT_R8_UINT, 1, counts, true);
        let depth = card.texture(w, h, DXGI_FORMAT_R16_FLOAT, 2, depth, true);
        // The title's mark of a room's inside (its stencil), where given.
        let none = vec![0u8; (w * h * 8) as usize];
        let rooms_t = card.texture(w, h, DXGI_FORMAT_R32G32_UINT, 8, rooms.unwrap_or(&none), false);
        let bytes = (w * h * 8) as usize;
        let (worked, after) = (card.buffer(&vec![0; bytes]), card.buffer(&vec![0; bytes]));
        let (cpu, table) = card.pass.table(&card.device);
        let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * card.pass.step) as usize };
        let mut c = [0u32; CONSTANTS as usize];
        (c[0], c[1], c[2]) = (w, h, 3);
        // SAFETY: slots of the test's heap; textures and buffers live through the readback; an open list.
        unsafe {
            card.device.CreateUnorderedAccessView(&light, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
            card.device.CreateUnorderedAccessView(&counts, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R8_UINT)), at(4));
            card.device.CreateUnorderedAccessView(&depth, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16_FLOAT)), at(8));
            card.device.CreateShaderResourceView(&rooms_t, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            let rounds = (0..super::super::histfill::ROUNDS).flat_map(|i| [(&fill, &worked, far && i == 0), (&back, &worked, false)]);
            for (pso, words, far) in rounds.chain([(&inspect, &after, false)]) {
                c[3] = if far { 1 + u32::from(rooms.is_some()) } else { 0 };
                bind(&card.list, &card.pass, table, &[(P_WORDS, words.GetGPUVirtualAddress())]);
                card.list.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                card.list.SetPipelineState(pso);
                card.list.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
                card.uav_barrier();
            }
        }
        // The buffers leave their unordered-access use with the run, before they are copied from.
        card.run();
        (card.read(&worked, 0, bytes as u64), card.read(&after, 0, bytes as u64))
    }

    /// Ground a body uncovered (a short history beside a long one at the same depth) takes the long one's light
    /// and count; settled ground, the body, ground at another depth and ground with no longer-lived neighbour stay.
    /// (On the system's software device, with the plain tests: a fill that does nothing shows nowhere else but in play.)
    #[test]
    fn uncovered_ground_takes_its_neighbours_history() {
        let card = Card::software();
        let (w, h) = (96u32, 64u32);
        let e5 = |v: u32| v | (v << 9) | (v << 18) | (23 << 27); // v / 2 in each channel, as the encoder writes it for v of 256..512
        let (settled, fresh, body, far) = (e5(400), e5(300), e5(270), e5(500));
        let near = half_bits(10.0).to_le_bytes();
        let away = half_bits(30.0).to_le_bytes();
        let mut light = Vec::new();
        let mut counts = Vec::new();
        let mut depth = Vec::new();
        // Columns 0..64: ground at 10 with a body (class bits set) at 20..30 x 20..40 and the strip it uncovered
        // at 30..40. Columns 64..96: ground at 30, all of it with a short history.
        let kind = |x: u32, y: u32| -> (u32, u8, [u8; 2]) {
            if x >= 64 {
                (far, 2, away)
            } else if (20..30).contains(&x) && (20..40).contains(&y) {
                (body, 0x40 | 15, near)
            } else if (30..40).contains(&x) && (20..40).contains(&y) || (20..64).contains(&x) && y >= 44 {
                // (and a strip wider than one reach, along the bottom)
                (fresh, 2, near)
            } else {
                (settled, 0x20 | 15, near)
            }
        };
        for y in 0..h {
            for x in 0..w {
                let (l, c, d) = kind(x, y);
                light.extend_from_slice(&l.to_le_bytes());
                counts.push(c);
                depth.extend_from_slice(&d);
            }
        }
        let (worked, after) = history_filled(&card, w, h, &light, &counts, &depth, false, None);
        // (What the last round worked out: the counts, and the light where it changed one.)
        for (w, a) in worked.chunks_exact(8).zip(after.chunks_exact(8)) {
            assert!(w[4..] == a[4..] && (w[..4] == [0; 4] || w[..4] == a[..4]), "what the fill works out is what the images hold");
        }
        let word = |x: u32, y: u32, k: usize| {
            let i = ((y * w + x) * 8) as usize + 4 * k;
            u32::from_le_bytes(after[i..i + 4].try_into().unwrap())
        };
        for y in 0..h {
            for x in 0..w {
                let (l, c, _) = kind(x, y);
                if c == 2 && x < 64 {
                    assert_eq!((word(x, y, 0), word(x, y, 1)), (settled, 15), "uncovered ground at {x},{y}");
                } else {
                    assert_eq!((word(x, y, 0), word(x, y, 1)), (l, u32::from(c)), "left as it was at {x},{y}");
                }
            }
        }
    }

    /// The road a vehicle 600 pixels wide uncovers at speed, seen from above on a slanted road beside a wall lit
    /// otherwise: its middle is past the reach of the rounds of 32 pixels, and with the far round takes the road's light
    /// and count everywhere, never the wall's; the wall and the vehicle stay as they were.
    #[test]
    #[ignore = "needs a D3D12 device with R8_UINT and R16_FLOAT typed UAV loads"]
    fn a_wide_strip_of_road_takes_the_roads_history() {
        let card = Card::new();
        let (w, h) = (1920u32, 640u32);
        let e5 = |v: u32| v | (v << 9) | (v << 18) | (23 << 27);
        let (road, fresh, body, wall) = (e5(400), e5(260), e5(270), e5(500));
        // The vehicle over the top 100 rows, the 240 below it uncovered; the wall stands left of column 500.
        let kind = |x: u32, y: u32| -> (u32, u8) {
            let behind = (660..1260).contains(&x);
            match (x, y) {
                (..500, _) => (wall, 15),
                (_, ..100) if behind => (body, 0x40 | 15),
                (_, 100..340) if behind => (fresh, 1),
                _ => (road, 15),
            }
        };
        // 1/depth is linear over each plane: the road from 6.7 m at the top to 4 m at the bottom, the wall across it, its face 40 cm nearer (what lies within 3% of the depth of the plane counts as on it).
        let z = |x: u32, y: u32| {
            let row = 0.15 + 0.1 * y as f32 / h as f32;
            1.0 / if x < 500 { row + 0.02 + 0.0006 * (500 - x) as f32 } else { row }
        };
        let (mut light, mut counts, mut depth) = (Vec::new(), Vec::new(), Vec::new());
        for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
            let (l, c) = kind(x, y);
            light.extend_from_slice(&l.to_le_bytes());
            counts.push(c);
            depth.extend_from_slice(&half_bits(z(x, y)).to_le_bytes());
        }
        let marked = |bit: u32| -> Vec<u8> { (0..w * h).flat_map(|_| [0u32, bit]).flat_map(u32::to_le_bytes).collect() };
        let filled = |far: bool, bit: u32| -> Vec<[u32; 2]> {
            let (_, after) = history_filled(&card, w, h, &light, &counts, &depth, far, Some(&marked(bit)));
            after.chunks_exact(8).map(|b| [0, 4].map(|k| u32::from_le_bytes(b[k..k + 4].try_into().unwrap()))).collect()
        };
        let (near, far) = (filled(false, 0), filled(true, 0));
        assert!(filled(true, INTERIOR_BITS) == near, "inside a room the far round is a near one");
        assert_eq!(near[(110 * w + 960) as usize], [fresh, 1], "the middle is out of the near rounds' reach");
        for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
            let (l, c) = kind(x, y);
            let expected = if c == 1 { [road, 15] } else { [l, u32::from(c)] };
            assert_eq!(far[(y * w + x) as usize], expected, "at {x},{y}");
        }
    }

    /// The fill on recorded images of a resolve, for a comparison outside: `LARP_TEST_HISTORY_FILL` names a folder
    /// with `light.bin` (32 bits a pixel), `counts.bin` (8) and `depth.bin` (16), 1920 x 1072; `filled.bin` is
    /// written there (light and count, 32 bits each).
    #[test]
    #[ignore = "needs a D3D12 device and recorded images"]
    fn history_fill_on_recorded_images() {
        let Ok(folder) = std::env::var("LARP_TEST_HISTORY_FILL") else { return };
        let folder = std::path::Path::new(&folder);
        let read = |name: &str| std::fs::read(folder.join(name)).expect("an image");
        let (w, h) = (1920u32, 1072u32);
        let card = Card::new();
        let (worked, after) = history_filled(&card, w, h, &read("light.bin"), &read("counts.bin"), &read("depth.bin"), std::env::var("LARP_PROBE_FILL_FAR").is_ok(), None);
        assert_eq!(worked, after);
        std::fs::write(folder.join("filled.bin"), &after).expect("written");
    }
}
