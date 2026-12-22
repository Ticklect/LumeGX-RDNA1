//! The PC as the launcher reads it: the graphics card the layer runs on and its memory, an NVIDIA
//! card anywhere in it, the screen and its refresh rate, the RAM and the page files; the
//! suggestion of options for it, and the warning when Windows cannot give a run enough memory.

use crate::paths::{Layer, wide};
use crate::texts::{Lang, fmt, text};

/// The sizes `larp.exe` takes (`larp-game`'s resolution option), all 16:9: the title has no other,
/// and the layer leaves any other out, so the game would run at its own size.
pub const RES_SIZES: [&str; 5] = ["3840x2160", "2560x1440", "1920x1080", "1664x936", "1280x720"];

#[derive(Clone, Debug)]
pub struct Hardware {
    pub gpu: String,
    pub vram_gb: f64,
    pub screen_w: u32,
    pub screen_h: u32,
    pub hz: u32,
    pub ram_gb: f64,
    /// Physical cores and logical processors (0: not known).
    pub cpu_cores: u32,
    pub cpu_threads: u32,
    /// `larp.exe` can make its device on no card here, for want of a feature ([`card_refused`]).
    pub card_refused: bool,
}

/// A registry value's text, or `None`.
fn reg_text(key: &str, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let (k, n) = (wide(key), wide(name));
    let mut buf = vec![0u16; 8192];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: terminated names; a buffer of `size` bytes.
    let ok = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), n.as_ptr(), RRF_RT_REG_SZ | RRF_RT_REG_MULTI_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size)
    } == 0;
    ok.then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

fn reg_u64(key: &str, name: &str) -> Option<u64> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_ANY, RegGetValueW};
    let (k, n) = (wide(key), wide(name));
    let mut buf = [0u8; 8];
    let mut size = 8u32;
    // SAFETY: terminated names; eight bytes.
    let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), n.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) } == 0;
    ok.then(|| match size {
        4 => u64::from(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
        8 => u64::from_le_bytes(buf),
        _ => 0,
    })
}

const DISPLAY_CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

/// A device id's vendor and device (`VEN_1002&DEV_731F`), upper case.
fn vendor_device(id: &str) -> Option<String> {
    let id = id.to_ascii_uppercase();
    let at = id.find("VEN_")?;
    id.get(at..at + 17).filter(|s| s[8..].starts_with("&DEV_")).map(str::to_owned)
}

/// Whether the registry's entry for a card (its `MatchingDeviceId`) is of one of the devices in
/// the PC now; where either says nothing, it may be.
fn is_present(entry: &str, present: &[String]) -> bool {
    let Some(card) = vendor_device(entry) else { return true };
    let mut here = present.iter().filter_map(|id| vendor_device(id)).peekable();
    here.peek().is_none() || here.any(|id| id == card)
}

/// The display adapters the registry lists for cards in the PC now (it keeps the entries of cards
/// taken out): (name, provider, memory bytes).
fn adapters() -> Vec<(String, String, u64)> {
    let present = present_displays().unwrap_or_default();
    (0..32)
        .filter_map(|i| {
            let key = format!(r"{DISPLAY_CLASS}\{i:04}");
            let name = reg_text(&key, "DriverDesc")?;
            if !is_present(&reg_text(&key, "MatchingDeviceId").unwrap_or_default(), &present) {
                return None;
            }
            let provider = reg_text(&key, "ProviderName").unwrap_or_default();
            let mem = reg_u64(&key, "HardwareInformation.qwMemorySize").or_else(|| reg_u64(&key, "HardwareInformation.MemorySize")).unwrap_or(0);
            Some((name, provider, mem))
        })
        .collect()
}

/// The display devices plugged in now, as Windows names them (`PCI\VEN_10DE&DEV_2484&…`), or
/// `None` when Windows cannot list them. Unlike the registry's class keys, which keep an entry
/// for every card a PC has had, this holds only the devices present, laptops' render-only cards
/// included.
fn present_displays() -> Option<Vec<String>> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CR_BUFFER_SMALL,
        CR_SUCCESS,
    };
    let class = wide("{4d36e968-e325-11ce-bfc1-08002be10318}");
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    // A device can arrive between the two calls: then the list is a little longer; ask again.
    for _ in 0..3 {
        let mut len = 0u32;
        // SAFETY: a terminated class name; `len` receives the list's length in characters.
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, class.as_ptr(), flags) } != CR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: a buffer of `buf.len()` characters.
        match unsafe { CM_Get_Device_ID_ListW(class.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, flags) } {
            CR_SUCCESS => return Some(buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()),
            CR_BUFFER_SMALL => continue,
            _ => return None,
        }
    }
    None
}

/// A device name of NVIDIA's (PCI vendor 10DE).
fn is_nvidia_device(id: &str) -> bool {
    id.to_ascii_uppercase().contains("VEN_10DE")
}

/// An NVIDIA card in this PC now (`LARP_LAUNCHER_NVIDIA=1` says yes, for testing). A card that
/// was taken out does not count: its driver's registry entry stays behind, and DLSS offered on
/// that ground hid HelixSR on AMD cards and fetched NVIDIA's DLSS for them.
pub fn has_nvidia() -> bool {
    if std::env::var("LARP_LAUNCHER_NVIDIA").is_ok_and(|v| v.trim() == "1") {
        return true;
    }
    match present_displays() {
        Some(ids) => ids.iter().any(|id| is_nvidia_device(id)),
        None => adapters().iter().any(|(n, p, _)| n.to_ascii_uppercase().contains("NVIDIA") || p.to_ascii_uppercase().contains("NVIDIA")),
    }
}

/// An NVIDIA card with DLSS in this PC now: an RTX. A GeForce GTX has none, and DLSS offered there
/// gave the game's own anti-aliasing in its place, with HelixSR, which runs on it, not offered.
pub fn has_rtx() -> bool {
    if std::env::var("LARP_LAUNCHER_NVIDIA").is_ok_and(|v| v.trim() == "1") {
        return true;
    }
    if !has_nvidia() {
        return false;
    }
    let mut names = adapters().into_iter().filter(|(n, p, _)| format!("{n} {p}").to_ascii_uppercase().contains("NVIDIA")).map(|a| a.0).peekable();
    // No name to go by: taken to have it, as the game finds out.
    names.peek().is_none() || names.any(|n| dlss_by_name(&n))
}

fn dlss_by_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.contains("RTX") || !["GEFORCE", "GTX", "QUADRO", "TITAN"].iter().any(|old| name.contains(old))
}

/// The RAM in bytes, and the commit limit (RAM and page files) in bytes.
pub fn memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a sized structure.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return (0, 0);
    }
    (m.ullTotalPhys, m.ullTotalPageFile)
}

/// The primary screen's size in pixels and its refresh rate.
fn screen() -> (u32, u32, u32) {
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: the primary display's current mode, a sized structure.
    if unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) } == 0 {
        return (1920, 1080, 60);
    }
    (mode.dmPelsWidth.max(1), mode.dmPelsHeight.max(1), if mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 60 })
}

impl Hardware {
    /// The card the game runs on is one of Intel's.
    pub fn is_intel(&self) -> bool {
        self.gpu.to_ascii_uppercase().contains("INTEL")
    }
}

/// Whether `larp.exe adapter` ended with this error, `said`: the device a run makes is refused, as
/// the card or its driver has no D3D12 enhanced barriers (`larp-gpu`, `host::enhanced_barriers`).
/// It tries the very same device, so this is no guess from the card's name. Any other error, a
/// missing Agility SDK among them, is not taken for it.
fn card_refused(said: &str) -> bool {
    said.lines().any(|l| l.starts_with("Error: ") && l.contains("enhanced barriers"))
}

/// What `larp.exe adapter` says: the card the layer runs on (`name\tMiB\t0xVVVV`), or none and
/// whether it is refused (`refused`, see [`card_refused`]).
fn layer_adapter(layer: &Layer, refused: &mut bool) -> Option<(String, f64)> {
    use std::os::windows::process::CommandExt;
    let out = crate::paths::helper_output(std::process::Command::new(&layer.exe).arg("adapter").creation_flags(0x0800_0000)).ok()?;
    *refused = !out.status.success() && card_refused(&String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().rev().find(|l| l.contains('\t'))?;
    let mut parts = line.split('\t');
    let name = parts.next()?.trim().to_owned();
    let mib = parts.next()?.trim().parse::<f64>().ok()?;
    Some((name, mib / 1024.0))
}

/// The processor's physical cores and logical processors, as Windows lists them; (0, 0) when it
/// cannot be read.
pub fn cpu() -> (u32, u32) {
    use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformation, SYSTEM_LOGICAL_PROCESSOR_INFORMATION};
    let mut bytes = 0u32;
    // SAFETY: the documented size query: a null buffer, the length wanted comes back.
    unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut bytes) };
    let n = bytes as usize / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    if n == 0 {
        return (0, std::thread::available_parallelism().map_or(0, |n| n.get() as u32));
    }
    // SAFETY: plain data, zeroed.
    let mut list: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> = (0..n).map(|_| unsafe { std::mem::zeroed() }).collect();
    let mut bytes = (n * size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>()) as u32;
    // SAFETY: a buffer of `bytes` bytes.
    if unsafe { GetLogicalProcessorInformation(list.as_mut_ptr(), &mut bytes) } == 0 {
        return (0, std::thread::available_parallelism().map_or(0, |n| n.get() as u32));
    }
    // Relationship 0 is RelationProcessorCore: one entry a core, its mask the logical processors.
    let cores = list.iter().filter(|e| e.Relationship == 0);
    let (c, t) = cores.fold((0u32, 0u32), |(c, t), e| (c + 1, t + e.ProcessorMask.count_ones()));
    (c, t)
}

/// The card with the most memory, by the registry alone: its name and memory in GB. Nothing is
/// started for it, so it can be asked before there is a window. `None` when not known.
pub fn main_card() -> Option<(String, f64)> {
    let (name, _, mem) = adapters().into_iter().max_by_key(|a| a.2)?;
    (mem > 0).then(|| (name, mem as f64 / f64::from(1u32 << 30)))
}

pub fn hardware(layer: Option<&Layer>) -> Hardware {
    let mut card_refused = false;
    let (gpu, vram_gb) = layer
        .and_then(|l| layer_adapter(l, &mut card_refused))
        .filter(|a| a.1 > 0.0)
        .or_else(main_card)
        .unwrap_or_else(|| ("?".to_owned(), 0.0));
    let (w, h, hz) = screen();
    let (ram, _) = memory();
    let (cpu_cores, cpu_threads) = cpu();
    Hardware { gpu, vram_gb, screen_w: w, screen_h: h, hz, ram_gb: ram as f64 / f64::from(1u32 << 30), cpu_cores, cpu_threads, card_refused }
}

/// The processor's name, as Windows shows it.
fn cpu_name() -> Option<String> {
    let name = reg_text(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")?;
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

/// Windows' name, release and build: "Windows 11 Pro 24H2 (26100)".
fn windows_name() -> Option<String> {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let product = reg_text(KEY, "ProductName")?;
    let build = reg_text(KEY, "CurrentBuild").unwrap_or_default();
    Some(windows_text(&product, reg_text(KEY, "DisplayVersion").as_deref().unwrap_or(""), &build))
}

/// Whether the player is told that Developer Mode would let the layer have card memory the CPU
/// writes directly: Windows `build` is known and before 24H2 (from there on Windows gives it by
/// itself), `developer_mode` is off, and the Environment variables field (`extra`) does not turn
/// it off (`LARP_UPLOAD_HEAPS_OPT_IN` or `LARP_GPU_UPLOAD_HEAPS`).
fn wants_developer_mode(build: Option<u32>, developer_mode: bool, extra: &str) -> bool {
    let off = |name: &str| {
        let value = crate::play::extra_variables(extra).filter(|(n, _)| n == name).last();
        value.is_some_and(|(_, v)| ["0", "off", "false"].iter().any(|w| v.eq_ignore_ascii_case(w)))
    };
    build.is_some_and(|b| b < 26100) && !developer_mode && !off("LARP_UPLOAD_HEAPS_OPT_IN") && !off("LARP_GPU_UPLOAD_HEAPS")
}

/// [`wants_developer_mode`] of this PC. Only reads: Windows' settings are the player's.
pub fn developer_mode_hint(extra: &str) -> bool {
    let build = reg_text(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuild").and_then(|b| b.trim().parse().ok());
    !on_wine() && wants_developer_mode(build, developer_mode(), extra)
}

/// Under Wine, which has no Developer Mode and where the layer does not ask for that memory.
pub fn on_wine() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    // SAFETY: plain lookups in ntdll, always loaded.
    unsafe {
        let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
    }
}

/// Windows' Developer Mode, as its settings keep it; off where nothing is kept.
fn developer_mode() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY, RegGetValueW};
    let (k, n) = (wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock"), wide("AllowDevelopmentWithoutDevLicense"));
    let (mut on, mut size) = (0u32, 4u32);
    // SAFETY: terminated names; a value of four bytes.
    let ok = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), n.as_ptr(), RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY, std::ptr::null_mut(), (&raw mut on).cast(), &mut size)
    } == 0;
    ok && on != 0
}

/// Windows 11 still names itself "Windows 10" in `ProductName`; its builds start at 22000.
fn windows_text(product: &str, release: &str, build: &str) -> String {
    let mut name = product.trim().to_owned();
    if build.trim().parse::<u32>().is_ok_and(|b| b >= 22000) {
        name = name.replacen("Windows 10", "Windows 11", 1);
    }
    for part in [release.trim(), &format!("({})", build.trim())] {
        if !part.is_empty() && part != "()" {
            name.push(' ');
            name.push_str(part);
        }
    }
    name
}

/// The bug report form's "graphics card" and "CPU, RAM and Windows" lines for `hw`:
/// ("AMD Radeon RX 5700 XT, 8 GB", "AMD Ryzen 7 5800X, 32 GB, Windows 10 Pro 21H2 (19044)").
/// The driver's version is left for the player: AMD's own number is not the one they know.
pub fn report_lines(hw: &Hardware) -> (String, String) {
    let card = if hw.vram_gb > 0.0 { format!("{}, {:.0} GB", hw.gpu, hw.vram_gb.round()) } else { hw.gpu.clone() };
    let ram = (hw.ram_gb > 0.0).then(|| format!("{:.0} GB", hw.ram_gb.round()));
    let system = [cpu_name(), ram, windows_name()].into_iter().flatten().collect::<Vec<_>>().join(", ");
    (card.replace('?', "").trim().to_owned(), system)
}

/// A card the layer draws without mesh shaders, by its name: AMD's RX 5000 (RDNA 1), Vega and
/// the RX 400 / 500 (Polaris), NVIDIA's GTX (Pascal, Turing without RTX).
pub fn no_mesh_shaders(gpu_upper: &str) -> bool {
    let g = gpu_upper;
    if g.contains("NVIDIA") {
        return g.contains("GTX");
    }
    if !(g.contains("RADEON") || g.contains("AMD")) {
        return false;
    }
    if g.contains("VEGA") {
        return true;
    }
    // "RX 5700 XT", "RX 5600", "RX 580", "RX 470": the model number after "RX".
    let Some(at) = g.find("RX ") else { return false };
    let digits: String = g[at + 3..].chars().take_while(char::is_ascii_digit).collect();
    match digits.len() {
        4 => digits.starts_with('5'),
        3 => digits.starts_with('4') || digits.starts_with('5'),
        _ => false,
    }
}

/// Whether the card has ray queries (DXR 1.1), by its name: NVIDIA RTX, AMD RX 6000 and later
/// (and the Radeon AI PRO R and PRO W 6000 and later), Intel Arc B. An unknown card says no, so
/// ray-traced options are left out rather than forced.
pub fn ray_queries(gpu: &str) -> bool {
    let g = gpu.to_ascii_uppercase();
    if g.contains("NVIDIA") {
        return g.contains("RTX");
    }
    if g.contains("ARC") {
        // Arc A lacks a D3D12 feature the layer needs; B has it.
        return g.split_whitespace().any(|w| w.len() >= 3 && w.starts_with('B') && w[1..].bytes().all(|b| b.is_ascii_digit()));
    }
    if g.contains("RADEON") || g.contains("AMD") {
        if let Some(at) = g.find("RX ") {
            let digits: String = g[at + 3..].chars().take_while(char::is_ascii_digit).collect();
            return digits.len() == 4 && matches!(digits.as_bytes()[0], b'6' | b'7' | b'9');
        }
        if g.contains("PRO R9") {
            return true;
        }
        if let Some(at) = g.find("PRO W") {
            return g[at + 5..].chars().next().is_some_and(|c| matches!(c, '6' | '7'));
        }
    }
    false
}

/// A number as .NET's `N0` gives it in `lang`: rounded, thousands by `,` (English) or `.`.
pub fn n0(value: f64, lang: Lang) -> String {
    let sep = if lang == Lang::Pt { '.' } else { ',' };
    crate::paths::thousands(value.max(0.0).round() as u64, sep)
}

fn free_and_total(drive: &str) -> Option<(f64, f64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = wide(&format!("{drive}\\"));
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: a terminated root path; two outputs.
    let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) } != 0;
    ok.then(|| (free as f64 / f64::from(1u32 << 30), total as f64 / f64::from(1u32 << 30)))
}

/// The warning when Windows can commit less than a run needs (RAM and page files, 40 GB), or
/// `None`. A file of a fixed size counts at its maximum; one Windows manages grows only as far
/// as the drive's free space and Windows' own cap for it (three times the RAM, at least 4 GB, at
/// most an eighth of the drive). Mixed or unreadable: not judged.
pub fn memory_warning(lang: Lang) -> Option<String> {
    const NEED_GB: f64 = 40.0;
    let (ram, limit) = memory();
    if ram == 0 {
        return None;
    }
    let ram_gb = ram as f64 / f64::from(1u32 << 30);
    let files = reg_text(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management", "PagingFiles")?;
    let mut fixed_gb = 0.0;
    let mut managed: Vec<String> = Vec::new();
    for entry in files.split('\0') {
        let p: Vec<&str> = entry.split_whitespace().collect();
        let Some(first) = p.first() else { continue };
        let (min, max) = (p.get(1).and_then(|v| v.parse::<i64>().ok()), p.get(2).and_then(|v| v.parse::<i64>().ok()));
        let is_managed = first.starts_with('?') || p.len() < 3 || (min == Some(0) && max == Some(0));
        if is_managed {
            let drive = if first.starts_with('?') {
                std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned())
            } else {
                first.chars().take(2).collect()
            }
            .to_ascii_uppercase();
            if !managed.contains(&drive) {
                managed.push(drive);
            }
        } else {
            fixed_gb += max.unwrap_or(0) as f64 / 1024.0;
        }
    }
    let t = |k| text(lang, k);
    if !managed.is_empty() {
        if fixed_gb > 0.0 {
            return None;
        }
        let now_gb = (limit.saturating_sub(ram)) as f64 / f64::from(1u32 << 30);
        let (mut free, mut cap) = (0.0, 0.0);
        for d in &managed {
            let (f, total) = free_and_total(d)?;
            free += f;
            cap += (3.0 * ram_gb).max(4.0).min(total / 8.0);
        }
        let reach = ram_gb + (now_gb + free).min(cap);
        if reach >= NEED_GB {
            return None;
        }
        let by_disk = now_gb + free < cap && ram_gb + cap >= NEED_GB;
        let fix = if by_disk {
            fmt(t("m_memory_disk"), &[&n0((NEED_GB - reach).ceil(), lang), &managed.join(", ")])
        } else {
            fmt(t("m_memory_fixed"), &[&n0((NEED_GB - ram_gb).ceil() * 1024.0, lang)])
        };
        let now = fmt(t("m_memory_now"), &[&n0((now_gb + free).min(cap), lang)]);
        return Some(fmt(t("m_memory"), &[&n0(reach, lang), &n0(ram_gb, lang), &now, &fix]));
    }
    let reach = ram_gb + fixed_gb;
    if reach >= NEED_GB {
        return None;
    }
    let now = fmt(t("m_memory_now"), &[&n0(fixed_gb, lang)]);
    let fix = fmt(t("m_memory_fixed"), &[&n0((NEED_GB - ram_gb).ceil() * 1024.0, lang)]);
    Some(fmt(t("m_memory"), &[&n0(reach, lang), &n0(ram_gb, lang), &now, &fix]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn developer_mode_is_asked_for_only_where_it_would_help() {
        for build in [19045, 22631, 26099] {
            assert!(wants_developer_mode(Some(build), false, ""), "{build}");
            assert!(!wants_developer_mode(Some(build), true, ""), "{build}: on already");
        }
        // 24H2 and later need none; a build that is not known is not judged.
        for build in [Some(26100), Some(26200), None] {
            assert!(!wants_developer_mode(build, false, ""), "{build:?}");
        }
        // Switched off by the player: nothing to gain.
        for extra in ["LARP_UPLOAD_HEAPS_OPT_IN=0", "LARP_X=1; larp_gpu_upload_heaps = OFF", "LARP_GPU_UPLOAD_HEAPS=1;LARP_GPU_UPLOAD_HEAPS=false"] {
            assert!(!wants_developer_mode(Some(22631), false, extra), "{extra}");
        }
        for extra in ["LARP_UPLOAD_HEAPS_OPT_IN=1", "LARP_GPU_UPLOAD_HEAPS=auto", "LARP_GPU_UPLOAD_HEAPS=0;LARP_GPU_UPLOAD_HEAPS=1", "LARP_FED_MAPPED=0"] {
            assert!(wants_developer_mode(Some(22631), false, extra), "{extra}");
        }
    }

    #[test]
    fn nvidia_by_pci_vendor_only() {
        assert!(is_nvidia_device(r"PCI\VEN_10DE&DEV_2484&SUBSYS_146B10DE&REV_A1\4&1A2B3C4D&0&0008"));
        assert!(is_nvidia_device(r"pci\ven_10de&dev_1f08"));
        // AMD (an RX 5500 XT), Intel and Microsoft's basic display driver.
        assert!(!is_nvidia_device(r"PCI\VEN_1002&DEV_7340&SUBSYS_0B0E1002&REV_C5\6&2D5F1E3&0&00000019"));
        assert!(!is_nvidia_device(r"PCI\VEN_8086&DEV_9BC5&SUBSYS_86941043&REV_05\3&11583659&0&10"));
        assert!(!is_nvidia_device(r"ROOT\BasicDisplay\0000"));
    }

    #[test]
    fn only_rtx_cards_have_dlss() {
        for (name, has) in [
            ("NVIDIA GeForce RTX 4060", true),
            ("NVIDIA RTX A2000", true),
            ("Quadro RTX 4000", true),
            ("NVIDIA GeForce GTX 1660 SUPER", false),
            ("NVIDIA GeForce MX450", false),
            ("Quadro P2000", false),
        ] {
            assert_eq!(dlss_by_name(name), has, "{name}");
        }
    }

    #[test]
    fn a_card_taken_out_is_not_this_pcs() {
        let present = [r"PCI\VEN_1002&DEV_731F&SUBSYS_57011682&REV_C1\6&2D5F1E3&0&00000019".to_owned(), r"ROOT\BasicDisplay\0000".to_owned()];
        assert!(is_present(r"pci\ven_1002&dev_731f&rev_c1", &present));
        assert!(!is_present(r"pci\ven_10de&dev_2204", &present));
        // Nothing to go by: kept.
        assert!(is_present("", &present));
        assert!(is_present(r"pci\ven_10de&dev_2204", &[]));
        assert_eq!(vendor_device("VEN_10"), None);
    }

    #[test]
    fn present_displays_lists_this_pcs_card() {
        // Windows always has a display device here, the basic driver at least.
        assert!(present_displays().is_some_and(|ids| !ids.is_empty()));
    }

    #[test]
    fn windows_is_named_by_its_build() {
        assert_eq!(windows_text("Windows 10 Pro", "24H2", "26100"), "Windows 11 Pro 24H2 (26100)");
        assert_eq!(windows_text("Windows 10 IoT Enterprise LTSC 2021", "21H2", "19044"), "Windows 10 IoT Enterprise LTSC 2021 21H2 (19044)");
        assert_eq!(windows_text("Windows 10 Home", "", ""), "Windows 10 Home");
    }

    #[test]
    fn report_lines_name_the_card_and_its_memory() {
        let (card, system) = report_lines(&hw("AMD Radeon RX 5700 XT", 7.98, 1920, 1080, 60));
        assert_eq!(card, "AMD Radeon RX 5700 XT, 8 GB");
        assert!(system.contains("32 GB"), "{system}");
        // No answer from `larp.exe adapter` and none in the registry: the player fills it in.
        assert_eq!(report_lines(&hw("?", 0.0, 1920, 1080, 60)).0, "");
    }

    fn hw(gpu: &str, vram: f64, w: u32, h: u32, hz: u32) -> Hardware {
        Hardware { gpu: gpu.into(), vram_gb: vram, screen_w: w, screen_h: h, hz, ram_gb: 32.0, cpu_cores: 8, cpu_threads: 16, card_refused: false }
    }

    #[test]
    fn only_the_missing_feature_is_a_refused_card() {
        // As larp prints it: the cards it passes over, then why there is no device.
        let skipped = "\u{1b}[2m2026-12-22T13:46:45.1Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m larp_gpu::host: host device: skipping adapter without enhanced barriers adapter=Radeon RX 590 Series\n";
        let error = "Error: the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which the layer requires (0x887A0004)\n";
        assert!(card_refused(&format!("{skipped}{error}")));
        assert!(!card_refused(skipped), "another card may have been taken");
        assert!(!card_refused(&format!("{skipped}Error: The parameter is incorrect. (0x80070057)\n")));
        assert!(!card_refused(""));
    }

    #[test]
    fn numbers_as_n0() {
        assert_eq!(n0(31.6, Lang::En), "32");
        assert_eq!(n0(12288.0, Lang::En), "12,288");
        assert_eq!(n0(12288.0, Lang::Pt), "12.288");
    }

    #[test]
    fn cards_without_mesh_shaders_are_known_by_name() {
        use super::no_mesh_shaders as n;
        assert!(n("AMD RADEON RX 5700 XT"));
        assert!(n("AMD RADEON RX 580 2048SP"));
        assert!(n("RADEON RX VEGA 56"));
        assert!(n("NVIDIA GEFORCE GTX 1660 SUPER"));
        assert!(!n("AMD RADEON RX 6700 XT"));
        assert!(!n("AMD RADEON RX 7800 XT"));
        assert!(!n("NVIDIA GEFORCE RTX 3060"));
        assert!(!n("INTEL(R) ARC(TM) A770 GRAPHICS"));
    }
}
