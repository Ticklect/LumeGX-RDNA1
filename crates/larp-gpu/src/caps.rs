//! What the host can do, in one record read once when the host device is
//! made ([`Caps::read`]), and the features that depend on it, each chosen
//! from the record and a switch of `auto`, `0` or `1` ([`Switch`],
//! [`resolve`]). Both are said in one block of the log at the start: a
//! `host can:` line for each capability, then a `host feature:` line for
//! each feature, on or off and why.
//!
//! Per-format answers (`D3D12_FEATURE_FORMAT_SUPPORT`, `FORMAT_INFO`) stay
//! with the code that asks them.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::amdgen::AmdGen;

/// The host's answers, as the device and the system give them once.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Caps {
    /// The adapter's PCI vendor and device id; `None` if the system does not
    /// name the adapter.
    pub(crate) ids: Option<(u32, u32)>,
    /// An AMD card's generation by its device id (`crate::amdgen`).
    pub(crate) amd_generation: Option<AmdGen>,
    /// The user-mode driver version (`IDXGIAdapter::CheckInterfaceSupport`).
    pub(crate) driver: Option<i64>,
    /// The card's own memory and the system's budget of it for this
    /// process at the start, in bytes.
    pub(crate) dedicated_memory: u64,
    pub(crate) local_budget: u64,
    /// Card memory the CPU maps (`D3D12_OPTIONS16.GPUUploadHeapSupported`:
    /// Resizable BAR on, a recent driver).
    pub(crate) gpu_upload_heaps: bool,
    /// One memory for the CPU and the card (`D3D12_FEATURE_ARCHITECTURE1`).
    pub(crate) uma: bool,
    pub(crate) cache_coherent_uma: bool,
    /// The narrowest and widest waves (`D3D12_OPTIONS1`), if asked.
    pub(crate) wave_lanes: Option<(u32, u32)>,
    /// Native 16-bit shader operations (`D3D12_OPTIONS4`).
    pub(crate) native_half: bool,
    /// `D3D12_OPTIONS22.CreateByteOffsetViewsSupported` (`crate::byteviews`).
    pub(crate) byte_offset_views: bool,
    /// `D3D12_OPTIONS3.BarycentricsSupported`.
    pub(crate) barycentrics: bool,
    /// `D3D12_OPTIONS5.RaytracingTier` (0 if not asked).
    pub(crate) raytracing_tier: i32,
    /// `D3D12_OPTIONS7.MeshShaderTier` (0 if not asked).
    pub(crate) mesh_shader_tier: i32,
    /// The highest shader model up to 6.6 (0 if not asked).
    pub(crate) shader_model: i32,
    /// `D3D12_OPTIONS2.DepthBoundsTestSupported`.
    pub(crate) depth_bounds: bool,
    /// `D3D12_OPTIONS12.RelaxedFormatCastingSupported`.
    pub(crate) relaxed_format_casting: bool,
    /// `D3D12_OPTIONS8.UnalignedBlockTexturesSupported`.
    pub(crate) unaligned_blocks: bool,
    /// `D3D12_OPTIONS.ResourceHeapTier` and `TiledResourcesTier` (0 if not
    /// asked).
    pub(crate) resource_heap_tier: i32,
    pub(crate) tiled_resources_tier: i32,
    /// Presents the screen's refresh does not hold
    /// (`DXGI_FEATURE_PRESENT_ALLOW_TEARING`).
    pub(crate) tearing: bool,
}

/// The maker of the card the title draws with (its PCI `VendorId`), 0 until the device is made.
static VENDOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Its own memory in MB, 0 until the device is made.
static MEMORY_MB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The PCI `VendorId` of the card the title draws with; none before the device is made.
pub fn card_vendor() -> Option<u32> {
    Some(VENDOR.load(std::sync::atomic::Ordering::Acquire)).filter(|&v| v != 0)
}

/// The own memory of the card the title draws with, in MB; 0 before the device is made or where
/// it is not known.
pub fn card_memory_mb() -> u64 {
    MEMORY_MB.load(std::sync::atomic::Ordering::Acquire)
}

/// What is told the card's name and driver once it is opened ([`on_card`]).
static ON_CARD: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Sets what is told the card's name, ids and driver version, as one text,
/// when the host device is made (the runtime's crash records).
pub fn on_card(tell: fn(&str)) {
    let _ = ON_CARD.set(tell);
}

/// The card as a crash record names it.
fn card_words(name: &str, ids: Option<(u32, u32)>, driver: Option<i64>) -> String {
    let name = if name.is_empty() { "unknown card" } else { name };
    let ids = ids.map_or_else(String::new, |(vendor, device)| format!(" ({vendor:04x}:{device:04x})"));
    let driver = driver.map_or_else(|| "unknown".to_owned(), crate::amdgen::driver_version);
    format!("{name}{ids}, driver {driver}")
}

/// `device`'s answer to `feature` in a `T`, if it gives one.
fn ask<T: Default>(device: &ID3D12Device, feature: D3D12_FEATURE) -> Option<T> {
    let mut data = T::default();
    // SAFETY: a plain query into a structure of the size given.
    unsafe { device.CheckFeatureSupport(feature, (&raw mut data).cast(), size_of::<T>() as u32) }
        .ok()
        .map(|()| data)
}

impl Caps {
    /// Asks `device` and its `adapter` once.
    pub(crate) fn read(device: &ID3D12Device, adapter: Option<&IDXGIAdapter3>) -> Caps {
        // SAFETY: plain queries of live objects into our own structures.
        let desc = adapter.and_then(|a| unsafe { a.GetDesc1() }.ok());
        let ids = desc.as_ref().map(|d| (d.VendorId, d.DeviceId));
        let amd_generation =
            ids.filter(|&(vendor, _)| vendor == 0x1002).and_then(|(_, id)| crate::amdgen::generation(id));
        // SAFETY: as above.
        let driver = adapter.and_then(|a| unsafe { a.CheckInterfaceSupport(&IDXGIDevice::IID) }.ok());
        if let Some(tell) = ON_CARD.get() {
            let name = desc.as_ref().map_or_else(String::new, |d| {
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                String::from_utf16_lossy(&d.Description[..end]).trim().to_owned()
            });
            tell(&card_words(&name, ids, driver));
        }
        let local_budget = adapter
            .and_then(|a| {
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                // SAFETY: as above.
                unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok().map(|()| crate::cardmem::without_held([info.Budget, 0])[0])
            })
            .unwrap_or(0);
        let o1 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>(device, D3D12_FEATURE_D3D12_OPTIONS1);
        let o = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS>(device, D3D12_FEATURE_D3D12_OPTIONS);
        let architecture = ask::<D3D12_FEATURE_DATA_ARCHITECTURE1>(device, D3D12_FEATURE_ARCHITECTURE1);
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        // SAFETY: as in `ask`; the query reads the highest model asked for.
        let model = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
        }
        .map_or(0, |()| model.HighestShaderModel.0);
        let tearing = {
            let mut allow = windows::core::BOOL(0);
            // SAFETY: as above.
            let asked = unsafe {
                CreateDXGIFactory2::<IDXGIFactory2>(DXGI_CREATE_FACTORY_FLAGS(0))
                    .and_then(|f| f.cast::<IDXGIFactory5>())
                    .and_then(|f| {
                        f.CheckFeatureSupport(
                            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                            std::ptr::from_mut(&mut allow).cast(),
                            size_of::<windows::core::BOOL>() as u32,
                        )
                    })
            };
            asked.is_ok() && allow.as_bool()
        };
        Caps {
            ids,
            amd_generation,
            driver,
            dedicated_memory: desc.map_or(0, |d| d.DedicatedVideoMemory as u64),
            local_budget,
            gpu_upload_heaps: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device, D3D12_FEATURE_D3D12_OPTIONS16)
                .is_some_and(|o| o.GPUUploadHeapSupported.as_bool()),
            uma: architecture.is_some_and(|a| a.UMA.as_bool()),
            cache_coherent_uma: architecture.is_some_and(|a| a.CacheCoherentUMA.as_bool()),
            wave_lanes: o1.map(|o| (o.WaveLaneCountMin, o.WaveLaneCountMax)),
            // `D3D12_OPTIONS4`: its third field.
            native_half: ask::<[i32; 3]>(device, D3D12_FEATURE(23)).is_some_and(|o| o[2] != 0),
            // `D3D12_OPTIONS22`: BOOL ShaderExecutionReorderingActuallyReorders,
            // BOOL CreateByteOffsetViewsSupported, UINT Max1DDispatchSize,
            // UINT Max1DDispatchMeshSize.
            byte_offset_views: ask::<[i32; 4]>(device, D3D12_FEATURE(65)).is_some_and(|o| o[1] != 0),
            barycentrics: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS3>(device, D3D12_FEATURE_D3D12_OPTIONS3)
                .is_some_and(|o| o.BarycentricsSupported.as_bool()),
            raytracing_tier: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>(device, D3D12_FEATURE_D3D12_OPTIONS5)
                .map_or(0, |o| o.RaytracingTier.0),
            mesh_shader_tier: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>(device, D3D12_FEATURE_D3D12_OPTIONS7)
                .map_or(0, |o| o.MeshShaderTier.0),
            shader_model: model,
            depth_bounds: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS2>(device, D3D12_FEATURE_D3D12_OPTIONS2)
                .is_some_and(|o| o.DepthBoundsTestSupported.as_bool()),
            relaxed_format_casting: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>(device, D3D12_FEATURE_D3D12_OPTIONS12)
                .is_some_and(|o| o.RelaxedFormatCastingSupported.as_bool()),
            unaligned_blocks: ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS8>(device, D3D12_FEATURE_D3D12_OPTIONS8)
                .is_some_and(|o| o.UnalignedBlockTexturesSupported.as_bool()),
            resource_heap_tier: o.map_or(0, |o| o.ResourceHeapTier.0),
            tiled_resources_tier: o.map_or(0, |o| o.TiledResourcesTier.0),
            tearing,
        }
    }

    /// An AMD card (`VendorId` 0x1002).
    pub(crate) fn amd(&self) -> bool {
        self.ids.is_some_and(|(vendor, _)| vendor == 0x1002)
    }

    /// Mesh shaders at shader model 6.6 (translated mesh shaders need both).
    pub(crate) fn mesh_shaders(&self) -> bool {
        self.mesh_shader_tier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED.0 && self.shader_model >= D3D_SHADER_MODEL_6_6.0
    }

    /// Inline ray queries (ray tracing tier 1.1).
    pub(crate) fn ray_queries(&self) -> bool {
        self.raytracing_tier >= D3D12_RAYTRACING_TIER_1_1.0
    }

    /// Each capability by name, with its value as the log says it.
    pub(crate) fn lines(&self) -> Vec<(&'static str, String)> {
        let tier = |t: i32| if t == 0 { "none".to_owned() } else { format!("{}.{}", t / 10, t % 10) };
        let mb = |b: u64| format!("{} MB", b >> 20);
        vec![
            ("adapter", self.ids.map_or_else(|| "unknown".to_owned(), |(v, d)| format!("{v:04x}:{d:04x}"))),
            ("AMD generation", self.amd_generation.map_or("none known", AmdGen::name).to_owned()),
            ("driver", self.driver.map_or_else(|| "unknown".to_owned(), crate::amdgen::driver_version)),
            ("dedicated memory", mb(self.dedicated_memory)),
            ("local budget", mb(self.local_budget)),
            ("GPU upload heaps", self.gpu_upload_heaps.to_string()),
            ("unified memory", format!("{} (cache coherent {})", self.uma, self.cache_coherent_uma)),
            ("wave lanes", self.wave_lanes.map_or_else(|| "unknown".to_owned(), |(min, max)| format!("{min} to {max}"))),
            ("native 16-bit shader operations", self.native_half.to_string()),
            ("byte offset views", self.byte_offset_views.to_string()),
            ("barycentrics", self.barycentrics.to_string()),
            ("ray tracing tier", tier(self.raytracing_tier)),
            ("mesh shader tier", tier(self.mesh_shader_tier)),
            ("shader model (up to 6.6)", format!("{}.{}", self.shader_model >> 4, self.shader_model & 0xf)),
            ("depth bounds test", self.depth_bounds.to_string()),
            ("relaxed format casting", self.relaxed_format_casting.to_string()),
            ("unaligned block textures", self.unaligned_blocks.to_string()),
            ("resource heap tier", self.resource_heap_tier.to_string()),
            ("tiled resources tier", self.tiled_resources_tier.to_string()),
            ("presents without vertical sync", self.tearing.to_string()),
        ]
    }

    /// Says [`Caps::lines`], one `host can:` line each.
    pub(crate) fn say(&self) {
        VENDOR.store(self.ids.map_or(0, |(vendor, _)| vendor), std::sync::atomic::Ordering::Release);
        MEMORY_MB.store(self.dedicated_memory >> 20, std::sync::atomic::Ordering::Release);
        for (name, value) in self.lines() {
            tracing::info!("host can: {name}: {value}");
        }
    }
}

/// A switch of a host-dependent feature: `auto` (the default) takes the
/// host's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Switch {
    Auto,
    Off,
    On,
}

impl Switch {
    /// `0`, `off`, `false`; `1`, `on`, `true`; anything else, or nothing,
    /// `auto`. Case and surrounding blanks do not count.
    pub(crate) fn parse(text: Option<&str>) -> Switch {
        match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("0" | "off" | "false") => Switch::Off,
            Some("1" | "on" | "true") => Switch::On,
            _ => Switch::Auto,
        }
    }

    /// The switch in environment variable `var`, `unset` where it is not set or blank.
    pub(crate) fn from_env_or(var: &str, unset: Switch) -> Switch {
        match std::env::var(var) {
            Ok(v) if !v.trim().is_empty() => Switch::parse(Some(&v)),
            _ => unset,
        }
    }
}

/// A feature chosen: whether it is on, and why, as the log says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) on: bool,
    pub(crate) why: String,
}

/// The feature that `switch` (of variable `var`) asks for, where the host
/// `has` what it needs (`what`). `1` on a host without it stays off.
pub(crate) fn resolve(var: &str, switch: Switch, has: bool, what: &str) -> Resolved {
    let (on, why) = match (switch, has) {
        (Switch::Auto, true) => (true, format!("auto: the host has {what}")),
        (Switch::Auto, false) => (false, format!("auto: the host has no {what}")),
        (Switch::Off, _) => (false, format!("off: {var}=0")),
        (Switch::On, true) => (true, format!("on: {var}=1")),
        (Switch::On, false) => (false, format!("off: {var}=1 asked for it, but the host has no {what}")),
    };
    Resolved { on, why }
}

/// The host-dependent features chosen here, from [`Caps`] and their switches.
#[derive(Clone, Debug)]
pub(crate) struct Features {
    /// Buffers in card memory the CPU maps (GPU upload heaps,
    /// `LARP_GPU_UPLOAD_HEAPS`): the lists' scratch chunks, the mapped
    /// windows of title memory, the page directory of title memory by
    /// address, the descriptor heaps' tables, and the fed graphics heap
    /// with [`Features::fed_mapped`]. Off: each is in upload memory or fed
    /// by copies.
    pub(crate) gpu_upload: Resolved,
    /// The title's graphics heap fed straight into card memory the CPU maps
    /// (`LARP_FED_MAPPED`, `crate::perf_flags::fed_mapped`).
    pub(crate) fed_mapped: Resolved,
    /// Its switch: where it is not `0` the fed heap asks for such memory,
    /// and a host without it says so (`host buffers:`).
    pub(crate) fed_mapped_asked: bool,
}

impl Features {
    pub(crate) fn choose(caps: &Caps) -> Features {
        // By the host unless switched (`0` or `1`): taken where it has such heaps, the copies through the copy
        // queue elsewhere.
        Self::choose_with(caps, Switch::from_env_or("LARP_GPU_UPLOAD_HEAPS", Switch::Auto), crate::perf_flags::fed_mapped())
    }

    /// [`Features::choose`] with the switches given.
    fn choose_with(caps: &Caps, upload: Switch, fed: Switch) -> Features {
        let gpu_upload = resolve("LARP_GPU_UPLOAD_HEAPS", upload, caps.gpu_upload_heaps, "GPU upload heaps");
        let fed_mapped = resolve("LARP_FED_MAPPED", fed, gpu_upload.on, "GPU upload heaps in use (LARP_GPU_UPLOAD_HEAPS)");
        Features { gpu_upload, fed_mapped, fed_mapped_asked: fed != Switch::Off }
    }

    /// Says each feature, one `host feature:` line each.
    pub(crate) fn say(&self) {
        said_resolved("buffers in card memory the CPU maps (LARP_GPU_UPLOAD_HEAPS)", &self.gpu_upload);
        said_resolved("the fed graphics heap in card memory the CPU maps (LARP_FED_MAPPED)", &self.fed_mapped);
        // The line the fed heap's switch said before it was chosen here.
        tracing::info!(on = self.fed_mapped.on, "perf: the fed graphics heap in card memory the CPU maps (LARP_FED_MAPPED)");
    }
}

fn said_resolved(label: &str, feature: &Resolved) {
    tracing::info!("host feature: {label}: {}; {}", if feature.on { "on" } else { "off" }, feature.why);
}

/// Says a host-dependent feature chosen elsewhere (the translator's,
/// mostly), with why: `var` where it is set, else `auto` and `host`, what
/// the host has.
pub(crate) fn said(label: &str, var: &str, on: bool, host: &str) {
    let set = (!var.is_empty()).then(|| std::env::var(var).ok()).flatten().filter(|v| !v.trim().is_empty());
    let why = match set {
        Some(v) => format!("{var}={}", v.trim()),
        None => format!("auto: {host}"),
    };
    tracing::info!("host feature: {label}: {}; {why}", if on { "on" } else { "off" });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_parse_as_auto_off_on() {
        for text in ["0", "off", "OFF", "false", " False "] {
            assert_eq!(Switch::parse(Some(text)), Switch::Off, "{text}");
        }
        for text in ["1", "on", "On", "true", "TRUE "] {
            assert_eq!(Switch::parse(Some(text)), Switch::On, "{text}");
        }
        for text in ["", "auto", "AUTO", "yes", "2"] {
            assert_eq!(Switch::parse(Some(text)), Switch::Auto, "{text}");
        }
        assert_eq!(Switch::parse(None), Switch::Auto);
    }

    #[test]
    fn a_feature_is_never_forced_where_the_host_has_none() {
        let r = |s, has| resolve("LARP_X", s, has, "it");
        assert_eq!(r(Switch::Auto, true), Resolved { on: true, why: "auto: the host has it".into() });
        assert_eq!(r(Switch::Auto, false), Resolved { on: false, why: "auto: the host has no it".into() });
        assert_eq!(r(Switch::Off, true), Resolved { on: false, why: "off: LARP_X=0".into() });
        assert_eq!(r(Switch::Off, false).on, false);
        assert_eq!(r(Switch::On, true), Resolved { on: true, why: "on: LARP_X=1".into() });
        let forced = r(Switch::On, false);
        assert!(!forced.on);
        assert!(forced.why.starts_with("off: LARP_X=1 asked for it, but the host has no"));
    }

    #[test]
    fn mapped_memory_follows_the_host_with_the_switches_unset() {
        use Switch::{Auto, Off, On};
        let rebar = Caps { gpu_upload_heaps: true, ..Caps::default() };
        let f = Features::choose_with(&rebar, Auto, Auto);
        assert!(f.gpu_upload.on && f.fed_mapped.on && f.fed_mapped_asked);
        // Without the heaps the fed heap still asks, and is told no (as before).
        let f = Features::choose_with(&Caps::default(), Auto, Auto);
        assert!(!f.gpu_upload.on && !f.fed_mapped.on && f.fed_mapped_asked);
        // The fed heap's own switch turns only it off; the paths' switch turns both.
        let f = Features::choose_with(&rebar, Auto, Off);
        assert!(f.gpu_upload.on && !f.fed_mapped.on && !f.fed_mapped_asked);
        let f = Features::choose_with(&rebar, Off, On);
        assert!(!f.gpu_upload.on && !f.fed_mapped.on);
        // Asked for on a host without them: off.
        let f = Features::choose_with(&Caps::default(), On, On);
        assert!(!f.gpu_upload.on && !f.fed_mapped.on);
    }

    #[test]
    fn derived_answers_as_the_sites_asked_them() {
        let none = Caps::default();
        assert!(!none.mesh_shaders() && !none.ray_queries() && !none.amd());
        let mesh = Caps { mesh_shader_tier: 10, shader_model: D3D_SHADER_MODEL_6_6.0, ..Caps::default() };
        assert!(mesh.mesh_shaders());
        assert!(!Caps { shader_model: 0x65, ..mesh }.mesh_shaders());
        assert!(Caps { raytracing_tier: 11, ..none }.ray_queries());
        assert!(!Caps { raytracing_tier: 10, ..none }.ray_queries());
        assert!(Caps { ids: Some((0x1002, 0x7551)), ..none }.amd());
        let lines = Caps { ids: Some((0x1002, 0x7551)), raytracing_tier: 11, ..none }.lines();
        assert!(lines.contains(&("adapter", "1002:7551".to_owned())));
        assert!(lines.contains(&("ray tracing tier", "1.1".to_owned())));
    }
}

#[cfg(test)]
#[test]
fn a_card_is_named_with_its_driver() {
    let driver = 32i64 << 48 | 21045 << 16 | 29003;
    assert_eq!(
        card_words("AMD Radeon RX 5700 XT", Some((0x1002, 0x731f)), Some(driver)),
        "AMD Radeon RX 5700 XT (1002:731f), driver 32.0.21045.29003"
    );
    assert_eq!(card_words("", None, None), "unknown card, driver unknown");
}
