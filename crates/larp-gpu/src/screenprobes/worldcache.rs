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
//!   texels; one off screen, behind the camera or hidden, inside a room, the room's mean light as L0 alone; outside
//!   the title's value is kept. The title's units: its SH is the scene's radiance / 8 (the shading writes x 1/8, the
//!   integration reads x 8 and writes x 1/8, the emitters read x 8); ours is the scene's x 1/k, so cache = ours x k / 8
//!   (k and 1/8 from the 16-byte buffer our trace reads).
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
const P_TARGET: u32 = 12;
/// The cache's constants: as many bytes as its programs read (to 0x734).
const CONSTS_BYTES: u64 = 0x740;
/// A probe of the cache's SH.
const SH_BYTES: u64 = 56;
/// Where the log's counts are in our sky buffer (`WC_AT` of the shader), and how many bytes.
const COUNTS_AT: u64 = 256;
const COUNTS_BYTES: u64 = 44;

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
        let written = w[7] + w[8];
        tracing::info!(
            marked = w[5],
            found = w[6],
            from_probes = w[7],
            from_room = w[8],
            mean_l0 = if written > 0 { w[9] as f32 / 16.0 / written as f32 } else { 0.0 },
            room = format_args!("{:.3} {:.3} {:.3}", f(0), f(1), f(2)),
            inside = w[3],
            probes = w[4],
            k = f(10),
            emitters_read_filled = READ_FILLED.swap(0, Relaxed),
            emitters_read_other = READ_OTHER.swap(0, Relaxed),
            activation_format = ACTIVATION_FORMAT.load(Relaxed) as u32,
            "screen probes: world cache (LARP_PROBE_WORLD_CACHE_LOG): probes that marked a cell, cells with a probe, \
             cells written from a probe and with the room's mean, their mean L0 (cache units), the room's mean light, \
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
        // The counts (the marks' to the fill's, five words) set to zero for the next second.
        let constants = [0u32, 5];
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
pub(super) fn pipelines(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<[ID3D12PipelineState; 4]> {
    use windows::core::s;
    if !switched() {
        return None;
    }
    let made = || -> windows::core::Result<[ID3D12PipelineState; 4]> {
        let codes = crate::ours::codes(source(), &[s!("cache_marks"), s!("cache_room"), s!("cache_fill"), s!("fill")], s!("cs_5_1"))?;
        let made = |code: &[u8]| crate::pipeline::ours_compute(device, root, root_bytes, code);
        Ok([made(&codes[0])?, made(&codes[1])?, made(&codes[2])?, made(&codes[3])?])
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
        }
        assert!(wanted(true, false, SAMPLE_CACHE) && !wanted(true, false, EMITTERS) && wanted(true, true, EMITTERS));
        assert!(marks_for(true, ACTIVATE_CACHE) && !marks_for(true, SAMPLE_CACHE));
        let off = super::super::source_with(false, false, &[]);
        assert!(!off.contains("cache_fill") && !off.contains("wc_target") && !off.contains("WORLD_CACHE"));
        let on = super::super::source_with(false, false, &["WORLD_CACHE"]);
        assert!(on.starts_with("#define WORLD_CACHE 1\r\n") && on.contains("void cache_fill"));
    }

    /// With the cache's part the entries compile, and the pass's own programs are the code they were without it.
    #[test]
    fn the_cache_part_compiles_and_leaves_the_pass_alone() {
        let off = super::super::source_with(false, false, &[]);
        let on = super::super::source_with(false, false, &["WORLD_CACHE"]);
        for entry in [s!("cache_marks"), s!("cache_room"), s!("cache_fill")] {
            crate::host::compile(&on, entry, s!("cs_5_1")).expect("the cache's entry compiles");
        }
        for entry in [s!("trace"), s!("filter"), s!("place"), s!("fill")] {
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
}
