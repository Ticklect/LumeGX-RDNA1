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
        let out = match should_ask(build, crate::host::on_wine(), switch.as_deref()) {
            Err(why) => why,
            // SAFETY: one GUID and no configuration structs, before any device.
            Ok(()) => match unsafe { D3D12EnableExperimentalFeatures(1, &GPU_UPLOAD_HEAPS_ON_UNSUPPORTED_OS, None, None) } {
                Ok(()) => OptIn::Granted,
                Err(e) => OptIn::Refused(e.code().0),
            },
        };
        match out {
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
    use super::{NATIVE_FROM_BUILD, OptIn, should_ask};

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
