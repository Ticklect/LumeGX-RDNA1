//! The sky and the room's openings for the probes' rays, and the reflections' misses inside filled from the probes
//! (`screenprobes_sky.hlsli`). Each behind its own switch, off by default:
//! - the set's sky term: a probe ray that reaches nothing on screen takes the title's sky cube that way where a
//!   persistent occupancy grid lets it through (64^3 cells of 0.5 m about the camera, fixed in the world, filled from
//!   the depth every frame: what is empty and what is solid, never light), else outside the ground's bounce (the
//!   cube's ground level times the mean albedo about the probe) and inside the room's light as before;
//! - the set's openings: a probe inside a room takes the room's openings (`crate::portals`, uploaded each frame,
//!   the 256 nearest) as area lights: the sky cube through the opening where the grid shows sky beyond, else the
//!   ground's level, over the opening's solid angle; openings behind a solid cell are left out;
//! - the reflections' fill (`1` whole): the reflections' misses inside a room take the probes' resolved diffuse
//!   light (times the share) in place of the scaled sky, by daylight only.
//!
//! The light comes from the cube of this frame (x 8 to the scene's units, / k to the probes'), so it follows the
//! title's sky at once; only geometry persists.

use super::*;

/// Whether the sky term is on (part of the lighting set).
pub(super) fn sky_term() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch("sky term", "1").is_some_and(|v| v.trim() == "1"))
}

/// Whether the openings term is on (part of the lighting set).
fn openings() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch("openings", "1").is_some_and(|v| v.trim() == "1"))
}

/// Whether the room's openings are wanted by the probes (`crate::portals` reads them then).
pub(crate) fn openings_on() -> bool {
    openings() && fast() && trace()
}

/// The share of the probes' light a reflection miss inside takes (part of the lighting set).
pub(super) fn refl_share() -> f32 {
    static SHARE: OnceLock<f32> = OnceLock::new();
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

/// The occupancy grid's side in cells (a power of two; the shader's `occ_cells`, `occ_cell` 0.5 m).
const OCC_CELLS: u32 = 64;
/// A cell's size in metres (the shader's `occ_cell`).
pub(super) const OCC_CELL: f32 = 0.5;
/// Its bytes: a word a cell, then the window's origin and a flag.
const OCC_BYTES: u64 = (OCC_CELLS as u64).pow(3) * 4 + 16;
/// The openings uploaded at most, and how far from the camera.
const PORTALS_MOST: usize = 256;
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
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pipes {}
// SAFETY: as above.
unsafe impl Sync for Pipes {}

fn pipes(device: &ID3D12Device, pass: &Pass) -> Option<&'static Pipes> {
    static PIPES: OnceLock<Option<Pipes>> = OnceLock::new();
    PIPES
        .get_or_init(|| {
            let made = || -> windows::core::Result<Pipes> {
                use windows::core::s;
                let make = |entry| -> windows::core::Result<ID3D12PipelineState> {
                    let code = crate::host::compile(source(), entry, s!("cs_5_1"))?;
                    // SAFETY: the description points at live code and our root signature.
                    unsafe {
                        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&pass.root),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                            ..Default::default()
                        })
                    }
                };
                Ok(Pipes {
                    occ_scroll: make(s!("occ_scroll"))?,
                    occ_carve: make(s!("occ_carve"))?,
                    occ_solid: make(s!("occ_solid"))?,
                    reflect: make(s!("reflection_fill"))?,
                    occ: buffer(device, OCC_BYTES)?,
                })
            };
            made().map_err(|e| tracing::error!("screen probes: the sky term's pipelines could not be made ({e}); it is left out")).ok()
        })
        .as_ref()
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
        return Frame { constants, occ: None };
    }
    let mut flags = if sky_term() { G4_SKY } else { 0 } | if openings() { G4_OPENINGS } else { 0 };
    if cube {
        flags |= G4_CUBE;
    }
    let occ = if eye { pipes(device, pass) } else { None };
    if let Some(p) = occ {
        flags |= G4_OCC;
        // SAFETY: a slot of our heap; our live buffer.
        unsafe { device.CreateUnorderedAccessView(&p.occ, None::<&ID3D12Resource>, Some(&raw_uav((OCC_BYTES / 4) as u32)), occ_at) };
        list.keep(&p.occ);
    }
    let mut count = 0u32;
    if openings() {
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
        static SAID: AtomicU64 = AtomicU64::new(0);
        let n = SAID.fetch_add(1, Relaxed);
        if n == 0 || (n + 1).is_power_of_two() && n < 4096 {
            tracing::info!(openings = records.len(), cube, traces = n + 1, "screen probes: the room's openings as lights (the set's openings)");
        }
    }
    constants[0] = flags | count << 8;
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(sky_term = sky_term(), openings = openings(), cube, grid = occ.is_some(), "screen probes: the sky term (the set's sky term, the set's openings)"));
    Frame { constants, occ }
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

/// The scene's depth a trace read, kept weakly for the reflections' fill.
pub(super) fn note_depth(depth: This, copy: &Arc<crate::resource::HostTexture>) {
    if refl_share() > 0.0 {
        *DEPTH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held { resource: depth, copy: Arc::downgrade(copy) });
    }
}

/// the reflections' fill: behind the title's ray misses and their scaling (`crate::ambient`), over the reflections'
/// image `target` (the title's, in the unordered access layout).
pub(crate) fn reflections_filled(list: &HostList, state: &mut crate::draw::State, target: &Arc<crate::resource::HostTexture>) {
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
    let (Some((cube, cube_copy)), Some((resolved, resolved_copy)), Some((depth, depth_copy))) = (held(&SKY_CUBE), held(&RESOLVED), held(&DEPTH)) else {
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
    for r in [cube, resolved, depth] {
        crate::list::uses(list, r, 0x40);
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
