//! Why there is no host device, for the player: each graphics card and what it
//! was refused for, and the D3D12 runtime in use. Without a device nothing is
//! drawn and the title ends seconds later at the first thing it reads back, with
//! a message about that; `larp run` stops before the title with this instead.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};

/// The packaged runtime, as it is named to the player.
const OURS: &str = r"bin\D3D12\D3D12Core.dll";

/// The cards the choice of a host device refused, and why ([`refused`]).
static REFUSED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Whether one of them is an AMD card that can run it: its driver is what lacks.
static CAN: AtomicBool = AtomicBool::new(false);
/// What ended the making of the host device ([`failed`]).
static FAILED: Mutex<Option<String>> = Mutex::new(None);

/// Notes that the card `name` (PCI ids `vendor`, `device`) is not the host device, for `error`.
pub(crate) fn refused(name: &str, vendor: u32, device: u32, error: &windows::core::Error) {
    if vendor == 0x1002 && crate::amdgen::generation(device).is_some() {
        CAN.store(true, Ordering::Relaxed);
    }
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).push((name.trim().to_owned(), reason(error)));
}

/// Notes that there is no host device, for `error`.
pub(crate) fn failed(error: &windows::core::Error) {
    *FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason(error));
}

/// `error` in few words. The launcher shows the first 300 letters of the line.
fn reason(error: &windows::core::Error) -> String {
    if [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_RESET].contains(&error.code()) {
        // The runtime gives a process one device per card: another's, removed.
        return "its D3D12 device was lost before LumeGX got it (a dxgi.dll or d3d12.dll of another program in bin?)".into();
    }
    let said = error.message();
    match said.strip_prefix("the host device has ").or_else(|| said.strip_prefix("the host device is ")) {
        // Our own words (`crate::host` `enhanced_barriers`): up to their explanation.
        Some(ours) => ours.split(" (").next().unwrap_or(ours).to_owned(),
        None => format!("no D3D12 device ({:#010x}: {})", error.code().0 as u32, said.trim().trim_end_matches('.')),
    }
}

/// Why this process has no host device, in one line; `None` where it has one.
/// Makes the device where nothing asked for it yet.
pub fn no_device() -> Option<String> {
    if crate::host::host().is_some() {
        return None;
    }
    let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let failed = FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Some(words(&refused, failed.as_deref(), &runtime(), CAN.load(Ordering::Relaxed)))
}

fn words(refused: &[(String, String)], failed: Option<&str>, runtime: &str, can: bool) -> String {
    let mut cards: Vec<String> = Vec::new();
    for (name, why) in refused {
        let card = format!("{name}: {why}");
        if !cards.contains(&card) {
            cards.push(card);
        }
    }
    if let Some(why) = failed
        && !refused.iter().any(|(_, w)| w == why)
    {
        cards.push(if refused.is_empty() { format!("no graphics card with D3D12 was found: {why}") } else { why.to_owned() });
    }
    // With the packaged runtime in use the lack is the card's or its driver's.
    let old = runtime.ends_with(OURS) && cards.iter().any(|c| c.ends_with("enhanced barriers"));
    let old = match (old, can) {
        (true, true) => ". This card can run it: update its driver (AMD Software: Adrenalin Edition)",
        (true, false) => ". Radeon RX 5000 and newer can run it, RX 400/500 cannot; for a newer card, update its driver",
        _ => "",
    };
    format!("LumeGX cannot use this PC's graphics. {}. {runtime}{old}", cards.join("; "))
}

/// The D3D12 runtime this process uses and whether the packaged one is there.
fn runtime() -> String {
    let folder = crate::uploadheaps::own_folder().unwrap_or_default();
    let packaged = folder.join("D3D12").join("D3D12Core.dll");
    let modules = crate::uploadheaps::loaded_modules();
    let loaded = |name: &str| {
        modules.iter().find(|m| Path::new(m).file_name().is_some_and(|n| n.eq_ignore_ascii_case(name))).map(Path::new)
    };
    // A Windows without a D3D12Core.dll has its runtime in d3d12.dll itself.
    let used = loaded("D3D12Core.dll").or_else(|| loaded("d3d12.dll"));
    let version = |file: &Path| file_version(file).unwrap_or_else(|| "of unknown version".to_owned());
    runtime_words(used.map(|f| (f, version(f))), &packaged, packaged.is_file().then(|| version(&packaged)))
}

/// The runtime `used` (its file and version) beside the `packaged` one, whose
/// version is given where its file is there. No full path: it may hold the
/// player's name.
fn runtime_words(used: Option<(&Path, String)>, packaged: &Path, there: Option<String>) -> String {
    let lower = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase();
    let ours = used.as_ref().is_some_and(|(file, _)| lower(file) == lower(packaged));
    let used = match &used {
        Some((_, version)) if ours => format!("D3D12 runtime: {version}, {OURS}"),
        Some((file, version)) => {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let place = if lower(file).contains(r"\system32\") { "Windows' own" } else { "from another folder" };
            format!("D3D12 runtime: {version}, {place} {name}")
        }
        None => "D3D12 runtime: none loaded".to_owned(),
    };
    match there {
        None => format!("{used}; {OURS} is missing: open the LumeGX launcher and let it download it"),
        Some(_) if ours => used,
        Some(version) => format!("{used}; {OURS} ({version}) is there but not used: the LumeGX launcher downloads the right one"),
    }
}

/// The version in a file's version resource.
fn file_version(file: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-ended path; a buffer of the size asked for, aligned for the
    // structure read from it; the pointer returned lies in it and is read
    // while it lives.
    unsafe {
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), std::ptr::null_mut());
        let mut data = vec![0u64; (size as usize).div_ceil(8)];
        if size == 0 || GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
        let root = [u16::from(b'\\'), 0];
        if VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut at, &mut len) == 0
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let v = at.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let (ms, ls) = (v.dwFileVersionMS, v.dwFileVersionLS);
        // Windows gives its own files' 10.0 as 6.2 to a program that names no
        // newer Windows in its manifest, with the build as it is.
        let ms = if ms == 6 << 16 | 2 && ls >> 16 >= 10_240 { 10 << 16 } else { ms };
        Some(format!("{}.{}.{}.{}", ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_OUTOFMEMORY;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED;
    use windows::core::Error;

    const PACKAGED: &str = r"C:\Users\someone\LumeGX\bin\D3D12\D3D12Core.dll";

    #[test]
    fn two_cards_without_enhanced_barriers_and_no_packaged_runtime() {
        let why = reason(&Error::new(
            DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which the layer requires",
        ));
        assert_eq!(why, "no D3D12 enhanced barriers");
        let cards = [("AMD Radeon(TM) RX 5600M Series".to_owned(), why.clone()), ("AMD Radeon(TM) Graphics".to_owned(), why.clone())];
        let system = Path::new(r"C:\WINDOWS\SYSTEM32\D3D12Core.dll");
        let runtime = runtime_words(Some((system, "10.0.19041.1".into())), Path::new(PACKAGED), None);
        let line = words(&cards, Some(&why), &runtime, true);
        assert_eq!(
            line,
            "LumeGX cannot use this PC's graphics. AMD Radeon(TM) RX 5600M Series: no D3D12 enhanced barriers; AMD \
             Radeon(TM) Graphics: no D3D12 enhanced barriers. D3D12 runtime: 10.0.19041.1, Windows' own D3D12Core.dll; \
             bin\\D3D12\\D3D12Core.dll is missing: open the LumeGX launcher and let it download it"
        );
        // All of it in what the launcher shows of a line, with `larp: ` or `Error: `
        // before it, and nothing the next start or the launcher takes for a card failure.
        assert!(line.len() + 7 <= 300, "{}", line.len());
        assert!(!line.contains("host GPU failure") && !line.contains("device removed"));
    }

    #[test]
    fn a_removed_device_and_one_that_was_never_made() {
        let removed = reason(&Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED));
        assert!(removed.contains("dxgi.dll") && !removed.contains("device removed") && !removed.contains("0x887"));
        let made = reason(&Error::from_hresult(E_OUTOFMEMORY));
        assert!(made.starts_with("no D3D12 device (0x8007000e: "), "{made}");
        let ours = Some((Path::new(r"c:\users\SOMEONE\LumeGX\bin\d3d12\D3D12Core.dll"), "1.620.2.0".to_owned()));
        let runtime = runtime_words(ours, Path::new(PACKAGED), Some("1.620.2.0".into()));
        assert_eq!(runtime, r"D3D12 runtime: 1.620.2.0, bin\D3D12\D3D12Core.dll");
        assert!(words(&[], Some(&made), &runtime, false).contains("no graphics card with D3D12 was found: no D3D12 device"));
        let unused = runtime_words(None, Path::new(PACKAGED), Some("1.620.2.0".into()));
        assert!(unused.contains("none loaded") && unused.contains("not used"));
        assert!(!unused.contains("someone"));
    }

    #[test]
    fn an_old_card_with_the_packaged_runtime_is_told_so() {
        let ours = Some((Path::new(PACKAGED), "1.620.2.0".to_owned()));
        let runtime = runtime_words(ours, Path::new(PACKAGED), Some("1.620.2.0".into()));
        let line = words(&[("Radeon RX 590 Series".into(), "no D3D12 enhanced barriers".into())], None, &runtime, false);
        assert!(line.ends_with("Radeon RX 5000 and newer can run it, RX 400/500 cannot; for a newer card, update its driver"), "{line}");
        assert!(line.len() + 7 <= 300, "{}", line.len());
        // One of a generation that has them: its driver is too old.
        let line = words(&[("AMD Radeon RX 5700 XT".into(), "no D3D12 enhanced barriers".into())], None, &runtime, true);
        assert!(line.ends_with("This card can run it: update its driver (AMD Software: Adrenalin Edition)"), "{line}");
        assert!(line.len() + 7 <= 300, "{}", line.len());
    }

    #[test]
    fn a_files_version_is_read() {
        let system = std::env::var("SystemRoot").unwrap();
        let version = file_version(&Path::new(&system).join(r"System32\d3d12.dll")).unwrap();
        assert!(version.starts_with("10.0."), "{version}");
        assert_eq!(file_version(Path::new("no such file.dll")), None);
    }
}
