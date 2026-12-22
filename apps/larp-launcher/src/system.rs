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

/// What `larp.exe adapter` says: the card the layer runs on (`name\tMiB\t0xVVVV`).
fn layer_adapter(layer: &Layer) -> Option<(String, f64)> {
    use std::os::windows::process::CommandExt;
    let out = crate::paths::helper_output(std::process::Command::new(&layer.exe).arg("adapter").creation_flags(0x0800_0000)).ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().rev().find(|l| l.contains('\t'))?;
    let mut parts = line.split('\t');
    let name = parts.next()?.trim().to_owned();
    let mib = parts.next()?.trim().parse::<f64>().ok()?;
    Some((name, mib / 1024.0))
}

pub fn hardware(layer: Option<&Layer>) -> Hardware {
    let (mut gpu, mut vram_gb) = layer.and_then(layer_adapter).unwrap_or_else(|| ("?".to_owned(), 0.0));
    if vram_gb <= 0.0
        && let Some((name, _, mem)) = adapters().into_iter().max_by_key(|a| a.2)
        && mem > 0
    {
        gpu = name;
        vram_gb = mem as f64 / f64::from(1u32 << 30);
    }
    let (w, h, hz) = screen();
    let (ram, _) = memory();
    Hardware { gpu, vram_gb, screen_w: w, screen_h: h, hz, ram_gb: ram as f64 / f64::from(1u32 << 30) }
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

/// The suggestion for `hw`: (resolution, upscaler, frame rate, texture detail). `helixsr`:
/// HelixSR's DLSS is built in `bin\helixsr`, so DLSS runs here without an RTX card.
pub fn recommendation(hw: &Hardware, helixsr: bool) -> [(&'static str, String); 4] {
    let screen = format!("{}x{}", hw.screen_w, hw.screen_h);
    let sizes: Vec<(&str, u32, u32)> = RES_SIZES
        .iter()
        .map(|s| {
            let (w, h) = s.split_once('x').unwrap_or(("0", "0"));
            (*s, w.parse().unwrap_or(0), h.parse().unwrap_or(0))
        })
        .collect();
    let res = if RES_SIZES.contains(&screen.as_str()) {
        screen
    } else {
        let aspect = f64::from(hw.screen_w) / f64::from(hw.screen_h.max(1));
        let fit: Vec<_> = sizes.iter().filter(|s| s.1 <= hw.screen_w && s.2 <= hw.screen_h).collect();
        let largest = |want: f64| {
            fit.iter()
                .filter(|s| (f64::from(s.1) / f64::from(s.2) - want).abs() < 0.05)
                .max_by_key(|s| u64::from(s.1) * u64::from(s.2))
                .map(|s| s.0.to_owned())
        };
        largest(aspect).or_else(|| largest(16.0 / 9.0)).unwrap_or_else(|| "1280x720".to_owned())
    };
    let h: u32 = res.split_once('x').and_then(|(_, h)| h.parse().ok()).unwrap_or(1080);
    let v = hw.vram_gb;
    let mut upscaler = if v >= 15.0 {
        if h <= 1440 { "fsr native" } else { "fsr quality" }
    } else if v >= 11.0 {
        if h <= 1080 {
            "fsr native"
        } else if h <= 1440 {
            "fsr quality"
        } else {
            "fsr balanced"
        }
    } else if v >= 7.0 {
        if h <= 1080 {
            "fsr quality"
        } else if h <= 1440 {
            "fsr balanced"
        } else {
            "fsr performance"
        }
    } else {
        "fsr performance"
    }
    .to_owned();
    let g = hw.gpu.to_ascii_uppercase();
    if (g.contains("NVIDIA") && g.contains("RTX")) || helixsr {
        upscaler = upscaler.replacen("fsr ", "dlss ", 1);
    }
    let mut rate = if hw.hz >= 59 {
        "60"
    } else if hw.hz >= 40 {
        "40"
    } else {
        "30"
    };
    // Cards without mesh shaders run mesh programs as compute. Keep the
    // RX 5000 recommendation consistent with the 16 GB profile at 1080p.
    // Preserve performance mode at higher resolutions.
    if no_mesh_shaders(&g) {
        let rdna1 = g.split_once("RX ").is_some_and(|(_, model)| {
            model.starts_with('5') && model.bytes().take_while(u8::is_ascii_digit).count() == 4
        });
        upscaler = match upscaler.as_str() {
            "dlss quality" | "dlss native" if rdna1 => "dlss balanced",
            "dlss native" => "dlss quality",
            "fsr native" | "fsr quality" => "fsr balanced",
            other => other,
        }
        .to_owned();
        rate = "30";
    }
    // A level off on cards of 8 GB, ahead of the layer's own (`LARP_TEXTURE_AUTO`), which
    // comes only once the card has stayed full: an RX 5700 XT at full stayed over its budget for
    // 40 s through both of the layer's steps and its device was removed 11 s after the second
    // (LumeGX-RDNA1 issue 6, 1440p).
    let texture = if v > 0.0 && v < 9.0 { "1 level down" } else { "full" };
    [("resolution", res), ("upscaler", upscaler), ("frame_rate", rate.to_owned()), ("texture_detail", texture.to_owned())]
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
        Hardware { gpu: gpu.into(), vram_gb: vram, screen_w: w, screen_h: h, hz, ram_gb: 32.0 }
    }

    #[test]
    fn the_suggestion_follows_the_card_and_the_screen() {
        let values = |r: [(&str, String); 4]| r.map(|x| x.1);
        let r = recommendation(&hw("AMD Radeon RX 7800 XT", 16.0, 2560, 1440, 165), false);
        assert_eq!(values(r), ["2560x1440", "fsr native", "60", "full"]);
        let r = recommendation(&hw("NVIDIA GeForce RTX 4060", 8.0, 1920, 1080, 60), false);
        assert_eq!(values(r), ["1920x1080", "dlss quality", "60", "1 level down"]);
        // 10 GB and more: full.
        let r = recommendation(&hw("NVIDIA GeForce RTX 3080", 10.0, 1920, 1080, 60), false);
        assert_eq!(r[3].1, "full");
        // 1366x768 is in no list: the largest 16:9 that fits.
        let r = recommendation(&hw("Intel Arc", 6.0, 1366, 768, 50), false);
        assert_eq!(values(r), ["1280x720", "fsr performance", "40", "1 level down"]);
        // 2560x1600 (16:10): no 16:10 size fits, the largest 16:9 does.
        let r = recommendation(&hw("AMD", 12.0, 2560, 1600, 60), false);
        assert_eq!(r[0].1, "2560x1440");
        assert_eq!(r[1].1, "fsr quality");
    }

    #[test]
    fn a_wide_screen_is_suggested_a_size_the_game_takes() {
        for (w, h, want) in [(3440, 1440, "2560x1440"), (2560, 1080, "1920x1080"), (5120, 1440, "2560x1440"), (1600, 900, "1280x720")] {
            assert_eq!(recommendation(&hw("AMD Radeon RX 6800", 16.0, w, h, 144), false)[0].1, want, "{w}x{h}");
        }
    }

    #[test]
    fn an_rx_5700_xt_gets_balanced_with_or_without_helixsr() {
        // The card's memory as `larp.exe adapter` gives it: a little under 8 GB.
        let card = hw("AMD Radeon RX 5700 XT", 7.98, 1920, 1080, 120);
        assert_eq!(recommendation(&card, true).map(|x| x.1), ["1920x1080", "dlss balanced", "30", "1 level down"]);
        assert_eq!(recommendation(&card, false).map(|x| x.1), ["1920x1080", "fsr balanced", "30", "1 level down"]);
        // More memory and a smaller screen: still no native without mesh shaders.
        let vii = hw("Radeon RX Vega 64", 16.0, 1920, 1080, 60);
        assert_eq!(recommendation(&vii, true)[1].1, "dlss quality");
        assert_eq!(recommendation(&vii, false)[1].1, "fsr balanced");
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
