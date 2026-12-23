//! AMD's FidelityFX runtime on the host: the loader
//! `amd_fidelityfx_loader_dx12.dll` and the effect libraries beside it
//! (`amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`),
//! from the folder `LARP_FSR_PATH` names. FSR upscaling ([`crate::dlss`])
//! and FSR frame generation ([`crate::dlssfg`]) call it through [`api`].
//!
//! The runtime is loaded and called by function pointer, not linked:
//! nothing of AMD's is part of this program. Its API is the public one of
//! the SDK's headers (`ffx_api.h`, `dx12/ffx_api_dx12.h`, `ffx_upscale.h`,
//! `ffx_framegeneration.h`): five calls taking chains of descriptions, each
//! headed by its type and the next in the chain. The loader picks, for each
//! effect, the newest version the device has (FSR 4 on the AMD cards that
//! have it, else FSR 3.1); [`prepare`] says which versions it offers.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::Interface;

/// `ffxReturnCode_t` values (`FfxApiReturnCodes`).
pub const OK: u32 = 0;
pub const ERROR: u32 = 1;
pub const UNKNOWN_DESCTYPE: u32 = 2;
pub const PARAMETER: u32 = 6;

/// Description types (`ffx_api.h`, `ffx_api_dx12.h`, `ffx_upscale.h`,
/// `ffx_framegeneration.h`).
pub const QUERY_GET_VERSIONS: u64 = 4;
/// `FFX_API_DESC_TYPE_OVERRIDE_VERSION` (`ffxOverrideVersion`): chained to a
/// creation, it pins the effect to one version id of [`versions`].
pub const OVERRIDE_VERSION: u64 = 5;
pub const QUERY_GET_PROVIDER_VERSION: u64 = 6;
pub const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
pub const CREATE_UPSCALE: u64 = 0x0001_0000;
pub const DISPATCH_UPSCALE: u64 = 0x0001_0001;
pub const QUERY_UPSCALE_JITTER_PHASE_COUNT: u64 = 0x0001_0004;
pub const QUERY_UPSCALE_JITTER_OFFSET: u64 = 0x0001_0005;
pub const QUERY_UPSCALE_GPU_MEMORY: u64 = 0x0001_0008;
pub const CREATE_UPSCALE_VERSION: u64 = 0x0001_000B;
pub const CREATE_FRAMEGENERATION: u64 = 0x0002_0001;
pub const CONFIGURE_FRAMEGENERATION: u64 = 0x0002_0002;
pub const DISPATCH_FRAMEGENERATION: u64 = 0x0002_0003;
pub const DISPATCH_FRAMEGENERATION_PREPARE: u64 = 0x0002_0004;
pub const DISPATCH_FRAMEGENERATION_PREPARE_CAMERAINFO: u64 = 0x0002_000A;
pub const QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE: u64 = 0x0002_0007;
pub const DISPATCH_FRAMEGENERATION_PREPARE_V2: u64 = 0x0002_000C;
pub const CREATE_FRAMEGENERATION_VERSION: u64 = 0x0002_000E;
/// The frame generation swap chain (`ffx_api_framegeneration_dx12.h`):
/// wrapping a swap chain, its version, and waiting for its presents.
pub const CREATE_FGSWAPCHAIN_WRAP_DX12: u64 = 0x0003_0001;
pub const DISPATCH_FGSWAPCHAIN_WAIT_FOR_PRESENTS_DX12: u64 = 0x0003_0007;
pub const CREATE_FGSWAPCHAIN_VERSION_DX12: u64 = 0x0003_000B;

/// `FfxApiResourceState`: the state a resource named in a description is
/// in, and is left in, around the call that records with it.
pub const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
pub const STATE_COMPUTE_READ: u32 = 1 << 2;
pub const STATE_PIXEL_COMPUTE_READ: u32 = (1 << 3) | (1 << 2);

/// `ffxOverrideVersion`: forces a specific FidelityFX provider version ID
/// (e.g. forcing FSR 3.1.x on RDNA 4 via `LARP_FSR_VERSION=3`).
#[repr(C)]
pub struct OverrideVersion {
    pub header: Header,
    pub version_id: u64,
}

/// `FfxApiResourceDescription`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDescription {
    pub kind: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_count: u32,
    pub flags: u32,
    pub usage: u32,
}

/// `FfxApiResource`: a resource named in a description.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: ResourceDescription,
    pub state: u32,
}

impl Resource {
    /// None named.
    pub const NONE: Resource = Resource {
        resource: std::ptr::null_mut(),
        description: ResourceDescription { kind: 0, format: 0, width: 0, height: 0, depth: 0, mip_count: 0, flags: 0, usage: 0 },
        state: 0,
    };
}

/// `ffxApiGetSurfaceFormatDX12`: a DXGI format as the runtime names it
/// (0, unknown, for the ones it has none for).
pub fn surface_format(format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> u32 {
    use windows::Win32::Graphics::Dxgi::Common::*;
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT | DXGI_FORMAT_R8_UINT => 7,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS | DXGI_FORMAT_R32_UINT => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT
        | DXGI_FORMAT_R32_FLOAT => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

/// `ffxApiGetResourceDX12`: a texture of the host device in `state`, as a
/// description names it.
pub fn resource(texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, state: u32) -> Resource {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::*;
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    /// `FfxApiResourceUsage`.
    const DEPTH_TARGET: u32 = 1 << 2;
    const STENCIL_TARGET: u32 = 1 << 5;
    const UAV: u32 = 1 << 1;
    let mut usage = match desc.Format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => DEPTH_TARGET,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DEPTH_TARGET | STENCIL_TARGET,
        _ => 0,
    };
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        usage |= UAV;
    }
    // `FfxApiResourceType` (`ffxApiGetResourceDX12`): buffer 0, 1D 1, 2D 2,
    // cube 3 (a 2D texture of six layers), 3D 4.
    let kind = match (desc.Dimension, desc.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Resource {
        resource: texture.as_raw(),
        description: ResourceDescription {
            kind,
            format: surface_format(desc.Format),
            width: desc.Width as u32,
            height: desc.Height,
            depth: u32::from(desc.DepthOrArraySize),
            mip_count: u32::from(desc.MipLevels),
            flags: 0,
            usage,
        },
        state,
    }
}

/// `ffxApiHeader`: every description starts with one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub kind: u64,
    pub next: *mut Header,
}

impl Header {
    pub const fn new(kind: u64) -> Self {
        Self { kind, next: std::ptr::null_mut() }
    }
}

/// `ffxCreateBackendDX12Desc`: chained to an effect's creation, the device
/// it runs on.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BackendDx12 {
    pub header: Header,
    pub device: *mut c_void,
}

/// `ffxQueryDescGetVersions`.
#[repr(C)]
struct GetVersions {
    header: Header,
    create_desc_type: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const u8,
}

/// `ffxQueryGetProviderVersion`.
#[repr(C)]
pub struct ProviderVersion {
    pub header: Header,
    pub id: u64,
    pub name: *const u8,
}

pub type Context = *mut c_void;
type Create = unsafe extern "C" fn(*mut Context, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut Context, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut Context, *const Header) -> u32;
type Query = unsafe extern "C" fn(*mut Context, *mut Header) -> u32;
type Dispatch = unsafe extern "C" fn(*mut Context, *const Header) -> u32;

/// Any of the runtime's calls: `ffxCreateContext` has three arguments, the
/// others two and don't read the third.
type Call = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void) -> u32;

unsafe extern "C" {
    /// `d3d12ma/thrown.cpp`.
    fn larp_ffx_call(
        call: Call,
        context: *mut c_void,
        description: *mut c_void,
        extra: *const c_void,
        error: u32,
        why: *mut u8,
        room: usize,
    ) -> u32;
    /// The same with a read or write near address 0 by `module`'s own code given back as
    /// `error`, where it was in `fault`.
    fn larp_ffx_create(
        call: Call,
        context: *mut c_void,
        description: *mut c_void,
        module: *const c_void,
        error: u32,
        why: *mut u8,
        room: usize,
        fault: *mut usize,
    ) -> u32;
}

/// The loader's exports, as found: create, destroy, configure, query, dispatch.
static RAW: OnceLock<[usize; 5]> = OnceLock::new();

/// `call` with a C++ exception it throws given back as [`ERROR`]. The
/// runtime throws out of its C functions when it can't get memory, and no
/// frame above the call catches it: the game ended there.
///
/// # Safety
/// As `call`'s.
unsafe fn caught(name: &str, call: Call, context: *mut c_void, description: *mut c_void, extra: *const c_void) -> u32 {
    let mut why = [0u8; 256];
    // SAFETY: the caller's; `why` is written within its size.
    let result = unsafe { larp_ffx_call(call, context, description, extra, ERROR, why.as_mut_ptr(), why.len()) };
    say_thrown(name, &why);
    result
}

/// Says the exception `why` tells of, if there was one.
fn say_thrown(name: &str, why: &[u8]) {
    if why[0] != 0 {
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 8 {
            let end = why.iter().position(|&b| b == 0).unwrap_or(why.len());
            tracing::warn!(
                why = %String::from_utf8_lossy(&why[..end]),
                "FSR: AMD's runtime failed inside {name} with an exception of its own (most often no memory left); taken \
                 as a refusal (the first 8 are said)"
            );
        }
    }
}

/// AMD's frame generation library faulted ([`create_frame_generation`]).
static FAULTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether it did: no context of it is made or destroyed after.
pub(crate) fn faulted() -> bool {
    FAULTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Makes a frame generation context. A null pointer the library reads or writes through on the
/// way (a descriptor heap it was refused and did not look at) is a refusal too, not the game's
/// end.
///
/// Only for this call, and only for a fault in the library's own code. No list, no swap chain
/// and no lock of ours is in its hands here; what it had made is lost, and as its destructors do
/// not run for a fault, a lock it held stays held: so it is asked for nothing that takes one
/// again ([`faulted`]). A fault in Direct3D, the driver or the heap may leave their locks held,
/// which everybody needs: that one ends the game as before. So does one in the calls that record
/// a frame: they leave a list half written, its barriers with it, and the card would hang on it.
///
/// # Safety
/// As the runtime's `ffxCreateContext`.
pub(crate) unsafe fn create_frame_generation(context: *mut Context, description: *mut Header) -> u32 {
    let Some(raw) = RAW.get() else { return ERROR };
    // SAFETY: a terminated name; the module stays loaded, as the loader keeps it.
    let library = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide("amd_fidelityfx_framegeneration_dx12.dll").as_ptr())
    };
    // SAFETY: the loader's export, whose arguments these are.
    unsafe { create_in(std::mem::transmute::<usize, Call>(raw[0]), library as usize, context.cast(), description.cast()) }
}

/// [`create_frame_generation`] with `call`, for faults in the module at `library` (0: none).
///
/// # Safety
/// As `call`'s.
unsafe fn create_in(call: Call, library: usize, context: *mut c_void, description: *mut c_void) -> u32 {
    if faulted() {
        return ERROR;
    }
    let (mut why, mut fault) = ([0u8; 256], 0usize);
    // SAFETY: the caller's; `why` is written within its size.
    let result =
        unsafe { larp_ffx_create(call, context, description, library as _, ERROR, why.as_mut_ptr(), why.len(), &mut fault) };
    say_thrown("ffxCreateContext", &why);
    if fault != 0 {
        FAULTED.store(true, std::sync::atomic::Ordering::Relaxed);
        tracing::error!(
            at = format_args!("+{:#x}", fault.wrapping_sub(library)),
            "FSR: AMD's frame generation library read through a null pointer as it was made (most often no memory left); \
             it is not used again in this run"
        );
    }
    result
}

/// The `i`th of [`RAW`], through [`caught`].
///
/// # Safety
/// As the runtime's call.
unsafe fn raw(i: usize, name: &str, context: *mut c_void, description: *mut c_void, extra: *const c_void) -> u32 {
    let Some(raw) = RAW.get() else { return ERROR };
    // SAFETY: the loader's export, whose arguments these are.
    unsafe { caught(name, std::mem::transmute::<usize, Call>(raw[i]), context, description, extra) }
}

unsafe extern "C" fn create(context: *mut Context, description: *mut Header, allocator: *const c_void) -> u32 {
    // SAFETY: the caller's.
    unsafe { raw(0, "ffxCreateContext", context.cast(), description.cast(), allocator) }
}

unsafe extern "C" fn destroy(context: *mut Context, allocator: *const c_void) -> u32 {
    // SAFETY: the caller's.
    unsafe { raw(1, "ffxDestroyContext", context.cast(), allocator.cast_mut(), std::ptr::null()) }
}

unsafe extern "C" fn configure(context: *mut Context, description: *const Header) -> u32 {
    // SAFETY: the caller's.
    unsafe { raw(2, "ffxConfigure", context.cast(), description.cast_mut().cast(), std::ptr::null()) }
}

unsafe extern "C" fn query(context: *mut Context, description: *mut Header) -> u32 {
    // SAFETY: the caller's.
    unsafe { raw(3, "ffxQuery", context.cast(), description.cast(), std::ptr::null()) }
}

unsafe extern "C" fn dispatch(context: *mut Context, description: *const Header) -> u32 {
    // SAFETY: the caller's.
    unsafe { raw(4, "ffxDispatch", context.cast(), description.cast_mut().cast(), std::ptr::null()) }
}

/// The runtime's five calls, each through [`caught`]. A context is not thread-safe
/// (`frame-interpolation-api.md`, "Thread safety"): each is used under a
/// lock of its own.
pub struct Api {
    pub create: Create,
    pub destroy: Destroy,
    pub configure: Configure,
    pub query: Query,
    pub dispatch: Dispatch,
}

static API: OnceLock<Api> = OnceLock::new();

/// The runtime, once [`prepare`] loaded it.
pub fn api() -> Option<&'static Api> {
    API.get()
}

/// A [`BackendDx12`] for the host device; `None` before the device is made.
pub fn backend() -> Option<BackendDx12> {
    let host = crate::host::host()?;
    Some(BackendDx12 { header: Header::new(CREATE_BACKEND_DX12), device: host.device.as_raw() })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the FidelityFX loader has no {}", name.to_string_lossy())),
    }
}

/// The versions the runtime offers on the host device for an effect,
/// newest first as the runtime lists them: (id, name).
pub fn versions(create_desc_type: u64) -> Vec<(u64, String)> {
    let (Some(api), Some(host)) = (api(), crate::host::host()) else { return Vec::new() };
    let mut count = 0u64;
    let mut q = GetVersions {
        header: Header::new(QUERY_GET_VERSIONS),
        create_desc_type,
        device: host.device.as_raw(),
        count: &mut count,
        ids: std::ptr::null_mut(),
        names: std::ptr::null_mut(),
    };
    // SAFETY: the runtime's query with no context; it writes the count.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK || count == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u64; count as usize];
    let mut names = vec![std::ptr::null::<u8>(); count as usize];
    q.ids = ids.as_mut_ptr();
    q.names = names.as_mut_ptr();
    // SAFETY: arrays of `count` entries, as the first call said.
    if unsafe { (api.query)(std::ptr::null_mut(), &mut q.header) } != OK {
        return Vec::new();
    }
    ids.iter()
        .zip(&names)
        .take(count as usize)
        .map(|(&id, &name)| {
            let text = if name.is_null() {
                String::from("?")
            } else {
                // SAFETY: a terminated string the runtime keeps.
                unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned()
            };
            (id, text)
        })
        .collect()
}

/// The version a made context runs, as the runtime names it.
pub fn provider(context: &mut Context) -> Option<String> {
    let api = api()?;
    let mut q = ProviderVersion { header: Header::new(QUERY_GET_PROVIDER_VERSION), id: 0, name: std::ptr::null() };
    // SAFETY: a context the runtime made; it writes the name's pointer.
    if unsafe { (api.query)(context, &mut q.header) } != OK || q.name.is_null() {
        return None;
    }
    // SAFETY: a terminated string the runtime keeps.
    Some(unsafe { std::ffi::CStr::from_ptr(q.name.cast()) }.to_string_lossy().into_owned())
}

/// Loads the runtime from `LARP_FSR_PATH` once the host device is made.
/// Ok: the line to print, with the versions offered on this device; Err:
/// why FSR is not there. Calling again returns the first answer.
pub fn prepare() -> Result<String, String> {
    static ANSWER: OnceLock<Result<String, String>> = OnceLock::new();
    ANSWER.get_or_init(load).clone()
}

fn load() -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    crate::host::host().ok_or("no host D3D12 device")?;
    let folder = std::env::var("LARP_FSR_PATH")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .ok_or("LARP_FSR_PATH unset (the folder of amd_fidelityfx_loader_dx12.dll)")?;
    let path = format!(r"{}\amd_fidelityfx_loader_dx12.dll", folder.trim_end_matches(['\\', '/']));
    let w = wide(&path);
    // SAFETY: a terminated path. The altered search finds the effect
    // libraries the loader loads from its own folder.
    let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!("no FidelityFX loader at {path}"));
    }
    let module = module as usize;
    let _ = RAW.set([
        export(module, c"ffxCreateContext")?,
        export(module, c"ffxDestroyContext")?,
        export(module, c"ffxConfigure")?,
        export(module, c"ffxQuery")?,
        export(module, c"ffxDispatch")?,
    ]);
    let _ = API.set(Api { create, destroy, configure, query, dispatch });
    let names = |kind| {
        let v: Vec<String> = versions(kind).into_iter().map(|(_, name)| name).collect();
        if v.is_empty() { "none".to_owned() } else { v.join(", ") }
    };
    let upscaler = names(CREATE_UPSCALE);
    let framegeneration = names(CREATE_FRAMEGENERATION);
    Ok(format!("FidelityFX loader {path}; upscaler versions {upscaler}; frame generation versions {framegeneration}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn larp_ffx_throws(context: *mut c_void, description: *mut c_void, extra: *const c_void) -> u32;
        fn larp_ffx_faults(context: *mut c_void, description: *mut c_void, extra: *const c_void) -> u32;
        fn larp_ffx_takes_fault(module: *const c_void, code: u32, at: usize, near: usize) -> i32;
    }

    /// Without the guard the process ends here. After a fault the library is not called again.
    #[test]
    fn a_null_the_library_reads_as_a_context_is_made_is_a_refusal() {
        // (This program stands for the library: its own code faults.)
        // SAFETY: a plain query.
        let own = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
        let null = std::ptr::null_mut();
        unsafe extern "C" fn fine(_: *mut c_void, _: *mut c_void, _: *const c_void) -> u32 {
            7
        }
        // SAFETY: the test's own functions, which read no argument.
        unsafe {
            assert_eq!(create_in(fine, own, null, null), 7);
            assert_eq!(create_in(larp_ffx_throws, own, null, null), ERROR);
            assert!(!faulted());
            assert_eq!(create_in(larp_ffx_faults, own, null, null), ERROR);
            assert!(faulted());
            assert_eq!(create_in(fine, own, null, null), ERROR);
        }
    }

    /// Only a fault near address 0, by the library's own code.
    #[test]
    fn other_faults_stay_faults() {
        const ACCESS: u32 = 0xC000_0005;
        // SAFETY: plain queries; no memory is read at the addresses.
        unsafe {
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            let own = GetModuleHandleW(std::ptr::null());
            let other = GetModuleHandleW(wide("kernel32.dll").as_ptr()) as usize;
            let here = larp_ffx_faults as *const () as usize;
            assert_eq!(larp_ffx_takes_fault(own, ACCESS, here, 0), 1);
            assert_eq!(larp_ffx_takes_fault(own, ACCESS, here, 0x48), 1);
            assert_eq!(larp_ffx_takes_fault(own, ACCESS, here, 0x7ff0_0000_0000), 0, "not a null");
            assert_eq!(larp_ffx_takes_fault(own, ACCESS, other + 0x1000, 0), 0, "another module");
            assert_eq!(larp_ffx_takes_fault(own, 0xC000_00FD, here, 0), 0, "a full stack");
            assert_eq!(larp_ffx_takes_fault(std::ptr::null(), ACCESS, here, 0), 0, "no library");
        }
    }

    /// Without the catch the process ends here.
    #[test]
    fn an_exception_out_of_the_runtime_is_a_refusal() {
        let null = std::ptr::null_mut();
        // SAFETY: the test's own functions, which read no argument but a number.
        unsafe {
            assert_eq!(caught("a test", larp_ffx_throws, null, null, null), ERROR);
            let mut number = 7u32;
            assert_eq!(caught("a test", larp_ffx_throws, (&raw mut number).cast(), null, null), ERROR);
            unsafe extern "C" fn fine(_: *mut c_void, _: *mut c_void, extra: *const c_void) -> u32 {
                extra as u32
            }
            assert_eq!(caught("a test", fine, null, null, 5usize as _), 5);
        }
    }
}
