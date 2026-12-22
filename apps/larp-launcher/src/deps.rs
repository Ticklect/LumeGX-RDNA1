//! The third-party DLLs LumeGX needs, from their official sources, each checked against its
//! SHA-256 and its publisher's signature before it is put where `larp.exe` looks (what
//! `install-deps.ps1` did):
//!
//! - `bin\D3D12\`: `D3D12Core.dll`, `d3d12SDKLayers.dll`, Microsoft's DirectX 12 Agility SDK
//!   1.620.2 (the `Microsoft.Direct3D.D3D12` package on nuget.org);
//! - `bin\fsr\`: AMD FidelityFX SDK v2.4.0's loader, upscaler and frame generation (AMD's
//!   GitHub, `signedbin`);
//! - `bin\dlss\`: NVIDIA DLSS v310.9.16 (NVIDIA's GitHub), on a PC with an NVIDIA card;
//! - `bin\xess\`: Intel XeSS (upscaler and frame generation) and XeLL from the XeSS SDK v3.0.2 (Intel's GitHub
//!   release; the whole package, 73 MB, of which two DLLs and Intel's license are kept), when asked;
//! - `bin\helixsr\`: HelixSR 3.4.1's DLSS (github.com/lonewolf0622/HelixSR, freeware, closed
//!   source), on a card without NVIDIA's, when asked: its release fetched and checked, then its own
//!   setup builds DLSS's network on this PC from NVIDIA's DLSS DLL, which that setup fetches from
//!   NVIDIA. Not signed: only the release's SHA-256 is checked.
//!
//! A file already in place with the right SHA-256 is kept; nothing half-written is left.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::update::Progress;

const AGILITY_URL: &str = "https://www.nuget.org/api/v2/package/Microsoft.Direct3D.D3D12/1.620.2";
const AGILITY_SHA: &str = "70489669C2BBEAF318B62D72B0AC3E753D521387BFC848C9763791C4E920BFCC";
const AGILITY_FILES: [(&str, &str); 2] = [
    ("D3D12Core.dll", "70A6D47D335B4A15180544C01A35B84474522A369DC582D85FE057313A3AEAA0"),
    ("d3d12SDKLayers.dll", "3140822F550003D322B0A0681E0C40AF7364C561296A1D7EEB96B3258C9CD32D"),
];
const FSR_BASE: &str = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/";
const FSR_FILES: [(&str, &str); 3] = [
    ("amd_fidelityfx_loader_dx12.dll", "E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB"),
    ("amd_fidelityfx_upscaler_dx12.dll", "AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE"),
    ("amd_fidelityfx_framegeneration_dx12.dll", "E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6"),
];
const DLSS_BASE: &str = "https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/";
const DLSS_FILES: [(&str, &str); 2] = [
    ("nvngx_dlss.dll", "D00B5B0AB29C3CA101B70C3A5ECB3A01B7EF33766A3383A28A18623083E6123E"),
    ("nvngx_dlssg.dll", "8D59D49B36410DD6B62FEF2503A5871D347415BD85D943FA0848563A95DD50C7"),
];

const XESS_URL: &str = "https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip";
const XESS_SHA: &str = "88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990";
const XESS_FILES: [(&str, &str); 3] = [
    ("libxess.dll", "251659DD84A3E84DE67C886A4186E01F3ECA49B00641906FE38BB6B807E5D5B7"),
    ("libxess_fg.dll", "EC5E0C65E075570C6EDE72618BB666D0BE0C2E10B2EA9762C0FE8CB8E375AB27"),
    ("libxell.dll", "D2030DCD694FDA8F2EC7E044B13E6DB8F0B56D4BA9113A5EFAD334E3F3DED8C7"),
];

/// HelixSR 3.4.1's release (its `SHA256SUMS.txt`).
const HELIXSR_URL: &str = "https://github.com/lonewolf0622/HelixSR/releases/download/v3.4.1/HelixSR-3.4.1.zip";
const HELIXSR_SHA: &str = "31AB3FCEE0AA385712C123C6717DC579C60AEAEFF40F705DBE91753F96AC46DA";
/// What HelixSR's own setup (`helixsr-setup.ps1` of 3.4.1) fetches into its data folder
/// (`%LOCALAPPDATA%\HelixSR`) before it builds, from the same places, checked by the same SHA-256
/// and put where it puts them, so that HelixSR's setup run later takes them as its own.
const HELIXSR_PYTHON: (&str, &str) = (
    "https://www.python.org/ftp/python/3.14.8/python-3.14.8-embed-amd64.zip",
    "A93ABE456AB01BD96D7A085B3CDB6566B3063F4241360D114142FBDB07F0A310",
);
const HELIXSR_NUMPY: (&str, &str) = (
    "https://files.pythonhosted.org/packages/a4/73/d2c08231e4fde7e415501fd02c715d96e98599b2d8384445933944152984/numpy-2.5.3-cp314-cp314-win_amd64.whl",
    "2C25DFA72943E4336DDB6B0EE4277B47A0C85BEDE0807530EC68103BF58E2C10",
);
const HELIXSR_DXC: (&str, &str) = (
    "https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.9.2607/dxc_2026_07_29.zip",
    "A1DFB116BA3EEAE6A1582291B53A8E7BF65AD760676BD3194685C8F7367CD241",
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Set {
    Agility,
    Fsr,
    Dlss,
    Xess,
    Helixsr,
    /// HelixSR's optional Preset K (NVIDIA's DLSS 4 transformer network), built into `bin\helixsr\k`.
    PresetK,
    /// HelixSR's FSR 4 upscaler, AMD's FidelityFX drop-in, beside copies of AMD's files in `bin\helixsr-fsr`.
    HelixFsr,
}

fn has_sha(path: &Path, sha: &str) -> bool {
    path.is_file() && larp_net::sha256_file(path).is_ok_and(|s| s == sha)
}

fn signed_by(path: &Path, who: &str) -> bool {
    larp_net::signer(path).is_ok_and(|s| s.contains(who))
}

/// DLLs of a set that are in place but are not the build the launcher fetches: their names, and
/// whether every one of them is still signed by the set's publisher (another of its versions) or
/// not (another build altogether, such as HelixSR's FSR 4 in place of AMD's upscaler).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Swap {
    pub files: Vec<&'static str>,
    pub publisher: bool,
}

/// A set's folder under `bin`, its files with their SHA-256, and its publisher as signed.
type Pinned = (&'static str, &'static [(&'static str, &'static str)], &'static str);

/// The files of `set` the launcher checks by SHA-256, the folder under `bin` they are in and
/// their publisher. HelixSR and Preset K have none: they are built on this PC.
fn pinned(set: Set) -> Option<Pinned> {
    match set {
        Set::Agility => Some(("D3D12", &AGILITY_FILES[..], "Microsoft Corporation")),
        Set::Fsr => Some(("fsr", &FSR_FILES[..], "Advanced Micro Devices")),
        Set::Dlss => Some(("dlss", &DLSS_FILES[..], "NVIDIA Corporation")),
        Set::Xess => Some(("xess", &XESS_FILES[..], "Intel Corporation")),
        // Built on this PC, or copied there from AMD's own: no fixed checksum to compare.
        Set::Helixsr | Set::PresetK | Set::HelixFsr => None,
    }
}

/// The DLLs of `set` in `bin` whose SHA-256 is not the one the launcher installs. A missing file
/// is not counted: the Status row says that already. None when every file there is the one fetched.
pub fn swapped(bin: &Path, set: Set) -> Option<Swap> {
    let (sub, files, who) = pinned(set)?;
    let dir = bin.join(sub);
    let files: Vec<&'static str> = files.iter().filter(|(n, sha)| dir.join(n).is_file() && !has_sha(&dir.join(n), sha)).map(|(n, _)| *n).collect();
    if files.is_empty() {
        return None;
    }
    let publisher = files.iter().all(|n| signed_by(&dir.join(n), who));
    Some(Swap { files, publisher })
}

/// [`swapped`] for every set with fixed files.
pub fn all_swapped(bin: &Path) -> Vec<(Set, Swap)> {
    [Set::Agility, Set::Fsr, Set::Dlss, Set::Xess].into_iter().filter_map(|s| swapped(bin, s).map(|w| (s, w))).collect()
}

/// The bug report form's "replaced components" line for `swaps` (see [`all_swapped`]), empty when
/// there are none: "FSR: amd_fidelityfx_upscaler_dx12.dll (another build); ...".
pub fn report_line(swaps: &[(Set, Swap)]) -> String {
    swaps
        .iter()
        .map(|(set, w)| {
            let name = match set {
                Set::Agility => "Agility SDK",
                Set::Fsr => "FSR",
                Set::Dlss => "NVIDIA DLSS",
                Set::Xess => "XeSS",
                Set::Helixsr => "HelixSR",
                Set::PresetK => "Preset K",
                Set::HelixFsr => "HelixSR FSR",
            };
            let what = if w.publisher { "another version from its maker" } else { "another build" };
            format!("{name}: {} ({what})", w.files.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `url` into `to`, checked against `sha`; nothing left at `to` otherwise.
fn save_checked(url: &str, to: &Path, sha: &str, say: &dyn Fn(String)) -> Result<()> {
    let name = to.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    larp_net::download(url, to, |done, total| {
        say(match total {
            Some(t) if t > 0 => format!("{name}: {} / {} MB", done >> 20, (t >> 20).max(1)),
            _ => format!("{name}: {} MB", done >> 20),
        })
    })
    .with_context(|| format!("download of {url}"))?;
    let got = larp_net::sha256_file(to)?;
    if got != sha {
        let _ = std::fs::remove_file(to);
        bail!("SHA-256 of {url} is {got}, not {sha}; not installed");
    }
    Ok(())
}

/// `from`, checked (its SHA-256 and who signed it), into `to`: whole or not at all, and only once
/// it has passed. A different file already there is kept beside it (`<name>.before`, numbered
/// where there is one): it may be one the player put there.
fn place(from: &Path, to: &Path, sha: &str, who: &str) -> Result<()> {
    let name = to.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    if !has_sha(from, sha) || !signed_by(from, who) {
        bail!("{name} failed its SHA-256 or signature check");
    }
    swap_in(from, to)
}

fn swap_in(from: &Path, to: &Path) -> Result<()> {
    let name = to.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let new = to.with_file_name(format!("new-{name}"));
    std::fs::copy(from, &new).with_context(|| format!("copying {name}"))?;
    let before = to.is_file().then(|| {
        (1..).map(|n| to.with_file_name(if n == 1 { format!("{name}.before") } else { format!("{name}.before{n}") })).find(|p| !p.exists())
    });
    if let Some(Some(before)) = &before {
        std::fs::rename(to, before).with_context(|| format!("keeping {name} (is a program using it?)"))?;
    }
    if let Err(e) = std::fs::rename(&new, to) {
        if let Some(Some(before)) = &before {
            let _ = std::fs::rename(before, to);
        }
        let _ = std::fs::remove_file(&new);
        return Err(e).with_context(|| format!("putting {name} in place"));
    }
    Ok(())
}

/// The process building HelixSR, while one does ([`stop`]).
static BUILDING: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);

/// Ends the build under way, with what it started: the window is closing, and it would go on
/// alone for many minutes over a folder nobody takes away.
pub fn stop() {
    let Some(id) = BUILDING.lock().ok().and_then(|b| *b) else { return };
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &id.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Held while a build's folders in `bin` are in use, by this window or another.
fn build_lock(bin: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(bin.join("helixsr-build.lock"))?;
    file.try_lock().context("HelixSR is being installed by another window")?;
    Ok(file)
}

/// At the start: what an install cut short left in `bin` (some 700 MB for HelixSR's).
pub fn tidy(bin: &Path) {
    let left: Vec<PathBuf> = ["helixsr-build", "helixsr-fsr-build", "helixsr.new", "helixsr-fsr.new"].iter().map(|n| bin.join(n)).filter(|p| p.is_dir()).collect();
    if left.is_empty() {
        return;
    }
    let Ok(_lock) = build_lock(bin) else { return };
    for dir in left {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Installs `set` into `bin`; the lines of what was done.
pub fn install(bin: &Path, set: Set, progress: &Progress) -> Result<Vec<String>> {
    let say = |s: String| {
        if let Ok(mut p) = progress.lock() {
            *p = s;
        }
    };
    if set == Set::Helixsr {
        return install_helixsr(bin, &say);
    }
    if set == Set::PresetK {
        return install_preset_k(bin, &say);
    }
    if set == Set::HelixFsr {
        return install_helix_fsr(bin, &say);
    }
    let mut done = Vec::new();
    let temp = std::env::temp_dir().join(format!("larp-deps-{}", std::process::id()));
    std::fs::create_dir_all(&temp)?;
    match set {
        Set::Helixsr | Set::PresetK | Set::HelixFsr => unreachable!("installed above"),
        Set::Agility => {
            let dir = bin.join("D3D12");
            std::fs::create_dir_all(&dir)?;
            if AGILITY_FILES.iter().all(|(n, sha)| has_sha(&dir.join(n), sha)) {
                done.push(format!("Agility SDK: already in {}", dir.display()));
            } else {
                let pkg = temp.join("Microsoft.Direct3D.D3D12.1.620.2.nupkg");
                save_checked(AGILITY_URL, &pkg, AGILITY_SHA, &say)?;
                let x = temp.join("agility");
                let _ = std::fs::remove_dir_all(&x);
                let members: Vec<String> = AGILITY_FILES.iter().map(|(n, _)| format!("build/native/bin/x64/{n}")).collect();
                larp_net::unzip(&pkg, &x, &members)?;
                for (n, sha) in AGILITY_FILES {
                    let from = x.join("build").join("native").join("bin").join("x64").join(n);
                    if !from.is_file() {
                        bail!("{n} is not in the package");
                    }
                    let to = dir.join(n);
                    if !has_sha(&to, sha) {
                        place(&from, &to, sha, "Microsoft Corporation")?;
                    }
                }
                let _ = std::fs::remove_dir_all(&x);
                let _ = std::fs::remove_file(&pkg);
                done.push(format!("Agility SDK: installed in {} (signed by Microsoft, SHA-256 checked)", dir.display()));
            }
        }
        Set::Xess => {
            let dir = bin.join("xess");
            std::fs::create_dir_all(&dir)?;
            if XESS_FILES.iter().all(|(n, sha)| has_sha(&dir.join(n), sha)) {
                done.push(format!("XeSS: already in {}", dir.display()));
            } else {
                let pkg = temp.join("XeSS_SDK_3.0.2.zip");
                save_checked(XESS_URL, &pkg, XESS_SHA, &say)?;
                let x = temp.join("xess");
                let _ = std::fs::remove_dir_all(&x);
                let mut members: Vec<String> = XESS_FILES.iter().map(|(n, _)| format!("bin/{n}")).collect();
                members.push("LICENSE.txt".to_owned());
                larp_net::unzip(&pkg, &x, &members)?;
                for (n, sha) in XESS_FILES {
                    let from = x.join("bin").join(n);
                    if !from.is_file() {
                        bail!("{n} is not in the package");
                    }
                    let to = dir.join(n);
                    if !has_sha(&to, sha) {
                        place(&from, &to, sha, "Intel Corporation")?;
                    }
                }
                // Intel's terms go with its files (its license asks for them with a redistribution).
                let _ = std::fs::copy(x.join("LICENSE.txt"), dir.join("LICENSE.txt"));
                let _ = std::fs::remove_dir_all(&x);
                let _ = std::fs::remove_file(&pkg);
                done.push(format!("XeSS: installed in {} (signed by Intel, SHA-256 checked)", dir.display()));
            }
        }
        Set::Fsr | Set::Dlss => {
            let (sub, base, files, who, label) = match set {
                Set::Fsr => ("fsr", FSR_BASE, &FSR_FILES[..], "Advanced Micro Devices", "FSR"),
                _ => ("dlss", DLSS_BASE, &DLSS_FILES[..], "NVIDIA Corporation", "DLSS"),
            };
            let dir = bin.join(sub);
            std::fs::create_dir_all(&dir)?;
            for (n, sha) in files {
                let to = dir.join(n);
                if has_sha(&to, sha) {
                    done.push(format!("{label}: {n} already in place"));
                    continue;
                }
                let fetched = temp.join(n);
                save_checked(&format!("{base}{n}"), &fetched, sha, &say)?;
                place(&fetched, &to, sha, who)?;
                let _ = std::fs::remove_file(&fetched);
                done.push(format!("{label}: {n} installed (signed, SHA-256 checked)"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&temp);
    Ok(done)
}

/// HelixSR's FSR 4 drop-in (its release's `HLX-FSR4`, which needs no build) into `bin\helixsr-fsr`,
/// as its readme lays it out: AMD's loader (and frame generation) as fetched into `bin\fsr`, AMD's
/// upscaler under the name the drop-in looks for it by, the drop-in under AMD's. `bin\fsr` is left
/// as it is.
fn install_helix_fsr(bin: &Path, say: &dyn Fn(String)) -> Result<Vec<String>> {
    const MEMBER: &str = "HelixSR-3.4.1/HLX-FSR4/amd_fidelityfx_upscaler_dx12.dll";
    const LICENSE: &str = "HelixSR-3.4.1/LICENSE";
    let amd = bin.join("fsr");
    let upscaler = amd.join("amd_fidelityfx_upscaler_dx12.dll");
    if !upscaler.is_file() || !amd.join("amd_fidelityfx_loader_dx12.dll").is_file() {
        bail!("AMD's FSR is not in {} yet: get it first, then HelixSR's FSR 4", amd.display());
    }
    let _lock = build_lock(bin)?;
    let work = bin.join("helixsr-fsr-build");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let zip = work.join("HelixSR-3.4.1.zip");
    save_checked(HELIXSR_URL, &zip, HELIXSR_SHA, say)?;
    say("HelixSR FSR 4: unpacking".to_owned());
    larp_net::unzip(&zip, &work, &[MEMBER.to_owned(), LICENSE.to_owned()])?;
    let new = bin.join("helixsr-fsr.new");
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    for entry in std::fs::read_dir(&amd)? {
        let from = entry?.path();
        if from.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
            std::fs::copy(&from, new.join(from.file_name().context("a file with no name")?))?;
        }
    }
    std::fs::rename(new.join("amd_fidelityfx_upscaler_dx12.dll"), new.join("amd_fidelityfx_upscaler_dx12.amd.dll"))?;
    std::fs::copy(work.join(MEMBER), new.join("amd_fidelityfx_upscaler_dx12.dll"))?;
    std::fs::copy(work.join(LICENSE), new.join("HelixSR-LICENSE.txt"))?;
    let dir = bin.join("helixsr-fsr");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&new, &dir)?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(vec![format!("HelixSR 3.4.1's FSR 4: in {} (its release's SHA-256 checked)", dir.display())])
}

/// HelixSR's DLSS into `bin\helixsr`: its release fetched and unpacked beside `bin` (some 700 MB,
/// on the disk the package is on, gone afterwards), Python, numpy and DXC as its setup has them,
/// then its build script with the network alone (`--no-fg --no-hlx`) and its questions answered
/// with their defaults (`--yes`: NVIDIA's DLL fetched, which the launcher asked about first). Not
/// `helixsr-setup.ps1`: that one goes on to HelixSR's game installer, which with `-Yes` updates the
/// games that have HelixSR; this changes no game. Its output is kept in `bin\helixsr-setup.log`.
fn install_helixsr(bin: &Path, say: &dyn Fn(String)) -> Result<Vec<String>> {
    let dir = bin.join("helixsr");
    if dir.join("helixsr.dll").is_file() {
        return Ok(vec![format!("HelixSR: already in {}", dir.display())]);
    }
    let _lock = build_lock(bin)?;
    let work = bin.join("helixsr-build");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).context("LOCALAPPDATA is not set")?.join("HelixSR");
    let result = build_helixsr(bin, &work, &data, say);
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// The unpacked HelixSR release with what its setup needs on this PC: Python with numpy and DXC in
/// `data`. The release folder, Python's path, the setup script and the folder it builds into.
struct Prepared {
    release: PathBuf,
    python: PathBuf,
    script: PathBuf,
    out: PathBuf,
}

/// In a tool's folder once all of it is unpacked.
const WHOLE: &str = ".lumegx-whole";

fn prepare_helixsr(work: &Path, data: &Path, say: &dyn Fn(String)) -> Result<Prepared> {
    let zip = work.join("HelixSR-3.4.1.zip");
    save_checked(HELIXSR_URL, &zip, HELIXSR_SHA, say)?;
    say("HelixSR: unpacking".to_owned());
    let x = work.join("x");
    larp_net::unzip(&zip, &x, &[])?;
    let _ = std::fs::remove_file(&zip);
    let release = helixsr_release(&x).context("the HelixSR zip has no setup\\helixsr_setup.py")?;
    std::fs::create_dir_all(data)?;
    // Python with numpy: the embeddable package and the wheel unpacked over it, as its setup does.
    // The mark comes last: files an unpacking cut short left are not taken for whole, and are
    // unpacked over.
    let python_dir = data.join("python");
    let whole = python_dir.join(WHOLE);
    if !whole.is_file() || !python_dir.join("numpy").is_dir() || !python_dir.join("python.exe").is_file() {
        for (name, (url, sha)) in [("python.zip", HELIXSR_PYTHON), ("numpy.zip", HELIXSR_NUMPY)] {
            let f = data.join(name);
            save_checked(url, &f, sha, say)?;
            larp_net::unzip(&f, &python_dir, &[])?;
            let _ = std::fs::remove_file(&f);
        }
        std::fs::write(&whole, "")?;
    }
    let dxc_dir = data.join("dxc");
    let whole = dxc_dir.join(WHOLE);
    if !whole.is_file() || !dxc_dir.join("dxc.exe").is_file() {
        let f = data.join("dxc.zip");
        save_checked(HELIXSR_DXC.0, &f, HELIXSR_DXC.1, say)?;
        let tmp = data.join("dxc-unpack");
        let _ = std::fs::remove_dir_all(&tmp);
        larp_net::unzip(&f, &tmp, &[])?;
        std::fs::create_dir_all(&dxc_dir)?;
        for e in std::fs::read_dir(tmp.join("bin").join("x64")).context("DXC's zip has no bin\\x64")? {
            let e = e?;
            if e.file_type()?.is_file() {
                std::fs::copy(e.path(), dxc_dir.join(e.file_name()))?;
            }
        }
        std::fs::write(&whole, "")?;
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_file(&f);
    }
    let python = python_dir.join("python.exe");
    let script = release.join("setup").join("helixsr_setup.py");
    let out = release.join("HelixSR");
    Ok(Prepared { release, python, script, out })
}

fn build_helixsr(bin: &Path, work: &Path, data: &Path, say: &dyn Fn(String)) -> Result<Vec<String>> {
    let Prepared { release, python, script, out } = prepare_helixsr(work, data, say)?;
    let log = bin.join("helixsr-setup.log");
    say("HelixSR: building DLSS's network on this PC (10 to 20 minutes)".to_owned());
    let code = run_logged(&python, &script, &helixsr_args(&out, data), &release, &log, say)?;
    // Its setup takes these as done (3 to 5: a part other than the network not built).
    if !matches!(code, 0 | 3..=5) {
        bail!("HelixSR's setup failed (exit {code}); its output is in {}", log.display());
    }
    let status = std::process::Command::new(&python)
        .arg(&script)
        .arg(&out)
        .arg("--status")
        .current_dir(&release)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("asking HelixSR's setup what it built")?;
    if !String::from_utf8_lossy(&status.stdout).split_whitespace().any(|w| w == "network=1") {
        bail!("HelixSR's network was not built; its setup's output is in {}", log.display());
    }
    // Put in place whole or not at all.
    let dir = bin.join("helixsr");
    let new = bin.join("helixsr.new");
    let _ = std::fs::remove_dir_all(&new);
    copy_tree(&out, &new)?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&new, &dir)?;
    let _ = std::fs::rename(&log, dir.join("setup.log"));
    Ok(vec![format!("HelixSR 3.4.1: DLSS's network built on this PC and put in {} (its release's SHA-256 checked)", dir.display())])
}

/// HelixSR's Preset K into `bin\helixsr\k`, beside the network already there: the release fetched
/// again (the build needs its setup folder), its setup run with `--fg-only --preset-k`, which builds
/// Preset K alone from NVIDIA's DLL (fetched, used once, deleted). The tested build is checked by the
/// setup itself (its weights' SHA-256); `--status` has to say `k=1`. Whole or not at all.
fn install_preset_k(bin: &Path, say: &dyn Fn(String)) -> Result<Vec<String>> {
    let dir = bin.join("helixsr");
    let k = dir.join("k");
    if preset_k_built(&k) {
        return Ok(vec![format!("Preset K: already in {}", k.display())]);
    }
    if !dir.join("helixsr.dll").is_file() {
        bail!("HelixSR's DLSS is not in {} yet: get it first, then Preset K", dir.display());
    }
    let _lock = build_lock(bin)?;
    let work = bin.join("helixsr-build");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).context("LOCALAPPDATA is not set")?.join("HelixSR");
    let result = build_preset_k(bin, &work, &data, say);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn preset_k_built(k: &Path) -> bool {
    ["helixsr.dll", "helixsr_modelk_kernels.pak", "helixsr_modelk_weights.bin"].iter().all(|n| k.join(n).metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
}

fn build_preset_k(bin: &Path, work: &Path, data: &Path, say: &dyn Fn(String)) -> Result<Vec<String>> {
    let Prepared { release, python, script, out } = prepare_helixsr(work, data, say)?;
    let log = bin.join("helixsr-presetk.log");
    say("HelixSR: building Preset K on this PC (many minutes)".to_owned());
    let code = run_logged(&python, &script, &preset_k_args(&out, data), &release, &log, say)?;
    if code != 0 {
        bail!("HelixSR's Preset K build failed (exit {code}); its output is in {}", log.display());
    }
    let status = std::process::Command::new(&python)
        .arg(&script)
        .arg(&out)
        .arg("--status")
        .current_dir(&release)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("asking HelixSR's setup what it built")?;
    if !String::from_utf8_lossy(&status.stdout).split_whitespace().any(|w| w == "k=1") || !preset_k_built(&out.join("k")) {
        bail!("Preset K was not built; its setup's output is in {}", log.display());
    }
    let k = bin.join("helixsr").join("k");
    let new = bin.join("helixsr").join("k.new");
    let _ = std::fs::remove_dir_all(&new);
    copy_tree(&out.join("k"), &new)?;
    // A user's settings in an earlier k folder stay.
    let ini = k.join("helixsr.ini");
    if ini.is_file() {
        let _ = std::fs::copy(&ini, new.join("helixsr.ini"));
    }
    let _ = std::fs::remove_dir_all(&k);
    std::fs::rename(&new, &k)?;
    let _ = std::fs::rename(&log, k.join("setup.log"));
    Ok(vec![format!("HelixSR Preset K built on this PC and put in {}", k.display())])
}

/// Preset K alone: the network is in place already (`--fg-only`), nothing else is built again.
fn preset_k_args(out: &Path, data: &Path) -> Vec<std::ffi::OsString> {
    let mut a = helixsr_args(out, data);
    a.push("--fg-only".into());
    a.push("--preset-k".into());
    a
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The release folder in the unpacked zip: the one with `setup\helixsr_setup.py`, at its top or
/// one folder down.
fn helixsr_release(x: &Path) -> Option<PathBuf> {
    let has = |p: &Path| p.join("setup").join("helixsr_setup.py").is_file();
    if has(x) {
        return Some(x.to_path_buf());
    }
    std::fs::read_dir(x).ok()?.flatten().map(|e| e.path()).find(|p| p.is_dir() && has(p))
}

/// `helixsr_setup.py`'s arguments: the network alone, into `out`, with DXC from `data`.
fn helixsr_args(out: &Path, data: &Path) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = vec![out.into()];
    a.push("--dxc".into());
    a.push(data.join("dxc").join("dxc.exe").into());
    a.push("--dxc-dir".into());
    a.push(data.join("dxc").into());
    a.push("--dxc2609-dir".into());
    a.push(data.join("dxc2609").into());
    for flag in ["--no-fg", "--no-hlx", "--yes"] {
        a.push(flag.into());
    }
    a
}

/// `python script args` in `cwd` with no input and no window; every line of its output into
/// `log`, the last of its standard output shown as the progress. Its exit code.
fn run_logged(python: &Path, script: &Path, args: &[std::ffi::OsString], cwd: &Path, log: &Path, say: &dyn Fn(String)) -> Result<i32> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let mut child = std::process::Command::new(python)
        .arg(script)
        .args(args)
        .current_dir(cwd)
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("starting {}", python.display()))?;
    let building = |id| {
        if let Ok(mut b) = BUILDING.lock() {
            *b = id;
        }
    };
    building(Some(child.id()));
    let file = std::sync::Mutex::new(std::fs::File::create(log).with_context(|| format!("creating {}", log.display()))?);
    let write = |line: &str| {
        if let Ok(mut f) = file.lock() {
            let _ = writeln!(f, "{line}");
        }
    };
    let mut stdout = child.stdout.take().context("no standard output")?;
    let mut stderr = child.stderr.take().context("no standard error")?;
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            for line in text.lines() {
                write(line);
            }
        });
        // Progress bars redraw with a carriage return: a line ends at either.
        let mut line = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == b'\n' || b == b'\r' {
                    let text = String::from_utf8_lossy(&line).trim().to_owned();
                    if !text.is_empty() {
                        write(&text);
                        say(format!("HelixSR: {}", text.chars().take(110).collect::<String>()));
                    }
                    line.clear();
                } else {
                    line.push(b);
                }
            }
        }
    });
    let status = child.wait();
    building(None);
    Ok(status?.code().unwrap_or(-1))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_tree(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("larp-deps-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_bad_file_takes_nothing_away_and_the_players_is_kept() {
        let d = scratch("place");
        let (from, to) = (d.join("fetched.dll"), d.join("a.dll"));
        std::fs::write(&from, b"bad").unwrap();
        std::fs::write(&to, b"mine").unwrap();
        assert!(place(&from, &to, "0", "AMD").is_err());
        assert_eq!(std::fs::read(&to).unwrap(), b"mine");
        for (new, kept) in [(b"one!", "a.dll.before"), (b"two!", "a.dll.before2")] {
            let was = std::fs::read(&to).unwrap();
            std::fs::write(&from, new).unwrap();
            swap_in(&from, &to).unwrap();
            assert_eq!(std::fs::read(&to).unwrap(), new);
            assert_eq!(std::fs::read(d.join(kept)).unwrap(), was);
        }
        assert!(!d.join("new-a.dll").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_a_cut_short_build_left_goes_unless_one_runs() {
        let d = scratch("tidy");
        std::fs::create_dir_all(d.join("helixsr-build").join("x")).unwrap();
        std::fs::create_dir_all(d.join("helixsr")).unwrap();
        let lock = build_lock(&d).unwrap();
        tidy(&d);
        assert!(d.join("helixsr-build").exists());
        drop(lock);
        tidy(&d);
        assert!(!d.join("helixsr-build").exists() && d.join("helixsr").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn helixsr_builds_the_network_alone_and_answers_with_defaults() {
        let a = helixsr_args(Path::new("R\\HelixSR"), Path::new("D\\HelixSR"));
        let a: Vec<String> = a.iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(a[0], "R\\HelixSR");
        assert!(a.windows(2).any(|w| w[0] == "--dxc" && w[1] == "D\\HelixSR\\dxc\\dxc.exe"));
        for flag in ["--no-fg", "--no-hlx", "--yes"] {
            assert!(a.iter().any(|x| x == flag), "{flag}");
        }
        // Nothing that names a game: its game installer is not run.
        assert!(!a.iter().any(|x| x == "--folder"));
    }

    #[test]
    fn preset_k_builds_alone_from_the_network_already_there() {
        let a = preset_k_args(Path::new("R\\HelixSR"), Path::new("D\\HelixSR"));
        let a: Vec<String> = a.iter().map(|s| s.to_string_lossy().into_owned()).collect();
        for flag in ["--fg-only", "--preset-k", "--no-fg", "--no-hlx", "--yes"] {
            assert!(a.iter().any(|x| x == flag), "{flag}");
        }
    }

    #[test]
    fn preset_k_in_place_is_kept_and_nothing_is_fetched() {
        let d = scratch("kbuilt");
        let k = d.join("helixsr").join("k");
        std::fs::create_dir_all(&k).unwrap();
        for n in ["helixsr.dll", "helixsr_modelk_kernels.pak", "helixsr_modelk_weights.bin"] {
            std::fs::write(k.join(n), b"x").unwrap();
        }
        let lines = install_preset_k(&d, &|_| {}).unwrap();
        assert!(lines[0].starts_with("Preset K: already in"));
        assert!(!d.join("helixsr-build").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn preset_k_needs_helixsr_first() {
        let d = scratch("knohx");
        assert!(install_preset_k(&d, &|_| {}).is_err());
        assert!(!d.join("helixsr-build").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn helixsr_release_is_found_at_the_top_or_one_folder_down() {
        let d = scratch("release");
        assert_eq!(helixsr_release(&d), None);
        let nested = d.join("HelixSR-3.4.1");
        std::fs::create_dir_all(nested.join("setup")).unwrap();
        std::fs::write(nested.join("setup").join("helixsr_setup.py"), b"x").unwrap();
        assert_eq!(helixsr_release(&d), Some(nested.clone()));
        assert_eq!(helixsr_release(&nested), Some(nested));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn helixsr_in_place_is_kept_and_nothing_is_fetched() {
        let d = scratch("kept");
        let dir = d.join("helixsr");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("helixsr.dll"), b"x").unwrap();
        let lines = install_helixsr(&d, &|_| {}).unwrap();
        assert!(lines[0].starts_with("HelixSR: already in"));
        assert!(!d.join("helixsr-build").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_dll_that_is_not_the_one_fetched_is_named_and_a_missing_one_is_not() {
        let d = scratch("swapped");
        // Nothing there: nothing swapped (the Status row says missing).
        assert_eq!(swapped(&d, Set::Fsr), None);
        assert!(all_swapped(&d).is_empty());
        // AMD's upscaler replaced by another, unsigned build; the loader and generator absent.
        let fsr = d.join("fsr");
        std::fs::create_dir_all(&fsr).unwrap();
        std::fs::write(fsr.join("amd_fidelityfx_upscaler_dx12.dll"), b"another build").unwrap();
        let w = swapped(&d, Set::Fsr).unwrap();
        assert_eq!(w.files, vec!["amd_fidelityfx_upscaler_dx12.dll"]);
        assert!(!w.publisher);
        assert_eq!(all_swapped(&d), vec![(Set::Fsr, w)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_report_line_names_each_set_its_files_and_whose_they_are() {
        assert_eq!(report_line(&[]), "");
        let swaps = [
            (Set::Fsr, Swap { files: vec!["amd_fidelityfx_upscaler_dx12.dll"], publisher: false }),
            (Set::Agility, Swap { files: vec!["D3D12Core.dll", "d3d12SDKLayers.dll"], publisher: true }),
        ];
        assert_eq!(
            report_line(&swaps),
            "FSR: amd_fidelityfx_upscaler_dx12.dll (another build); Agility SDK: D3D12Core.dll, d3d12SDKLayers.dll (another version from its maker)"
        );
    }

    #[test]
    fn helixsr_built_on_this_pc_is_never_called_swapped() {
        let d = scratch("swaphx");
        std::fs::create_dir_all(d.join("helixsr").join("k")).unwrap();
        std::fs::write(d.join("helixsr").join("helixsr.dll"), b"x").unwrap();
        assert_eq!(swapped(&d, Set::Helixsr), None);
        assert_eq!(swapped(&d, Set::PresetK), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_tree_is_copied_with_its_folders() {
        let d = scratch("tree");
        std::fs::create_dir_all(d.join("a").join("k")).unwrap();
        std::fs::write(d.join("a").join("helixsr.dll"), b"1").unwrap();
        std::fs::write(d.join("a").join("k").join("helixsr.ini"), b"2").unwrap();
        copy_tree(&d.join("a"), &d.join("b")).unwrap();
        assert_eq!(std::fs::read(d.join("b").join("helixsr.dll")).unwrap(), b"1");
        assert_eq!(std::fs::read(d.join("b").join("k").join("helixsr.ini")).unwrap(), b"2");
        let _ = std::fs::remove_dir_all(&d);
    }
}
