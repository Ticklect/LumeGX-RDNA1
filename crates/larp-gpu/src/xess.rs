//! Intel XeSS super resolution in place of the title's FidelityFX upscaler (from Larp-Navi,
//! kazin1898/Larp-Navi, GPL-3.0-or-later):
//! the third answer of [`crate::dlss`], whose entry points pass a context
//! made for XeSS here. XeSS takes what DLSS takes (colour, depth, motion
//! vectors at the render size, the jitter in pixels, a reset), so a
//! dispatch is the title's FidelityFX description read as the DLSS path
//! reads it and recorded by Intel's runtime into the title's host list
//! where the dispatch stands.
//!
//! The runtime is Intel's `libxess.dll` (XeSS SDK, `xess.h`,
//! `xess_d3d12.h`), loaded by path from `xess\` beside `larp.exe`,
//! `larp.exe`'s own folder, or the folder `LARP_XESS_PATH` names. It runs
//! on any D3D12 card with shader model 6.4 (the DP4a path off Intel cards).
//!
//! What the SDK's guide (`xess_sr_developer_guide_english.md`) asks, and
//! how the title's description gives it:
//! - inputs in `NON_PIXEL_SHADER_RESOURCE`, the output in
//!   `UNORDERED_ACCESS`: the states the DLSS path puts them in
//!   ([`crate::dlss::input_resource`], [`crate::dlss::output_resource`]);
//!   the runtime records no barriers of its own on them.
//! - the jitter in pixels, in `[-0.5, 0.5]`, as applied to the projection
//!   (`[2][0] += Jx * 2 / W`, `[2][1] -= Jy * 2 / H`): FidelityFX's
//!   convention, passed as the title states it (`LARP_XESS_JITTER=negate`
//!   flips it, to look for a sign slip).
//! - motion vectors from the current frame to the last in pixels at the
//!   render size, scaled by `xessSetVelocityScale`: the description's
//!   motion vector scale.
//! - pre-exposed colour: the inverse of the pre-exposure as the exposure
//!   multiplier.
//! - the input size within the quality preset's range: the preset is
//!   picked from the title's largest render size against its output size
//!   ([`preset`]), and each dispatch passes its render size.
//!
//! The context is initialised at the first dispatch, when it is known
//! whether the title hands an exposure texture; its pipelines are built
//! (blocking) when the title makes its context, at its start or reset.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::object::This;

/// `LARP_XESS_SANITIZE` (default ON): runs a lightweight 1-pass compute shader
/// before `xessD3D12Execute` that heals NaN/Inf/negative/FP16-overflow HDR texels
/// so Intel XeSS DP4a's temporal feedback loop cannot blow them up into neon
/// cyan/blue/purple/white bloom clouds. Set `LARP_XESS_SANITIZE=0` to disable.
fn sanitize_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_XESS_SANITIZE").ok().as_deref().map(str::trim),
            Some("0" | "off" | "OFF" | "false" | "FALSE")
        )
    })
}

const SANITIZE_HLSL: &str = r#"
cbuffer Size : register(b0) {
    uint width;
    uint height;
};
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);

bool is_clean(float3 v) {
    return !any(isnan(v)) && !any(isinf(v)) && all(v >= 0.0) && all(v <= 65000.0);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    int2 p = int2(id.xy);
    float4 c = src.Load(int3(p, 0));
    if (!is_clean(c.rgb)) {
        int2 lim = int2(width - 1, height - 1);
        float3 acc = float3(0.0, 0.0, 0.0);
        float w = 0.0;
        [unroll]
        for (int dy = -1; dy <= 1; ++dy) {
            [unroll]
            for (int dx = -1; dx <= 1; ++dx) {
                if (dx == 0 && dy == 0) continue;
                int2 q = clamp(p + int2(dx, dy), int2(0, 0), lim);
                float3 n = src.Load(int3(q, 0)).rgb;
                if (is_clean(n)) {
                    acc += min(n, 256.0);
                    w += 1.0;
                }
            }
        }
        c.rgb = (w > 0.0) ? (acc / w) : float3(0.0, 0.0, 0.0);
    } else {
        float peak = max(c.r, max(c.g, c.b));
        if (peak > 1024.0) {
            c.rgb *= (1024.0 / peak);
        }
    }
    if (isnan(c.a) || isinf(c.a)) c.a = 1.0;
    dst[p] = c;
}
"#;

const SANITIZE_VIEWS: u32 = 64;

struct Sanitizer {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    clean: Mutex<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 interfaces are free-threaded; mutable `clean` is behind a Mutex.
unsafe impl Send for Sanitizer {}
unsafe impl Sync for Sanitizer {}

fn sanitize_usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

fn sanitizer_transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

impl Sanitizer {
    fn new(device: &ID3D12Device) -> windows::core::Result<Sanitizer> {
        use windows::core::s;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 1,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, 2),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            ..Default::default()
        };
        let code = crate::host::compile(SANITIZE_HLSL, s!("main"), s!("cs_5_1"))?;
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: SANITIZE_VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Sanitizer {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pso,
                clean: Mutex::new(None),
            })
        }
    }

    fn target(&self, device: &ID3D12Device, src_desc: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
        let mut slot = self.clean.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref() {
            let d = unsafe { existing.GetDesc() };
            if (d.Width, d.Height, d.Format) == (src_desc.Width, src_desc.Height, src_desc.Format) {
                return Some(existing.clone());
            }
        }
        if src_desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || src_desc.DepthOrArraySize != 1
            || src_desc.SampleDesc.Count != 1
            || !sanitize_usable(device, src_desc.Format)
        {
            return None;
        }
        let made_desc = D3D12_RESOURCE_DESC {
            MipLevels: 1,
            Alignment: 0,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..*src_desc
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        let res = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &made_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
        };
        let tex = res.ok().and(made)?;
        tracing::info!(
            size = format_args!("{}x{}", src_desc.Width, src_desc.Height),
            format = src_desc.Format.0,
            "XeSS: HDR NaN/Inf color sanitizer active (LARP_XESS_SANITIZE=1)"
        );
        *slot = Some(tex.clone());
        Some(tex)
    }

    /// Sanitizes `color` (in `NON_PIXEL_SHADER_RESOURCE`) into a persistent
    /// UAV-backed texture and leaves the returned texture in
    /// `NON_PIXEL_SHADER_RESOURCE` ready for `xessD3D12Execute`.
    fn run(
        &self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        color: &ID3D12Resource,
        render: [u32; 2],
    ) -> Option<ID3D12Resource> {
        let src_desc = unsafe { color.GetDesc() };
        let dst = self.target(device, &src_desc)?;
        let width = render[0].min(src_desc.Width as u32);
        let height = render[1].min(src_desc.Height);
        if width == 0 || height == 0 {
            return None;
        }
        let slot = (self.next.fetch_add(1, Relaxed) % (SANITIZE_VIEWS / 2)) * 2;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + ((slot + at) * self.step) as usize };
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(slot * self.step) };
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: src_desc.Format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
            },
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: src_desc.Format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
            },
        };
        let dims = [width, height];
        unsafe {
            device.CreateShaderResourceView(color, Some(&srv), cpu(0));
            device.CreateUnorderedAccessView(&dst, None, Some(&uav), cpu(1));
            list.ResourceBarrier(&[sanitizer_transition(
                &dst,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRoot32BitConstants(0, 2, dims.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu);
            list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.ResourceBarrier(&[sanitizer_transition(
                &dst,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
        }
        Some(dst)
    }
}

static SANITIZER: OnceLock<Option<Sanitizer>> = OnceLock::new();

/// Lets go of the sanitiser's texture on a change of mode or scale
/// (`crate::dlss::resetting`): whether there was one. A list that recorded
/// with it holds its own share until it has run; the next dispatch that
/// needs it makes it again at that dispatch's size.
pub(crate) fn release_sanitizer() -> bool {
    match SANITIZER.get() {
        Some(Some(pass)) => pass.clean.lock().unwrap_or_else(|e| e.into_inner()).take().is_some(),
        _ => false,
    }
}

fn sanitizer(device: &ID3D12Device) -> Option<&'static Sanitizer> {
    SANITIZER.get_or_init(|| match Sanitizer::new(device) {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!("XeSS: HDR color sanitizer unavailable ({e}); passing raw color to XeSS");
            None
        }
    })
    .as_ref()
}

/// `xess_context_handle_t`.
type Handle = *mut c_void;

/// `xess_version_t`.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

/// `xess_d3d12_init_params_t` (packed to 8, as `repr(C)` lays it out).
#[repr(C)]
struct InitParams {
    output: [u32; 2],
    quality: i32,
    flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

/// `xess_d3d12_execute_params_t`.
#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter: [f32; 2],
    exposure: f32,
    reset_history: u32,
    input: [u32; 2],
    color_base: [u32; 2],
    velocity_base: [u32; 2],
    depth_base: [u32; 2],
    responsive_mask_base: [u32; 2],
    reserved0: [u32; 2],
    output_base: [u32; 2],
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

const _: () = {
    assert!(std::mem::size_of::<InitParams>() == 64);
    assert!(std::mem::offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(std::mem::offset_of!(ExecuteParams, jitter) == 48);
    assert!(std::mem::offset_of!(ExecuteParams, input) == 64);
    assert!(std::mem::offset_of!(ExecuteParams, descriptor_heap) == 120);
    assert!(std::mem::size_of::<ExecuteParams>() == 136);
};

/// `xess_result_t`: success, and the warnings (above 0) that are not
/// failures.
const SUCCESS: i32 = 0;

/// `xess_init_flags_t`.
const HIGH_RES_MV: u32 = 1 << 0;
const INVERTED_DEPTH: u32 = 1 << 1;
const EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
const LDR_INPUT_COLOR: u32 = 1 << 6;
const JITTERED_MV: u32 = 1 << 7;
const ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

/// `FFX_UPSCALE_ENABLE_*` create flags of the title's description.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

/// `ffxReturnCode_t` values the title is answered with.
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;

type GetVersion = unsafe extern "C" fn(*mut Version) -> i32;
type CreateContext = unsafe extern "C" fn(device: *mut c_void, context: *mut Handle) -> i32;
type BuildPipelines = unsafe extern "C" fn(Handle, library: *mut c_void, blocking: bool, flags: u32) -> i32;
type Init = unsafe extern "C" fn(Handle, *const InitParams) -> i32;
type Execute = unsafe extern "C" fn(Handle, list: *mut c_void, *const ExecuteParams) -> i32;
type DestroyContext = unsafe extern "C" fn(Handle) -> i32;
type SetPair = unsafe extern "C" fn(Handle, f32, f32) -> i32;
type SetOne = unsafe extern "C" fn(Handle, f32) -> i32;
type LogCallback = unsafe extern "C" fn(message: *const std::ffi::c_char, level: i32);
type SetLogging = unsafe extern "C" fn(Handle, level: i32, Option<LogCallback>) -> i32;

/// The runtime's exports.
struct Api {
    create: CreateContext,
    build: BuildPipelines,
    init: Init,
    execute: Execute,
    destroy: DestroyContext,
    velocity_scale: SetPair,
    exposure_multiplier: SetOne,
    logging: SetLogging,
}

static API: OnceLock<Api> = OnceLock::new();

/// The runtime's version, as `xessGetVersion` names it.
static VERSION: OnceLock<String> = OnceLock::new();

/// The version of the runtime [`prepare`] loaded, where it is ready.
pub fn version() -> Option<String> {
    if ready() { VERSION.get().cloned() } else { None }
}

/// Since the start: contexts made, refused, released; since the last
/// report: executions, failed ones, ones with nothing recorded.
static CREATED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
/// Since the start: title shares let go on a change or a resize, and
/// runtime contexts made anew at a dispatch after one.
static RELEASED: AtomicU64 = AtomicU64::new(0);
static RECREATED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The library's file name.
const LIBRARY: &str = "libxess.dll";

/// The library to load: in the folder `LARP_XESS_PATH` names; without it,
/// the first of `xess\` beside `larp.exe` and `larp.exe`'s own folder that
/// holds one.
fn library_path() -> Result<String, String> {
    if let Some(folder) = std::env::var("LARP_XESS_PATH").ok().filter(|p| !p.trim().is_empty()) {
        return Ok(format!(r"{}\{LIBRARY}", folder.trim_end_matches(['\\', '/'])));
    }
    let program = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    [program.as_ref().map(|p| p.join("xess")), program]
        .into_iter()
        .flatten()
        .map(|folder| folder.join(LIBRARY))
        .find(|file| file.is_file())
        .map(|file| file.display().to_string())
        .ok_or_else(|| format!("Could not find {LIBRARY} beside larp.exe or in its xess subfolder. Set LARP_XESS_PATH to the folder containing {LIBRARY}."))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("{LIBRARY} has no {}", name.to_string_lossy())),
    }
}

/// Loads the runtime once the host device is made and makes a context on
/// it to see that the card takes XeSS. Ok: the line to print; Err: why
/// XeSS is not used. Calling again returns the first answer.
pub fn prepare() -> Result<String, String> {
    static ANSWER: OnceLock<Result<String, String>> = OnceLock::new();
    // (asked before the host device is made: not answered for good, as
    // the next ask may come once it is)
    if ANSWER.get().is_none() && crate::host::host().is_none() {
        return Err("no host D3D12 device yet".to_owned());
    }
    ANSWER.get_or_init(load).clone()
}

/// XeSS can answer: [`prepare`] found the runtime and the card takes it.
/// Asked per frame by the fallback chain, so the answer is cached in a
/// bool (no `Result` clone) and the runtime is not even probed where its
/// library is absent: a run that never picks XeSS, and has no Intel
/// runtime beside the game, never touches it. Where the library is
/// present, the first call that could fall back to XeSS loads it (the
/// disclosure in the log/menu names it when it answers). A runtime
/// installed mid-run is picked up at the next start, as a failed
/// [`prepare`] already was for the rest of the run.
pub fn ready() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    static READY: OnceLock<bool> = OnceLock::new();
    if let Some(&ready) = READY.get() {
        return ready;
    }
    if !*PRESENT.get_or_init(|| library_path().is_ok()) {
        return false;
    }
    // Not answered for good before the host device is made, as in
    // [`prepare`]: the next ask may come once it is.
    if crate::host::host().is_none() {
        return false;
    }
    *READY.get_or_init(|| prepare().is_ok())
}

/// The runtime is loaded (a [`prepare`] went well); never loads it.
pub fn loaded() -> bool {
    API.get().is_some()
}

fn load() -> Result<String, String> {
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let path = library_path()?;
    let (api, version) = open(&host.device, &path)?;
    let _ = API.set(api);
    let _ = VERSION.set(version.clone());
    Ok(format!("XeSS {version} at {path}"))
}

/// The runtime at `path`, its exports and version, once `device` takes a context of it.
fn open(device: &ID3D12Device, path: &str) -> Result<(Api, String), String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let w = wide(path);
    // SAFETY: a terminated path.
    let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!("{LIBRARY} at {path} did not load"));
    }
    let module = module as usize;
    let get_version = export(module, c"xessGetVersion")?;
    // SAFETY: the library's exports, of these signatures (`xess.h`,
    // `xess_d3d12.h`).
    let api = unsafe {
        Api {
            create: std::mem::transmute::<usize, CreateContext>(export(module, c"xessD3D12CreateContext")?),
            build: std::mem::transmute::<usize, BuildPipelines>(export(module, c"xessD3D12BuildPipelines")?),
            init: std::mem::transmute::<usize, Init>(export(module, c"xessD3D12Init")?),
            execute: std::mem::transmute::<usize, Execute>(export(module, c"xessD3D12Execute")?),
            destroy: std::mem::transmute::<usize, DestroyContext>(export(module, c"xessDestroyContext")?),
            velocity_scale: std::mem::transmute::<usize, SetPair>(export(module, c"xessSetVelocityScale")?),
            exposure_multiplier: std::mem::transmute::<usize, SetOne>(export(module, c"xessSetExposureMultiplier")?),
            logging: std::mem::transmute::<usize, SetLogging>(export(module, c"xessSetLoggingCallback")?),
        }
    };
    let mut version = Version::default();
    // SAFETY: the export, of this signature; it writes the version.
    let result = unsafe { std::mem::transmute::<usize, GetVersion>(get_version)(&mut version) };
    let version = if result == SUCCESS {
        format!("{}.{}.{}", version.major, version.minor, version.patch)
    } else {
        "?".to_owned()
    };
    // A context made and dropped: the runtime says here whether the card
    // takes XeSS (an unsupported device or driver is refused at once).
    let mut probe: Handle = std::ptr::null_mut();
    // SAFETY: a live device and an out pointer.
    let result = unsafe { (api.create)(device.as_raw(), &mut probe) };
    if result < SUCCESS || probe.is_null() {
        return Err(format!("XeSS {version} at {path} takes no context on this card ({})", result_name(result)));
    }
    // SAFETY: the context just made.
    unsafe { (api.destroy)(probe) };
    Ok((api, version))
}

fn result_name(result: i32) -> String {
    let name = match result {
        1 => "warning: nonexisting folder",
        2 => "warning: old driver",
        0 => "success",
        -1 => "unsupported device",
        -2 => "unsupported driver",
        -3 => "uninitialized",
        -4 => "invalid argument",
        -5 => "device out of memory",
        -6 => "device error",
        -7 => "not implemented",
        -8 => "invalid context",
        -9 => "operation in progress",
        -10 => "unsupported",
        -11 => "cannot load library",
        -12 => "wrong call order",
        _ => "unknown",
    };
    format!("{result}, {name}")
}

/// The runtime's messages, warnings and errors, into the log.
unsafe extern "C" fn log(message: *const std::ffi::c_char, level: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: a terminated string the runtime passes for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::error!("XeSS: {text}");
    } else {
        tracing::warn!("XeSS: {text}");
    }
}

/// `xess_quality_settings_t` for a ratio of output to render size: the
/// preset whose range of input sizes (`xess_sr_developer_guide`, "Dynamic
/// Input Resolution", XeSS 1.3 and later) holds it, the tightest first.
fn preset(ratio: f32) -> (i32, &'static str) {
    match ratio {
        // No ratio at all is not ultra performance.
        r if !r.is_finite() || r <= 0.0 => (103, "quality"),
        r if r <= 1.01 => (106, "native anti-aliasing"),
        r if r <= 1.51 => (104, "ultra quality"),
        r if r <= 1.71 => (103, "quality"),
        r if r <= 2.01 => (102, "balanced"),
        r if r <= 2.31 => (101, "performance"),
        _ => (100, "ultra performance"),
    }
}

/// A context of the runtime's, destroyed when the last list that recorded
/// with it has run (each holds a share).
struct Runtime {
    handle: Handle,
    /// What the context runs with, once initialised: its init flags, and
    /// the last velocity scale and exposure multiplier set.
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    initialised: Option<u32>,
    velocity_scale: [f32; 2],
    exposure_multiplier: f32,
    /// A dispatch since the context was initialised: the first resets the
    /// history.
    evaluated: bool,
    /// Initialising was refused in this generation
    /// ([`crate::dlss::generation`]) at these init flags: not tried again
    /// until a change, or a dispatch whose exposure texture asks other
    /// flags, instead of at every frame.
    init_failed: Option<(u64, u32)>,
}

// SAFETY: the runtime's context is used under `state`'s lock alone.
unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(api) = API.get() {
            // SAFETY: a context the runtime made; no list that recorded
            // with it is still to run (each held a share).
            let result = unsafe { (api.destroy)(self.handle) };
            if result < SUCCESS {
                tracing::warn!(result = %result_name(result), "XeSS: a context could not be destroyed");
            }
            DESTROYED.fetch_add(1, Relaxed);
        }
    }
}

/// What a runtime context is made for: the title's create flags, largest
/// render size and output size, and the quality preset of their ratio.
#[derive(Clone, Copy)]
struct Shape {
    flags: u32,
    max_render: [u32; 2],
    output: [u32; 2],
    quality: i32,
}

impl Shape {
    fn new(flags: u32, max_render: [u32; 2], output: [u32; 2]) -> Shape {
        let ratio =
            (output[0] as f32 / max_render[0].max(1) as f32).max(output[1] as f32 / max_render[1].max(1) as f32);
        Shape { flags, max_render, output, quality: preset(ratio).0 }
    }
}

/// The XeSS side of a context the title made. The runtime's context is let
/// go on a change of mode or scale ([`Context::release`], from
/// `crate::dlss::resetting`) and made anew before the next dispatch that
/// asks for it ([`ensure`]), at that dispatch's sizes, so the old buffers
/// and the new are not resident together and a context the title keeps
/// across a change still answers.
pub(crate) struct Context {
    inner: Mutex<Inner>,
}

struct Inner {
    runtime: Option<Arc<Runtime>>,
    shape: Shape,
    /// The generation ([`crate::dlss::generation`]) in which making the
    /// runtime context was last refused: not tried again until a change.
    refused_generation: Option<u64>,
}

impl Context {
    /// Lets go of the runtime context and its buffers: whether there was
    /// one. What a recorded list holds stays until that list has run.
    pub(crate) fn release(&self) -> bool {
        let runtime = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.refused_generation = None;
            inner.runtime.take()
        };
        let had = runtime.is_some();
        if had {
            RELEASED.fetch_add(1, Relaxed);
        }
        // Dropped outside the lock: destroying a context is the runtime's
        // call, and a dispatch making one again waits on the lock alone.
        drop(runtime);
        had
    }

    /// The runtime context and the shape it was made for, where there is
    /// one.
    fn runtime(&self) -> Option<(Arc<Runtime>, Shape)> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.runtime.clone().map(|runtime| (runtime, inner.shape))
    }
}

/// The runtime context for a dispatch asking `render` to `upscale`, made
/// anew where a change let it go, where it was made for other sizes than
/// the dispatch asks (another output, or a render past its largest), or
/// where its buffers are far larger than a resetting dispatch needs
/// ([`crate::dlss::shrink_worthwhile`]). Called before the dispatch is
/// recorded, as making it builds pipelines. A refusal is latched for the
/// generation: the dispatch then records nothing, as a refused context's
/// always has, until the next change.
pub(crate) fn ensure(ctx: &Context, render: [u32; 2], upscale: [u32; 2], reset: bool) {
    let release = crate::dlss::context_release();
    let mut inner = ctx.inner.lock().unwrap_or_else(|e| e.into_inner());
    if inner.runtime.is_some() {
        let shape = inner.shape;
        let fits = upscale == shape.output
            && render[0] <= shape.max_render[0]
            && render[1] <= shape.max_render[1];
        let shrink = crate::dlss::shrink_worthwhile(shape.max_render, render, reset, release)
            || crate::dlss::shrink_worthwhile(shape.output, upscale, reset, release);
        if !release || (fits && !shrink) {
            return;
        }
        let max_render = if crate::dlss::shrink_worthwhile(shape.max_render, render, reset, release) {
            render
        } else {
            [shape.max_render[0].max(render[0]), shape.max_render[1].max(render[1])]
        };
        inner.shape = Shape::new(shape.flags, max_render, upscale);
        // The title's share goes before the new context is made; a
        // recorded list's share keeps the old one until it has run.
        drop(inner.runtime.take());
        RELEASED.fetch_add(1, Relaxed);
    } else if inner.refused_generation == Some(crate::dlss::generation()) {
        return;
    } else if release {
        let shape = inner.shape;
        let max_render =
            [shape.max_render[0].max(render[0]), shape.max_render[1].max(render[1])];
        inner.shape = Shape::new(shape.flags, max_render, upscale);
    }
    match make_runtime(&inner.shape) {
        Ok(runtime) => {
            inner.refused_generation = None;
            RECREATED.fetch_add(1, Relaxed);
            inner.runtime = Some(runtime);
        }
        Err(why) => {
            inner.refused_generation = Some(crate::dlss::generation());
            REFUSED.fetch_add(1, Relaxed);
            tracing::error!(
                "XeSS: the title's upscaler context was not made again: {why}; its dispatches record nothing \
                 until the next change of mode or scale"
            );
        }
    }
}

/// The init flags for the title's create flags, with or without the
/// title's exposure texture.
fn init_flags(ffx_flags: u32, exposure_texture: bool) -> u32 {
    let mut flags = 0;
    if ffx_flags & FFX_HDR == 0 {
        flags |= LDR_INPUT_COLOR;
    }
    if ffx_flags & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= HIGH_RES_MV;
    }
    if ffx_flags & FFX_MV_JITTERED != 0 {
        flags |= JITTERED_MV;
    }
    if ffx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= INVERTED_DEPTH;
    }
    if exposure_texture && ffx_flags & FFX_AUTO_EXPOSURE == 0 {
        flags |= EXPOSURE_SCALE_TEXTURE;
    } else {
        flags |= ENABLE_AUTOEXPOSURE;
    }
    flags
}

/// `ffxCreateContext` for XeSS: a runtime context for the title's flags and
/// sizes (`ffxCreateContextDescUpscale`: flags at 0x10, the largest render
/// size at 0x14, the output size at 0x1C), its pipelines built now.
pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    let read = |offset: usize| -> u32 {
        // SAFETY: a field of the title's description.
        unsafe { desc.add(offset).cast::<u32>().read_unaligned() }
    };
    let shape = Shape::new(read(0x10), [read(0x14), read(0x18)], [read(0x1C), read(0x20)]);
    match make_runtime(&shape) {
        Ok(runtime) => (
            Context {
                inner: Mutex::new(Inner {
                    runtime: Some(runtime),
                    shape,
                    refused_generation: None,
                }),
            },
            FFX_OK,
        ),
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::error!(
                "XeSS: the title's upscaler context was not made: {why}; its dispatches record nothing"
            );
            (
                Context {
                    inner: Mutex::new(Inner {
                        runtime: None,
                        shape,
                        // Not tried again at every dispatch: a change of
                        // mode or scale is the next chance.
                        refused_generation: Some(crate::dlss::generation()),
                    }),
                },
                FFX_ERROR,
            )
        }
    }
}

/// A runtime context made for `shape`, its pipelines built now (blocking,
/// as at the title's start or reset). Err: why not.
fn make_runtime(shape: &Shape) -> Result<Arc<Runtime>, String> {
    let (Some(api), Some(host)) = (API.get(), crate::host::host()) else {
        return Err("no XeSS runtime or host device".to_owned());
    };
    // Ordered, preflighted burst (crate::commitmem::preflight): context
    // creation plus the blocking pipeline build below, one at a time.
    let guard = crate::commitmem::preflight(
        "XeSS context creation",
        crate::commitmem::context_estimate(shape.output),
    );
    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: the host device and an out pointer.
    let mut result = unsafe { (api.create)(host.device.as_raw(), &mut handle) };
    if (result < SUCCESS || handle.is_null()) && guard.retry_worth_it() {
        crate::commitmem::release_for_retry("XeSS context creation");
        handle = std::ptr::null_mut();
        // SAFETY: as above; the failed attempt made no context.
        result = unsafe { (api.create)(host.device.as_raw(), &mut handle) };
    }
    if result < SUCCESS || handle.is_null() {
        crate::commitmem::failed("the XeSS context");
        return Err(format!("the runtime refused it ({})", result_name(result)));
    }
    // SAFETY: the context just made; a callback that lives for the program.
    unsafe { (api.logging)(handle, 2, Some(log)) };
    let runtime = Arc::new(Runtime { handle, state: Mutex::new(State::default()) });
    CREATED.fetch_add(1, Relaxed);
    // The pipelines for the flags the first dispatch most likely asks (no
    // exposure texture where the title asks for auto exposure), built
    // before the title's first frame needs them.
    let predicted = init_flags(shape.flags, shape.flags & FFX_AUTO_EXPOSURE == 0);
    let started = std::time::Instant::now();
    // SAFETY: a context the runtime made, no pipeline library.
    let built = unsafe { (api.build)(handle, std::ptr::null_mut(), true, predicted) };
    tracing::info!(
        flags = format_args!("{:#x}", shape.flags),
        max_render = format_args!("{}x{}", shape.max_render[0], shape.max_render[1]),
        output = format_args!("{}x{}", shape.output[0], shape.output[1]),
        preset = preset(
            (shape.output[0] as f32 / shape.max_render[0].max(1) as f32)
                .max(shape.output[1] as f32 / shape.max_render[1].max(1) as f32)
        )
        .1,
        ratio = format_args!(
            "{:.3}x",
            (shape.output[0] as f32 / shape.max_render[0].max(1) as f32)
                .max(shape.output[1] as f32 / shape.max_render[1].max(1) as f32)
        ),
        pipelines = %result_name(built),
        build_ms = started.elapsed().as_millis() as u64,
        "XeSS: the title's upscaler context made"
    );
    drop(guard);
    Ok(runtime)
}

fn once_failed(what: &str, result: i32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = %result_name(result),
            "XeSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// What a dispatch hands XeSS, read from the title's description by
/// [`crate::dlss::dispatch`].
pub(crate) struct Dispatch {
    pub color: This,
    pub depth: This,
    pub vectors: This,
    pub exposure: This,
    pub output: This,
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub pre_exposure: f32,
    pub reset: bool,
}

/// The jitter as passed: the title's, or flipped (`LARP_XESS_JITTER=negate`).
fn negate_jitter() -> bool {
    static NEGATE: OnceLock<bool> = OnceLock::new();
    *NEGATE.get_or_init(|| std::env::var("LARP_XESS_JITTER").as_deref() == Ok("negate"))
}

/// Records XeSS into the title's host list where its dispatch stands. Ok:
/// recorded (the list then holds the context's share); the caller does the
/// rest a recorded upscale is followed by.
pub(crate) fn dispatch(
    ctx: &Context,
    list: &crate::host::HostList,
    state: &mut crate::draw::State,
    d: &Dispatch,
) -> Result<(), ()> {
    let _zone = larp_tracy::zone!("upscaler: XeSS execute");
    let (Some(api), Some((runtime, shape))) = (API.get(), ctx.runtime()) else {
        SKIPPED.fetch_add(1, Relaxed);
        return Err(());
    };
    // [`ensure`] has made the context anew for these sizes where the
    // release is on; with it off, a dispatch asking other sizes than the
    // context was made for records nothing, as before.
    if d.upscale != shape.output || d.render[0] > shape.max_render[0] || d.render[1] > shape.max_render[1] {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                render = format_args!("{}x{}", d.render[0], d.render[1]),
                upscale = format_args!("{}x{}", d.upscale[0], d.upscale[1]),
                made_for = format_args!(
                    "{}x{} to {}x{}",
                    shape.max_render[0], shape.max_render[1], shape.output[0], shape.output[1]
                ),
                "XeSS: a dispatch asks sizes the context was not made for; nothing recorded (said once; counted)"
            );
        }
        return Err(());
    }
    let found = (
        crate::dlss::input_resource(list, d.color),
        crate::dlss::input_resource(list, d.depth),
        crate::dlss::input_resource(list, d.vectors),
        crate::dlss::output_resource(list, d.output),
    );
    let (Some(color), Some(depth), Some(vectors), Some(output)) = found else {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                colour = found.0.is_some(),
                depth = found.1.is_some(),
                motion_vectors = found.2.is_some(),
                output = found.3.is_some(),
                "XeSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                 output keeps what it had (said once; counted)"
            );
        }
        return Err(());
    };
    let exposure = crate::dlss::input_resource(list, d.exposure);
    let mut s = runtime.state.lock().unwrap_or_else(|e| e.into_inner());
    let flags = match s.initialised {
        Some(flags) => flags,
        None => {
            let flags = init_flags(shape.flags, exposure.is_some());
            if s.init_failed == Some((crate::dlss::generation(), flags)) {
                SKIPPED.fetch_add(1, Relaxed);
                return Err(());
            }
            let params = InitParams {
                output: shape.output,
                quality: shape.quality,
                flags,
                creation_node_mask: 1,
                visible_node_mask: 1,
                temp_buffer_heap: std::ptr::null_mut(),
                buffer_heap_offset: 0,
                temp_texture_heap: std::ptr::null_mut(),
                texture_heap_offset: 0,
                pipeline_library: std::ptr::null_mut(),
            };
            let memory = |when| {
                if let Some(host) = crate::host::host() {
                    host.log_video_memory(when);
                }
            };
            // The world-entry burst itself: init allocates the temp
            // heaps (null above) at the first dispatch, beside world
            // streaming and any stacked proxy's own burst. Preflight,
            // ordered, retried once after a release under tight commit.
            let guard = crate::commitmem::preflight(
                "XeSS context initialisation at the first dispatch",
                crate::commitmem::context_estimate(shape.output),
            );
            memory("right before the XeSS context is initialised");
            // SAFETY: a context the runtime made and parameters alive for
            // the call.
            let mut result = unsafe { (api.init)(runtime.handle, &params) };
            if result < SUCCESS && guard.retry_worth_it() {
                crate::commitmem::release_for_retry("XeSS context initialisation");
                // SAFETY: as above; a failed init leaves it uninitialised.
                result = unsafe { (api.init)(runtime.handle, &params) };
            }
            drop(guard);
            memory("right after the XeSS context is initialised");
            if result < SUCCESS {
                s.init_failed = Some((crate::dlss::generation(), flags));
                crate::commitmem::failed("the XeSS context initialisation");
                once_failed("initialising", result);
                return Err(());
            }
            s.init_failed = None;
            tracing::info!(
                init_flags = format_args!("{flags:#x}"),
                exposure_texture = flags & EXPOSURE_SCALE_TEXTURE != 0,
                auto_exposure = flags & ENABLE_AUTOEXPOSURE != 0,
                result = %result_name(result),
                "XeSS: context initialised"
            );
            s.initialised = Some(flags);
            flags
        }
    };
    let scale = [
        if d.vectors_scale[0] == 0.0 { 1.0 } else { d.vectors_scale[0] },
        if d.vectors_scale[1] == 0.0 { 1.0 } else { d.vectors_scale[1] },
    ];
    if s.velocity_scale != scale {
        // SAFETY: an initialised context.
        let result = unsafe { (api.velocity_scale)(runtime.handle, scale[0], scale[1]) };
        if result < SUCCESS {
            once_failed("setting the velocity scale", result);
            return Err(());
        }
        s.velocity_scale = scale;
    }
    let multiplier =
        if d.pre_exposure.is_finite() && d.pre_exposure > 0.0 { 1.0 / d.pre_exposure } else { 1.0 };
    if s.exposure_multiplier != multiplier {
        // SAFETY: an initialised context.
        let result = unsafe { (api.exposure_multiplier)(runtime.handle, multiplier) };
        if result < SUCCESS {
            once_failed("setting the exposure multiplier", result);
            return Err(());
        }
        s.exposure_multiplier = multiplier;
    }
    let jitter = if negate_jitter() { [-d.jitter[0], -d.jitter[1]] } else { d.jitter };
    let exposure_texture = if flags & EXPOSURE_SCALE_TEXTURE != 0 {
        match exposure {
            Some(e) => e.as_raw(),
            None => {
                SKIPPED.fetch_add(1, Relaxed);
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        "XeSS: a dispatch without the exposure texture the context was initialised for recorded \
                         nothing (said once; counted)"
                    );
                }
                return Err(());
            }
        }
    } else {
        std::ptr::null_mut()
    };
    let sanitized_color = if sanitize_enabled()
        && let Some(host) = crate::host::host()
        && let Some(pass) = sanitizer(&host.device)
    {
        crate::cardzones::own(list, "layer: XeSS HDR sanitize");
        pass.run(&host.device, list.list(), &color, d.render)
    } else {
        None
    };
    let color_raw = sanitized_color.as_ref().map_or_else(|| color.as_raw(), |c| c.as_raw());
    let params = ExecuteParams {
        color: color_raw,
        velocity: vectors.as_raw(),
        depth: depth.as_raw(),
        exposure_scale: exposure_texture,
        responsive_mask: std::ptr::null_mut(),
        output: output.as_raw(),
        jitter,
        exposure: 1.0,
        reset_history: u32::from(d.reset || !s.evaluated),
        input: d.render,
        color_base: [0, 0],
        velocity_base: [0, 0],
        depth_base: [0, 0],
        responsive_mask_base: [0, 0],
        reserved0: [0, 0],
        output_base: [0, 0],
        descriptor_heap: std::ptr::null_mut(),
        descriptor_heap_offset: 0,
    };
    crate::cardzones::own(list, "layer: upscaler (XeSS)");
    // SAFETY: an initialised context, an open host list and live host
    // resources in the states the runtime asks.
    let result = unsafe { (api.execute)(runtime.handle, list.list().as_raw(), &params) };
    if let Some(clean) = sanitized_color {
        unsafe {
            list.list().ResourceBarrier(&[sanitizer_transition(
                &clean,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        list.hold(Box::new(clean));
    }
    drop(s);
    // The runtime set its own heaps, root signature and pipeline.
    state.after_foreign(list);
    // The list's run needs the context: destroyed only after it.
    list.hold(Box::new(runtime.clone()));
    if result < SUCCESS {
        once_failed("executing", result);
        return Err(());
    }
    runtime.state.lock().unwrap_or_else(|e| e.into_inner()).evaluated = true;
    EVALUATED.fetch_add(1, Relaxed);
    Ok(())
}

/// The XeSS part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "XeSS {:.2} executed, {:.2} failed, {:.2} with nothing recorded; since the start {} contexts made, {} \
         destroyed, {} refused, {} shares released on a change, {} made anew at a dispatch",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
        RELEASED.load(Relaxed),
        RECREATED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_hold_the_title_ratios() {
        assert_eq!(preset(1.0).0, 106);
        assert_eq!(preset(1.5).0, 104); // quality, 2/3
        assert_eq!(preset(1.0 / 0.58).0, 102); // balanced
        assert_eq!(preset(2.0).0, 102); // performance, 1/2
        assert_eq!(preset(3.0).0, 100); // ultra performance, 1/3
        assert_eq!(preset(f32::NAN).0, 103);
        assert_eq!(preset(0.0).0, 103);
    }

    #[test]
    fn flags_follow_the_title() {
        // The title's 0x29: HDR, inverted depth, auto exposure.
        assert_eq!(init_flags(0x29, false), INVERTED_DEPTH | ENABLE_AUTOEXPOSURE);
        assert_eq!(init_flags(0x29, true), INVERTED_DEPTH | ENABLE_AUTOEXPOSURE);
        assert_eq!(init_flags(FFX_DEPTH_INVERTED, true), LDR_INPUT_COLOR | INVERTED_DEPTH | EXPOSURE_SCALE_TEXTURE);
    }

    /// The sanitizer's pass on a device: its shader compiles and binds as declared.
    #[test]
    #[ignore = "makes a device"]
    fn sanitizer_makes_its_pipeline() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a device");
        Sanitizer::new(&device.expect("a device")).map(|_| ()).expect("the pass");
    }

    /// The runtime of `LARP_XESS_PATH` on a device, with the layouts this file gives its structures: a context
    /// made, initialised as for the title and one upscale of 1280x720 to 1920x1080 run to its end.
    #[test]
    #[ignore = "needs libxess.dll (LARP_XESS_PATH) and makes a device"]
    fn the_runtime_upscales_one_frame() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a device");
        let device = device.expect("a device");
        let (api, version) = open(&device, &library_path().expect("the library")).expect("the runtime");
        let texture = |size: [u32; 2], format, flags, state| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a texture.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("a texture");
            made.expect("a texture")
        };
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let (render, out) = ([1280, 720], [1920, 1080]);
        let color = texture(render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, read);
        let depth = texture(render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, read);
        let vectors = texture(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, read);
        let output = texture(out, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let flags = init_flags(0x29, false);
        let mut handle: Handle = std::ptr::null_mut();
        // SAFETY: the runtime's calls on a context it made, parameters alive for each; a list recorded, closed and
        // run, waited for before anything it names is released.
        unsafe {
            assert!((api.create)(device.as_raw(), &mut handle) >= SUCCESS);
            assert!((api.build)(handle, std::ptr::null_mut(), true, flags) >= SUCCESS);
            let params = InitParams {
                output: out,
                quality: preset(1.5).0,
                flags,
                creation_node_mask: 1,
                visible_node_mask: 1,
                temp_buffer_heap: std::ptr::null_mut(),
                buffer_heap_offset: 0,
                temp_texture_heap: std::ptr::null_mut(),
                texture_heap_offset: 0,
                pipeline_library: std::ptr::null_mut(),
            };
            let result = (api.init)(handle, &params);
            assert!(result >= SUCCESS, "init: {}", result_name(result));
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).expect("a queue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            let execute = ExecuteParams {
                color: color.as_raw(),
                velocity: vectors.as_raw(),
                depth: depth.as_raw(),
                exposure_scale: std::ptr::null_mut(),
                responsive_mask: std::ptr::null_mut(),
                output: output.as_raw(),
                jitter: [0.25, -0.25],
                exposure: 1.0,
                reset_history: 1,
                input: render,
                color_base: [0, 0],
                velocity_base: [0, 0],
                depth_base: [0, 0],
                responsive_mask_base: [0, 0],
                reserved0: [0, 0],
                output_base: [0, 0],
                descriptor_heap: std::ptr::null_mut(),
                descriptor_heap_offset: 0,
            };
            let result = (api.execute)(handle, list.as_raw(), &execute);
            assert!(result >= SUCCESS, "execute: {}", result_name(result));
            list.Close().expect("the list closes");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a list"))]);
            queue.Signal(&fence, 1).expect("signalled");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while fence.GetCompletedValue() < 1 && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(fence.GetCompletedValue(), 1, "the list ran");
            device.GetDeviceRemovedReason().expect("the device stands");
            assert!((api.destroy)(handle) >= SUCCESS);
        }
        println!("XeSS {version}: one frame upscaled");
    }
}
