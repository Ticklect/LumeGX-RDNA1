//! The sky and the room's openings for the probes' rays, and the reflections' misses inside filled from the probes
//! (`screenprobes_sky.hlsli`). Each behind its own switch, off by default:
//! - the set's sky term: a probe ray that reaches nothing on screen takes the title's sky cube that way where a
//!   persistent occupancy grid lets it through (64^3 cells of 0.5 m about the camera, fixed in the world, filled from
//!   the depth every frame: what is empty and what is solid, never light), else outside the ground's bounce (the
//!   cube's ground level times the mean albedo about the probe) and inside the room's light as before;
//! - the set's openings: a probe inside a room takes the room's openings (`crate::portals`, uploaded each frame,
//!   the 256 nearest) as area lights: the sky cube through the opening where the grid shows sky beyond, else the
//!   ground's level, over the opening's solid angle; openings behind a solid cell are left out, and with the opening
//!   plane (`LARP_PROBE_OPENING_PLANE`, on; `0` leaves it out) those the grid shows covered at their own plane (a curtain);
//! - the reflections' fill (`1` whole): the reflections' misses inside a room take the probes' resolved diffuse
//!   light (times the share) in place of the scaled sky, by daylight only.
//!
//! The light comes from the cube of this frame (x 8 to the scene's units, / k to the probes'), so it follows the
//! title's sky at once; only geometry persists.

use super::*;

/// Whether the sky term is on (part of the lighting set; the simple light takes its light outside from it too).
pub(super) fn sky_term() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| simple::on() || switch("sky term", "1").is_some_and(|v| v.trim() == "1"))
}

/// Whether the openings term is on (part of the lighting set).
fn openings() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| switch("openings", "1").is_some_and(|v| v.trim() == "1"))
}

/// Whether the room's openings are read: by the set's term, or by the simple light, for those no camera has seen.
fn openings_read() -> bool {
    openings() || simple::on()
}

/// Whether an opening the grid shows covered at its own plane gives no light (`LARP_PROBE_OPENING_PLANE`, on; `0` leaves it out; with the
/// set's openings): a curtain, a blind or a shut door hangs where the ways to the opening, which stop a cell and a half
/// short of it, never reach, so a curtained room took the daylight of its windows whole. The shader's
/// `opening_plane_open`: most of 3 x 3 points over the opening's face solid just inside it, the opening shut; half or
/// fewer, open. Set in the pass's text (`super::source`), so with it off the pass is the code it was.
pub(super) fn opening_plane() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = openings() && !std::env::var("LARP_PROBE_OPENING_PLANE").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
        if on {
            tracing::info!("screen probes: openings covered at their own plane give no light (LARP_PROBE_OPENING_PLANE)");
        }
        on
    })
}

/// With the opening plane: the log says, every 64 traces where the openings changed, each opening's points tested
/// and shut and the share it keeps (`LARP_PROBE_OPENING_LOG=1`, off).
pub(super) fn opening_plane_log() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| opening_plane() && std::env::var("LARP_PROBE_OPENING_LOG").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the room's openings are wanted by the probes (`crate::portals` reads them then).
pub(crate) fn openings_on() -> bool {
    openings_read() && fast() && trace()
}

/// The share of the probes' light a reflection miss inside takes (part of the lighting set).
pub(super) fn refl_share() -> f32 {
    static SHARE: PerLight<f32> = PerLight::new();
    *SHARE.get_or_init(|| {
        switch("refl fill", "0.5").and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| s.is_finite() && *s > 0.0).map_or(0.0, |s| s.min(1.0))
    })
}

/// Whether any of the three reads the title's sky cube.
pub(super) fn wants_cube() -> bool {
    sky_term() || openings() || refl_share() > 0.0
}

/// Whether the occupancy grid is kept (it needs the frame constants' camera).
pub(super) fn occ_wanted() -> bool {
    sky_term() || openings()
}

/// Whether the ways of a probe inside whose own place in the grid is solid start in the air before it
/// (`LARP_PROBE_OCC_START=0` leaves it out): the shader's `occ_start`, a `#define` of the pass's text.
pub(super) fn occ_start() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = openings() && !std::env::var("LARP_PROBE_OCC_START").is_ok_and(|v| v.trim() == "0");
        if on {
            tracing::info!("screen probes: a surface inside whose own cell of the grid is solid looks for the openings from the air before it (LARP_PROBE_OCC_START=0 leaves it out)");
        }
        on
    })
}

/// Whether what is too thin to stop the light marks no cell of the occupancy grid in a room (`LARP_PROBE_OCC_THIN=0` leaves
/// it out): the shader's `thin_at`, a `#define` of the pass's text.
pub(super) fn occ_thin() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = occ_wanted() && !std::env::var("LARP_PROBE_OCC_THIN").is_ok_and(|v| v.trim() == "0");
        if on {
            tracing::info!("screen probes: thin things in a room (a fan's bars, a stud) mark no cell of the occupancy grid (LARP_PROBE_OCC_THIN=0: they do)");
        }
        on
    })
}

/// Whether a probe's ray outside passes the solid cells that hold only the surface it starts on
/// (`LARP_PROBE_OCC_OWN=0` leaves it out): the shader's `occ_own`, a `#define` of the pass's text.
pub(super) fn occ_own() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = sky_term() && !std::env::var("LARP_PROBE_OCC_OWN").is_ok_and(|v| v.trim() == "0");
        if on {
            tracing::info!("screen probes: a ray outside is not blocked by the grid's cells of its own surface (LARP_PROBE_OCC_OWN=0 leaves it out)");
        }
        on
    })
}

/// Whether figures and vehicles mark no cell of the occupancy grid (`LARP_PROBE_OCC_BODIES=1`: they do): the shader's
/// `body_at`, a `#define` of the pass's text.
pub(super) fn occ_no_bodies() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = occ_wanted() && !std::env::var("LARP_PROBE_OCC_BODIES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("screen probes: figures and vehicles mark no cell of the occupancy grid (LARP_PROBE_OCC_BODIES=1: they do)");
        }
        on
    })
}

/// The occupancy grid's side in cells (a power of two; the shader's `occ_cells`, `occ_cell` 0.5 m).
const OCC_CELLS: u32 = 64;
/// A cell's size in metres (the shader's `occ_cell`).
pub(super) const OCC_CELL: f32 = 0.5;
/// Its bytes: a word a cell, then the window's origin and a flag.
const OCC_BYTES: u64 = (OCC_CELLS as u64).pow(3) * 4 + 16;
/// The openings uploaded at most, and how far from the camera.
const PORTALS_MOST: usize = 256;
/// With the opening plane's log, a word an opening after the grid's origin (the shader's `occ_plane_at`).
const PLANE_LOG_BYTES: u64 = PORTALS_MOST as u64 * 4;
fn occ_bytes() -> u64 {
    OCC_BYTES + if opening_plane_log() { PLANE_LOG_BYTES } else { 0 }
}

/// The occupancy grid, one for both lights: it holds the places of surfaces, no light, so a switch finds it filled. Made
/// for the larger use of the two.
pub(super) fn occ_grid(device: &ID3D12Device) -> windows::core::Result<(ID3D12Resource, u64)> {
    static GRID: Mutex<Option<(ID3D12Resource, u64)>> = Mutex::new(None);
    let mut grid = GRID.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(have) = grid.as_ref() {
        return Ok(have.clone());
    }
    let bytes = crate::lighting::Light::ALL.map(|l| {
        let _light = crate::lighting::hold_to(l);
        occ_bytes()
    });
    let bytes = bytes[0].max(bytes[1]);
    let made = (buffer(device, bytes)?, bytes);
    *grid = Some(made.clone());
    Ok(made)
}
const PORTALS_RADIUS: f32 = 40.0;

/// The shader's `G4_*` bits.
const G4_SKY: u32 = 1;
const G4_OPENINGS: u32 = 2;
const G4_CUBE: u32 = 4;
const G4_OCC: u32 = 8;
const G4_EXITS: u32 = 16;

/// The scene's depth the last trace read (its stencil, for the reflections' fill).
static DEPTH: Mutex<Option<Held>> = Mutex::new(None);

/// Our pipelines of the shader's entries here, with the pass's root signature.
struct Pipes {
    occ_scroll: ID3D12PipelineState,
    occ_carve: ID3D12PipelineState,
    occ_solid: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    occ: ID3D12Resource,
    /// The opening plane's log: its words read back ([`plane_log`]).
    plane_log: Option<ID3D12Resource>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pipes {}
// SAFETY: as above.
unsafe impl Sync for Pipes {}

/// Makes the pipelines where this run uses them (`super::warm`).
pub(super) fn warm(device: &ID3D12Device, pass: &Pass) {
    if occ_wanted() || (refl_share() > 0.0 && trace()) {
        let _ = pipes(device, pass);
    }
}

fn pipes(device: &ID3D12Device, pass: &Pass) -> Option<&'static Pipes> {
    static PIPES: PerLight<Option<Pipes>> = PerLight::new();
    PIPES
        .get_or_init(|| {
            let made = || -> windows::core::Result<Pipes> {
                use windows::core::s;
                let codes =
                    crate::ours::codes(source(), &[s!("occ_scroll"), s!("occ_carve"), s!("occ_solid"), s!("reflection_fill")], s!("cs_5_1"))?;
                let make = |i: usize| crate::pipeline::ours_compute(device, &pass.root, &pass.root_bytes, &codes[i]);
                Ok(Pipes {
                    occ_scroll: make(0)?,
                    occ_carve: make(1)?,
                    occ_solid: make(2)?,
                    reflect: make(3)?,
                    occ: occ_grid(device)?.0,
                    plane_log: if opening_plane_log() { Some(readback(device, PLANE_LOG_BYTES)?) } else { None },
                })
            };
            made().map_err(|e| tracing::error!("screen probes: the sky term's pipelines could not be made ({e}); it is left out")).ok()
        })
        .as_ref()
}

/// A buffer the CPU reads back.
fn readback(device: &ID3D12Device, bytes: u64) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the out pointer is ours.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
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
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

/// A raw view of `words` 32-bit words from `first`, readable or writable.
fn raw_srv(first: u64, words: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV { FirstElement: first, NumElements: words, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
        },
    }
}
fn raw_uav(words: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: words, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW },
        },
    }
}

/// A table's null views of the occupancy grid (`occ`) and the openings (`portals`).
pub(super) fn null_views(device: &ID3D12Device, occ: D3D12_CPU_DESCRIPTOR_HANDLE, portals: D3D12_CPU_DESCRIPTOR_HANDLE) {
    // SAFETY: slots of our heap; null views.
    unsafe {
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&raw_uav(1)), occ);
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&raw_srv(0, 1)), portals);
    }
}

/// What a trace adds: the constants at b1, and the pipelines when the grid is filled.
pub(super) struct Frame {
    pub(super) constants: [u32; G4_CONSTANTS as usize],
    occ: Option<&'static Pipes>,
    /// The openings uploaded, kept for the opening plane's log.
    records: Vec<[f32; 16]>,
}

/// The trace's part: the switches, the cube's presence, the grid's view (table slot `occ_at`) and the openings
/// uploaded into the list's upload memory (slot `portals_at`), those about the trace's camera `at` where it was read,
/// else about the camera of the last opening drawn.
#[allow(clippy::too_many_arguments)]
pub(super) fn frame(
    list: &HostList,
    device: &ID3D12Device,
    pass: &Pass,
    cube: bool,
    eye: bool,
    at: Option<[f32; 3]>,
    occ_at: D3D12_CPU_DESCRIPTOR_HANDLE,
    portals_at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Frame {
    let mut constants = [0u32; G4_CONSTANTS as usize];
    if !occ_wanted() {
        return Frame { constants, occ: None, records: Vec::new() };
    }
    let mut flags = if sky_term() { G4_SKY } else { 0 } | if openings_read() { G4_OPENINGS } else { 0 };
    if cube {
        flags |= G4_CUBE;
    }
    let occ = if eye { pipes(device, pass) } else { None };
    if let Some(p) = occ {
        flags |= G4_OCC;
        // SAFETY: a slot of our heap; our live buffer.
        unsafe { device.CreateUnorderedAccessView(&p.occ, None::<&ID3D12Resource>, Some(&raw_uav((occ_bytes() / 4) as u32)), occ_at) };
        list.keep(&p.occ);
    }
    let mut count = 0u32;
    let mut kept = Vec::new();
    if openings_read() {
        let records = crate::portals::records_near_camera(at, PORTALS_RADIUS, PORTALS_MOST);
        let bytes = (records.len() * crate::portals::RECORD_BYTES) as u64;
        if bytes > 0
            && let Some((buffer, offset, _, data)) = list.scratch_view(bytes)
        {
            // SAFETY: `bytes` of mapped upload memory the list holds until its reset; a slot of our heap.
            unsafe {
                std::ptr::copy_nonoverlapping(records.as_ptr().cast::<u8>(), data, bytes as usize);
                device.CreateShaderResourceView(&*buffer, Some(&raw_srv(offset / 4, (bytes / 4) as u32)), portals_at);
            }
            count = records.len() as u32;
        }
        if opening_plane_log() {
            kept = records.clone();
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let n = SAID.fetch_add(1, Relaxed);
        if n == 0 || (n + 1).is_power_of_two() && n < 4096 {
            tracing::info!(openings = records.len(), cube, traces = n + 1, "screen probes: the room's openings as lights (the set's openings)");
        }
    }
    constants[0] = flags | count << 8;
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(sky_term = sky_term(), openings = openings(), cube, grid = occ.is_some(), "screen probes: the sky term (the set's sky term, the set's openings)"));
    Frame { constants, occ, records: kept }
}

impl Frame {
    /// The occupancy grid neither read nor filled this trace.
    pub(super) fn no_grid(&mut self) {
        self.occ = None;
        self.constants[0] &= !G4_OCC;
    }
}

/// The occupancy grid filled from this frame's depth: the cells new to the window cleared, the empty space the
/// camera sees through, then the surfaces. After the trace's bindings are set.
/// `scroll`: the camera's cell may have moved since the grid's window was set (else its scroll is left out).
/// `quick`: the carve's quarter of the pixels a frame (the shader's `HY_OCC_QUICK`, the set's occ quick).
pub(super) fn fill(f: &Frame, list: &HostList, list7: &ID3D12GraphicsCommandList7, width: u32, height: u32, scroll: bool, quick: bool) {
    let Some(p) = f.occ else { return };
    let carve = if quick { 64 } else { 32 };
    let steps = [
        (&p.occ_scroll, [OCC_CELLS / 4, OCC_CELLS / 4, OCC_CELLS / 4]),
        (&p.occ_carve, [width.div_ceil(carve), height.div_ceil(carve), 1]),
        (&p.occ_solid, [width.div_ceil(16), height.div_ceil(16), 1]),
    ];
    for (pipeline, [x, y, z]) in steps.into_iter().skip(usize::from(!scroll)) {
        // SAFETY: an open list with our root signature and views bound.
        unsafe {
            list.list().SetPipelineState(pipeline);
            list.list().Dispatch(x, y, z);
        }
        barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    }
}

/// The opening plane's log, after the trace (`frame`: the trace's constant 0, the frame the shader marks its words
/// with): every 64th trace the openings' words are copied out of the grid's buffer, and the copy before (64 traces
/// old, long done on the card) is read and said where it differs from the last said (at most 512 lines).
pub(super) fn plane_log(f: &Frame, list: &HostList, list7: &ID3D12GraphicsCommandList7, frame: u32) {
    let Some(p) = f.occ else { return };
    let Some(back) = p.plane_log.as_ref() else { return };
    static TRACES: AtomicU64 = AtomicU64::new(0);
    if TRACES.fetch_add(1, Relaxed) % 64 != 0 {
        return;
    }
    static PENDING: Mutex<Option<(u32, Vec<[f32; 16]>)>> = Mutex::new(None);
    static LAST: Mutex<String> = Mutex::new(String::new());
    static SAID: AtomicU64 = AtomicU64::new(0);
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, records)) = pending.take() {
        let mut words = vec![0u32; PORTALS_MOST];
        // SAFETY: our readback buffer, its copy finished 64 traces ago; `words` holds its bytes.
        unsafe {
            let mut data = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: PLANE_LOG_BYTES as usize };
            if back.Map(0, Some(&range), Some(&mut data)).is_ok() && !data.is_null() {
                std::ptr::copy_nonoverlapping(data.cast::<u32>(), words.as_mut_ptr(), PORTALS_MOST);
                back.Unmap(0, Some(&D3D12_RANGE::default()));
            }
        }
        let text = plane_words(&words, &records, at);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if *last != text && SAID.fetch_add(1, Relaxed) < 512 {
            tracing::info!(frame = at, openings = records.len(), "screen probes: the openings at their own plane (LARP_PROBE_OPENING_LOG): {text}");
            *last = text;
        }
    }
    let from = (OCC_CELLS as u64).pow(3) * 4 + 16;
    let to_copy = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
    };
    let back_again = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    };
    let group = |g: &D3D12_GLOBAL_BARRIER| D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: g } };
    // SAFETY: an open list; our live buffers, which the list holds; groups pointing at live barriers.
    unsafe {
        list7.Barrier(&[group(&to_copy)]);
        list.list().CopyBufferRegion(back, 0, &p.occ, from, PLANE_LOG_BYTES);
        list7.Barrier(&[group(&back_again)]);
    }
    list.keep(&p.occ);
    list.keep(back);
    *pending = Some((frame, f.records.clone()));
}

/// The log's text for the openings' words (`records`: the openings uploaded that trace; `frame`: its constant 0):
/// each opening tested that frame as `k (x y z) w x h m: shut/points -> share kept`, `small` where it was too small
/// to test.
fn plane_words(words: &[u32], records: &[[f32; 16]], frame: u32) -> String {
    let mut out = Vec::new();
    for (k, r) in records.iter().enumerate().take(words.len()) {
        let w = words[k];
        if w >> 16 != frame & 0xffff {
            continue;
        }
        let corner = |i: usize| [r[i * 4], r[i * 4 + 1], r[i * 4 + 2]];
        let n = if r[3] >= 4.0 { 4 } else { 3 };
        let centre: [f32; 3] = std::array::from_fn(|c| (0..n).map(|i| corner(i)[c]).sum::<f32>() / n as f32);
        let len = |a: [f32; 3], b: [f32; 3]| (0..3).map(|c| (a[c] - b[c]).powi(2)).sum::<f32>().sqrt();
        let (wide, high) = (len(corner(1), corner(0)), len(corner(n - 1), corner(0)));
        let (points, shut) = ((w >> 8) & 0xff, w & 0xff);
        let place = format!("{k} ({:.1} {:.1} {:.1}) {wide:.1} x {high:.1} m", centre[0], centre[1], centre[2]);
        if points == 0 {
            out.push(format!("{place}: small"));
        } else {
            let kept = (2.0 - 2.0 * shut as f32 / points as f32).clamp(0.0, 1.0);
            out.push(format!("{place}: {shut}/{points} -> {kept:.2}"));
        }
    }
    if out.is_empty() { "none tested".to_owned() } else { out.join("; ") }
}

/// The scene's depth a trace read, kept weakly for the reflections' fill and the history fill.
pub(super) fn note_depth(copy: &Arc<crate::resource::HostTexture>) {
    *DEPTH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held { copy: Arc::downgrade(copy) });
}

/// The depth last noted, if it still lives.
pub(super) fn depth_noted() -> Option<Arc<crate::resource::HostTexture>> {
    held(&DEPTH)
}

/// the reflections' fill: behind the title's ray misses and their scaling (`crate::ambient`), over the reflections'
/// image `target` (the title's, in the unordered access layout).
pub(crate) fn reflections_filled(list: &HostList, state: &mut crate::draw::State, target: &Arc<crate::resource::HostTexture>) {
    let _light = crate::lighting::hold();
    let share = refl_share();
    if share <= 0.0 || !fast() || !trace() {
        return;
    }
    // SAFETY: a live resource.
    let d = unsafe { target.texture.GetDesc() };
    let format = match d.Format {
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return,
    };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.DepthOrArraySize != 1 {
        return;
    }
    let (Some(cube_copy), Some(resolved_copy), Some(depth_copy)) = (held(&SKY_CUBE), held(&RESOLVED), held(&DEPTH)) else {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) == 600 {
            tracing::warn!("reflections' fill: no sky cube, resolved light or depth seen (the reflections' fill); left as they are");
        }
        return;
    };
    // SAFETY: a live resource.
    let dd = unsafe { depth_copy.texture.GetDesc() };
    let Some((_, Some(stencil))) = depth_views(dd.Format) else { return };
    let Some(host) = crate::host::host() else { return };
    let Some(pass) = pass(&host.device) else { return };
    let Some(p) = pipes(&host.device, pass) else { return };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return };
    for copy in [&cube_copy, &resolved_copy, &depth_copy] {
        crate::list::reads_kept(list, copy);
    }
    let (width, height) = (d.Width as u32, d.Height);
    let (cpu, table) = pass.table(&host.device);
    let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
    let exits = super::exits();
    let mut constants = [0u32; CONSTANTS as usize];
    constants[2] = width;
    constants[3] = height;
    constants[12] = INTERIOR_BITS;
    let mut g4 = [0u32; G4_CONSTANTS as usize];
    g4[0] = G4_CUBE | if exits.is_some() { G4_EXITS } else { 0 };
    g4[1] = share.to_bits();
    g4[2] = exits.map_or(0, |(_, across, down)| across | down << 16);
    let mut views = Vec::new();
    if let Some((e, _, _)) = exits {
        // SAFETY: our live buffer.
        views.push((P_WORDS, unsafe { e.GetGPUVirtualAddress() }));
        list.keep(e);
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(share, width, height, "reflections' fill: the misses inside take the probes' light by daylight (the reflections' fill)"));
    crate::cardzones::own(list, "layer: reflections filled from the probes");
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: an open list; slots of our heap; live textures the list holds; our heap, root signature and pipeline.
    unsafe {
        let device = &host.device;
        device.CreateShaderResourceView(&depth_copy.texture, Some(&srv(stencil, 1)), at(1));
        device.CreateUnorderedAccessView(&target.texture, None::<&ID3D12Resource>, Some(&uav(format)), at(4));
        device.CreateShaderResourceView(&resolved_copy.texture, Some(&srv(DXGI_FORMAT_R32_UINT, 0)), at(6));
        device.CreateShaderResourceView(&cube_copy.texture, Some(&srv_faces(DXGI_FORMAT_R11G11B10_FLOAT)), at(7));
        let l = list.list();
        bind(l, pass, table, &views);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.as_ptr().cast(), 0);
        l.SetPipelineState(&p.reflect);
        l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    for t in [&target.texture, &depth_copy.texture, &resolved_copy.texture, &cube_copy.texture] {
        list.keep(t);
    }
    list.keep(&pass.spare);
    state.after_foreign(list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::s;

    /// The occupancy grid's slot of a world cell (the shader's `occ_at`, inside the window).
    fn slot(c: [i32; 3]) -> usize {
        let m = OCC_CELLS as i32 - 1;
        (((c[2] & m) * OCC_CELLS as i32 + (c[1] & m)) * OCC_CELLS as i32 + (c[0] & m)) as usize
    }
    fn cell_of(p: [f32; 3]) -> [i32; 3] {
        p.map(|c| (c / OCC_CELL).floor() as i32)
    }
    /// What `occ_solid` writes for a surface: the cell of every point of it (here every 2 cm), on the plane `x`.
    fn surface(grid: &mut [u32], x: f32, y: [f32; 2], z: [f32; 2], skip: Option<[f32; 4]>) {
        let mut yy = y[0];
        while yy <= y[1] {
            let mut zz = z[0];
            while zz <= z[1] {
                if !skip.is_some_and(|w| yy > w[0] && yy < w[1] && zz > w[2] && zz < w[3]) {
                    grid[slot(cell_of([x, yy, zz]))] = 2;
                }
                zz += 0.02;
            }
            yy += 0.02;
        }
    }

    /// A synthetic room: a probe at (2, 2, 1.5) m, the wall at x = 4.1 with a window (y 1.25 to 2.75, z 1 to 2.2)
    /// and a small one (y 3.1 to 3.8, z 1.2 to 1.9); the wall's cells solid, the windows' empty. With a curtain
    /// 10 cm inside the big window the shader's `opening_plane_open` shuts it (0); without one it stays open (1),
    /// the wall round it not counted; a curtain over half of it leaves it open, over four fifths shuts it (two cells across
    /// hold the points); the small one is not tested.
    #[test]
    #[ignore = "needs a D3D12 device"]
    fn a_curtain_at_the_opening_shuts_it() {
        let entry = "\nRWByteAddressBuffer plane_out : register(u9);\n[numthreads(1, 1, 1)]\nvoid plane_check(uint3 id : SV_DispatchThreadID)\n{\n    float4 c0 = asfloat(portals.Load4(id.x * 64)), c1 = asfloat(portals.Load4(id.x * 64 + 16));\n    float4 c2 = asfloat(portals.Load4(id.x * 64 + 32)), c3 = asfloat(portals.Load4(id.x * 64 + 48));\n    float3 probe = asfloat(uint3(g4_unused0, g4_unused1, g4_unused2));\n    int3 origin = int3(floor(probe / occ_cell)) - int(occ_cells / 2);\n    uint shut, total;\n    float open = opening_plane_open(c0.xyz, c1.xyz, c2.xyz, c3.xyz, c0.w >= 4, probe, origin, shut, total);\n    plane_out.Store3(id.x * 12, uint3(asuint(open), shut, total));\n}\n";
        let text = format!("{}{entry}", super::super::source_with(false, false, &[]));
        let code = crate::host::compile(&text, s!("plane_check"), s!("cs_5_1")).expect("the check compiles");
        let probe = [2.0f32, 2.0, 1.5];
        let quad = |y: [f32; 2], z: [f32; 2]| -> [f32; 16] {
            let x = 4.1;
            [x, y[0], z[0], 4.0, x, y[1], z[0], 0.0, x, y[1], z[1], 0.0, x, y[0], z[1], 0.0]
        };
        let (big, small) = (quad([1.25, 2.75], [1.0, 2.2]), quad([3.1, 3.8], [1.2, 1.9]));
        let run = |curtain: Option<f32>| -> Vec<(f32, u32, u32)> {
            let mut grid = vec![0u32; (OCC_BYTES / 4) as usize];
            // The room's air seen empty, then the wall round both windows solid.
            for z in 0..6 {
                for y in 0..8 {
                    for x in 0..8 {
                        grid[slot([x, y, z])] = 1;
                    }
                }
            }
            surface(&mut grid, 4.1, [0.0, 2.95], [0.0, 3.0], Some([1.25, 2.75, 1.0, 2.2]));
            surface(&mut grid, 4.1, [2.95, 4.0], [0.0, 3.0], Some([3.1, 3.8, 1.2, 1.9]));
            if let Some(top) = curtain {
                surface(&mut grid, 4.0, [1.25, top], [1.0, 2.2], None);
            }
            // SAFETY: plain D3D12 calls on objects made here, waited for before they go.
            unsafe { dispatch(&code, &grid, &[big, small], probe) }
        };
        let open = run(None);
        let shut = run(Some(2.75));
        let half = run(Some(1.95));
        let most = run(Some(2.45));
        assert_eq!(open[0], (1.0, 0, 9), "no curtain: open, the wall round it not counted");
        assert_eq!(shut[0], (0.0, 9, 9), "a curtain over the whole window: shut");
        assert_eq!(half[0], (1.0, 3, 9), "a curtain over half of it: open");
        assert_eq!(most[0], (0.0, 9, 9), "a curtain over four fifths: the cells (0.5 m) see it whole");
        assert_eq!(open[1], (1.0, 0, 0), "a window under a metre across is not tested");
        assert_eq!(shut[1], (1.0, 0, 0));
    }

    /// A street whose road lies 3 cm above a cell's edge, so that its own cells are solid, with a wall (3 m high) and a
    /// vehicle's side (z to 1.5 m) on it. With `OCC_OWN` the road's rays reach the sky, and the ones towards the wall,
    /// the vehicle and a ceiling stay blocked; without it the road's own cells stop them.
    #[test]
    #[ignore = "needs a D3D12 device"]
    fn a_road_does_not_block_its_own_rays() {
        let entry = "\nRWByteAddressBuffer way_out : register(u9);\n[numthreads(1, 1, 1)]\nvoid way_check(uint3 id : SV_DispatchThreadID)\n{\n    float3 o = asfloat(portals.Load3(id.x * 64)), n = asfloat(portals.Load3(id.x * 64 + 16)), d = asfloat(portals.Load3(id.x * 64 + 32));\n    float3 e = asfloat(uint3(g4_unused0, g4_unused1, g4_unused2));\n    way_out.Store3(id.x * 12, uint3(asuint(1.0), occ_way_from(e, o - e, n, normalize(d)), 0));\n}\n";
        let eye = [4.0f32, 4.0, 5.0];
        let road = 2.03f32;
        let mut grid = vec![1u32; (OCC_BYTES / 4) as usize];
        for y in -12..24 {
            for x in -12..24 {
                grid[slot([x, y, 4])] = 2;
            }
        }
        surface(&mut grid, 8.1, [-6.0, 12.0], [road, road + 3.0], None);
        surface(&mut grid, 0.1, [-6.0, 12.0], [road, road + 1.5], None);
        let up = [0.0f32, 0.0, 1.0];
        let ray = |p: [f32; 3], n: [f32; 3], d: [f32; 3]| -> [f32; 16] {
            [p[0], p[1], p[2], 0.0, n[0], n[1], n[2], 0.0, d[0], d[1], d[2], 0.0, 0.0, 0.0, 0.0, 0.0]
        };
        let on_road = |x: f32| [x, 4.0, road + 0.04];
        let rays = [
            ray(on_road(4.0), up, [0.0, 1.0, 0.15]),
            ray(on_road(4.0), up, [0.0, 1.0, 0.4]),
            ray(on_road(4.0), up, up),
            ray(on_road(6.6), up, [1.0, 0.0, 0.3]),
            ray(on_road(7.7), up, [1.0, 0.0, 0.05]),
            ray(on_road(1.2), up, [-1.0, 0.0, 0.3]),
            ray([8.06, 4.0, 3.2], [-1.0, 0.0, 0.0], [-1.0, 0.0, 1.0]),
        ];
        let ways = |own: bool| -> Vec<u32> {
            let defined: &[&str] = if own { &["OCC_OWN"] } else { &[] };
            let text = format!("{}{entry}", super::super::source_with(false, false, defined));
            let code = crate::host::compile(&text, s!("way_check"), s!("cs_5_1")).expect("the check compiles");
            // SAFETY: plain D3D12 calls on objects made here, waited for before they go.
            unsafe { dispatch(&code, &grid, &rays, eye) }.into_iter().map(|r| r.1).collect()
        };
        let (before, after) = (ways(false), ways(true));
        assert_eq!(&before[..2], &[1, 1], "the road's own cells stop its low rays");
        assert_eq!(after, [0, 0, 0, 1, 1, 1, 0], "the road's rays pass, the wall and the vehicle block, the wall's ray leaves it");
    }

    /// Runs `code` over `portals` (a record a group) with `grid` as the occupancy grid; each record's three words (for
    /// `plane_check` the share, shut, points).
    unsafe fn dispatch(code: &[u8], grid: &[u32], portals: &[[f32; 16]], probe: [f32; 3]) -> Vec<(f32, u32, u32)> {
        // SAFETY: as the caller's.
        unsafe {
            let device = super::super::worldcache::tests::Card::fast();
            let params = [
                crate::host::root_param_constants(1, G4_CONSTANTS),
                root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 8),
                root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 12),
                root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 9),
            ];
            let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).expect("the root signature");
            let blob = blob.expect("the root signature");
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())).expect("the root");
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .expect("the pipeline");
            let made = |kind: D3D12_HEAP_TYPE, bytes: u64, uav: bool, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: bytes,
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
            let filled = |bytes: &[u8]| -> ID3D12Resource {
                let r = made(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, false, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut p = std::ptr::null_mut();
                r.Map(0, None, Some(&mut p)).expect("mapped");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
                r.Unmap(0, None);
                r
            };
            let bytes = |w: &[u32]| std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 4).to_vec();
            let grid_up = filled(&bytes(grid));
            let occ = made(D3D12_HEAP_TYPE_DEFAULT, grid_up.GetDesc().Width, true, D3D12_RESOURCE_STATE_COMMON);
            let flat: Vec<u32> = portals.iter().flatten().map(|f| f.to_bits()).collect();
            let records = filled(&bytes(&flat));
            let out = made(D3D12_HEAP_TYPE_DEFAULT, 4096, true, D3D12_RESOURCE_STATE_COMMON);
            let back = made(D3D12_HEAP_TYPE_READBACK, 4096, false, D3D12_RESOURCE_STATE_COPY_DEST);
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).expect("a list");
            let list7: ID3D12GraphicsCommandList7 = list.cast().expect("enhanced barriers");
            let global = |sb, sa, ab, aa| D3D12_GLOBAL_BARRIER { SyncBefore: sb, SyncAfter: sa, AccessBefore: ab, AccessAfter: aa };
            let group = |g: &D3D12_GLOBAL_BARRIER| D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: g } };
            list.CopyBufferRegion(&occ, 0, &grid_up, 0, grid_up.GetDesc().Width);
            let g = global(D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
            list7.Barrier(&[group(&g)]);
            list.SetComputeRootSignature(&root);
            let mut g4 = [0u32; G4_CONSTANTS as usize];
            g4[0] = G4_OCC | G4_SKY | (portals.len() as u32) << 8;
            g4[3] = probe[0].to_bits();
            g4[4] = probe[1].to_bits();
            g4[5] = probe[2].to_bits();
            list.SetComputeRoot32BitConstants(0, G4_CONSTANTS, g4.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, occ.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, records.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, out.GetGPUVirtualAddress());
            list.Dispatch(portals.len() as u32, 1, 1);
            let g = global(D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_COPY_SOURCE);
            list7.Barrier(&[group(&g)]);
            list.CopyBufferRegion(&back, 0, &out, 0, 4096);
            list.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("signalled");
            while fence.GetCompletedValue() < 1 {
                assert!(device.GetDeviceRemovedReason().is_ok(), "the device stays");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).expect("mapped");
            let w = std::slice::from_raw_parts(p.cast::<u32>(), portals.len() * 3);
            let got = (0..portals.len()).map(|k| (f32::from_bits(w[k * 3]), w[k * 3 + 1], w[k * 3 + 2])).collect();
            back.Unmap(0, None);
            got
        }
    }
}
