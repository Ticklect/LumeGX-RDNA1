//! The title's world irradiance cache fed from our probes (`LARP_PROBE_WORLD_CACHE=1`, off when not set).
//!
//! Without ray queries the title's own trace of the screen probes is left out, and with it the marks it made in
//! the world cache: the cache then holds a few dozen probes about the title's own sample points, all of them lit
//! by the sky (their rays all miss). The emitters that read the cache at their own place (the phone's screen, the
//! direct form of `LightMixOutputCS_Scene_Emitters`) find no probe indoors and fall to their floor.
//!
//! With the switch:
//! - **marks**, at the dispatch of `CS_LightMixer_ActivateIrradianceCache`, before it: for each of our probe
//!   records, the cell corner about the probe's point that faces the camera most is marked wanted (64) in the
//!   cache's activation, as the title's trace marks it; the title then gives those cells probes in this frame's
//!   virtual table;
//! - **fill**, at the end of our trace (the probes' spatial filter dispatch, after `SampleIrradianceCache` of the
//!   same frame has read the cache): every cell of that virtual table with a probe gets our light as the probe's
//!   L2 SH (`screenprobes_cache.hlsli`). A cell on screen near one of our probes inside a room takes that probe's
//!   texels; one off screen, behind the camera or hidden, what the store keeps for it (below), else inside a room the
//!   room's mean light as L0 alone; outside the title's value is kept. The title's units: its SH is the scene's
//!   radiance / 8 (the shading writes x 1/8, the integration reads x 8 and writes x 1/8, the emitters read x 8);
//!   ours is the scene's x 1/k, so cache = ours x k / 8
//!   (k and 1/8 from the 16-byte buffer our trace reads).
//!
//! - **one store**: what our probes give a cell is kept in a store of ours, a slot for each of the title's cells at the
//!   cell's world index wrapped and tagged with the world cell, so it stays where it is in the world whatever probe
//!   the title gives the cell (its virtual table moves a probe with its cell as the window scrolls, and gives a freed
//!   probe to another cell: a slot answers only for the cell it names). A cell seen again blends its new light into
//!   what is kept (`WC_BLEND`); a cell off screen takes what is kept, else inside the mean of its kept neighbours, else
//!   the room's mean; outside the title's value stays. The trace's rays of probes inside that reach nothing on
//!   screen read the store along them (`wc_ray`) in place of the room's level: the last cell holding light before the
//!   first solid cell of the occupancy grid, times the room's mean colour (what a surface there sends back of the light
//!   reaching it). The store needs the camera's world position (the title's frame constants, kept with the switch).
//!
//! Why the room cannot brighten round the loop probe -> store -> probe: the store only answers rays that reached
//! nothing on screen, and a texel it answers takes rho x the mean light at the cell, rho <= 0.8 (the room's mean
//! colour, held as the lamps' level holds it), so each turn of the loop passes on at most rho of what it got; with m
//! the share of a probe's rays the store answers, a cell's light L goes to (1 - m) H + m (rho L + O) (H the hits, O
//! the openings added on top), whose fixed point (1 - m) H + m O over (1 - m rho) is bounded by H + O over 1 - rho and is
//! reached geometrically (rate m rho) from above or below; the card test `the_store_loop_converges` runs it.
//!
//! The cache's buffers are taken to be a pair that changes places each frame (no frame writes the pair the emitters
//! read, and each rebuilds the other): the emitters of the next frame then read the table and SH this frame's
//! `SampleIrradianceCache` read. `LARP_PROBE_WORLD_CACHE_LOG=1` says once a second what was marked and written, and
//! whether the emitters read the buffer filled.
//!
//! Without the switch nothing is watched or recorded, and the pass's text (so every program of it) is as before.

use super::*;

/// `CS_LightMixer_ActivateIrradianceCache`: its activation (t1+0, a byte a cell) and the cache's constants (t0+20).
pub(super) const ACTIVATE_CACHE: &str = "741447eb077ae6d3";
/// `CS_LightMixer_SampleIrradianceCache`: the virtual table (t0+22), the probes' SH (t0+8) and the constants (t0+20).
pub(super) const SAMPLE_CACHE: &str = "b957ea3d24638c72";
/// `LightMixOutputCS_Scene_Emitters`: the probes' SH it reads (t0+37), for the log.
pub(super) const EMITTERS: &str = "6a62009bc6a4146e";

/// The root parameter of u7, which the trace no longer reads: the activation or the SH written.
pub(super) const P_TARGET: u32 = 12;
/// The cache's constants: as many bytes as its programs read (to 0x734).
const CONSTS_BYTES: u64 = 0x740;
/// A probe of the cache's SH.
const SH_BYTES: u64 = 56;
/// Where the log's counts are in our sky buffer (`WC_AT` of the shader), and how many bytes.
const COUNTS_AT: u64 = 256;
const COUNTS_BYTES: u64 = 68;
/// The counts set to zero each second: the words from byte 20 of them on.
const COUNTS_ZEROED: u32 = 12;

/// The store's slots (one for each of the title's 32 x 32 x 32 x 5 cells), their bytes, and the levels after them
/// (`WC_SLOTS`, `WC_SLOT`, `WC_HEAD` of the shader).
const STORE_SLOTS: u64 = 163_840;
const STORE_SLOT: u64 = 64;
const STORE_BYTES: u64 = STORE_SLOTS * STORE_SLOT + 512;
/// The bits of the trace's constant 21 (`screenprobes_cache_trace.hlsli`): the store is bound and the camera's world
/// position known; the log counts the rays the store answers.
pub(super) const WC_READ: u32 = 1;
const WC_COUNT_RAYS: u32 = 2;

/// Whether `value` turns the switch on.
fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// The switch alone (the pass's text follows it).
pub(super) fn switched() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(std::env::var("LARP_PROBE_WORLD_CACHE").ok().as_deref()))
}

/// Whether the cache is fed: the switch, with our trace of the probes.
pub(crate) fn on() -> bool {
    static SAID: std::sync::Once = std::sync::Once::new();
    let on = switched() && fast() && trace();
    if on {
        SAID.call_once(|| tracing::info!("screen probes: the title's world cache is fed from our probes (LARP_PROBE_WORLD_CACHE)"));
    }
    on
}

fn log_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    on() && *ON.get_or_init(|| switch_on(std::env::var("LARP_PROBE_WORLD_CACHE_LOG").ok().as_deref()))
}

/// Whether the views of a dispatch of `hash` are noted, for `on` and `log`.
fn wanted(on: bool, log: bool, hash: &str) -> bool {
    on && (hash == SAMPLE_CACHE || (log && hash == EMITTERS))
}

/// Whether the marks are recorded before a dispatch of `hash`, for `on`.
fn marks_for(on: bool, hash: &str) -> bool {
    on && hash == ACTIVATE_CACHE
}

pub(super) fn watched(hash: &str) -> bool {
    wanted(on(), log_on(), hash)
}

pub(crate) fn marks_wanted(hash: &str) -> bool {
    marks_for(on(), hash)
}

/// Our store of the cache's light (`screenprobes_cache.hlsli`), made once with the switch: zeroed, so no slot holds
/// light until a probe of ours gives it some.
pub(super) fn store(device: &ID3D12Device) -> Option<&'static ID3D12Resource> {
    static STORE: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            if !switched() {
                return None;
            }
            buffer(device, STORE_BYTES)
                .map_err(|e| tracing::warn!(error = %e, "screen probes: the world cache's store could not be made; its cells are not kept (LARP_PROBE_WORLD_CACHE)"))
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
/// hits' mean, then the room's level only where the store gave none, and the counts added at the probe's end. Each
/// place is found once in the text (the test says so), else the text is left as it is; the lines are joined as the
/// text's are.
pub(super) fn trace_part(text: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines = |l: &[&str]| l.join(nl);
    let places: [(String, String); 5] = [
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
    ];
    let mut out = text.to_owned();
    for (from, to) in &places {
        if out.matches(from.as_str()).count() != 1 {
            tracing::error!(place = %from.lines().next().unwrap_or_default(), "screen probes: the world cache's place in the trace is not found once; the trace does not read the store");
            return text.to_owned();
        }
        out = out.replacen(from.as_str(), to, 1);
    }
    out
}

/// What `SampleIrradianceCache` bound this frame.
struct Cache {
    table: Words,
    sh: Words,
    consts: Words,
    frame: u64,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
/// The title address of the SH last filled, and how often the emitters read it or another.
static FILLED: AtomicU64 = AtomicU64::new(0);
static READ_FILLED: AtomicU64 = AtomicU64::new(0);
static READ_OTHER: AtomicU64 = AtomicU64::new(0);
/// The activation's view format as the layer made it (the title's is R8_UINT), for the log.
static ACTIVATION_FORMAT: AtomicU64 = AtomicU64::new(0);

/// The views of `SampleIrradianceCache` or of the emitters ([`watched`]).
pub(super) fn noted(hash: &str, views: &Views) {
    if hash == EMITTERS {
        if let Some(sh) = words(views, 0, 37, false) {
            let filled = FILLED.load(Relaxed);
            if filled != 0 {
                (if sh.address == filled { &READ_FILLED } else { &READ_OTHER }).fetch_add(1, Relaxed);
            }
        }
        return;
    }
    let table = words(views, 0, 22, false).filter(|w| w.len >= 4 && w.len % 4 == 0);
    let sh = words(views, 0, 8, false).filter(|w| {
        w.len >= SH_BYTES && w.len % SH_BYTES == 0 && w.shadow.host_shape().1.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    });
    let consts = words(views, 0, 20, false).filter(|w| w.len >= CONSTS_BYTES);
    let found = (table.is_some(), sh.is_some(), consts.is_some());
    let mut kept = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *kept = match (table, sh, consts) {
        (Some(table), Some(sh), Some(consts)) => Some(Cache { table, sh, consts, frame: crate::frame::current() }),
        _ => {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Relaxed) < 4 {
                tracing::warn!(table = found.0, sh = found.1, consts = found.2, "screen probes: the world cache's views not all found at its sampling; not fed this frame (LARP_PROBE_WORLD_CACHE)");
            }
            None
        }
    };
}

/// Whether the store is written into the cache before a dispatch of `hash`, for `on`.
fn sampled_for(on: bool, hash: &str) -> bool {
    on && hash == SAMPLE_CACHE
}

pub(crate) fn sampled_wanted(hash: &str) -> bool {
    sampled_for(on(), hash)
}

/// Before a dispatch of `CS_LightMixer_SampleIrradianceCache` ([`sampled_wanted`]): every cell of its virtual table
/// whose store slot holds light, or inside a room every other cell (its kept neighbours, else the room's mean), is
/// written into the probes' SH it is about to read (t0+8, which the title's spatial filter has just rewritten), so the
/// records it makes, which the emitters of the record form read (the phone), carry our light. Whether anything was
/// recorded (the caller then sets the title's pipeline and roots again).
pub(crate) fn sampled(list: &HostList, views: &Views) -> bool {
    let Some(globals) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.globals.clone()) else {
        return false;
    };
    let Some(table) = words(views, 0, 22, false).filter(|w| w.len >= 4 && w.len % 4 == 0) else { return false };
    let Some(sh) = words(views, 0, 8, false).filter(|w| {
        w.len >= SH_BYTES && w.len % SH_BYTES == 0 && w.shadow.host_shape().1.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    }) else {
        return false;
    };
    let Some(consts) = words(views, 0, 20, false).filter(|w| w.len >= CONSTS_BYTES) else { return false };
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let Some(cache) = pass.cache.as_ref() else { return false };
    let Some(store) = store(&host.device) else { return false };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return false };
    let cells = (table.len / 4) as u32;
    let mut constants = [0u32; CONSTANTS as usize];
    constants[18] = cells;
    constants[19] = (sh.len / SH_BYTES) as u32;
    constants[20] = u32::from(log_on());
    constants[21] = WC_READ;
    let (_, t) = pass.table(&host.device);
    crate::cardzones::own(list, "layer: screen probes, world cache before its sampling");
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
            &[(P_LAMPS, table.gpu()), (P_COLOURS, consts.gpu()), (P_GLOBALS, globals.gpu()), (P_TARGET, sh.gpu()), (P_WORDS, store_at), (P_SKY, sky)],
        );
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetPipelineState(&cache[4]);
        l.Dispatch(cells.div_ceil(64), 1, 1);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    sh.shadow.gpu_writes(list, sh.address, sh.len);
    for w in [&table, &sh, &consts, &globals] {
        list.hold_copy(&w.shadow);
    }
    list.keep(store);
    list.keep(&pass.spare);
    list.keep(&pass.sky_mean);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(cells, "screen probes: the store written into the world cache before its sampling (LARP_PROBE_WORLD_CACHE)"));
    true
}

/// Before a dispatch of `CS_LightMixer_ActivateIrradianceCache` ([`marks_wanted`]): our marks recorded into `list`;
/// whether they were (the caller then sets the title's pipeline and roots again).
pub(crate) fn marked(list: &HostList, views: &Views) -> bool {
    let Some((camera, records)) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| (s.camera.clone(), s.records.clone())) else {
        return false;
    };
    let Some(activation) = words(views, 1, 0, true).filter(|w| w.len >= 4 && w.len % 4 == 0) else { return false };
    let Some(consts) = words(views, 0, 20, false).filter(|w| w.len >= CONSTS_BYTES) else { return false };
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let Some(cache) = pass.cache.as_ref() else { return false };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return false };
    if ACTIVATION_FORMAT.load(Relaxed) == 0
        && let Some(v) = view(views, 1, 0)
    {
        ACTIVATION_FORMAT.store(u64::from(crate::descriptor::host::buffer_view_format(v).0 as u32) | 1 << 32, Relaxed);
    }
    let probes = (records.len / 12) as u32;
    let mut constants = [0u32; CONSTANTS as usize];
    constants[0] = crate::frame::current() as u32;
    constants[4] = probes;
    constants[18] = activation.len as u32;
    constants[20] = u32::from(log_on());
    let (_, table) = pass.table(&host.device);
    crate::cardzones::own(list, "layer: screen probes, world cache marks");
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: our live buffer.
    let sky = unsafe { pass.sky_mean.GetGPUVirtualAddress() };
    let l = &list.list();
    // SAFETY: an open list; slots of our heap; live buffers the list holds; our heap, root signature and pipeline.
    unsafe {
        bind(l, pass, table, &[(P_CAMERA, camera.gpu()), (P_RECORDS, records.gpu()), (P_TARGET, activation.gpu()), (P_COLOURS, consts.gpu()), (P_SKY, sky)]);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetPipelineState(&cache[0]);
        l.Dispatch(probes.div_ceil(64), 1, 1);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    activation.shadow.gpu_writes(list, activation.address, activation.len);
    for w in [&camera, &records, &activation, &consts] {
        list.hold_copy(&w.shadow);
    }
    list.keep(&pass.spare);
    list.keep(&pass.sky_mean);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(probes, cells = activation.len, "screen probes: our probes mark the world cache's cells (LARP_PROBE_WORLD_CACHE)"));
    true
}

/// At the end of our trace (`traced_pass`, its views and constants still bound): the cache's cells written our light,
/// where `SampleIrradianceCache` of this frame was seen.
pub(super) fn fill(list: &HostList, pass: &Pass, list7: &ID3D12GraphicsCommandList7) {
    if !on() {
        return;
    }
    let Some(cache) = pass.cache.as_ref() else { return };
    let now = crate::frame::current();
    let Some(c) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|c| now.saturating_sub(c.frame) <= 1) else {
        static MISSED: AtomicU64 = AtomicU64::new(0);
        if MISSED.fetch_add(1, Relaxed) == 300 {
            tracing::warn!("screen probes: no world cache sampled in 300 traces; not fed (LARP_PROBE_WORLD_CACHE)");
        }
        return;
    };
    let cells = (c.table.len / 4) as u32;
    let most = (c.sh.len / SH_BYTES) as u32;
    let spare = [cells, most, u32::from(log_on())];
    crate::cardzones::own(list, "layer: screen probes, world cache fill");
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    let l = &list.list();
    // SAFETY: an open list with our root signature, table and the trace's views bound; live buffers the list holds;
    // our pipelines.
    unsafe {
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 3, spare.as_ptr().cast(), 18);
        // Our store at u0 (the filter's buffer before, which nothing reads after it): the trace's constant 21 says
        // whether it is bound (`trace_bits`), and the trace bound the same store at u7.
        if let Some(host) = crate::host::host()
            && let Some(store) = store(&host.device)
        {
            l.SetComputeRootUnorderedAccessView(P_WORDS, store.GetGPUVirtualAddress());
            list.keep(store);
        }
        l.SetComputeRootUnorderedAccessView(P_TARGET, c.sh.gpu());
        l.SetComputeRootShaderResourceView(P_LAMPS, c.table.gpu());
        l.SetComputeRootShaderResourceView(P_COLOURS, c.consts.gpu());
        l.SetPipelineState(&cache[1]);
        l.Dispatch(1, 1, 1);
    }
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: as above.
    unsafe {
        l.SetPipelineState(&cache[2]);
        l.Dispatch(cells.div_ceil(64), 1, 1);
    }
    c.sh.shadow.gpu_writes(list, c.sh.address, c.sh.len);
    for w in [&c.table, &c.sh, &c.consts] {
        list.hold_copy(&w.shadow);
    }
    FILLED.store(c.sh.address, Relaxed);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(cells, probes = most, "screen probes: the world cache's cells written from our probes (LARP_PROBE_WORLD_CACHE)"));
    if log_on() {
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        counts(list, pass, list7, &cache[3]);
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
        let written = w[7] + w[8] + w[11] + w[12];
        tracing::info!(
            marked = w[5],
            found = w[6],
            from_probes = w[7],
            from_kept = w[11],
            from_near = w[12],
            from_room = w[8],
            held = w[15],
            before_sampling = w[16],
            mean_l0 = if written > 0 { w[9] as f32 / 16.0 / written as f32 } else { 0.0 },
            rays_from_store = w[13],
            rays_as_before = w[14],
            room = format_args!("{:.3} {:.3} {:.3}", f(0), f(1), f(2)),
            inside = w[3],
            probes = w[4],
            k = f(10),
            emitters_read_filled = READ_FILLED.swap(0, Relaxed),
            emitters_read_other = READ_OTHER.swap(0, Relaxed),
            activation_format = ACTIVATION_FORMAT.load(Relaxed) as u32,
            "screen probes: world cache (LARP_PROBE_WORLD_CACHE_LOG): probes that marked a cell, cells with a probe, \
             cells written from a probe (blended into the light kept), from the light kept (off screen), from their \
             neighbours' and from the room's mean, cells whose store slot holds light, cells written before the title's \
             sampling (its records, the record form's input), their mean L0 (cache units), \
             rays of probes inside that reached nothing answered from the store and as before, the room's mean light, \
             probes inside and counted, k, emitter dispatches that read the SH filled and another"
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
        // The counts (the marks', the fill's and the trace's, from byte 20 on) set to zero for the next second.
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
    result.map_err(|e| tracing::warn!(error = %e, "screen probes: the world cache log's readback could not be made")).ok()?;
    made
}

/// The pipelines of the marks, the room's mean, the fill and the log's zeroing, from the pass's text with the cache's
/// part (made only with the switch).
pub(super) fn pipelines(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<[ID3D12PipelineState; 5]> {
    use windows::core::s;
    if !switched() {
        return None;
    }
    let made = || -> windows::core::Result<[ID3D12PipelineState; 5]> {
        let codes = crate::ours::codes(source(), &[s!("cache_marks"), s!("cache_room"), s!("cache_fill"), s!("fill"), s!("cache_sampled")], s!("cs_5_1"))?;
        let made = |code: &[u8]| crate::pipeline::ours_compute(device, root, root_bytes, code);
        Ok([made(&codes[0])?, made(&codes[1])?, made(&codes[2])?, made(&codes[3])?, made(&codes[4])?])
    };
    made().map_err(|e| tracing::error!("screen probes: the world cache's programs could not be made ({e}); not fed")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::s;

    /// Off (not set, empty, 0 or anything but 1): no dispatch is watched or has marks recorded before it, and the
    /// pass's text is the file's as before (so are its programs and the names they are kept under).
    #[test]
    fn off_watches_records_and_changes_nothing() {
        for v in [None, Some(""), Some("0"), Some("2"), Some("on")] {
            assert!(!switch_on(v), "{v:?}");
        }
        assert!(switch_on(Some("1")) && switch_on(Some(" 1 ")));
        for hash in [ACTIVATE_CACHE, SAMPLE_CACHE, EMITTERS, "8cb27ccf2d50c606", ""] {
            for log in [false, true] {
                assert!(!wanted(false, log, hash), "{hash} watched while off");
            }
            assert!(!marks_for(false, hash), "{hash} hooked while off");
            assert!(!sampled_for(false, hash), "{hash} written before while off");
        }
        assert!(wanted(true, false, SAMPLE_CACHE) && !wanted(true, false, EMITTERS) && wanted(true, true, EMITTERS));
        assert!(marks_for(true, ACTIVATE_CACHE) && !marks_for(true, SAMPLE_CACHE));
        let off = super::super::source_with(false, false, &[]);
        assert!(!off.contains("cache_fill") && !off.contains("wc_target") && !off.contains("WORLD_CACHE"));
        assert!(!off.contains("wc_ray") && !off.contains("from_cache") && !off.contains("wc_store"));
        let on = super::super::source_with(false, false, &["WORLD_CACHE"]);
        assert!(on.starts_with("#define WORLD_CACHE 1\r\n") && on.contains("void cache_fill"));
        // Every place of the trace's part is found once: the store answers the rays, the room's level only where it
        // did not, and the rays are counted.
        for part in [
            "if ((wc_store_bits & WC_READ) != 0) from_cache = wc_ray(origin, dir, inv_k, light);",
            "if (!exited && inside && !from_cache) light = lamp_term_miss",
            "bool from_cache = false;",
            "wc_rays[0] = 0; wc_rays[1] = 0;",
            "sky.InterlockedAdd(WC_RAYS_CACHE, wc_rays[0]);",
        ] {
            assert_eq!(on.matches(part).count(), 1, "{part}");
        }
        assert_eq!(on.matches("if (!exited && inside) light = lamp_term_miss").count(), 0);
        // The same with the text's lines ended by a line feed alone.
        let lf = trace_part(&off.replace("\r\n", "\n"));
        assert!(lf.contains("from_cache = wc_ray(origin, dir, inv_k, light);\n"));
    }

    /// With the cache's part the entries compile, and the pass's own programs but the trace are the code they were
    /// without it (the trace's rays that reach nothing inside read the store).
    #[test]
    fn the_cache_part_compiles_and_leaves_the_pass_alone() {
        let off = super::super::source_with(false, false, &[]);
        let on = super::super::source_with(false, false, &["WORLD_CACHE"]);
        for entry in [s!("cache_marks"), s!("cache_room"), s!("cache_fill"), s!("cache_sampled"), s!("trace")] {
            crate::host::compile(&on, entry, s!("cs_5_1")).expect("the cache's entry compiles");
        }
        for entry in [s!("filter"), s!("place"), s!("fill"), s!("lamp_level"), s!("keep_view")] {
            let a = crate::host::compile(&off, entry, s!("cs_5_1")).expect("compiles");
            let b = crate::host::compile(&on, entry, s!("cs_5_1")).expect("compiles");
            assert_eq!(a, b, "the cache's part changed a program of the pass");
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
    const CELLS: u32 = NXY * NXY * NZ * LEVELS;
    const SH_PROBES: u32 = 64;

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
    fn consts() -> Vec<u8> {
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
    /// The cell the marks choose for a point at level 0 (the shader's rule).
    fn cell_marked(p: [f32; 3]) -> u32 {
        let g: [f32; 3] = std::array::from_fn(|i| (p[i] / 16.0 * 0.5 + 0.5) * 32.0);
        let base: [i32; 3] = std::array::from_fn(|i| (g[i] - 0.5) as i32);
        let len = p.iter().map(|v| v * v).sum::<f32>().sqrt();
        let back = p.map(|v| -v / len);
        let mut best = (-2.0f32, [0i32; 3]);
        for k in 0..8 {
            let c = [base[0] + ((k >> 2) & 1), base[1] + ((k >> 1) & 1), base[2] + (k & 1)];
            let d: [f32; 3] = std::array::from_fn(|i| c[i] as f32 + 0.5 - g[i]);
            let n = d.iter().map(|v| v * v).sum::<f32>().sqrt();
            let s = (0..3).map(|i| d[i] / n * back[i]).sum::<f32>();
            if s > best.0 {
                best = (s, c);
            }
        }
        let c = best.1;
        c[2] as u32 + NZ * c[1] as u32 + NZ * NXY * c[0] as u32
    }

    /// On the card with synthetic data: a wall 3 m ahead, our base probes at the tiles' centres on it, all inside a
    /// room, every texel of every probe one colour. The marks set the cells the rule chooses to 64 (one set to 63
    /// before, one other cell's count left alone); the fill writes a cell before the wall from its probe and one
    /// behind the camera from the room's mean, both L0 = colour x k / 8 x 4 pi Y00 with no direction, and leaves a
    /// cell that is not ready and the probes no cell gives, and keeps the title's 28th half.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored worldcache"]
    fn a_constant_light_fills_the_cache() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        let text = super::super::source_with(false, false, &["WORLD_CACHE"]);
        let code = |entry| crate::host::compile(&text, entry, s!("cs_5_1")).expect("compiles");
        let codes = [code(s!("cache_marks")), code(s!("cache_room")), code(s!("cache_fill")), code(s!("clear"))];
        let across = W.div_ceil(32);
        let tiles = across * H.div_ceil(32);
        let probes = tiles * SETS as u32;
        let colour_word = 256u32 | 128 << 9 | 64 << 18 | 16 << 27; // (1, 0.5, 0.25) in R9G9B9E5
        let colour = [1.0f32, 0.5, 0.25];
        let (k, eighth) = (2.0f32, 0.125f32);
        // Records: the base set on the wall, the others none.
        let mut records = vec![0u32; (probes * 3) as usize];
        let mut points = Vec::new();
        for p in 0..probes {
            let at = (p * 3) as usize;
            if p < tiles {
                let (px, py) = ((p % across) * 32 + 16, (p / across) * 32 + 16);
                records[at] = px | (py << 13);
                records[at + 1] = 3.0f32.to_bits();
                records[at + 2] = 127 | (127 << 16);
                points.push(at_pixel(px as f32, py as f32, 3.0));
            } else {
                records[at + 1] = (-1.0f32).to_bits();
            }
        }
        let marked: std::collections::BTreeSet<u32> = points.iter().map(|p| cell_marked(*p)).collect();
        let first = *marked.iter().next().expect("a cell");
        let other = (0..CELLS).find(|c| !marked.contains(c)).expect("a cell not marked");
        let mut activation = vec![0u8; CELLS as usize];
        activation[first as usize] = 63;
        activation[other as usize] = 5;
        // The virtual table: the first marked cell gives probe 7, a cell behind the camera probe 9, a cell not ready 11.
        let behind = 16 + NZ * 2 + NZ * NXY * 16; // x 16 (0.5 m), y 2 (-14.5 m), z 16
        let not_ready = 16 + NZ * 20 + NZ * NXY * 16;
        let mut table = vec![u32::MAX; CELLS as usize];
        table[first as usize] = 7;
        table[behind as usize] = 9;
        table[not_ready as usize] = 11 | 1 << 29;
        let sh_in: Vec<u16> = (0..SH_PROBES * 28).map(|i| if i % 28 == 27 { 0x1234 } else { 0x3c00 }).collect();
        let mut camera = vec![0u32; 72];
        for (i, v) in rows().iter().flatten().enumerate() {
            camera[4 + i] = v.to_bits();
        }
        camera[17] = (W as f32).to_bits();
        camera[18] = (H as f32).to_bits();
        let means = vec![colour_word; probes as usize];
        let kb = [k.to_bits(), (1.0 / k).to_bits(), 8.0f32.to_bits(), eighth.to_bits()];
        let bytes32 = |w: &[u32]| w.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let stencil: Vec<u32> = (0..W * H).flat_map(|_| [0u32, INTERIOR_BITS]).collect();

        // SAFETY: plain D3D12 calls on objects made here, waited for before they go.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
            let device = device.expect("a device");
            let pass = Pass::new(&device).expect("the pass");
            let pso = |code: &[u8]| {
                device
                    .CreateComputePipelineState::<ID3D12PipelineState>(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&pass.root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })
                    .expect("a pipeline")
            };
            let psos: Vec<ID3D12PipelineState> = codes.iter().map(|c| pso(c)).collect();
            let made = |kind: D3D12_HEAP_TYPE, len: u64, uav: bool, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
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
                r.expect("a buffer")
            };
            let up = |b: &[u8]| {
                let r = made(D3D12_HEAP_TYPE_UPLOAD, b.len() as u64, false, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut p = std::ptr::null_mut();
                r.Map(0, None, Some(&mut p)).expect("mapped");
                std::ptr::copy_nonoverlapping(b.as_ptr(), p.cast::<u8>(), b.len());
                r.Unmap(0, None);
                r
            };
            let tex = |w: u32, h: u32, format, uav: bool, state| {
                let mut r: Option<ID3D12Resource> = None;
                device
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
                        state,
                        None,
                        &mut r,
                    )
                    .expect("a texture");
                r.expect("a texture")
            };
            // Inputs read in place (upload memory), and the buffers written or bound as unordered views.
            let camera_b = up(&bytes32(&camera));
            let k_b = up(&bytes32(&kb));
            let consts_b = up(&consts());
            let table_b = up(&bytes32(&table));
            let sh_bytes: Vec<u8> = sh_in.iter().flat_map(|v| v.to_le_bytes()).collect();
            let sources = [up(&bytes32(&records)), up(&bytes32(&means)), up(&activation), up(&sh_bytes), up(&vec![0u8; SKY_BYTES as usize])];
            let lens = [records.len() as u64 * 4, means.len() as u64 * 4, activation.len() as u64, sh_bytes.len() as u64, SKY_BYTES];
            let targets: Vec<ID3D12Resource> = lens.iter().map(|&n| made(D3D12_HEAP_TYPE_DEFAULT, n, true, D3D12_RESOURCE_STATE_COMMON)).collect();
            let [records_d, means_d, activation_d, sh_d, sky_d] = [0, 1, 2, 3, 4].map(|i| targets[i].clone());
            let stencil_t = tex(W, H, DXGI_FORMAT_R32G32_UINT, false, D3D12_RESOURCE_STATE_COPY_DEST);
            let image_w = 256u32;
            let image_h = (probes / (image_w / 8)) * 8;
            let image_t = tex(image_w, image_h, DXGI_FORMAT_R32_UINT, true, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let stencil_up = up(&bytes32(&stencil));
            let backs: Vec<ID3D12Resource> = [activation.len() as u64, sh_bytes.len() as u64].iter().map(|&n| made(D3D12_HEAP_TYPE_READBACK, n, false, D3D12_RESOURCE_STATE_COPY_DEST)).collect();

            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("a list");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            let mut value = 0u64;
            let mut run = |l: &ID3D12GraphicsCommandList| {
                l.Close().expect("closed");
                queue.ExecuteCommandLists(&[Some(l.cast().expect("a list"))]);
                value += 1;
                queue.Signal(&fence, value).expect("signalled");
                while fence.GetCompletedValue() < value {
                    assert!(device.GetDeviceRemovedReason().is_ok(), "the device stays");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                alloc.Reset().expect("reset");
                l.Reset(&alloc, None).expect("reset");
            };
            let uav_barrier = |l: &ID3D12GraphicsCommandList| {
                l.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
                    },
                }]);
            };

            // The uploads (the buffers fall back to common between lists).
            for (s, (t, n)) in sources.iter().zip(targets.iter().zip(lens)) {
                l.CopyBufferRegion(t, 0, s, 0, n);
            }
            let tl = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let bl = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&stencil_up),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32_UINT, Width: W, Height: H, Depth: 1, RowPitch: W * 8 },
                    },
                },
            };
            l.CopyTextureRegion(&tl(&stencil_t), 0, 0, 0, &bl, None);
            l.ResourceBarrier(&[crate::host::transition(&stencil_t, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            run(&l);

            // The table: the stencil at 1, the probes' image at 3.
            let (cpu, table_gpu) = pass.table(&device);
            let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
            device.CreateShaderResourceView(&stencil_t, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            device.CreateUnorderedAccessView(&image_t, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
            let mut c = [0u32; CONSTANTS as usize];
            c[2] = W;
            c[3] = H;
            c[4] = probes;
            c[5] = tiles;
            c[7] = 1;
            c[12] = INTERIOR_BITS;
            c[20] = 1;
            let views = [
                (P_CAMERA, camera_b.GetGPUVirtualAddress()),
                (P_K_NOW, k_b.GetGPUVirtualAddress()),
                (P_RECORDS, records_d.GetGPUVirtualAddress()),
                (P_MEANS, means_d.GetGPUVirtualAddress()),
                (P_SKY, sky_d.GetGPUVirtualAddress()),
                (P_LAMPS, table_b.GetGPUVirtualAddress()),
                (P_COLOURS, consts_b.GetGPUVirtualAddress()),
            ];
            let go = |l: &ID3D12GraphicsCommandList, pso: &ID3D12PipelineState, target: &ID3D12Resource, c: &[u32], groups: [u32; 2]| {
                let mut v = views.to_vec();
                v.push((P_TARGET, target.GetGPUVirtualAddress()));
                bind(l, &pass, table_gpu, &v);
                l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                l.SetPipelineState(pso);
                l.Dispatch(groups[0], groups[1], 1);
                uav_barrier(l);
            };
            // The image all one colour (`clear`), the marks, the room's mean, the fill.
            let mut cc = c;
            cc[0] = colour_word;
            cc[2] = image_w;
            cc[3] = image_h;
            go(&l, &psos[3], &sh_d, &cc, [image_w.div_ceil(8), cc[3].div_ceil(8)]);
            let mut cm = c;
            cm[18] = CELLS;
            go(&l, &psos[0], &activation_d, &cm, [probes.div_ceil(64), 1]);
            let mut cf = c;
            cf[18] = CELLS;
            cf[19] = SH_PROBES;
            go(&l, &psos[1], &sh_d, &cf, [1, 1]);
            go(&l, &psos[2], &sh_d, &cf, [CELLS.div_ceil(64), 1]);
            run(&l);
            l.CopyBufferRegion(&backs[0], 0, &activation_d, 0, activation.len() as u64);
            l.CopyBufferRegion(&backs[1], 0, &sh_d, 0, sh_bytes.len() as u64);
            run(&l);
            let read = |b: &ID3D12Resource, n: usize| {
                let mut p = std::ptr::null_mut();
                b.Map(0, None, Some(&mut p)).expect("mapped");
                let v = std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec();
                b.Unmap(0, None);
                v
            };
            let act = read(&backs[0], activation.len());
            let sh: Vec<u16> = read(&backs[1], sh_bytes.len()).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();

            // The marks.
            for cell in 0..CELLS {
                let want = if marked.contains(&cell) { 64 } else if cell == other { 5 } else { 0 };
                assert_eq!(act[cell as usize], want, "activation of cell {cell}");
            }
            println!("{} probes marked {} cells", points.len(), marked.len());
            // The fill: probes 7 and 9 written, L0 the colour's.
            let l0 = colour.map(|c| c * k * eighth * 4.0 * std::f32::consts::PI * 0.282095);
            for probe in [7usize, 9] {
                let h: Vec<f32> = sh[probe * 28..probe * 28 + 28].iter().map(|&v| half_to(v)).collect();
                let got_l0 = [h[0], h[1], h[2]];
                for i in 0..3 {
                    assert!((got_l0[i] - l0[i]).abs() <= 0.01 * l0[i], "probe {probe}: L00 {got_l0:?}, want {l0:?}");
                }
                // L1: (h3, h7, h11) x, (h4..6) y, (h8..10) z; L2 the rest but the 28th.
                let l1 = [3, 4, 5, 6, 7, 8, 9, 10, 11].map(|i| h[i].abs()).into_iter().fold(0.0f32, f32::max);
                let l2 = (12..27).map(|i| h[i].abs()).fold(0.0f32, f32::max);
                println!("probe {probe}: L00 {got_l0:?} (want {l0:?}), largest L1 {l1:.5}, largest L2 {l2:.5}");
                assert!(l1 <= 0.002 * l0[0], "probe {probe}: L1 {l1}");
                assert!(l2 <= if probe == 9 { 0.0 } else { 0.05 * l0[0] }, "probe {probe}: L2 {l2}");
                assert_eq!(sh[probe * 28 + 27], 0x1234, "probe {probe}: the title's 28th half kept");
            }
            for probe in [0usize, 11, 63] {
                assert!(sh[probe * 28..probe * 28 + 27].iter().all(|&v| v == 0x3c00), "probe {probe} written");
            }
        }
    }

    /// A device, our pass and a list for the store's card tests, with the buffers and textures they make.
    struct Card {
        device: ID3D12Device,
        pass: Pass,
        queue: ID3D12CommandQueue,
        alloc: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        value: std::cell::Cell<u64>,
    }

    impl Card {
        fn new() -> Card {
            use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
            // SAFETY: plain creations.
            unsafe {
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
                let device = device.expect("a device");
                let pass = Pass::new(&device).expect("the pass");
                let queue: ID3D12CommandQueue =
                    device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("a list");
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
                Card { device, pass, queue, alloc, list, fence, value: std::cell::Cell::new(0) }
            }
        }

        fn pso(&self, text: &str, entry: windows::core::PCSTR) -> ID3D12PipelineState {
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

        fn made(&self, kind: D3D12_HEAP_TYPE, len: u64, uav: bool, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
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
        fn buffer(&self, bytes: &[u8]) -> ID3D12Resource {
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
        fn input(&self, bytes: &[u8]) -> ID3D12Resource {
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
        fn texture(&self, w: u32, h: u32, format: DXGI_FORMAT, pixel: u32, texels: &[u8], uav: bool) -> ID3D12Resource {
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

        fn run(&self) {
            // SAFETY: our list, queue and fence; waited for.
            unsafe {
                self.list.Close().expect("closed");
                self.queue.ExecuteCommandLists(&[Some(self.list.cast().expect("a list"))]);
                let value = self.value.get() + 1;
                self.value.set(value);
                self.queue.Signal(&self.fence, value).expect("signalled");
                while self.fence.GetCompletedValue() < value {
                    assert!(self.device.GetDeviceRemovedReason().is_ok(), "the device stays");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                self.alloc.Reset().expect("reset");
                self.list.Reset(&self.alloc, None).expect("reset");
            }
        }

        /// `n` bytes of `b` from byte `at`, read back.
        fn read(&self, b: &ID3D12Resource, at: u64, n: u64) -> Vec<u8> {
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

        fn uav_barrier(&self) {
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

    fn bytes32(w: &[u32]) -> Vec<u8> {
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
    /// The base probes at the tiles' centres at depth `z`, normal `normal` (bytes), the other sets none.
    fn base_records(z: f32, normal: u32) -> (Vec<u32>, u32, u32) {
        let across = W.div_ceil(32);
        let tiles = across * H.div_ceil(32);
        let probes = tiles * SETS as u32;
        let mut records = vec![0u32; (probes * 3) as usize];
        for p in 0..probes {
            let at = (p * 3) as usize;
            if p < tiles {
                records[at] = ((p % across) * 32 + 16) | (((p / across) * 32 + 16) << 13);
                records[at + 1] = z.to_bits();
                records[at + 2] = normal;
            } else {
                records[at + 1] = (-1.0f32).to_bits();
            }
        }
        (records, tiles, probes)
    }

    /// On the card with synthetic data, the store keeps a cell's light off screen. A wall 3 m ahead, our probes on it
    /// inside a room, every texel one colour; the room's mean another. Seen, a cell's light goes to its probe and its
    /// store slot. With the camera turned away the cell keeps that light (not the room's mean), now under another
    /// probe of the title's; the probe it had, given to a cell far off, takes the room's mean, not the old light; a
    /// cell beside the kept one that was never seen takes the kept one's L0. Seen again in another colour, the kept
    /// light moves a tenth of the way to it.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored worldcache"]
    fn the_store_keeps_a_cell_off_screen() {
        let text = super::super::source_with(false, false, &["WORLD_CACHE"]);
        let card = Card::new();
        let [room, fill, clear] = [s!("cache_room"), s!("cache_fill"), s!("clear")].map(|e| card.pso(&text, e));
        let (records, tiles, probes) = base_records(3.0, 127 | (127 << 16));
        let (k, eighth) = (2.0f32, 0.125f32);
        let colour = [1.0f32, 0.5, 0.25];
        let colour_word = 256u32 | 128 << 9 | 64 << 18 | 16 << 27; // (1, 0.5, 0.25)
        let colour2 = [0.25f32, 0.5, 1.0];
        let colour2_word = 64u32 | 128 << 9 | 256 << 18 | 16 << 27; // (0.25, 0.5, 1)
        let grey = 0.25f32;
        let grey_word = 64u32 | 64 << 9 | 64 << 18 | 16 << 27; // (0.25, 0.25, 0.25)
        // The cell before the wall a probe gives light (as in the test above), its neighbour along z, and a cell far off.
        let p = at_pixel(16.0, 16.0, 3.0);
        let first = cell_marked(p);
        let beside = first + 1;
        let far = 16 + NZ * 2 + NZ * NXY * 16;
        let to_cache = k * eighth * 4.0 * std::f32::consts::PI * 0.282095;
        let want = |c: [f32; 3]| c.map(|v| v * to_cache);

        let sh_in = vec![0u8; (SH_PROBES * 56) as usize];
        let sh = card.buffer(&sh_in);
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
        c[7] = 1;
        c[12] = INTERIOR_BITS;
        c[18] = CELLS;
        c[19] = SH_PROBES;
        c[21] = WC_READ;
        // SAFETY: live buffers.
        let gpu = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
        // One frame: the image one colour, the room's mean, the fill, with `camera` and the virtual table `vt`.
        let frame = |camera: &ID3D12Resource, vt: &[u32], word: u32| {
            let vt_b = card.input(&bytes32(vt));
            let views = [
                (P_CAMERA, gpu(camera)),
                (P_K_NOW, gpu(&k_b)),
                (P_RECORDS, gpu(&records_d)),
                (P_MEANS, gpu(&means_d)),
                (P_SKY, gpu(&sky_d)),
                (P_LAMPS, gpu(&vt_b)),
                (P_COLOURS, gpu(&consts_b)),
                (P_GLOBALS, gpu(&globals_b)),
                (P_WORDS, gpu(&store)),
                (P_TARGET, gpu(&sh)),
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
            card.go(table, &views, &c, &room, 1);
            card.go(table, &views, &c, &fill, CELLS.div_ceil(64));
            card.run();
            let got = halves(&card.read(&sh, 0, u64::from(SH_PROBES) * 56));
            drop(vt_b);
            got
        };
        let l0 = |sh: &[f32], probe: usize| [sh[probe * 28], sh[probe * 28 + 1], sh[probe * 28 + 2]];
        let near = |a: [f32; 3], b: [f32; 3], tol: f32| (0..3).all(|i| (a[i] - b[i]).abs() <= tol * b[i].abs().max(1e-3));
        let mut vt = vec![u32::MAX; CELLS as usize];

        // Seen: the cell's light from its probe, kept.
        vt[first as usize] = 7;
        let one = frame(&forward, &vt, colour_word);
        println!("seen: probe 7 L00 {:?}, want {:?}", l0(&one, 7), want(colour));
        assert!(near(l0(&one, 7), want(colour), 0.01), "seen: {:?}", l0(&one, 7));

        // Turned away: the cell under probe 9 keeps that light; probe 7 at a cell far off takes the room's mean; the
        // cell beside the kept one takes its L0.
        vt[first as usize] = 9;
        vt[far as usize] = 7;
        vt[beside as usize] = 13;
        let two = frame(&turned, &vt, colour2_word);
        println!("off screen: kept {:?}, moved probe {:?}, beside {:?}", l0(&two, 9), l0(&two, 7), l0(&two, 13));
        assert!(near(l0(&two, 9), want(colour), 0.01), "kept: {:?}", l0(&two, 9));
        assert!(near(l0(&two, 7), want([grey; 3]), 0.02), "the moved probe: {:?}", l0(&two, 7));
        assert!((3..27).all(|i| two[7 * 28 + i] == 0.0), "the moved probe holds L0 alone");
        assert!(near(l0(&two, 13), want(colour), 0.01), "beside: {:?}", l0(&two, 13));
        assert!((3..27).all(|i| two[13 * 28 + i] == 0.0), "beside holds L0 alone");

        // Before the title's sampling (its SH rewritten by its own filter: zeros here), the same cells get the same
        // light from the store alone: kept, from the neighbour, the room's mean.
        {
            let sampled = card.pso(&text, s!("cache_sampled"));
            let zero = card.buffer(&vec![0u8; (SH_PROBES * 56) as usize]);
            let vt_b = card.input(&bytes32(&vt));
            let views = [
                (P_SKY, gpu(&sky_d)),
                (P_LAMPS, gpu(&vt_b)),
                (P_COLOURS, gpu(&consts_b)),
                (P_GLOBALS, gpu(&globals_b)),
                (P_WORDS, gpu(&store)),
                (P_TARGET, gpu(&zero)),
            ];
            card.go(table, &views, &c, &sampled, CELLS.div_ceil(64));
            card.run();
            let s = halves(&card.read(&zero, 0, u64::from(SH_PROBES) * 56));
            println!("before sampling: kept {:?}, moved probe {:?}, beside {:?}", l0(&s, 9), l0(&s, 7), l0(&s, 13));
            assert!(near(l0(&s, 9), want(colour), 0.01), "kept: {:?}", l0(&s, 9));
            assert!(near(l0(&s, 7), want([grey; 3]), 0.02), "the moved probe: {:?}", l0(&s, 7));
            assert!(near(l0(&s, 13), want(colour), 0.01), "beside: {:?}", l0(&s, 13));
            assert!(s[0..7 * 28].iter().all(|v| *v == 0.0), "a probe no cell gives was written");
        }

        // Seen again in another colour: a tenth of the way.
        let three = frame(&forward, &vt, colour2_word);
        let blended: [f32; 3] = std::array::from_fn(|i| 0.9 * want(colour)[i] + 0.1 * want(colour2)[i]);
        println!("seen again: {:?}, want {:?}", l0(&three, 9), blended);
        assert!(near(l0(&three, 9), blended, 0.01), "blended: {:?}", l0(&three, 9));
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
        let (records, tiles, probes) = base_records(1.5, 127 | (255 << 8) | (127 << 16));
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
    fn half_bits(v: f32) -> u16 {
        let b = v.to_bits();
        let sign = ((b >> 16) & 0x8000) as u16;
        let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
        if v == 0.0 {
            return sign;
        }
        let m = ((b >> 13) & 0x3ff) as u16;
        sign | ((e as u16) << 10) | m
    }
}
