//! GPU upload heaps (`D3D12_HEAP_TYPE_GPU_UPLOAD`: card memory the CPU maps
//! through a large BAR) on Windows before 24H2, asked for unless
//! `LARP_UPLOAD_HEAPS_OPT_IN=0`.
//!
//! Windows' own D3D12 runtime offers these heaps from 24H2 (build 26100) on.
//! Before it, only the Agility SDK's runtime does, and only for a process that
//! asks for the experimental feature `D3D12GPUUploadHeapsOnUnsupportedOS`
//! before it makes its first device, with Windows' Developer Mode on (its
//! d3d12.h: "enable GPU upload heaps support on an unsupported OS, driver
//! support is still required").
//!
//! Larp-Navi and ReVIctory ask for it the same way (Navi on every such
//! Windows, as here). The request only changes what `crate::caps` finds: `gpu_upload_heaps`
//! stays the one gate of every path that uses such heaps, so a host that
//! refuses (no Developer Mode, a runtime without the feature, a driver
//! without support) goes on exactly as without the switch.
//!
//! Not asked for where a `dxgi.dll` or `d3d12.dll` in our own folder is loaded
//! ([`proxy_beside`]): such a file (OptiScaler, say) stands before Windows' own
//! and may have made a device as it loaded, which the request removes. The
//! runtime then gives that same removed device to the layer too, and the game
//! has none.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::D3D12EnableExperimentalFeatures;
use windows::core::GUID;

/// `D3D12GPUUploadHeapsOnUnsupportedOS` (d3d12.h of the Agility SDK 1.615 and
/// later).
const GPU_UPLOAD_HEAPS_ON_UNSUPPORTED_OS: GUID = GUID::from_u128(0x45dc51f3_767f_4588_b206_0baa2b16fbae);

/// The first Windows build whose own runtime offers GPU upload heaps (24H2).
const NATIVE_FROM_BUILD: u32 = 26100;

/// What [`opt_in`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptIn {
    /// `LARP_UPLOAD_HEAPS_OPT_IN=0`: nothing asked.
    NotAsked,
    /// Under Wine (vkd3d-proton reads no such request): nothing asked.
    Wine,
    /// Windows offers the heaps itself at this build: nothing asked.
    Native,
    /// Another program's `dxgi.dll` or `d3d12.dll` runs from our folder: nothing asked.
    Proxy,
    /// Asked, and granted.
    Granted,
    /// Asked, and refused with this HRESULT.
    Refused(i32),
}

/// Whether the request is made, for Windows build `build` (0: not known),
/// whether this is Wine, and the value of the switch; `Err` says why not.
fn should_ask(build: u32, wine: bool, switch: Option<&str>) -> Result<(), OptIn> {
    if switch.is_some_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false")
    }) {
        return Err(OptIn::NotAsked);
    }
    if wine {
        return Err(OptIn::Wine);
    }
    if build >= NATIVE_FROM_BUILD {
        return Err(OptIn::Native);
    }
    Ok(())
}

/// The `dxgi.dll` or `d3d12.dll` among the loaded `modules` (full paths) that
/// lies in `folder` itself, whatever the case of either. Windows' own lies in
/// its system folder.
fn proxy_beside<'a>(folder: &str, modules: &'a [String]) -> Option<&'a str> {
    let plain = |path: &str| path.trim_start_matches(r"\\?\").replace('/', r"\").to_lowercase();
    let folder = plain(folder);
    let folder = folder.trim_end_matches('\\');
    modules.iter().map(String::as_str).find(|module| {
        plain(module).rsplit_once('\\').is_some_and(|(dir, name)| dir == folder && matches!(name, "dxgi.dll" | "d3d12.dll"))
    })
}

/// The full paths of the modules loaded in this process.
pub(crate) fn loaded_modules() -> Vec<String> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut modules = vec![std::ptr::null_mut(); 1024];
    let mut bytes = 0u32;
    let size = size_of_val(modules.as_slice()) as u32;
    // SAFETY: this process, a buffer of `size` bytes and a place for the count.
    if unsafe { K32EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), size, &mut bytes) } == 0 {
        return Vec::new();
    }
    modules.truncate(bytes as usize / size_of::<usize>());
    let mut wide = vec![0u16; 32 << 10];
    modules
        .into_iter()
        .filter_map(|module| {
            // SAFETY: a buffer of the length given; a module gone since gives 0.
            let n = unsafe { GetModuleFileNameW(module, wide.as_mut_ptr(), wide.len() as u32) } as usize;
            (n != 0).then(|| String::from_utf16_lossy(&wide[..n]))
        })
        .collect()
}

/// The folder `larp.exe` runs from, where a proxy is put.
pub(crate) fn own_folder() -> Option<std::path::PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_owned())
}

/// The `dxgi.dll` or `d3d12.dll` of another program that runs from our own
/// folder (OptiScaler, say), by its name. Read once: such a file is loaded with
/// the process, before the first device.
pub(crate) fn proxy() -> Option<&'static str> {
    static PROXY: OnceLock<Option<String>> = OnceLock::new();
    PROXY
        .get_or_init(|| {
            let folder = own_folder()?.to_string_lossy().into_owned();
            let modules = loaded_modules();
            let path = proxy_beside(&folder, &modules)?;
            Some(path.rsplit('\\').next().unwrap_or(path).to_owned())
        })
        .as_deref()
}

/// Windows' build number (`RtlGetVersion`, which no compatibility shim
/// changes); 0 if not known.
fn windows_build() -> u32 {
    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut VersionInfo) -> i32;
    }
    let mut v = VersionInfo { size: size_of::<VersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
    // SAFETY: an OSVERSIONINFOW with its size set; the call only fills it.
    if unsafe { RtlGetVersion(&mut v) } != 0 { 0 } else { v.build }
}

/// Asks the D3D12 runtime for `D3D12GPUUploadHeapsOnUnsupportedOS` unless
/// `LARP_UPLOAD_HEAPS_OPT_IN=0`, on a Windows before 24H2, and says what came
/// of it in the log. Must run before the process makes its first D3D12
/// device (the request removes devices made before it). Once per process.
pub(crate) fn opt_in() -> OptIn {
    static DONE: OnceLock<OptIn> = OnceLock::new();
    *DONE.get_or_init(|| {
        let build = windows_build();
        let switch = std::env::var("LARP_UPLOAD_HEAPS_OPT_IN").ok();
        let ask = should_ask(build, crate::host::on_wine(), switch.as_deref()).and_then(|()| {
            let Some(proxy) = proxy() else { return Ok(()) };
            tracing::info!(
                "GPU upload heaps (LARP_UPLOAD_HEAPS_OPT_IN): not asked for, as a {} beside LumeGX is loaded (another \
                 program's, such as OptiScaler): a device it has made already would be removed by the request",
                proxy
            );
            Err(OptIn::Proxy)
        });
        let out = match ask {
            Err(why) => why,
            // SAFETY: one GUID and no configuration structs, before any device.
            Ok(()) => match unsafe { D3D12EnableExperimentalFeatures(1, &GPU_UPLOAD_HEAPS_ON_UNSUPPORTED_OS, None, None) } {
                Ok(()) => OptIn::Granted,
                Err(e) => OptIn::Refused(e.code().0),
            },
        };
        match out {
            // Said above, with the file.
            OptIn::Proxy => {}
            OptIn::NotAsked => tracing::info!("GPU upload heaps: LARP_UPLOAD_HEAPS_OPT_IN=0, nothing asked"),
            OptIn::Wine => tracing::info!("GPU upload heaps (LARP_UPLOAD_HEAPS_OPT_IN): under Wine, nothing asked"),
            OptIn::Native => tracing::info!(
                build,
                "GPU upload heaps (LARP_UPLOAD_HEAPS_OPT_IN): this Windows offers them itself (24H2 or later), nothing asked"
            ),
            OptIn::Granted => tracing::info!(
                build,
                "GPU upload heaps (LARP_UPLOAD_HEAPS_OPT_IN): the request for Windows before 24H2 was granted; \
                 the `host can:` line says whether the driver has them"
            ),
            OptIn::Refused(hr) => tracing::info!(
                build,
                hr = format_args!("{:#010x}", hr as u32),
                "GPU upload heaps (LARP_UPLOAD_HEAPS_OPT_IN): the request was refused (Developer Mode off, or a runtime \
                 without the feature); the host goes on without them"
            ),
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::{NATIVE_FROM_BUILD, OptIn, loaded_modules, own_folder, proxy_beside, should_ask};

    #[test]
    fn a_proxy_is_a_dxgi_or_d3d12_in_our_own_folder_only() {
        let list = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        let bin = r"D:\Games\LumeGX\bin";
        let windows = [r"D:\Games\LumeGX\bin\larp.exe", r"C:\WINDOWS\System32\dxgi.dll", r"C:\Windows\SYSTEM32\d3d12.dll"];
        assert_eq!(proxy_beside(bin, &list(&windows)), None, "Windows' own");
        for proxy in [r"D:\Games\LumeGX\bin\dxgi.dll", r"d:\games\lumegx\BIN\DXGI.DLL", r"\\?\D:\Games\LumeGX\bin\D3D12.dll"] {
            let mut with = list(&windows);
            with.push(proxy.to_owned());
            assert_eq!(proxy_beside(bin, &with), Some(proxy));
            assert_eq!(proxy_beside(&format!(r"\\?\{bin}\"), &with), Some(proxy));
        }
        // The Agility SDK's files, a folder below or beside, another name.
        let others = [
            r"D:\Games\LumeGX\bin\D3D12\D3D12Core.dll",
            r"D:\Games\LumeGX\bin\D3D12\d3d12.dll",
            r"D:\Games\LumeGX\bin2\dxgi.dll",
            r"D:\Games\LumeGX\bin\nvngx.dll",
            r"dxgi.dll",
        ];
        assert_eq!(proxy_beside(bin, &list(&others)), None);
        assert_eq!(proxy_beside("", &list(&windows)), None);
    }

    #[test]
    fn this_process_and_its_folder_are_read() {
        let exe = std::env::current_exe().unwrap().to_string_lossy().to_lowercase();
        let modules = loaded_modules();
        assert!(modules.iter().any(|m| m.to_lowercase() == exe), "{exe} in {modules:?}");
        assert_eq!(proxy_beside(&own_folder().unwrap().to_string_lossy(), &modules), None);
        assert_eq!(super::proxy(), None);
    }

    #[test]
    fn it_is_asked_unless_the_switch_says_no() {
        assert_eq!(should_ask(22631, false, None), Ok(()));
        assert_eq!(should_ask(22631, false, Some("0")), Err(OptIn::NotAsked));
        assert_eq!(should_ask(22631, false, Some(" off ")), Err(OptIn::NotAsked));
        assert_eq!(should_ask(22631, false, Some("")), Ok(()));
        assert_eq!(should_ask(22631, false, Some("auto")), Ok(()));
        assert_eq!(should_ask(22631, false, Some("1")), Ok(()));
        assert_eq!(should_ask(19045, false, Some(" ON ")), Ok(()));
    }

    #[test]
    fn a_windows_that_has_the_heaps_or_wine_is_not_asked() {
        assert_eq!(should_ask(NATIVE_FROM_BUILD, false, Some("1")), Err(OptIn::Native));
        assert_eq!(should_ask(26300, false, Some("1")), Err(OptIn::Native));
        assert_eq!(should_ask(NATIVE_FROM_BUILD - 1, false, Some("1")), Ok(()));
        assert_eq!(should_ask(22631, true, Some("1")), Err(OptIn::Wine));
        // A build that is not known is asked: the runtime refuses what it cannot do.
        assert_eq!(should_ask(0, false, Some("1")), Ok(()));
    }

    /// The request itself, on this PC (a Windows that needs none grants or refuses it all the
    /// same): a device can still be made after it. In a process of its own: it removes devices
    /// made before it.
    #[test]
    #[ignore = "changes the process's D3D12: run alone"]
    fn a_device_is_made_after_the_request() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: as in `opt_in`.
        let asked = unsafe { D3D12EnableExperimentalFeatures(1, &super::GPU_UPLOAD_HEAPS_ON_UNSUPPORTED_OS, None, None) };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain object creation and a query with its own size.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a device");
        let device = device.expect("a device");
        let mut o16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        // SAFETY: as above.
        let read = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut o16).cast(), size_of_val(&o16) as u32)
        };
        println!("asked {asked:?}, options {read:?}, heaps {}", o16.GPUUploadHeapSupported.as_bool());
        // SAFETY: a plain query.
        assert!(unsafe { device.GetDeviceRemovedReason() }.is_ok());
    }

    #[test]
    fn this_windows_build_is_read() {
        assert!(super::windows_build() >= 10_000);
    }
}
