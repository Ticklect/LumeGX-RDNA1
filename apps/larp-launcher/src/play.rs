//! PLAY: the choices as the game's own files take them (`settings.ini`, `menu_style.ini` in the
//! title's data folder), the environment `larp.exe` is started with, and the start.

use std::path::Path;

use crate::paths::{GAME_EXE, Layer};
use crate::settings::Settings;

/// Whether the file at `path` is a DLL the layer could load: a whole PE32+ x86-64 DLL, not
/// merely a file with a DLL's name. A zero-byte, truncated, wrong-architecture or otherwise
/// corrupt file used to count as present, so the menu offered an upscaler the runtime could
/// not load and the missing-upscaler warning never fired. The header and every section's raw
/// data must lie inside the file. The DLL is not loaded here to prove it: mapping an untrusted
/// binary into the launcher to test it is a worse trade than checking its structure, and no
/// hash is demanded, so a community build of the same DLL still counts. The answer is kept by
/// path, size and modification time, since the pickers ask on every frame.
pub fn dll_ok(path: &Path) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static KEPT: OnceLock<Mutex<HashMap<std::path::PathBuf, (u64, Option<std::time::SystemTime>, bool)>>> = OnceLock::new();
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if !meta.is_file() {
        return false;
    }
    let stamp = (meta.len(), meta.modified().ok());
    let kept = KEPT.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(kept) = kept.lock()
        && let Some(&(len, modified, ok)) = kept.get(path)
        && (len, modified) == stamp
    {
        return ok;
    }
    let ok = read_dll_ok(path, meta.len());
    if let Ok(mut kept) = kept.lock() {
        kept.insert(path.to_path_buf(), (stamp.0, stamp.1, ok));
    }
    ok
}

fn read_dll_ok(path: &Path, len: u64) -> bool {
    use std::io::Read;
    // Every DLL these checks name is megabytes; a file under a page is a stub or a truncation.
    if len < 4096 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut head = vec![0u8; (len.min(64 * 1024)) as usize];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    pe_dll_ok(&head, len)
}

/// The PE structure in `head` (the file's first bytes) of a file of `len` bytes: DOS and PE
/// signatures, x86-64, the DLL characteristic, a PE32+ optional header, and each section's raw
/// data inside the file.
fn pe_dll_ok(head: &[u8], len: u64) -> bool {
    let u16_at = |at: usize| head.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| head.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if head.get(..2) != Some(&b"MZ"[..]) {
        return false;
    }
    let Some(pe) = u32_at(0x3c).map(|v| v as usize).filter(|&v| v >= 64 && v + 24 <= head.len()) else { return false };
    if head.get(pe..pe + 4) != Some(&b"PE\0\0"[..]) {
        return false;
    }
    let coff = pe + 4;
    let (Some(machine), Some(sections), Some(opt_len), Some(characteristics)) =
        (u16_at(coff), u16_at(coff + 2), u16_at(coff + 16), u16_at(coff + 18))
    else {
        return false;
    };
    // x86-64, a DLL, and sections the header table can hold.
    if machine != 0x8664 || characteristics & 0x2000 == 0 || sections == 0 || sections > 96 {
        return false;
    }
    let opt = coff + 20;
    // PE32+ (0x20b), with an image size: what a 64-bit loader maps.
    if u16_at(opt) != Some(0x20b) || opt_len < 112 || u32_at(opt + 56).is_none_or(|size| size == 0) {
        return false;
    }
    let table = opt + opt_len as usize;
    if table + sections as usize * 40 > head.len() {
        return false;
    }
    (0..sections as usize).all(|i| {
        let at = table + i * 40;
        match (u32_at(at + 16), u32_at(at + 20)) {
            // A section with no raw data (uninitialized) has nothing to be truncated.
            (Some(0), _) => true,
            (Some(size), Some(ptr)) => ptr > 0 && u64::from(ptr) + u64::from(size) <= len,
            _ => false,
        }
    })
}

/// FSR's upscaler is there whole: the loader and the upscaler DLL it loads. The loader alone
/// used to count, and the runtime then had nothing to upscale with.
pub fn has_fsr(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| {
        let dir = l.bin.join("fsr");
        dll_ok(&dir.join("amd_fidelityfx_loader_dx12.dll")) && dll_ok(&dir.join("amd_fidelityfx_upscaler_dx12.dll"))
    })
}

/// HelixSR's FSR 4 beside AMD's files (`bin\helixsr-fsr`, made by the Get it button): the folder.
pub fn helix_fsr_dir(layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    let dir = layer?.bin.join("helixsr-fsr");
    ["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_upscaler_dx12.dll", "amd_fidelityfx_upscaler_dx12.amd.dll"]
        .iter()
        .all(|n| dll_ok(&dir.join(n)))
        .then_some(dir)
}

/// HelixSR's FSR 4 is the version chosen, and it is there.
pub fn helix_fsr_chosen(s: &Settings, layer: Option<&Layer>) -> bool {
    s.get("fsr_version") == "helix" && helix_fsr_dir(layer).is_some()
}

pub fn has_dlss(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| dll_ok(&l.bin.join("dlss").join("nvngx_dlss.dll")))
}

/// HelixSR's DLSS (`bin\helixsr\helixsr.dll`, the HelixSR folder its setup built on this PC; not
/// in the package: neither its license nor NVIDIA's network allow that): NGX's exports, so the
/// layer runs DLSS through it on cards without NVIDIA's (`LARP_NGX_CORE`).
pub fn helixsr_dll(layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    layer.map(|l| l.bin.join("helixsr").join("helixsr.dll")).filter(|p| dll_ok(p))
}

/// HelixSR's Preset K (`bin\helixsr\k`, built by its setup with `--preset-k`): NVIDIA's DLSS 4
/// transformer network, its own DLL beside its shaders and weights; chosen by `dlss_model = k` in
/// place of the Model E network of `helixsr_dll`.
pub fn helixsr_k_dll(layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    let k = layer?.bin.join("helixsr").join("k");
    let built = dll_ok(&k.join("helixsr.dll"))
        && ["helixsr_modelk_kernels.pak", "helixsr_modelk_weights.bin"]
            .iter()
            .all(|n| std::fs::metadata(k.join(n)).is_ok_and(|m| m.is_file() && m.len() > 0));
    built.then(|| k.join("helixsr.dll"))
}

/// NVIDIA's DLSS can run: its DLL fetched and an NVIDIA card that has it (an RTX) in the PC. The DLL stays in `bin\dlss`
/// after a card change; on another card it cannot run and must not stand in HelixSR's way.
pub fn nvidia_dlss(layer: Option<&Layer>) -> bool {
    has_dlss(layer) && crate::system::has_rtx()
}

/// DLSS can run: NVIDIA's (see [`nvidia_dlss`]), or HelixSR's.
pub fn dlss_runs(layer: Option<&Layer>) -> bool {
    nvidia_dlss(layer) || helixsr_dll(layer).is_some()
}

/// The card a new install's settings go by: its name and memory in GB.
#[cfg(not(test))]
fn card() -> Option<(String, f64)> {
    crate::system::main_card()
}

#[cfg(test)]
thread_local! {
    /// The card's memory in GB for the tests, which do not go by this PC's; 0 is not known.
    static CARD_GB: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

#[cfg(test)]
fn card() -> Option<(String, f64)> {
    let gb = CARD_GB.get();
    (gb > 0.0).then(|| ("AMD Radeon RX 6600M".to_owned(), gb))
}

/// What a new install starts with here: the reference profile, with DLSS where it runs. On a card
/// known to have under 7 GB, what the suggestion gives such a card (`profiles::advise`), at the
/// reference's 30 FPS and FSR version. A Reset and F10's give the same.
pub fn fresh(layer: Option<&Layer>) -> Settings {
    use crate::profiles::{Host, Pc, SMALL_CARD_GB, advised_values};
    let mut s = Settings::default();
    let dlss = dlss_runs(layer);
    s.apply_16gb(dlss);
    if let Some((gpu, vram_gb)) = card().filter(|c| c.1 < SMALL_CARD_GB) {
        let pc = Pc { gpu, vram_gb, ram_gb: 0.0, cores: 0, threads: 0, screen_h: 0 };
        // FSR also before its files are here, as in the reference.
        let host = Host { dlss, fsr: true, vram_gb, ..Host::default() };
        for (key, value) in advised_values(&pc, &s, &host).1 {
            s.set(key, value);
        }
        s.set("frame_rate", "30");
        s.set("frame_generation", "off");
        s.set("fsr_version", "3.1");
    }
    s
}

/// Start a fresh install on the reference profile. An existing file, even
/// a partial one, is a user's choice. F10 changes still sync at startup.
pub fn load_settings(path: &Path, layer: Option<&Layer>) -> Settings {
    let mut s = if path.is_file() { Settings::load(path) } else { fresh(layer) };
    in_use(&mut s);
    s
}

/// The lowest streaming budget in MB on this card; none on one known to have under 5 GB. Below it
/// the game's loads are refused for so long that models and menus are missing. `larp.exe` itself
/// takes any number.
fn budget_floor() -> Option<u64> {
    let tiny = card().is_some_and(|c| c.1 < crate::profiles::TINY_CARD_GB);
    (!tiny).then_some(2500)
}

/// The streaming budgets in MB to choose from on this card.
pub fn stream_budgets() -> &'static [&'static str] {
    const ALL: &[&str] = &["3500", "3000", "2500", "2000"];
    if budget_floor().is_some() { &ALL[..3] } else { ALL }
}

/// Whether `budget` is a number of MB too low for this card.
fn budget_too_low(budget: &str) -> bool {
    budget_floor().is_some_and(|floor| budget.trim().parse::<u64>().is_ok_and(|mb| mb > 0 && mb < floor))
}

/// Values of earlier launchers as this one has them.
fn in_use(s: &mut Settings) {
    // `D:` alone is a folder of that drive, not its top: an earlier launcher kept it so.
    let dir = crate::paths::tidy_dir(s.get("game_dir"));
    s.set("game_dir", dir);
    // Earlier launchers offered sizes the game does not take: it ran at its own, and so it says.
    if !takes_size(s.get("resolution")) {
        s.set("resolution", "default");
    }
    // They offered budgets the game does not run well with on this card.
    if budget_too_low(s.get("stream_budget")) {
        let old = s.get("stream_budget").trim().to_owned();
        s.set("budget_raised", old);
        s.set("stream_budget", "auto");
    }
}

/// What the game's log says, once, of a saved streaming budget that is not used any more.
fn budget_note(s: &mut Settings) -> Option<String> {
    let old = s.get("budget_raised").to_owned();
    s.set("budget_raised", "");
    let now = s.get("stream_budget");
    (!old.is_empty() && matches!(now, "auto" | "default")).then(|| {
        format!(
            "launcher       streaming budget raised: {old} MB was saved, {now} is used; under 2500 MB the game's loads are refused \
             for long and models and menus are missing (cards of 5 GB and more)"
        )
    })
}

/// What the game's log says, once, of a saved automatic texture limit that is off now.
fn texture_note(s: &mut Settings) -> Option<String> {
    let was = !s.get("texture_auto").is_empty();
    s.set("texture_auto", "");
    (was && s.get("texture_memory") == "off").then(|| {
        "launcher       texture memory: the automatic limit, the default of 1.0.12, was saved and is off now; on a full card it made \
         textures very coarse and objects come late (it can be chosen again)"
            .to_owned()
    })
}

/// Takes into `s` what another window of the launcher wrote to `path` since `base`, the file as
/// this one last knew it ([`Settings::take_in`]).
pub fn take_in_others(s: &mut Settings, base: &mut Settings, path: &Path) {
    if let Some(mut disk) = Settings::on_disk(path) {
        in_use(&mut disk);
        s.take_in(base, disk);
    }
}

/// Saves `s`, another window's changes kept.
pub fn keep(s: &mut Settings, base: &mut Settings, path: &Path) -> std::io::Result<()> {
    take_in_others(s, base, path);
    s.save(path)?;
    base.clone_from(s);
    Ok(())
}

/// Whether the game takes `size` as its resolution, or it is left to the game.
fn takes_size(size: &str) -> bool {
    size == "default" || crate::system::RES_SIZES.contains(&size)
}

/// Intel's XeSS upscaler (`bin\xess\libxess.dll`), apart from its frame generation ([`has_xess`]).
pub fn has_xess_sr(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| dll_ok(&l.bin.join("xess").join("libxess.dll")))
}

pub fn has_xess(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| dll_ok(&l.bin.join("xess").join("libxess_fg.dll")) && dll_ok(&l.bin.join("xess").join("libxell.dll")))
}

/// Intel's frame generation's multiplier for a choice of the picker (`xess 2x` to `4x`).
fn xess_factor(choice: &str) -> Option<&'static str> {
    match choice {
        "xess 2x" => Some("2"),
        "xess 3x" => Some("3"),
        "xess 4x" => Some("4"),
        _ => None,
    }
}

/// Whether the layer's upscaler runs with these choices (one missing here runs as FSR,
/// [`menu_choices`]): frame generation of any kind needs it.
pub fn upscales(s: &Settings, layer: &Layer) -> bool {
    menu_choices(s, Some(layer)).0.iter().any(|(k, v)| *k == "upscaler" && v != "off")
}

/// Whether `bin\D3D12` has the D3D12Core.dll that `larp.exe` asks for: with none there, with one of
/// another version or with a file that is no DLL, D3D12 makes no device (`0x887E0003`).
pub fn has_agility(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| {
        crate::paths::file_version(&l.bin.join("D3D12").join("D3D12Core.dll")).is_some_and(|v| v[0] == 1 && v[1] == AGILITY)
    })
}

/// The Agility SDK's number as `larp.exe` exports it (`D3D12SDKVersion`), the second part of its
/// DLLs' version.
const AGILITY: u16 = 620;

/// An ordered list of `key = value` choices.
pub type Values = Vec<(&'static str, String)>;

fn mode_of(upscaler: &str, prefix: &str) -> Option<&'static str> {
    let mode = upscaler.strip_prefix(prefix)?;
    crate::profiles::MODES.into_iter().find(|m| *m == mode)
}

/// A frame-generation choice as the picker names it (`dlss 4x` is "DLSS 4\u{d7}").
pub fn fg_label(choice: &str) -> String {
    match choice.split_once(' ') {
        Some(("dlss", n)) => format!("DLSS {}", n.replace('x', "\u{d7}")),
        Some(("fsr", n)) => format!("FSR {}", n.replace('x', "\u{d7}")),
        Some(("mvfg", n)) => format!("MVFG {}", n.replace('x', "\u{d7}")),
        Some(("xess", n)) => format!("Intel XeSS {}", n.replace('x', "\u{d7}")),
        _ if choice == "off" => "off".to_owned(),
        _ => choice.to_owned(),
    }
}

/// What a requested frame-generation `choice` actually runs as here, and why it
/// differs (`None` where it runs as picked). Disclosure only: this names the
/// substitutions/clamps the launcher and layer already make, it changes none
/// of them, and the requested choice itself is never rewritten to the actual
/// (so it survives a card/runtime change and is honoured again where it can
/// run). `intel` is `None` where the card is not known yet: a XeSS 3x/4x ask
/// is then left as requested.
pub fn fg_actual(choice: &str, nvidia: bool, intel: Option<bool>, xess_runtime: bool, upscaler: bool) -> (String, Option<&'static str>) {
    let known = matches!(choice, "off" | "fsr 2x" | "fsr 3x" | "fsr 4x" | "mvfg 2x" | "mvfg 3x" | "mvfg 4x" | "dlss 2x" | "dlss 3x" | "dlss 4x" | "xess 2x" | "xess 3x" | "xess 4x");
    if !known {
        return ("off".into(), Some("not a frame-generation choice this launcher knows"));
    }
    if choice == "off" {
        return ("off".into(), None);
    }
    if !upscaler {
        return ("off".into(), Some("frame generation needs the layer's upscaler, which is off"));
    }
    match choice {
        "dlss 2x" if !nvidia => ("fsr 2x".into(), Some("DLSS frame generation needs an NVIDIA card")),
        "dlss 3x" if !nvidia => ("mvfg 3x".into(), Some("DLSS frame generation needs an NVIDIA card")),
        "dlss 4x" if !nvidia => ("mvfg 4x".into(), Some("DLSS frame generation needs an NVIDIA card")),
        "fsr 3x" | "fsr 4x" => ("fsr 2x".into(), Some("FSR frame generation makes one generated picture per frame, 2x at most")),
        "xess 2x" | "xess 3x" | "xess 4x" if !xess_runtime => ("off".into(), Some("the Intel XeSS frame-generation runtime is not installed")),
        "xess 3x" | "xess 4x" if intel == Some(false) => ("xess 2x".into(), Some("XeSS frame generation past 2x is Intel cards only")),
        _ => (choice.to_owned(), None),
    }
}

fn frame_generation(file: &mut Values, choice: &str) {
    frame_generation_on(file, choice, crate::system::has_rtx());
}

/// The frame generation `choice` as the game's file takes it. DLSS's frame generation needs an
/// NVIDIA card: without one (`nvidia` false) "DLSS 2×" runs as FSR 2× and 3× or 4× on motion vectors, and with frame generation
/// off the generator is set to FSR, so the F10 menu's own switch does not start on a DLSS that
/// cannot run here (it then stays off, saying only "not available").
fn frame_generation_on(file: &mut Values, choice: &str, nvidia: bool) {
    let (generator, factor) = match choice {
        "dlss 2x" if nvidia => ("dlss", "2x"),
        "dlss 3x" if nvidia => ("dlss", "3x"),
        "dlss 4x" if nvidia => ("dlss", "4x"),
        // Without an NVIDIA card: 2x on FSR, 3x and 4x on motion vectors (any card).
        "dlss 2x" | "fsr 2x" => ("fsr", "2x"),
        // (The F10 menu offers FSR past 2x: written as asked, the layer makes 2x and says so.)
        "fsr 3x" => ("fsr", "3x"),
        "fsr 4x" => ("fsr", "4x"),
        "dlss 3x" => ("mvfg", "3x"),
        "dlss 4x" => ("mvfg", "4x"),
        "mvfg 2x" => ("mvfg", "2x"),
        "mvfg 3x" => ("mvfg", "3x"),
        "mvfg 4x" => ("mvfg", "4x"),
        _ => {
            if !nvidia {
                file.push(("frame_generator", "fsr".into()));
            }
            file.push(("frame_generation", "off".into()));
            return;
        }
    };
    file.push(("frame_generator", generator.into()));
    file.push(("frame_generation", factor.into()));
}

/// Whether the launcher's frame generation `choice` will not run as
/// picked, so the original choice is passed to the game for disclosure
/// (`LARP_FG_LAUNCHER_CHOICE` in [`environment`]): a DLSS choice on a
/// card with no NVIDIA frame generation (remapped by
/// [`frame_generation_on`]), a XeSS choice whose runtime or upscaler
/// inputs are not there, or any choice with no layer upscaler to give
/// it inputs. Disclosure only; the remap itself is unchanged.
fn fg_remapped(choice: &str, nvidia: bool, xess_runs: bool, upscales: bool) -> bool {
    if choice == "off" {
        return false;
    }
    if !upscales {
        return true;
    }
    (choice.starts_with("dlss ") && !nvidia) || (xess_factor(choice).is_some() && !xess_runs)
}

/// The upscaler the choice asks for that is not here: the game runs without it, on another one
/// or on its own anti-aliasing (see [`menu_choices`]).
pub fn missing_upscaler(s: &Settings, layer: Option<&Layer>) -> Option<&'static str> {
    let up = s.get("upscaler");
    if mode_of(up, "dlss ").is_some() {
        (!dlss_runs(layer)).then_some("DLSS")
    } else if mode_of(up, "xess ").is_some() {
        (!has_xess_sr(layer)).then_some("XeSS")
    } else if mode_of(up, "fsr ").is_some() {
        (!has_fsr(layer)).then_some("FSR")
    } else {
        None
    }
}

/// Log the requested picture settings and the upscaler actually selected by
/// the launcher's configuration. Runtime initialization can still fail;
/// the game's own later log reports that outcome.
fn disclosure(s: &Settings, layer: &Layer) -> String {
    use std::fmt::Write;
    let requested = s.get("upscaler");
    let (file, _) = menu_choices(s, Some(layer));
    let value = |key: &str| file.iter().rev().find(|(name, _)| *name == key).map(|(_, value)| value.as_str());
    let kind = value("upscaler").unwrap_or("off");
    let configured = if kind == "off" {
        "game taa".to_owned()
    } else if let Some(mode) = value("upscaler_mode") {
        format!("{kind} {mode}")
    } else {
        kind.to_owned()
    };
    let mut line = format!(
        "launcher plan: resolution={:?} upscaler={requested:?} texture_detail={:?} frame_rate={:?}",
        s.get("resolution"), s.get("texture_detail"), s.get("frame_rate")
    );
    if configured != requested && !(requested == "off" && configured == "game taa") {
        let _ = write!(line, " runs={configured:?} (configured; see runtime log)");
    }
    line
}

/// The menu's exposure steps; the slider's value goes to the nearest (the first of two as near).
fn exposure(value: &str) -> String {
    const STEPS: [f64; 13] = [-2.0, -1.5, -1.0, -0.75, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0];
    let v: f64 = value.trim().parse().unwrap_or(0.0);
    let mut near = STEPS[0];
    for s in STEPS {
        if (s - v).abs() < (near - v).abs() {
            near = s;
        }
    }
    if near == 0.0 {
        return "default".into();
    }
    // `+0.0#;-0.0#`: one decimal at least, two at most, the sign always.
    let two = format!("{:.2}", near.abs());
    let shown = if two.ends_with('0') { format!("{:.1}", near.abs()) } else { two };
    format!("{}{shown}", if near < 0.0 { '-' } else { '+' })
}

/// The launcher's keys that are the title's own world-load options, with the steps each takes.
pub const WORLD_LOAD: &[(&str, &[&str])] = &[
    ("draw_scale", crate::settings::DRAW_STEPS),
    ("crowd_density", crate::settings::DENSITY_STEPS),
    ("traffic_density", crate::settings::DENSITY_STEPS),
];

/// What `settings.ini` (`file`) and `menu_style.ini` (`menu`) of the title's data take.
pub fn menu_choices(s: &Settings, layer: Option<&Layer>) -> (Values, Values) {
    let mut file: Values = Vec::new();
    let mut menu: Values = Vec::new();
    file.push(("language", if s.get("language") == "auto" { "default".into() } else { s.get("language").into() }));
    file.push(("resolution", s.get("resolution").into()));
    file.push(("frame_rate", s.get("frame_rate").into()));
    // A DLSS choice with no DLSS here (neither NVIDIA's DLL nor HelixSR's, or another card now): the
    // same mode by FSR.
    let mut up = s.get("upscaler").to_owned();
    if let Some(mode) = mode_of(&up, "dlss ")
        && !dlss_runs(layer)
    {
        up = format!("fsr {mode}");
    }
    // The same for XeSS without its runtime here.
    if let Some(mode) = mode_of(&up, "xess ")
        && !has_xess_sr(layer)
    {
        up = format!("fsr {mode}");
    }
    if let Some(mode) = mode_of(&up, "dlss ") {
        file.push(("upscaler", "dlss".into()));
        file.push(("upscaler_mode", mode.into()));
        file.push(("upscaler_sharpening", s.get("sharpening").into()));
        frame_generation(&mut file, s.get("frame_generation"));
    } else if let Some(mode) = mode_of(&up, "xess ") {
        file.push(("upscaler", "xess".into()));
        file.push(("upscaler_mode", mode.into()));
        file.push(("upscaler_sharpening", s.get("sharpening").into()));
        frame_generation(&mut file, s.get("frame_generation"));
    } else if let Some(mode) = mode_of(&up, "fsr ")
        && has_fsr(layer)
    {
        file.push(("upscaler", "fsr".into()));
        file.push(("upscaler_mode", mode.into()));
        file.push(("upscaler_sharpening", s.get("sharpening").into()));
        frame_generation(&mut file, s.get("frame_generation"));
    } else {
        file.push(("upscaler", "off".into()));
        file.push(("frame_generation", "off".into()));
    }
    file.push(("exposure", exposure(s.get("exposure"))));
    if matches!(s.get("world_lod"), "0.5" | "default") {
        file.push(("lod_scale", s.get("world_lod").into()));
    }
    file.push(("texture_detail", s.get("texture_detail").into()));
    // The default as no choice, so that nothing of the launcher's fixes the F10 row.
    file.push(("texture_memory", match s.get("texture_memory") { "off" => "default", v => v }.into()));
    // The world's load, only where a choice was made (`keep`: the title's own, F10's).
    for &(key, _) in WORLD_LOAD {
        if s.get(key) != "keep" {
            file.push((key, s.get(key).into()));
        }
    }
    // The title's own options the console set (the launcher's record of them).
    for (key, value) in crate::profiles::decode(s.get("title_options")) {
        if let Some(&known) = crate::profiles::title_keys().iter().find(|k| **k == key) {
            file.push((known, value));
        }
    }
    file.push(("first_person", s.get("first_person").into()));
    // F10's own switch for Darner's scheme.
    file.push(("darner_mouse", if s.get("keyboard") == "darner" { "on" } else { "off" }.into()));
    // The default as no choice, so that nothing of the launcher's fixes the F10 row.
    file.push(("shader_notice", match s.get("shader_notice") { v @ ("off" | "always") => v, _ => "default" }.into()));
    // The same for the light, which the console's profile may have chosen.
    file.push(("lighting", if s.on("simple_light") { "simple" } else { "default" }.into()));
    file.push(("borderless", if s.get("window_mode") == "windowed" { "off" } else { "on" }.into()));
    menu.push(("prompts", s.get("prompts").into()));
    menu.push(("controls", s.get("input").into()));
    // On is the layer's own way: with a DualSense connected ("1" forces them on other pads too).
    menu.push(("ds_triggers", if s.on("ds_triggers") { "auto" } else { "0" }.into()));
    let meter = match s.get("perf_panel") {
        "compact" => "compact",
        "on" => "1",
        _ => "0",
    };
    menu.push(("perf_overlay", meter.into()));
    menu.push(("fg_present_queue", if s.on("fg_queue") { "1" } else { "0" }.into()));
    (file, menu)
}

/// The built-in keyboard's `controls.ini`, where the layer saves it when no other place is asked
/// for: beside `bin` in a release folder, beside `larp.exe` in a build tree.
pub fn controls_ini(layer: &Layer) -> std::path::PathBuf {
    let bin = &layer.bin;
    match bin.parent() {
        Some(root) if bin.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) => root.join("controls.ini"),
        _ => bin.join("controls.ini"),
    }
}

/// The options of `controls.ini` that are not keys: kept when a profile replaces every key.
const CONTROL_OPTIONS: &[&str] = &[
    "profile",
    "enabled",
    "sensitivity",
    "invert_y",
    "wheel_invert",
    "vehicle_auto_center",
    "keyboard_driving",
    "walk_scale",
    "ads_sensitivity",
    "lmb_melee",
    "stick_drag_range",
    "flight_mouse",
];

/// The keyboard's scheme chosen (`keyboard`), as the built-in keyboard takes it: its profile in
/// `controls.ini` ([`controls_ini`]). Classic or Modern PC where the file has another: every key
/// line taken out (the layer puts the profile's in), the options kept, the file before kept as
/// `controls.before-<profile>.ini` when it had keys. Custom: the profile's line alone. Darner's
/// scheme leaves the file as it is. Whether the file was written.
pub fn apply_keyboard(s: &Settings, layer: &Layer) -> std::io::Result<bool> {
    let profile = match s.get("keyboard") {
        p @ ("classic" | "modern" | "custom") => p,
        _ => return Ok(false),
    };
    let path = controls_ini(layer);
    let (text, encoding) = read_ini(&path)?;
    let values = ini_values(&path);
    if values.get("profile").map(String::as_str) == Some(profile) {
        return Ok(false);
    }
    let is_key = |line: &str| {
        let l = line.trim().trim_start_matches('\u{FEFF}');
        if l.is_empty() || l.starts_with(';') || l.starts_with('#') || l.starts_with('[') {
            return false;
        }
        l.split_once('=').is_some_and(|(k, _)| !CONTROL_OPTIONS.contains(&k.trim().to_ascii_lowercase().as_str()))
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    // The player's own keys: under Custom, or in a file that names no profile.
    let own = matches!(values.get("profile").map(String::as_str), Some("custom") | None);
    let kept = path.with_file_name("controls.custom.ini");
    let mut options = Values::new();
    if profile != "custom" && lines.iter().any(|l| is_key(l)) {
        // No copy, no change: the keys would be gone.
        std::fs::copy(&path, if own { kept } else { path.with_file_name(format!("controls.before-{profile}.ini")) })?;
        lines.retain(|l| !is_key(l));
    } else if profile == "custom" && !own && let Ok((text, _)) = read_ini(&kept) && text.lines().any(is_key) {
        // Back to Custom: the keys it had, with the options as they are now.
        lines = text.lines().map(str::to_owned).collect();
        options = CONTROL_OPTIONS.iter().filter(|k| **k != "profile").filter_map(|k| Some((*k, values.get(*k)?.clone()))).collect();
    }
    options.push(("profile", profile.to_owned()));
    let mut out = lines.join("\r\n");
    if !out.is_empty() {
        out.push_str("\r\n");
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::paths::write_whole(&path, encode_ini(&out, encoding))?;
    set_ini_values(&path, &options)?;
    Ok(true)
}

/// Another folder's `controls.ini`, `from`, for a layer that has no keys of the player's yet.
pub fn import_keys(from: &Path, layer: &Layer) {
    let to = controls_ini(layer);
    let has_keys = |p: &Path| ini_values(p).keys().any(|k| !CONTROL_OPTIONS.contains(&k.as_str()));
    if from.is_file() && !has_keys(&to) {
        let _ = std::fs::copy(from, to);
    }
}

/// How an ini file's text is stored, to be written back the same way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum IniEncoding {
    Utf8,
    /// UTF-16 by its byte-order mark, little or big end first.
    Utf16Le,
    Utf16Be,
    /// Neither: a Windows code page's letters (Notepad's "ANSI"). Each byte is kept as the char
    /// of the same number and written back as that byte, so nothing changes but the lines edited.
    CodePage,
}

/// An ini file's text as the game reads it (`decode_controls` in larp's built-in keyboard:
/// UTF-16 by its mark, else UTF-8; keys and values are ASCII), and how to write it back. A file
/// that is not there is empty; one that cannot be read is an error, never taken as empty: that
/// rewrote it with the launcher's lines alone, and a controls.ini lost every key.
fn read_ini(path: &Path) -> std::io::Result<(String, IniEncoding)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((String::new(), IniEncoding::Utf8)),
        Err(e) => return Err(e),
    };
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| -> String {
        char::decode_utf16(rest.as_chunks::<2>().0.iter().map(|&c| word(c))).map(|c| c.unwrap_or('\u{FFFD}')).collect()
    };
    Ok(match bytes.as_slice() {
        [0xFF, 0xFE, rest @ ..] => (utf16(rest, u16::from_le_bytes), IniEncoding::Utf16Le),
        [0xFE, 0xFF, rest @ ..] => (utf16(rest, u16::from_be_bytes), IniEncoding::Utf16Be),
        _ => match String::from_utf8(bytes) {
            Ok(text) => (text, IniEncoding::Utf8),
            Err(e) => (e.into_bytes().iter().map(|&b| char::from(b)).collect(), IniEncoding::CodePage),
        },
    })
}

/// The text of a file of the launcher's, however an editor saved it; empty where there is none.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    let (text, encoding) = read_ini(path)?;
    if encoding != IniEncoding::CodePage {
        return Ok(text);
    }
    // One character to a byte, as `read_ini` gives it: the bytes, in Windows' own code page.
    let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
    let len = i32::try_from(bytes.len()).unwrap_or(0);
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: both buffers with their lengths; a character takes no more units than bytes.
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), len) };
    Ok(if n > 0 { String::from_utf16_lossy(&wide[..n as usize]) } else { text })
}

/// `text` stored as `encoding` (UTF-16 with its mark).
fn encode_ini(text: &str, encoding: IniEncoding) -> Vec<u8> {
    match encoding {
        IniEncoding::Utf8 => text.as_bytes().to_vec(),
        IniEncoding::Utf16Le => [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        IniEncoding::Utf16Be => [0xFE, 0xFF].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect(),
        IniEncoding::CodePage => text.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect(),
    }
}

/// The values of an ini file by key (lower case; the last line of a key wins; comments,
/// sections and a byte-order mark skipped); none without the file.
fn ini_values(path: &Path) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok((text, _)) = read_ini(path) else { return out };
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with(';') || l.starts_with('#') || l.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            out.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    out
}

/// The limits of the textures' memory the launcher offers beside off and auto, as F10 has them.
pub const TEXTURE_MEMORY: [&str; 6] = ["400 MB", "600 MB", "800 MB", "1000 MB", "1200 MB", "1500 MB"];

/// The mouse sensitivities the launcher offers.
pub const MOUSE_SENS: [&str; 6] = ["0.5", "0.75", "1.0", "1.25", "1.5", "2.0"];

/// What the game's files hold of the launcher's choices, by the keys of `game_seen`: `f.` for
/// `settings.ini`, `m.` for `menu_style.ini`, `c.` for the keyboard's file.
type Held = std::collections::BTreeMap<String, String>;

/// The keys of the game's files that the launcher has a choice for; the ones on a line are one
/// choice between them.
const HELD: &[&[&str]] = &[
    &["f.language"],
    &["f.resolution"],
    &["f.frame_rate"],
    &["f.lod_scale"],
    &["f.upscaler", "f.upscaler_mode"],
    &["f.upscaler_sharpening"],
    &["f.frame_generation", "f.frame_generator"],
    &["f.exposure"],
    &["f.texture_detail"],
    &["f.texture_memory"],
    &["f.first_person"],
    &["f.darner_mouse", "c.profile"],
    // Two names for one option: the game takes either.
    &["c.sensitivity", "c.mouse_sensitivity"],
    &["c.invert_y"],
    &["f.borderless"],
    &["m.prompts"],
    &["m.controls"],
    &["m.ds_triggers"],
    &["m.perf_overlay"],
    &["m.fg_present_queue"],
    // When F10's built-in defaults were restored (see `sync_from_game`); never written here.
    &["m.restored"],
    &["f.shader_notice"],
    &["f.lighting"],
];

/// The game's files as they are now.
fn held(layer: &Layer, id: &str) -> Held {
    let data = layer.home.join("data").join(id);
    let mut all = Held::new();
    for (place, values) in
        [("f", ini_values(&data.join("settings.ini"))), ("m", ini_values(&data.join("menu_style.ini"))), ("c", ini_values(&controls_ini(layer)))]
    {
        for (k, v) in values {
            let key = format!("{place}.{k}");
            if !v.is_empty() && HELD.iter().any(|keys| keys.contains(&key.as_str())) {
                all.insert(key, v.replace(';', ","));
            }
        }
    }
    all
}

/// What these choices are in the game's files, by the same keys.
fn wanted(s: &Settings, layer: &Layer) -> Held {
    let (file, menu) = menu_choices(s, Some(layer));
    let mut all: Held = file.into_iter().map(|(k, v)| (format!("f.{k}"), v)).collect();
    all.extend(menu.into_iter().map(|(k, v)| (format!("m.{k}"), v)));
    all.insert("c.sensitivity".into(), s.get("mouse_sens").to_owned());
    all.insert("c.invert_y".into(), if s.on("invert_y") { "1" } else { "0" }.into());
    all
}

/// Notes in `s` what the game's files hold now (`game_seen`: the title's id, then `key=value`s),
/// and, with a `w:` before the key, what the launcher's choices were for them (`want`): where a
/// file holds what no choice here stands for, only a choice changed since is written over it.
fn note_seen(s: &mut Settings, layer: &Layer, id: &str, want: &Held) {
    let mut seen = id.to_owned();
    for (k, v) in held(layer, id) {
        seen.push_str(&format!(";{k}={v}"));
    }
    for (k, v) in want {
        seen.push_str(&format!(";w:{k}={}", v.replace(';', ",")));
    }
    s.set("game_seen", seen);
}

/// What PLAY writes into `settings.ini` and `menu_style.ini`: [`menu_choices`], less the choices
/// not touched here since the files were last looked at. Such a one is in the file already, or
/// the file has a value of F10's that the launcher has no choice for, and that stays.
pub fn to_write(s: &Settings, layer: &Layer, id: &str) -> (Values, Values) {
    let (mut file, mut menu) = menu_choices(s, Some(layer));
    let (now, was, want) = (held(layer, id), last_wanted(s, id), wanted(s, layer));
    let due = |key: String| {
        let Some(keys) = HELD.iter().find(|keys| keys.contains(&key.as_str())) else { return true };
        keys.iter().any(|k| want.get(*k) != was.get(*k) || (want.contains_key(*k) && !k.starts_with("c.") && !now.contains_key(*k)))
    };
    file.retain(|(k, _)| due(format!("f.{k}")));
    menu.retain(|(k, _)| due(format!("m.{k}")));
    (file, menu)
}

/// The mouse's options in the keyboard's file: there they go before the launcher's variables, so
/// a choice changed here since the file was last looked at is put there as well.
fn mouse_to_write(s: &Settings, layer: &Layer, id: &str) -> Values {
    let (now, was) = (held(layer, id), last_wanted(s, id));
    let mut values = Values::new();
    for (key, name, noted) in
        [("c.sensitivity", "sensitivity", "c.sensitivity"), ("c.mouse_sensitivity", "mouse_sensitivity", "c.sensitivity"), ("c.invert_y", "invert_y", "c.invert_y")]
    {
        let want = wanted(s, layer).remove(noted);
        if now.contains_key(key) && was.contains_key(noted) && was.get(noted) != want.as_ref() {
            values.push((name, want.unwrap_or_default()));
        }
    }
    values
}

/// Writes PLAY's choices into the files of the title `id`, and notes them in `s`.
fn write_choices(s: &mut Settings, layer: &Layer, id: &str) -> std::io::Result<()> {
    let (mut file, mut menu) = to_write(s, layer, id);
    let mouse = mouse_to_write(s, layer, id);
    let data = layer.home.join("data").join(id);
    // F10's own streaming budget, which goes before `auto` and the game's: too low, it is put back.
    if matches!(s.get("stream_budget"), "auto" | "default")
        && let Some(old) = ini_values(&data.join("menu_style.ini")).remove("stream_budget").filter(|v| budget_too_low(v))
    {
        menu.push(("stream_budget", String::new()));
        s.set("budget_raised", old.trim());
    }
    // The automatic texture limit in the game's file from when that was the default: put back too.
    if !s.get("texture_auto").is_empty()
        && s.get("texture_memory") == "off"
        && ini_values(&data.join("settings.ini")).get("texture_memory").is_some_and(|v| v.eq_ignore_ascii_case("auto"))
    {
        file.retain(|(k, _)| *k != "texture_memory");
        file.push(("texture_memory", "default".into()));
    }
    set_ini_values(&data.join("settings.ini"), &file)?;
    set_ini_values(&data.join("menu_style.ini"), &menu)?;
    if !mouse.is_empty() {
        set_ini_values(&controls_ini(layer), &mouse)?;
    }
    let want = wanted(s, layer);
    note_seen(s, layer, id, &want);
    Ok(())
}

/// What [`note_seen`] kept for this title; none where nothing was (an earlier launcher).
fn last_seen(s: &Settings, id: &str) -> Option<Held> {
    let mut parts = s.get("game_seen").split(';');
    (parts.next()? == id)
        .then(|| parts.filter_map(|p| p.split_once('=')).filter(|(k, _)| !k.starts_with("w:")).map(|(k, v)| (k.to_owned(), v.to_owned())).collect())
}

/// The launcher's choices as [`note_seen`] kept them for this title.
fn last_wanted(s: &Settings, id: &str) -> Held {
    let mut parts = s.get("game_seen").split(';');
    if parts.next() != Some(id) {
        return Held::new();
    }
    parts.filter_map(|p| p.strip_prefix("w:")?.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

/// Everything the game's files hold is taken into `s`, changed since the last look or not: after
/// an import, which is the player's choice whatever the launcher had.
pub fn take_from_game(s: &mut Settings, layer: Option<&Layer>) {
    if let Some(id) = crate::paths::title_id(s.get("game_dir")) {
        // (The built-in defaults restored before the import are not news.)
        let restored = layer.and_then(|l| held(l, &id).remove("m.restored"));
        s.set("game_seen", restored.map_or(id.clone(), |at| format!("{id};m.restored={at}")));
    }
    sync_from_game(s, layer);
}

/// Every choice back to what a new install has here ([`fresh`]; but what [`crate::settings::RESET_KEEPS`] names), and with
/// them everything F10 changed: the game's `settings.ini` and `menu_style.ini` are set aside, so
/// that PLAY and the game write them anew. The keys in `controls.ini` stay, and the scheme they
/// are of; the mouse's two options there are the launcher's and go back. How many files were set
/// aside; or, with every file and choice left as it was, which one could not be and why.
/// The game must not be running: it would write its files again.
pub fn reset(s: &mut Settings, layer: Option<&Layer>) -> Result<usize, String> {
    let dir = s.get("game_dir").to_owned();
    let Some(layer) = layer else {
        s.reset(&dir, &fresh(None));
        return Ok(0);
    };
    // The language is kept, also one chosen in F10 since.
    sync_from_game(s, Some(layer));
    let data = layer.home.join("data");
    let id = crate::paths::title_id(&dir);
    // With no game folder to tell the title by, every title's.
    let titles: Vec<String> = match &id {
        Some(id) => vec![id.clone()],
        None => std::fs::read_dir(&data)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.len() == 8 && n.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect(),
    };
    let files: Vec<std::path::PathBuf> =
        titles.iter().flat_map(|t| ["settings.ini", "menu_style.ini"].map(|f| data.join(t).join(f))).collect();
    let keys = controls_ini(layer);
    let had = ini_values(&keys);
    let mouse: Values = [("sensitivity", "1.0"), ("mouse_sensitivity", "1.0"), ("invert_y", "0")]
        .into_iter()
        .filter(|(k, v)| had.get(*k).is_some_and(|now| now != v))
        .map(|(k, v)| (k, v.to_owned()))
        .collect();
    let before = std::fs::read(&keys);
    let mouse_failed = |e: std::io::Error| format!("{}: {e}", keys.display());
    if !mouse.is_empty() {
        set_ini_values(&keys, &mouse).map_err(mouse_failed)?;
    }
    let aside = larp_core::aside::set_aside(&files).inspect_err(|_| {
        if !mouse.is_empty() && let Ok(before) = &before {
            let _ = crate::paths::write_whole(&keys, before);
        }
    })?;
    s.reset(&dir, &fresh(Some(layer)));
    s.set("keyboard", keys_scheme(layer));
    match &id {
        Some(id) => {
            let want = wanted(s, layer);
            note_seen(s, layer, id, &want);
        }
        None => s.set("game_seen", ""),
    }
    Ok(aside.len())
}

/// The built-in keyboard's scheme by its file: its profile, else Classic PC (the layer's default)
/// unless the file binds keys.
fn keys_scheme(layer: &Layer) -> String {
    let controls = ini_values(&controls_ini(layer));
    match controls.get("profile").map(String::as_str) {
        Some(p @ ("classic" | "modern" | "custom")) => p.to_owned(),
        _ if controls.keys().all(|k| CONTROL_OPTIONS.contains(&k.as_str())) => "classic".to_owned(),
        _ => "custom".to_owned(),
    }
}

/// The launcher's choices that F10 has too, beside the ones of [`HELD`]'s files: its built-in
/// defaults put back these as well, which it cannot itself, as PLAY gives them by the command
/// line and by variables.
const F10_HAS: &[&str] = &[
    "console", "title_options", "window_mode", "resolution", "frame_rate", "exposure", "upscaler", "sharpening", "frame_generation", "fg_queue",
    "texture_detail", "texture_memory", "stream_budget", "world_lod", "draw_scale", "crowd_density", "traffic_density", "simple_light",
    "input", "mouse_sens", "invert_y", "prompts", "ds_triggers", "first_person", "perf_panel", "shader_notice",
];

/// The launcher's defaults for the options of the game's `settings.ini`, for F10's own resets
/// (`LARP_SETTING_DEFAULTS`): as PLAY writes a new install's ([`fresh`]). Those the game's own
/// default stands for are left out.
fn setting_defaults(layer: &Layer) -> String {
    let (file, _) = menu_choices(&fresh(Some(layer)), Some(layer));
    let own: Vec<(&str, &str)> = file.iter().filter(|(k, v)| *k != "language" && v != "default").map(|(k, v)| (*k, v.as_str())).collect();
    crate::profiles::encode(&own)
}

/// What the game's own files hold of the launcher's choices ([`menu_choices`] in reverse): a
/// change made in the F10 menu, which writes them while the game runs, is taken into `s`, so
/// that the launcher shows it and PLAY does not write it back over. A value the launcher has no
/// choice for (a sharpening of 0.3, a resolution it does not list) leaves the launcher's
/// own, and PLAY leaves it in the file ([`to_write`]). `default` in the world's load is `keep`, so
/// that a profile's value does not come back; in the options PS5 Pro holds it is no choice of the
/// player's, and they stay held. Intel XeSS frame generation, which the game's files do not hold,
/// stays while they say the game's own is off. The keys changed, in order.
///
/// Only what changed in the files since the launcher last wrote or read them (`game_seen`) is
/// taken: the rest is what the launcher wrote for an earlier run, and a choice made here after
/// it, or one that run could not use (FSR's files missing), is newer. With nothing noted yet,
/// all of it is taken.
///
/// F10's "Restore built-in defaults" (`restored` in `menu_style.ini`, new since the last look)
/// puts the launcher's choices for the game back too ([`F10_HAS`]); what the files hold besides
/// those defaults was changed after it, and is taken.
pub fn sync_from_game(s: &mut Settings, layer: Option<&Layer>) -> Vec<&'static str> {
    let Some(layer) = layer else { return Vec::new() };
    let Some(id) = crate::paths::title_id(s.get("game_dir")) else { return Vec::new() };
    let data = layer.home.join("data").join(&id);
    let mut file = ini_values(&data.join("settings.ini"));
    let mut menu = ini_values(&data.join("menu_style.ini"));
    let (now, seen, was) = (held(layer, &id), last_seen(s, &id), last_wanted(s, &id));
    let same = |keys: &[&str]| seen.as_ref().is_some_and(|seen| keys.iter().all(|k| now.get(*k) == seen.get(*k)));
    for keys in HELD.iter().filter(|keys| same(keys)) {
        for k in *keys {
            match k.split_once('.') {
                Some(("f", k)) => file.remove(k),
                Some(("m", k)) => menu.remove(k),
                _ => None,
            };
        }
    }
    fn get<'a>(m: &'a std::collections::HashMap<String, String>, k: &str) -> Option<&'a str> {
        m.get(k).map(String::as_str).filter(|v| !v.is_empty())
    }
    let mut changed = Vec::new();
    let mut put = |s: &mut Settings, key: &'static str, value: String| {
        if s.get(key) != value {
            s.set(key, value);
            changed.push(key);
        }
    };
    if let Some(at) = now.get("m.restored") && seen.as_ref().is_some_and(|m| m.get("m.restored") != Some(at)) {
        let fresh = fresh(Some(layer));
        for &key in F10_HAS {
            put(s, key, fresh.get(key).to_owned());
        }
        put(s, "keyboard", keys_scheme(layer));
        let want = wanted(s, layer);
        file.retain(|k, v| k == "language" || v != "default" && want.get(&format!("f.{k}")) != Some(&*v));
    }
    if let Some(v) = get(&file, "language") {
        put(s, "language", if v == "default" { "auto".to_owned() } else { v.to_owned() });
    }
    if let Some(v) = get(&file, "resolution").filter(|v| takes_size(v)) {
        put(s, "resolution", v.to_owned());
    }
    if let Some(v) = get(&file, "frame_rate").filter(|v| matches!(*v, "30" | "40" | "60")) {
        put(s, "frame_rate", v.to_owned());
    }
    if s.get("world_lod") != "keep" && let Some(v) = get(&file, "lod_scale") {
        put(s, "world_lod", if matches!(v, "0.5" | "default") { v } else { "keep" }.to_owned());
    }
    match (get(&file, "upscaler"), get(&file, "upscaler_mode")) {
        (Some(up @ ("fsr" | "dlss" | "xess")), Some(mode)) if mode_of(&format!("x {mode}"), "x ").is_some() => {
            put(s, "upscaler", format!("{up} {mode}"));
        }
        (Some("off"), _) => put(s, "upscaler", "game taa".to_owned()),
        _ => {}
    }
    if let Some(v) = get(&file, "upscaler_sharpening").filter(|v| matches!(*v, "default" | "off" | "0.2" | "0.4" | "0.6" | "0.8" | "1")) {
        put(s, "sharpening", v.to_owned());
    }
    match (get(&file, "frame_generation"), get(&file, "frame_generator")) {
        (Some("off"), _) if !s.get("frame_generation").starts_with("xess") => put(s, "frame_generation", "off".to_owned()),
        // (FSR's 3x and 4x too, which it makes 2x of: the list then says so.)
        (Some(n @ ("2x" | "3x" | "4x")), Some(g @ ("fsr" | "dlss" | "mvfg"))) => {
            put(s, "frame_generation", format!("{g} {n}"));
        }
        _ => {}
    }
    if let Some(v) = get(&file, "exposure") {
        let ev = if v == "default" { Some(0.0) } else { v.parse::<f64>().ok().filter(|e| e.is_finite() && e.abs() <= 2.0) };
        if let Some(ev) = ev {
            // As the launcher's slider keeps it: tenths, `0` for none.
            let now = s.get("exposure").parse::<f64>().unwrap_or(0.0);
            if exposure(&ev.to_string()) != exposure(&now.to_string()) {
                put(s, "exposure", if ev == 0.0 { "0".to_owned() } else { format!("{ev:.2}") });
            }
        }
    }
    for &(key, steps) in WORLD_LOAD {
        if s.get(key) != "keep" && let Some(v) = get(&file, key).filter(|v| *v == "default" || steps.contains(v)) {
            put(s, key, if v == "default" { "keep" } else { v }.to_owned());
        }
    }
    // A title option the console set that the file now holds differently is the player's: dropped
    // from the record, so that PLAY does not write it back and a change of console does not take it.
    // Not so `default` in one held on every card (F10's built-in defaults, or a file the game wrote
    // before it knew of them): the title's own value there is the preset's unfinished shadows.
    let held = |k: &str| crate::profiles::PS5_PRO_HELD.iter().any(|(n, _)| *n == k);
    let recorded = crate::profiles::decode(s.get("title_options"));
    if !recorded.is_empty() {
        let kept: Vec<(&str, &str)> = recorded
            .iter()
            .filter(|(k, v)| get(&file, k).is_none_or(|now| now == v || (now == "default" && held(k))))
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let text = crate::profiles::encode(&kept);
        put(s, "title_options", text);
    }
    match get(&file, "texture_memory") {
        Some("default" | "off") => put(s, "texture_memory", "off".to_owned()),
        // (Not one from before it was off by default: see `write_choices`.)
        Some("auto") if s.get("texture_auto").is_empty() => put(s, "texture_memory", "auto".to_owned()),
        Some(v) if TEXTURE_MEMORY.contains(&v) => put(s, "texture_memory", v.to_owned()),
        _ => {}
    }
    if let Some(v) = get(&file, "texture_detail") {
        match v {
            "default" | "full" => put(s, "texture_detail", "full".to_owned()),
            "1 level down" | "2 levels down" => put(s, "texture_detail", v.to_owned()),
            _ => {}
        }
    }
    if let Some(v) = get(&file, "first_person").filter(|v| matches!(*v, "on" | "off")) {
        put(s, "first_person", v.to_owned());
    }
    // The keyboard's scheme: Darner's where its switch is on, else the built-in keyboard's
    // profile in its file (F10 > Controls > Keys changes it).
    match get(&file, "darner_mouse") {
        Some("on") => put(s, "keyboard", "darner".to_owned()),
        Some("off") => {
            put(s, "keyboard", keys_scheme(layer));
        }
        _ => {}
    }
    // The mouse's, which the keyboard's file has once F10 set them.
    if !same(&["c.sensitivity", "c.mouse_sensitivity"])
        && let Some(v) = now.get("c.sensitivity").or_else(|| now.get("c.mouse_sensitivity")).and_then(|v| v.parse::<f64>().ok())
        && let Some(choice) = MOUSE_SENS.iter().find(|c| c.parse::<f64>().is_ok_and(|c| (c - v).abs() < 0.001))
    {
        put(s, "mouse_sens", (*choice).to_owned());
    }
    if !same(&["c.invert_y"]) && let Some(v) = now.get("c.invert_y") {
        let on = v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on");
        put(s, "invert_y", if on { "on" } else { "off" }.to_owned());
    }
    match get(&file, "borderless") {
        Some("off") => put(s, "window_mode", "windowed".to_owned()),
        Some("on") if s.get("window_mode") == "windowed" => put(s, "window_mode", "borderless".to_owned()),
        _ => {}
    }
    // F10 keeps the default of these as no line at all.
    for (key, choice, default) in [("m.prompts", "prompts", "auto"), ("m.controls", "input", "auto"), ("m.perf_overlay", "perf_panel", "off"), ("m.fg_present_queue", "fg_queue", "off")] {
        if seen.as_ref().is_some_and(|m| m.contains_key(key)) && !now.contains_key(key) {
            put(s, choice, default.to_owned());
        }
    }
    if let Some(v) = get(&menu, "prompts").filter(|v| matches!(*v, "xbox" | "auto" | "playstation" | "keys")) {
        put(s, "prompts", v.to_owned());
    }
    if let Some(v) = get(&menu, "controls").filter(|v| matches!(*v, "auto" | "mnk" | "pad")) {
        put(s, "input", v.to_owned());
    }
    match get(&menu, "ds_triggers") {
        Some("1" | "auto") => put(s, "ds_triggers", "on".to_owned()),
        // An earlier launcher wrote "0" for everyone, and the game did not take it for off.
        Some("0") if seen.is_some() => put(s, "ds_triggers", "off".to_owned()),
        // F10 keeps Automatic as no line at all.
        None if seen.as_ref().is_some_and(|m| m.contains_key("m.ds_triggers")) && !now.contains_key("m.ds_triggers") => {
            put(s, "ds_triggers", "on".to_owned());
        }
        _ => {}
    }
    match get(&file, "shader_notice") {
        Some("default" | "needed" | "1") => put(s, "shader_notice", "needed".to_owned()),
        Some("off" | "0") => put(s, "shader_notice", "off".to_owned()),
        Some("always" | "2") => put(s, "shader_notice", "always".to_owned()),
        _ => {}
    }
    match get(&file, "lighting") {
        Some("default" | "normal" | "0") => put(s, "simple_light", "off".to_owned()),
        Some("simple" | "1") => put(s, "simple_light", "on".to_owned()),
        _ => {}
    }
    if let Some(v) = get(&menu, "fg_present_queue") {
        put(s, "fg_queue", if v == "1" { "on" } else { "off" }.to_owned());
    }
    match get(&menu, "perf_overlay") {
        Some("0") => put(s, "perf_panel", "off".to_owned()),
        Some("compact" | "mini") => put(s, "perf_panel", "compact".to_owned()),
        Some("1") => put(s, "perf_panel", "on".to_owned()),
        _ => {}
    }
    // A choice made here and not written yet stays due.
    let mut want = wanted(s, layer);
    for k in HELD.iter().filter(|keys| same(keys)).flat_map(|keys| keys.iter()) {
        match was.get(*k) {
            Some(v) => want.insert((*k).to_owned(), v.clone()),
            None => want.remove(*k),
        };
    }
    note_seen(s, layer, &id, &want);
    changed
}

/// The console's title options in the title's `settings.ini` now, where the file exists (PLAY
/// writes them otherwise): `set` as written, and `default` over the keys of `gone` the file holds
/// (the options an earlier console set that the new one does not name). Every other line stays.
pub fn write_title_options(s: &Settings, layer: &Layer, gone: &[String]) -> std::io::Result<bool> {
    let Some(id) = crate::paths::title_id(s.get("game_dir")) else { return Ok(false) };
    let path = layer.home.join("data").join(id).join("settings.ini");
    if !path.is_file() {
        return Ok(false);
    }
    let held = ini_values(&path);
    let mut values: Values = Vec::new();
    for key in gone {
        if let Some(&known) = crate::profiles::title_keys().iter().find(|k| **k == key.as_str())
            && held.contains_key(known)
        {
            values.push((known, "default".to_owned()));
        }
    }
    for (key, value) in crate::profiles::decode(s.get("title_options")) {
        if let Some(&known) = crate::profiles::title_keys().iter().find(|k| **k == key) {
            values.push((known, value));
        }
    }
    set_ini_values(&path, &values)?;
    Ok(true)
}

/// `values` set in the ini file at `path`, every other line kept: the last line of a key
/// replaced (case ignored), a key with none appended. Written back as it was stored (see
/// [`read_ini`]); a new file in UTF-8 with no byte-order mark.
pub fn set_ini_values(path: &Path, values: &Values) -> std::io::Result<()> {
    let (text, encoding) = read_ini(path)?;
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for (k, v) in values {
        let line = format!("{k} = {v}");
        let at = lines.iter().rposition(|l| {
            let t = l.trim_start();
            // By `get`: a byte count can fall inside an accented letter, and a slice there panics.
            t.get(..k.len()).is_some_and(|h| h.eq_ignore_ascii_case(k)) && t[k.len()..].trim_start().starts_with('=')
        });
        match at {
            Some(i) => lines[i] = line,
            None => lines.push(line),
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    crate::paths::write_whole(path, encode_ini(&text, encoding))
}

/// The environment `larp.exe` starts with, in order (a later name replaces an earlier one, the
/// case of names ignored).
pub fn environment(s: &Settings, layer: &Layer, files_written: bool, stamp: &str) -> Vec<(String, String)> {
    let mut e: Vec<(String, String)> = Vec::new();
    let set = |e: &mut Vec<(String, String)>, k: &str, v: String| {
        e.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
        e.push((k.to_owned(), v));
    };
    let bin = &layer.bin;
    set(&mut e, "LARP_SETTING_DEFAULTS", setting_defaults(layer));
    set(&mut e, "LARP_GAME_DIR", crate::paths::tidy_dir(s.get("game_dir")));
    set(&mut e, "LARP_DATA_DIR", layer.home.join("data").display().to_string());
    set(&mut e, "LARP_CACHE_DIR", layer.home.join("cache").display().to_string());
    if let Some(r) = &layer.replace {
        set(&mut e, "LARP_SHADER_REPLACE", r.display().to_string());
    }
    // The window: borderless over its monitor (`LARP_DISPLAY_MODE`), or a window with its frame.
    if matches!(s.get("window_mode"), "borderless" | "fullscreen") {
        set(&mut e, "LARP_DISPLAY_MODE", "borderless".into());
    }
    if nvidia_dlss(Some(layer)) {
        set(&mut e, "LARP_DLSS_PATH", bin.join("dlss").display().to_string());
    } else if let Some(dll) = helixsr_dll(Some(layer)) {
        // No NVIDIA DLSS here: HelixSR's DLL is NGX's core, its network built into it; Preset K's
        // DLL when it is built and chosen.
        let k = if s.get("dlss_model") == "k" { helixsr_k_dll(Some(layer)) } else { None };
        set(&mut e, "LARP_NGX_CORE", k.unwrap_or(dll).display().to_string());
    }
    // Intel's frame generation is a swap chain of its own, asked for by variable; the game's
    // own frame generation stays off with it (`frame_generation`'s `_` arm).
    // It works from the layer's upscaler's inputs: with the game's own anti-aliasing it has none.
    if let Some(factor) = xess_factor(s.get("frame_generation"))
        && has_xess(Some(layer))
        && upscales(s, layer)
    {
        set(&mut e, "LARP_XESS_FG", factor.into());
    }
    // A choice that will not run as picked: the game's log and menu then name it too.
    let fg_choice = s.get("frame_generation");
    let fg_upscales = upscales(s, layer);
    if fg_remapped(fg_choice, crate::system::has_rtx(), has_xess(Some(layer)) && fg_upscales, fg_upscales) {
        set(&mut e, "LARP_FG_LAUNCHER_CHOICE", fg_choice.into());
    }
    if has_xess(Some(layer)) || has_xess_sr(Some(layer)) {
        set(&mut e, "LARP_XESS_PATH", bin.join("xess").display().to_string());
    }
    if has_fsr(Some(layer)) {
        // HelixSR's folder lists its FSR 4 first, so it is what runs unless a version is named.
        let folder = helix_fsr_dir(Some(layer)).filter(|_| helix_fsr_chosen(s, Some(layer)));
        set(&mut e, "LARP_FSR_PATH", folder.unwrap_or_else(|| bin.join("fsr")).display().to_string());
        if s.get("fsr_version") == "3.1" {
            set(&mut e, "LARP_FSR_VERSION", "3".into());
        }
    }
    if !files_written {
        // No title id to find the game's files by: the choices as variables.
        let (file, menu) = menu_choices(s, Some(layer));
        let names = [
            ("language", "LARP_LANGUAGE"),
            ("resolution", "LARP_RESOLUTION"),
            ("upscaler", "LARP_UPSCALER"),
            ("frame_rate", "LARP_FRAME_RATE"),
            ("output", "LARP_HDR"),
            ("upscaler_sharpening", "LARP_SHARPENING"),
            ("exposure", "LARP_EXPOSURE"),
            ("frame_generation", "LARP_FRAME_GENERATION"),
            ("frame_generator", "LARP_FRAME_GENERATOR"),
            ("texture_detail", "LARP_TEXTURE_DETAIL"),
            ("texture_memory", "LARP_TEXTURE_LIMIT"),
            ("draw_scale", "LARP_DRAW_SCALE"),
            ("crowd_density", "LARP_CROWD_DENSITY"),
            ("traffic_density", "LARP_TRAFFIC_DENSITY"),
            ("first_person", "LARP_FIRST_PERSON"),
            ("shader_notice", "LARP_SHADER_NOTICE"),
            ("display_mode", "LARP_DISPLAY_MODE"),
            ("prompts", "LARP_PROMPTS"),
            ("controls", "LARP_CONTROLS"),
            ("ds_triggers", "LARP_DS_TRIGGERS"),
            ("perf_overlay", "LARP_PERF_OVERLAY"),
            ("fg_present_queue", "LARP_FG_PRESENT_QUEUE"),
        ];
        for (k, v) in file.iter().chain(menu.iter()) {
            if *k == "upscaler_mode" {
                // The mode's own name: the layer takes it exactly
                // (quality is 2/3, not 0.667), ultra performance too.
                if !crate::profiles::MODES.contains(&v.as_str()) {
                    continue;
                }
                set(&mut e, "LARP_UPSCALER_SCALE", v.clone());
                continue;
            }
            if v != "default"
                && let Some((_, name)) = names.iter().find(|(n, _)| n == k)
            {
                set(&mut e, name, v.clone());
            }
        }
    }
    // The game reads it from its file; a variable would hold F10's own switch where it is.
    if !files_written {
        set(&mut e, "LARP_MNK", if s.get("keyboard") == "darner" { "1" } else { "0" }.into());
    }
    // The built-in keyboard's file, the one the scheme chosen was written to ([`apply_keyboard`]).
    set(&mut e, "LARP_CONTROLS_INI", controls_ini(layer).display().to_string());
    if s.get("mouse_sens") != "1.0" {
        set(&mut e, "LARP_MOUSE_SENS", s.get("mouse_sens").into());
    }
    if s.on("invert_y") {
        set(&mut e, "LARP_MOUSE_INVERT_Y", "1".into());
    }
    match s.get("audio_lock") {
        "on" => set(&mut e, "LARP_AUDIO_LOCK", "1".into()),
        "off" => set(&mut e, "LARP_AUDIO_LOCK", "0".into()),
        _ => {}
    }
    let _ = stamp;
    // The pipelines: the menu waits only for the ones play is known to ask for (the default)
    // while the layer's background workers make the rest beside the game, or for every one of them. The
    // storage workers and the background workers are the layer's own choice.
    set(&mut e, "LARP_PIPELINE_HOLD", if s.on("pipelines_at_menu") { "all" } else { "drawn" }.into());
    // Whether a draw waits for its new pipeline: the layer's own choice (nothing sent; for now
    // always), always, or so long.
    match s.get("pipeline_wait") {
        "auto" | "off" => {}
        "never" => set(&mut e, "LARP_PIPELINE_WAIT_MS", "0".into()),
        ms => set(&mut e, "LARP_PIPELINE_WAIT_MS", ms.into()),
    }
    // Both are on in the layer unless `0`: on sends nothing, off turns them off.
    if !s.on("cpu_reuse") {
        set(&mut e, "LARP_MESH_SKIP_BINDS", "0".into());
    }
    if !s.on("mesh_defer") {
        set(&mut e, "LARP_MESH_DEFER_PIPELINE", "0".into());
    }
    // (Simple lighting goes to the game's file alone, `lighting`: as a variable it would hold the
    // F10 row, also where only a profile chose it.)
    // The title's recording threads: five (the game's own) to eight. Automatic sends nothing: the
    // layer goes by the processors itself.
    // Its async compute is off in the layer unless asked for, and runs only with five.
    if let Ok(n @ 5..=8) = s.get("recording_threads").parse::<u8>() {
        set(&mut e, "LARP_SUBRENDER_WORKERS", n.to_string());
        if n == 5 && s.on("async_compute") {
            set(&mut e, "LARP_ASYNC_COMPUTE", "1".into());
        }
    }
    for (name, value) in extra_variables(s.get("extra")) {
        set(&mut e, &name, value.to_owned());
    }
    if !s.on("achievement_popup") {
        set(&mut e, "LARP_ACHIEVEMENT_POPUP", "0".into());
    }
    // The original place and size are the layer's own.
    if let place @ ("top" | "top-left" | "top-right" | "bottom-left" | "bottom-right") = s.get("achievement_place") {
        set(&mut e, "LARP_ACHIEVEMENT_PLACE", place.into());
    }
    if let size @ ("small" | "large") = s.get("achievement_size") {
        set(&mut e, "LARP_ACHIEVEMENT_SIZE", size.into());
    }
    // The game on the player's Discord profile; the layer shows nothing unless asked.
    if s.on("discord") {
        set(&mut e, "LARP_DISCORD", "1".into());
    }
    e
}

/// Whether smoother frame generation has something to do with the frame generation that `choice`
/// runs as here ([`fg_actual`]): the layer's own (DLSS, FSR, MVFG), not Intel's.
pub fn fg_queue_applies(actual: &str) -> bool {
    ["dlss ", "fsr ", "mvfg "].iter().any(|g| actual.starts_with(g))
}

/// Another program's `dxgi.dll` or `d3d12.dll` beside `larp.exe` (OptiScaler, say): with one the
/// layer keeps the pictures on the game's own queue, whatever is chosen.
pub fn other_dxgi(layer: Option<&Layer>) -> Option<&'static str> {
    let bin = layer?.exe.parent()?;
    ["dxgi.dll", "d3d12.dll"].into_iter().find(|dll| bin.join(dll).is_file())
}

/// The `LARP_NAME=value` pairs of the Environment variables field, names in capitals; of a name
/// given twice the last counts.
pub fn extra_variables(extra: &str) -> impl Iterator<Item = (String, &str)> {
    extra.split(';').filter_map(|piece| {
        let (name, value) = piece.split_once('=')?;
        let name = name.trim();
        let ok = name.len() > 5
            && name.as_bytes()[..5].eq_ignore_ascii_case(b"LARP_")
            && name[5..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        ok.then(|| (name.to_ascii_uppercase(), value.trim()))
    })
}

/// MFG Unlocker asked for (in the Environment variables field, else in the game's menu) and its
/// `winmm.dll` in none of the places the game loads it from: the folder to put it in.
pub fn mfg_missing(s: &Settings, layer: &Layer) -> Option<std::path::PathBuf> {
    let extra = |name: &str| extra_variables(s.get("extra")).filter(|(n, _)| n == name).last().map(|(_, v)| v.to_owned());
    let on = extra("LARP_MFG_UNLOCKER").or_else(|| {
        let id = crate::paths::title_id(s.get("game_dir"))?;
        ini_values(&layer.home.join("data").join(id).join("menu_style.ini")).remove("mfg_unlocker")
    });
    if on.as_deref() != Some("1") || extra("LARP_MFG_UNLOCKER_DLL").is_some_and(|p| !p.is_empty()) {
        return None;
    }
    let bin = layer.exe.parent()?;
    if larp_core::mfg::find(bin).is_some() {
        return None;
    }
    Some(bin.parent().unwrap_or(bin).join("mfg"))
}

/// The file the game keeps its achievements in; none while the game folder is not known.
pub fn achievements_file(s: &Settings, layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    Some(layer?.home.join("data").join(crate::paths::title_id(s.get("game_dir"))?).join(larp_achievements::FILE))
}

/// The game's command line after `larp.exe`.
pub fn arguments(s: &Settings) -> Vec<String> {
    let mut a = vec![
        "run".to_owned(),
        Path::new(s.get("game_dir").trim()).join(GAME_EXE).display().to_string(),
        "--execute".to_owned(),
        "--console".to_owned(),
        s.get("console").to_owned(),
    ];
    // `auto`: the layer's budget by the card's memory; a number the user picked wins.
    if matches!(s.get("stream_budget"), "auto" | "3500" | "3000" | "2500" | "2000") {
        a.push("--stream-budget".to_owned());
        a.push(s.get("stream_budget").to_owned());
    }
    // The title's own argument for a start without its intro movie. It looks at its first
    // argument alone. `LARP_SKIP_INTRO=0` among the extra variables has the last word.
    let kept = extra_variables(s.get("extra")).filter(|(n, _)| n == "LARP_SKIP_INTRO").last().is_some_and(|(_, v)| v == "0");
    if s.on("skip_intro") && !kept {
        a.extend(["--".to_owned(), SKIP_INTRO.to_owned()]);
    }
    a
}

/// What the title starts straight at its first interactive screen with.
const SKIP_INTRO: &str = "-skipToIIS";

/// `larp.exe`'s command line for the F10 menu's export (`export`, into `file`) or import (of
/// `file`) of the settings at `settings_ini`, its notes in `lang`.
pub fn share_args(settings_ini: &Path, file: &Path, export: bool, lang: &str) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = vec!["--lang".into(), lang.into(), "settings".into()];
    a.push(if export { "export" } else { "import" }.into());
    a.push("--settings".into());
    a.push(settings_ini.into());
    a.push(if export { "--out" } else { "--file" }.into());
    a.push(file.into());
    a
}

/// The F10 menu's export or import, run by `larp.exe` with the game not running (the same
/// file the menu writes, each value checked as the menu checks it): the note it ends with, or
/// why not. `Err(None)`: no game folder chosen, so no title's settings.
pub fn share(layer: &Layer, game_dir: &str, file: &Path, export: bool, lang: &str) -> Result<String, Option<String>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let id = crate::paths::title_id(game_dir).ok_or(None)?;
    let data = layer.home.join("data");
    let settings_ini = data.join(&id).join("settings.ini");
    let mut cmd = std::process::Command::new(&layer.exe);
    cmd.args(share_args(&settings_ini, file, export, lang))
        .current_dir(&layer.home)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("LARP_") {
            cmd.env_remove(&k);
        }
    }
    // The files PLAY's run uses.
    cmd.env("LARP_DATA_DIR", &data).env("LARP_CONTROLS_INI", controls_ini(layer));
    let out = crate::paths::helper_output(&mut cmd).map_err(|e| Some(format!("{}: {e}", layer.exe.display())))?;
    let last = |bytes: &[u8]| String::from_utf8_lossy(bytes).lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().to_owned();
    if out.status.success() {
        Ok(last(&out.stdout))
    } else {
        let why = last(&out.stderr);
        Err(Some(why.strip_prefix("Error: ").unwrap_or(&why).to_owned()))
    }
}

/// Writes the game's files (where the title id is known) and starts `larp.exe` with the
/// environment, its output into `logs\play.log` and `logs\play-out.log`, no console window.
/// The log of the run before is kept beside it if that run ended badly
/// (`larp_core::runlog`). The game's process: `larp.exe` is the game itself (it starts no other), so it ends when the
/// game does. What the files hold is noted in `s` (`game_seen`), for the caller to save.
pub fn start(s: &mut Settings, layer: &Layer) -> anyhow::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Not from files an update is moving.
    let _files = crate::recovery::hold(&layer.home, std::time::Duration::from_secs(20))?;
    for d in ["data", "cache", "logs"] {
        std::fs::create_dir_all(layer.home.join(d))?;
    }
    apply_keyboard(s, layer)?;
    let id = crate::paths::title_id(s.get("game_dir"));
    if let Some(id) = &id {
        write_choices(s, layer, id)?;
    }
    let env = environment(s, layer, id.is_some(), &crate::paths::stamp_now());
    let logs = layer.home.join("logs");
    // The last run's log stays if that run ended badly: its crash record names it.
    larp_core::runlog::keep_if_bad(&logs);
    let mut err = std::fs::File::create(logs.join("play.log"))?;
    // What was chosen, at the head of the log; the game writes on behind it.
    let _ = std::io::Write::write_fmt(&mut err, format_args!("{}\n", disclosure(s, layer)));
    if let Some(note) = crate::recovery::build_note(&layer.exe) {
        let _ = std::io::Write::write_fmt(&mut err, format_args!("{note}\n"));
    }
    if let Some(note) = texture_note(s) {
        let _ = std::io::Write::write_fmt(&mut err, format_args!("{note}\n"));
    }
    if let Some(note) = budget_note(s) {
        let _ = std::io::Write::write_fmt(&mut err, format_args!("{note}\n"));
    }
    let out = std::fs::File::create(logs.join("play-out.log"))?;
    let mut cmd = std::process::Command::new(&layer.exe);
    cmd.args(arguments(s)).current_dir(&layer.home).stdout(out).stderr(err).creation_flags(CREATE_NO_WINDOW);
    // The launcher's own LARP_* variables are not passed on: only what it sets.
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("LARP_") {
            cmd.env_remove(&k);
        }
    }
    for (k, v) in &env {
        cmd.env(k, v);
    }
    cmd.env(larp_core::runlog::RUN, larp_core::runlog::new_name());
    let game = cmd.spawn()?;
    crate::paths::game_started(game.id());
    Ok(game)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A whole PE32+ x86-64 DLL, as `dll_ok` takes one: headers and one section in the file.
    fn write_dll(path: &Path) {
        let mut bytes = vec![0u8; 4096];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&128u32.to_le_bytes());
        bytes[128..132].copy_from_slice(b"PE\0\0");
        let coff = 132;
        bytes[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        bytes[coff + 16..coff + 18].copy_from_slice(&240u16.to_le_bytes());
        bytes[coff + 18..coff + 20].copy_from_slice(&0x2022u16.to_le_bytes());
        let opt = coff + 20;
        bytes[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        bytes[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        let section = opt + 240;
        bytes[section + 16..section + 20].copy_from_slice(&512u32.to_le_bytes());
        bytes[section + 20..section + 24].copy_from_slice(&512u32.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn layer_in(dir: &Path, fsr: bool, dlss: bool) -> Layer {
        let bin = dir.join("bin");
        if fsr {
            std::fs::create_dir_all(bin.join("fsr")).unwrap();
            write_dll(&bin.join("fsr").join("amd_fidelityfx_loader_dx12.dll"));
            write_dll(&bin.join("fsr").join("amd_fidelityfx_upscaler_dx12.dll"));
        }
        if dlss {
            std::fs::create_dir_all(bin.join("dlss")).unwrap();
            write_dll(&bin.join("dlss").join("nvngx_dlss.dll"));
        }
        Layer { exe: bin.join("larp.exe"), bin, replace: None, home: dir.to_path_buf() }
    }

    #[test]
    fn only_the_agility_sdk_larp_asks_for_counts() {
        let exe = include_str!("../../larp/src/agility.rs");
        assert!(exe.contains(&format!("D3D12SDKVersion: u32 = {AGILITY};")), "larp.exe asks for another");
        let d = scratch("agility");
        let l = layer_in(&d, false, false);
        assert!(!has_agility(Some(&l)), "none there");
        let dir = l.bin.join("D3D12");
        std::fs::create_dir_all(&dir).unwrap();
        // Half a download, and Windows' own runtime (10.0) copied there: D3D12 refuses both.
        std::fs::write(dir.join("D3D12Core.dll"), b"x").unwrap();
        assert!(!has_agility(Some(&l)));
        let own = Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\kernel32.dll");
        std::fs::copy(own, dir.join("D3D12Core.dll")).unwrap();
        assert!(!has_agility(Some(&l)));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("larp-play-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_consoles_title_options_reach_the_file_and_leave_with_it_only() {
        use crate::profiles::{Host, Id, PS5_PRO, apply, set_console};
        let d = scratch("title-options");
        let game = d.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>").unwrap();
        let layer = layer_in(&d, true, false);
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        std::fs::create_dir_all(ini.parent().unwrap()).unwrap();
        std::fs::write(&ini, "; my notes\r\n[picture]\r\ngamma = 12\r\nmotion_blur = on\r\n\r\n; a comment\r\n[untested]\r\nwater_quality = low\r\n").unwrap();
        let mut s = Settings::default();
        s.set("game_dir", game.display().to_string());
        let host = Host { fsr: true, vram_gb: 16.0, ..Host::default() };
        let line = |k: &str| ini_values(&ini).get(k).cloned();
        // PS5 Pro on a card without ray queries: the options held for it are written, the rest of
        // the file stays.
        apply(&mut s, Id::High, &host);
        let gone = set_console(&mut s, PS5_PRO, &host);
        assert!(arguments(&s).contains(&"ps5-pro".to_owned()));
        assert!(write_title_options(&s, &layer, &gone).unwrap());
        assert_eq!(line("motion_blur").as_deref(), Some("on"));
        assert_eq!(line("rt_local_shadows").as_deref(), Some("low"));
        assert_eq!(line("bvh_quality").as_deref(), Some("high"));
        assert_eq!(line("gamma").as_deref(), Some("12"));
        let text = std::fs::read_to_string(&ini).unwrap();
        assert!(text.contains("; my notes") && text.contains("; a comment") && text.contains("[untested]"), "{text}");
        // The player changes one the profile set, in F10; the launcher takes it as theirs.
        set_ini_values(&ini, &vec![("bvh_quality", "low".into())]).unwrap();
        sync_from_game(&mut s, Some(&layer));
        assert!(!crate::profiles::decode(s.get("title_options")).iter().any(|(k, _)| k == "bvh_quality"));
        // Series S: PS5 Pro's options go back to the title's own; the player's bvh_quality and
        // the unrelated keys stay.
        let gone = set_console(&mut s, "series-s", &host);
        assert!(write_title_options(&s, &layer, &gone).unwrap());
        assert_eq!(line("rt_local_shadows").as_deref(), Some("default"));
        assert_eq!(line("water_quality").as_deref(), Some("low"));
        assert_eq!(line("bvh_quality").as_deref(), Some("low"));
        assert_eq!(line("gamma").as_deref(), Some("12"));
        assert_eq!(crate::profiles::detect(&s, &host), Some(Id::High), "the profile is another choice");
        let text = std::fs::read_to_string(&ini).unwrap();
        assert!(text.contains("; my notes") && text.contains("; a comment"), "{text}");
        // A fresh install has no file yet: nothing is written, PLAY will.
        let _ = std::fs::remove_file(&ini);
        assert!(!write_title_options(&s, &layer, &[]).unwrap());
        set_console(&mut s, PS5_PRO, &host);
        let (file, _) = menu_choices(&s, Some(&layer));
        assert!(file.contains(&("rt_local_shadows", "low".to_owned())));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn default_in_the_file_keeps_what_ps5_pro_holds_and_lets_the_worlds_load_go() {
        use crate::profiles::{Host, PS5_PRO, decode, set_console};
        let d = scratch("back-to-default");
        let game = d.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>").unwrap();
        let layer = layer_in(&d, true, false);
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        let mut s = Settings::default();
        s.set("game_dir", game.display().to_string());
        set_console(&mut s, PS5_PRO, &Host { fsr: true, vram_gb: 16.0, ..Host::default() });
        s.set("draw_scale", "60%");
        s.set("crowd_density", "50%");
        // Every option at `default`, as F10's built-in defaults leave the file, or a game that was
        // running when PS5 Pro was chosen; one the launcher keeps out of stays so.
        let mut all: Values = crate::profiles::title_keys().into_iter().map(|k| (k, "default".to_owned())).collect();
        all.extend(WORLD_LOAD.iter().map(|&(k, _)| (k, "default".to_owned())));
        set_ini_values(&ini, &all).unwrap();
        let changed = sync_from_game(&mut s, Some(&layer));
        assert!(changed.contains(&"draw_scale") && !changed.contains(&"traffic_density"));
        for (key, _) in WORLD_LOAD {
            assert_eq!(s.get(key), "keep", "{key}");
        }
        // The held ones stay and PLAY writes them again; the others are at the title's own.
        let kept: Vec<String> = decode(s.get("title_options")).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kept, ["rt_local_shadows", "local_shadow_quality"]);
        let (file, _) = menu_choices(&s, Some(&layer));
        assert!(file.contains(&("rt_local_shadows", "low".to_owned())));
        assert!(file.contains(&("local_shadow_quality", "high".to_owned())));
        assert!(!file.iter().any(|(k, _)| *k == "draw_scale" || *k == "bvh_quality"));
        // A value of the player's own is still theirs.
        set_ini_values(&ini, &vec![("rt_local_shadows", "high".into())]).unwrap();
        sync_from_game(&mut s, Some(&layer));
        assert!(!decode(s.get("title_options")).iter().any(|(k, _)| k == "rt_local_shadows"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn exposure_goes_to_the_nearest_menu_step() {
        assert_eq!(exposure("0"), "default");
        assert_eq!(exposure("0.1"), "default");
        assert_eq!(exposure("0.3"), "+0.25");
        assert_eq!(exposure("1.2"), "+1.0");
        assert_eq!(exposure("-2.0"), "-2.0");
        assert_eq!(exposure("0.6"), "+0.5");
    }

    #[test]
    fn dlss_without_its_dll_is_the_same_fsr_mode_and_no_fsr_is_off() {
        let d = scratch("dlss");
        let mut s = Settings::default();
        s.set("upscaler", "dlss quality");
        s.set("frame_generation", "mvfg 3x");
        let (file, _) = menu_choices(&s, Some(&layer_in(&d, true, false)));
        let get = |k: &str| file.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("upscaler"), Some("fsr"));
        assert_eq!(get("upscaler_mode"), Some("quality"));
        assert_eq!(get("frame_generator"), Some("mvfg"));
        assert_eq!(get("frame_generation"), Some("3x"));
        let d2 = scratch("nofsr");
        let (file, menu) = menu_choices(&s, Some(&layer_in(&d2, false, false)));
        assert!(file.contains(&("upscaler", "off".into())));
        assert!(file.contains(&("frame_generation", "off".into())));
        assert!(menu.iter().all(|(k, _)| *k != "display_mode"));
        // The window is our layer's `borderless` switch: off for a window with its frame (the default).
        assert!(file.contains(&("borderless", "off".into())));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&d2);
    }

    #[test]
    fn ini_values_replace_the_last_line_of_a_key_and_keep_the_rest() {
        let d = scratch("ini");
        let p = d.join("x").join("settings.ini");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "keep = 1\nResolution = a\nresolution = b\n").unwrap();
        set_ini_values(&p, &vec![("resolution", "2560x1440".into()), ("hdr", "1".into())]).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert_eq!(t, "keep = 1\r\nResolution = a\r\nresolution = 2560x1440\r\nhdr = 1\r\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mfg_unlocker_without_its_dll_is_found() {
        let d = scratch("mfg");
        let bin = d.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let layer = Layer { exe: bin.join("larp.exe"), bin, replace: None, home: d.clone() };
        // (A PC with the DLL in its user folder: nothing is ever missing there.)
        let absent = larp_core::mfg::find(&layer.bin).is_none();
        let mut s = Settings::parse("");
        assert_eq!(mfg_missing(&s, &layer), None);
        s.set("extra", "LARP_MFG_UNLOCKER=1");
        assert_eq!(mfg_missing(&s, &layer), absent.then(|| d.join("mfg")));
        s.set("extra", "LARP_MFG_UNLOCKER=1;larp_mfg_unlocker=0");
        assert_eq!(mfg_missing(&s, &layer), None);
        s.set("extra", "LARP_MFG_UNLOCKER=1;LARP_MFG_UNLOCKER_DLL=D:\\x\\winmm.dll");
        assert_eq!(mfg_missing(&s, &layer), None);
        s.set("extra", "LARP_MFG_UNLOCKER=1");
        std::fs::create_dir_all(d.join("mfg")).unwrap();
        std::fs::write(d.join("mfg").join("winmm.dll"), "x").unwrap();
        assert_eq!(mfg_missing(&s, &layer), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_line_with_accents_is_kept_and_does_not_stop_play() {
        let d = scratch("ini-accents");
        let p = d.join("settings.ini");
        std::fs::create_dir_all(&d).unwrap();
        // "first_person" is 12 bytes: the 12th byte of the comment falls inside "ç".
        std::fs::write(&p, "first_person = 0\n; Configuração\n").unwrap();
        set_ini_values(&p, &vec![("first_person", "1".into())]).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "first_person = 1\r\n; Configuração\r\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn f10_settings_are_shared_by_larps_own_command() {
        let ini = Path::new("H\\data\\7952987A\\settings.ini");
        let file = Path::new("C:\\x\\LumeGX-config.ini");
        let words = |export: bool| -> Vec<String> {
            share_args(ini, file, export, "pt-BR").iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        assert_eq!(words(true), ["--lang", "pt-BR", "settings", "export", "--settings", "H\\data\\7952987A\\settings.ini", "--out", "C:\\x\\LumeGX-config.ini"]);
        assert_eq!(words(false), ["--lang", "pt-BR", "settings", "import", "--settings", "H\\data\\7952987A\\settings.ini", "--file", "C:\\x\\LumeGX-config.ini"]);
    }

    #[test]
    fn dlss_frame_generation_needs_an_nvidia_card() {
        let written = |choice: &str, nvidia: bool| {
            let mut file = Values::new();
            frame_generation_on(&mut file, choice, nvidia);
            file
        };
        let pair = |g: &str, n: &str| vec![("frame_generator", g.to_owned()), ("frame_generation", n.to_owned())];
        assert_eq!(written("dlss 2x", true), pair("dlss", "2x"));
        assert_eq!(written("dlss 2x", false), pair("fsr", "2x"));
        assert_eq!(written("mvfg 3x", false), pair("mvfg", "3x"));
        // Off: on an NVIDIA card the game's generator is left as it is; without one it becomes FSR.
        assert_eq!(written("off", true), vec![("frame_generation", "off".to_owned())]);
        assert_eq!(written("off", false), pair("fsr", "off"));
        assert_eq!(written("xess 3x", false), pair("fsr", "off"));
    }

    #[test]
    fn helixsr_runs_a_dlss_choice_as_ngx_core_without_nvidia_dlss() {
        let d = scratch("helixsr");
        let mut s = Settings::default();
        s.set("game_dir", "D:\\G");
        s.set("upscaler", "dlss quality");
        let layer = layer_in(&d, true, false);
        // Not there: the same mode by FSR, nothing asked of NGX.
        let (file, _) = menu_choices(&s, Some(&layer));
        assert!(file.contains(&("upscaler", "fsr".into())));
        assert!(!environment(&s, &layer, true, "20260101-000000").iter().any(|(n, _)| n == "LARP_NGX_CORE"));
        // There: DLSS, run by HelixSR's DLL as NGX's core.
        let dll = d.join("bin").join("helixsr").join("helixsr.dll");
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        write_dll(&dll);
        let (file, _) = menu_choices(&s, Some(&layer));
        assert!(file.contains(&("upscaler", "dlss".into())));
        assert!(file.contains(&("upscaler_mode", "quality".into())));
        let e = environment(&s, &layer, true, "20260101-000000");
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("LARP_NGX_CORE"), Some(dll.display().to_string().as_str()));
        assert_eq!(get("LARP_DLSS_PATH"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_leftover_nvidia_dll_runs_only_with_an_nvidia_card() {
        let d = scratch("leftover-dlss");
        let mut s = Settings::default();
        s.set("game_dir", "D:\\G");
        s.set("upscaler", "dlss quality");
        // NVIDIA's DLL from a card the PC once had, and HelixSR built since.
        let layer = layer_in(&d, true, true);
        let dll = d.join("bin").join("helixsr").join("helixsr.dll");
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        write_dll(&dll);
        let e = environment(&s, &layer, true, "");
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        if crate::system::has_nvidia() {
            assert!(get("LARP_DLSS_PATH").is_some());
            assert_eq!(get("LARP_NGX_CORE"), None);
        } else {
            assert_eq!(get("LARP_DLSS_PATH"), None);
            assert_eq!(get("LARP_NGX_CORE"), Some(dll.display().to_string().as_str()));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Each choice written to the game's file, against the game's own table of options: a value it
    /// does not have is left out by it, with no word to the player.
    #[test]
    fn the_game_takes_every_choice_written_to_its_file() {
        use larp_game::settings::SETTINGS;
        let d = scratch("game-takes");
        let layer = layer_in(&d, true, false);
        for dll in ["helixsr/helixsr.dll", "xess/libxess.dll", "xess/libxess_fg.dll", "xess/libxell.dll"] {
            let dll = layer.bin.join(dll);
            std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
            write_dll(&dll);
        }
        let mut choices: Vec<(&str, String)> = crate::system::RES_SIZES.iter().map(|v| ("resolution", (*v).to_owned())).collect();
        for up in ["fsr", "dlss", "xess"] {
            choices.extend(crate::profiles::MODES.map(|m| ("upscaler", format!("{up} {m}"))));
        }
        for (key, values) in [
            ("resolution", &["default"][..]),
            ("upscaler", &["game taa"]),
            ("language", &["auto", "en", "pt-BR", "es", "de", "fr", "pl", "tr", "zh-CN", "zh-TW"]),
            ("frame_rate", &["30", "40", "60"]),
            ("sharpening", &["default", "off", "0.2", "0.4", "0.6", "0.8", "1"]),
            ("frame_generation", &["off", "fsr 2x", "mvfg 2x", "mvfg 3x", "mvfg 4x", "dlss 2x", "dlss 3x", "dlss 4x", "xess 2x", "xess 3x", "xess 4x"]),
            ("exposure", &["-2", "-1.5", "-1", "-0.75", "-0.5", "-0.25", "0", "0.25", "0.5", "0.75", "1", "1.5", "2"]),
            ("world_lod", &["keep", "default", "0.5"]),
            ("texture_detail", &["full", "1 level down", "2 levels down"]),
            ("texture_memory", &["off", "auto", "400 MB", "1500 MB"]),
            ("first_person", &["on", "off"]),
            ("shader_notice", &["off", "needed", "always"]),
            ("simple_light", &["on", "off"]),
            ("keyboard", &["classic", "darner"]),
            ("window_mode", &["windowed", "borderless", "fullscreen"]),
        ] {
            choices.extend(values.iter().map(|v| (key, (*v).to_owned())));
        }
        for (key, value) in choices {
            let mut s = Settings::default();
            s.set(key, value.clone());
            for (name, written) in menu_choices(&s, Some(&layer)).0 {
                let option = SETTINGS.iter().find(|o| o.key == name).unwrap_or_else(|| panic!("the game has no option {name}"));
                assert!(written == "default" || option.choices.iter().any(|c| c.text == written), "{key} = {value}: the game does not take {name} = {written}");
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_size_the_game_does_not_take_is_left_to_the_game() {
        let d = scratch("old-size");
        std::fs::create_dir_all(&d).unwrap();
        let ini = d.join("launcher.ini");
        for (saved, want) in [("3440x1440", "default"), ("1600x900", "default"), ("2560x1440", "2560x1440"), ("default", "default")] {
            std::fs::write(&ini, format!("resolution = {saved}\r\n")).unwrap();
            assert_eq!(load_settings(&ini, None).get("resolution"), want);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_upscaler_chosen_but_not_here_is_named() {
        let d = scratch("missing-upscaler");
        let mut s = Settings::default();
        let bare = layer_in(&d, false, false);
        for (choice, name) in [("fsr balanced", Some("FSR")), ("dlss quality", Some("DLSS")), ("xess quality", Some("XeSS")), ("game taa", None)] {
            s.set("upscaler", choice);
            assert_eq!(missing_upscaler(&s, Some(&bare)), name, "{choice}");
            assert_eq!(missing_upscaler(&s, None), name, "{choice}, no layer");
        }
        // Each one there whole: nothing is missing. FSR is its loader and its upscaler DLL.
        for (choice, files) in [
            ("fsr balanced", &["fsr/amd_fidelityfx_loader_dx12.dll", "fsr/amd_fidelityfx_upscaler_dx12.dll"][..]),
            ("dlss quality", &["helixsr/helixsr.dll"][..]),
            ("xess quality", &["xess/libxess.dll"][..]),
        ] {
            for file in files {
                let dll = bare.bin.join(file);
                std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
                write_dll(&dll);
            }
            s.set("upscaler", choice);
            assert_eq!(missing_upscaler(&s, Some(&bare)), None, "{choice}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn helixsr_preset_k_is_ngx_core_only_when_built_and_chosen() {
        let d = scratch("helixsr-k");
        let mut s = Settings::default();
        s.set("game_dir", "D:\\G");
        s.set("upscaler", "dlss quality");
        let layer = layer_in(&d, true, false);
        let helixsr = d.join("bin").join("helixsr");
        let k = helixsr.join("k");
        std::fs::create_dir_all(&k).unwrap();
        write_dll(&helixsr.join("helixsr.dll"));
        let core = |s: &Settings| {
            environment(s, &layer, true, "20260101-000000").into_iter().find(|(n, _)| n == "LARP_NGX_CORE").map(|(_, v)| v)
        };
        let model_e = Some(helixsr.join("helixsr.dll").display().to_string());
        // Chosen, not built (its DLL without its weights): Model E.
        s.set("dlss_model", "k");
        write_dll(&k.join("helixsr.dll"));
        std::fs::write(k.join("helixsr_modelk_kernels.pak"), b"x").unwrap();
        assert_eq!(helixsr_k_dll(Some(&layer)), None);
        assert_eq!(core(&s), model_e);
        // Built and chosen: Preset K's DLL.
        std::fs::write(k.join("helixsr_modelk_weights.bin"), b"x").unwrap();
        assert_eq!(core(&s), Some(k.join("helixsr.dll").display().to_string()));
        // Built, Model E chosen (the default).
        s.set("dlss_model", "e");
        assert_eq!(core(&s), model_e);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn helixsr_fsr_4_runs_only_where_chosen_and_whole() {
        let d = scratch("helixfsr");
        let layer = layer_in(&d, true, false);
        let mut s = Settings::default();
        s.set("fsr_version", "helix");
        let path = |s: &Settings| {
            let e = environment(s, &layer, true, "20260101-000000");
            e.into_iter().find(|(n, _)| n == "LARP_FSR_PATH").map(|(_, v)| v)
        };
        let amd = Some(d.join("bin").join("fsr").display().to_string());
        let helix = d.join("bin").join("helixsr-fsr");
        std::fs::create_dir_all(&helix).unwrap();
        write_dll(&helix.join("amd_fidelityfx_loader_dx12.dll"));
        write_dll(&helix.join("amd_fidelityfx_upscaler_dx12.dll"));
        // AMD's own upscaler, which it passes the rest to, is missing: AMD's folder.
        assert!(!helix_fsr_chosen(&s, Some(&layer)));
        assert_eq!(path(&s), amd);
        write_dll(&helix.join("amd_fidelityfx_upscaler_dx12.amd.dll"));
        assert!(helix_fsr_chosen(&s, Some(&layer)));
        assert_eq!(path(&s), Some(helix.display().to_string()));
        for other in ["newest", "3.1"] {
            s.set("fsr_version", other);
            assert!(!helix_fsr_chosen(&s, Some(&layer)));
            assert_eq!(path(&s), amd);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn intel_frame_generation_is_asked_for_by_variable_once_got() {
        let d = scratch("xess");
        let mut s = Settings::default();
        s.set("frame_generation", "xess 3x");
        // Not got: nothing asked of the layer, and the game's own frame generation is off.
        let e = environment(&s, &layer_in(&d, true, false), true, "20260101-000000");
        assert!(!e.iter().any(|(n, _)| n == "LARP_XESS_FG"));
        let mut file = Values::new();
        frame_generation(&mut file, s.get("frame_generation"));
        assert!(file.contains(&("frame_generation", "off".to_owned())));
        // Got: its multiplier and its folder.
        let xess = d.join("bin").join("xess");
        std::fs::create_dir_all(&xess).unwrap();
        write_dll(&xess.join("libxess_fg.dll"));
        write_dll(&xess.join("libxell.dll"));
        let e = environment(&s, &layer_in(&d, true, false), true, "20260101-000000");
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("LARP_XESS_FG"), Some("3"));
        assert_eq!(get("LARP_XESS_PATH"), Some(xess.display().to_string().as_str()));
        // The game's own anti-aliasing gives it no inputs: not asked for.
        s.set("upscaler", "game taa");
        let e = environment(&s, &layer_in(&d, true, false), true, "20260101-000000");
        assert!(!e.iter().any(|(n, _)| n == "LARP_XESS_FG"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn beta_profile_preserves_user_choices_until_applied() {
        let d = scratch("beta");
        let layer = layer_in(&d, true, false);
        let mut s = Settings::default();
        s.set("upscaler", "dlss quality");
        s.set("resolution", "1920x1080");
        assert!(!menu_choices(&s, Some(&layer)).0.iter().any(|(k, _)| *k == "lod_scale"));
        s.apply_16gb(true);
        assert_eq!(s.get("upscaler"), "dlss balanced");
        assert_eq!(s.get("resolution"), "1920x1080");
        let file = menu_choices(&s, Some(&layer)).0;
        for pair in [("lod_scale", "0.5"), ("upscaler_mode", "balanced"), ("frame_generation", "off")] {
            assert!(file.contains(&(pair.0, pair.1.into())));
        }
        let env = environment(&s, &layer, true, "");
        // On is the layer's own: nothing sent.
        for key in ["LARP_MESH_REUSE_ARGS", "LARP_MESH_SKIP_BINDS", "LARP_MESH_DEFER_PIPELINE"] {
            assert!(!env.iter().any(|(k, _)| k == key), "{key}");
        }
        assert!(!env.iter().any(|(k, _)| k == "LARP_SUBRENDER_WORKERS"));
        assert!(!env.iter().any(|(k, _)| k == "LARP_ASYNC_COMPUTE"));
        assert!(!env.iter().any(|(k, v)| k.contains("ALTERNATE") || v == "alternate"));
        // Off turns each off in the layer.
        s.set("mesh_defer", "off");
        let env = environment(&s, &layer, true, "");
        assert!(env.contains(&("LARP_MESH_DEFER_PIPELINE".into(), "0".into())));
        assert!(!env.iter().any(|(k, _)| k == "LARP_MESH_SKIP_BINDS"));
        s.set("cpu_reuse", "off");
        let env = environment(&s, &layer, true, "");
        assert!(env.contains(&("LARP_MESH_SKIP_BINDS".into(), "0".into())));
        assert!(!env.iter().any(|(k, _)| k == "LARP_MESH_REUSE_ARGS"));
    }

    #[test]
    fn new_install_and_one_click_use_the_same_reference_settings() {
        let d = scratch("beta2");
        let layer = layer_in(&d, true, false);
        let ini = d.join("launcher.ini");
        let fresh = load_settings(&ini, Some(&layer));
        assert_eq!(fresh.get("upscaler"), "fsr balanced");
        let hx = layer.bin.join("helixsr");
        std::fs::create_dir_all(&hx).unwrap();
        write_dll(&hx.join("helixsr.dll"));
        let reference = load_settings(&ini, Some(&layer));
        assert_eq!(reference.get("upscaler"), "dlss balanced");
        std::fs::write(&ini, "stream_budget = 3000\nframe_generation = fsr 2x\nmesh_defer = off\n").unwrap();
        let mut existing = load_settings(&ini, Some(&layer));
        assert_eq!(existing.get("stream_budget"), "3000");
        assert_eq!(existing.get("frame_generation"), "fsr 2x");
        assert!(!existing.on("mesh_defer"));
        existing.apply_16gb(dlss_runs(Some(&layer)));
        assert_eq!(existing, reference);
        let file = menu_choices(&reference, Some(&layer)).0;
        for (key, value) in [("upscaler", "dlss"), ("upscaler_mode", "balanced"), ("frame_generation", "off"),
            ("texture_detail", "1 level down"), ("frame_rate", "30"), ("lod_scale", "0.5"),
            ("upscaler_sharpening", "0.2"), ("borderless", "on")] {
            assert!(file.contains(&(key, value.into())), "{key}");
        }
        let env = environment(&reference, &layer, true, "");
        assert!(env.contains(&("LARP_PIPELINE_HOLD".into(), "drawn".into())));
        // Whether draws wait for new pipelines is the layer's choice unless one was made here.
        assert!(!env.iter().any(|(k, _)| k == "LARP_PIPELINE_WAIT_MS"));
        for (chosen, sent) in [("never", "0"), ("8", "8")] {
            let env = environment(&Settings::parse(&format!("pipeline_wait = {chosen}\n")), &layer, true, "");
            assert!(env.contains(&("LARP_PIPELINE_WAIT_MS".into(), sent.into())), "{chosen}");
        }
        assert!(!env.iter().any(|(k, _)| k == "LARP_SUBRENDER_WORKERS"));
        assert!(!env.iter().any(|(k, _)| k == "LARP_ASYNC_COMPUTE"));
        // A new profile asks for the budget by the card's memory; a saved one keeps its number.
        let budget = |s: &Settings| arguments(s).windows(2).find(|a| a[0] == "--stream-budget").map(|a| a[1].clone());
        assert_eq!(budget(&reference).as_deref(), Some("auto"));
        assert_eq!(fresh.get("stream_budget"), "auto");
        assert_eq!(budget(&fresh).as_deref(), Some("auto"));
        assert_eq!(budget(&Settings::parse("stream_budget = 2500\n")).as_deref(), Some("2500"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_dll_counts_only_where_it_is_whole() {
        let d = scratch("dll-ok");
        let dll = d.join("thing.dll");
        // Nothing there, an empty file, a stub, and text with a DLL's name: none of them is one.
        assert!(!dll_ok(&dll));
        for bytes in [&b""[..], &b"x"[..], &b"MZ"[..], &[0u8; 8192][..]] {
            std::fs::write(&dll, bytes).unwrap();
            assert!(!dll_ok(&dll), "{} bytes", bytes.len());
        }
        write_dll(&dll);
        assert!(dll_ok(&dll));
        let whole = std::fs::read(&dll).unwrap();
        // Truncated into its section, a 32-bit machine, and not a DLL at all.
        std::fs::write(&dll, &whole[..600]).unwrap();
        assert!(!dll_ok(&dll), "truncated");
        // A same-size rewrite is told from the kept answer by its modification time.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut wrong = whole.clone();
        wrong[132..134].copy_from_slice(&0x14cu16.to_le_bytes());
        std::fs::write(&dll, &wrong).unwrap();
        assert!(!dll_ok(&dll), "x86, not x86-64");
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut exe = whole.clone();
        exe[150..152].copy_from_slice(&0x0022u16.to_le_bytes());
        std::fs::write(&dll, &exe).unwrap();
        assert!(!dll_ok(&dll), "an executable, not a DLL");
        // FSR is its loader and its upscaler: either one corrupt and FSR is not offered, and a
        // choice of it is named missing instead of falling back in silence.
        let layer = layer_in(&d, true, false);
        assert!(has_fsr(Some(&layer)));
        std::fs::write(layer.bin.join("fsr").join("amd_fidelityfx_upscaler_dx12.dll"), b"").unwrap();
        assert!(!has_fsr(Some(&layer)));
        let mut s = Settings::default();
        s.set("upscaler", "fsr balanced");
        assert_eq!(missing_upscaler(&s, Some(&layer)), Some("FSR"));
        // The log line says what was chosen and what runs in its place.
        let line = disclosure(&s, &layer);
        assert!(line.contains("upscaler=\"fsr balanced\""), "{line}");
        assert!(line.contains("runs=\"game taa\""), "{line}");
        write_dll(&layer.bin.join("fsr").join("amd_fidelityfx_upscaler_dx12.dll"));
        let line = disclosure(&s, &layer);
        assert!(!line.contains("runs="), "{line}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn simple_lighting_is_off_by_default_and_asks_for_the_simple_light() {
        let d = scratch("simple-light");
        let layer = layer_in(&d, true, false);
        for (ini, value) in [("", "default"), ("simple_light = on\n", "simple")] {
            let s = Settings::parse(ini);
            assert!(menu_choices(&s, Some(&layer)).0.contains(&("lighting", value.into())), "{ini}");
            // Never as a variable, which would hold the F10 row; one the player set by hand goes along.
            for written in [true, false] {
                assert!(environment(&s, &layer, written, "").iter().all(|(k, _)| k != "LARP_SCREEN_PROBES_LIGHT"), "{ini}");
            }
            let env = environment(&s, &layer, true, "");
            assert!(!env.iter().any(|(k, _)| k == "LARP_SCREEN_PROBES_TRACE" || k == "LARP_LIST_THIN"), "{ini}");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn recording_threads_batch_and_sharpening_defaults_and_choices() {
        let d = scratch("sliders");
        let layer = layer_in(&d, true, false);
        let of = |ini: &str, key: &str| {
            let env = environment(&Settings::parse(ini), &layer, true, "");
            env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        assert_eq!(Settings::default().get("sharpening"), "0.2");
        for (ini, threads, on) in [
            // Automatic: the layer's own rule, nothing sent.
            ("", None, None),
            ("recording_threads = auto\nasync_compute = on\n", None, None),
            ("cpu_workers = 5\n", None, None),
            ("recording_threads = 5\n", Some("5"), None),
            ("recording_threads = 5\nasync_compute = on\n", Some("5"), Some("1")),
            ("recording_threads = 6\n", Some("6"), None),
            ("recording_threads = 8\nasync_compute = on\n", Some("8"), None),
            ("recording_threads = 12\n", None, None),
        ] {
            assert_eq!(of(ini, "LARP_SUBRENDER_WORKERS").as_deref(), threads, "{ini}");
            assert_eq!(of(ini, "LARP_ASYNC_COMPUTE").as_deref(), on, "{ini}");
        }
        // The mesh batch is the layer's own, whatever an older file kept; More variables still sets it.
        for ini in ["", "mesh_batch = 32\n", "mesh_batch = 032\n", "mesh_batch = 64\n", "mesh_batch = 128\n"] {
            assert_eq!(of(ini, "LARP_MESH_RECORDS_BATCH"), None, "{ini}");
        }
        assert_eq!(of("extra = LARP_MESH_RECORDS_BATCH=64\n", "LARP_MESH_RECORDS_BATCH").as_deref(), Some("64"));
        assert_eq!(of("", "LARP_LIST_THIN"), None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn worker_counts_are_the_layers_own_unless_extra_names_them() {
        let dir = scratch("workers");
        let layer = layer_in(&dir, false, false);
        let mut s = Settings::default();
        for files_written in [false, true] {
            let env = environment(&s, &layer, files_written, "");
            for key in ["LARP_DSTORAGE_WORKERS", "LARP_PIPELINE_BACKGROUND_THREADS"] {
                assert!(!env.iter().any(|(k, _)| k == key), "{key}");
            }
        }
        s.set("extra", "LARP_DSTORAGE_WORKERS=4; LARP_PIPELINE_BACKGROUND_THREADS=3");
        let env = environment(&s, &layer, true, "");
        assert!(env.contains(&("LARP_DSTORAGE_WORKERS".into(), "4".into())));
        assert!(env.contains(&("LARP_PIPELINE_BACKGROUND_THREADS".into(), "3".into())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_intro_movie_is_skipped_unless_turned_off_and_extra_has_the_last_word() {
        for (ini, skipped) in [
            ("", true),
            ("skip_intro = on\r\n", true),
            ("skip_intro = off\r\n", false),
            ("extra = LARP_SKIP_INTRO=0\r\n", false),
            ("extra = LARP_SKIP_INTRO=1\r\n", true),
            ("extra = LARP_SKIP_INTRO=0;LARP_SKIP_INTRO=1\r\n", true),
        ] {
            let a = arguments(&Settings::parse(ini));
            // Last, behind the `--` that `larp.exe` hands the rest to the title from.
            assert_eq!(a.ends_with(&["--".into(), "-skipToIIS".into()]), skipped, "{ini}");
            assert_eq!(a.iter().any(|a| a == "--" || a == "-skipToIIS"), skipped, "{ini}");
        }
    }

    #[test]
    fn only_the_pipelines_play_needs_are_made_at_the_menu_unless_all_are_asked_for() {
        let dir = scratch("hold");
        let layer = layer_in(&dir, false, false);
        let hold = |s: &Settings| environment(s, &layer, true, "").into_iter().find(|(k, _)| k == "LARP_PIPELINE_HOLD").map(|(_, v)| v);
        assert_eq!(hold(&Settings::default()).as_deref(), Some("drawn"));
        // The old key was saved as `on` in every file: it no longer counts.
        assert_eq!(hold(&Settings::parse("pipelines_all = on\n")).as_deref(), Some("drawn"));
        assert_eq!(hold(&Settings::parse("pipelines_at_menu = on\n")).as_deref(), Some("all"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_achievement_popup_is_told_only_what_is_not_the_original() {
        let d = scratch("popup-place");
        let layer = layer_in(&d, false, false);
        let told = |place: &str, size: &str, popup: &str| {
            let mut s = Settings::default();
            for (key, value) in [("achievement_place", place), ("achievement_size", size), ("achievement_popup", popup)] {
                s.set(key, value);
            }
            // As the file keeps it, so that the keys are ones it knows.
            let e = environment(&Settings::parse(&s.text()), &layer, true, "20260101-000000");
            ["PLACE", "SIZE", "POPUP"].map(|n| e.iter().find(|(k, _)| *k == format!("LARP_ACHIEVEMENT_{n}")).map(|(_, v)| v.clone()))
        };
        assert_eq!(told("bottom", "medium", "on"), [None, None, None]);
        for place in ["top", "top-left", "top-right", "bottom-left", "bottom-right"] {
            assert_eq!(told(place, "medium", "on"), [Some(place.to_owned()), None, None]);
        }
        for size in ["small", "large"] {
            assert_eq!(told("bottom", size, "on"), [None, Some(size.to_owned()), None]);
        }
        assert_eq!(told("middle", "huge", "off"), [None, None, Some("0".to_owned())]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_game_shows_on_discord_unless_turned_off() {
        let dir = scratch("discord");
        let layer = layer_in(&dir, false, false);
        let asked = |s: &Settings| environment(s, &layer, true, "").into_iter().find(|(k, _)| k == "LARP_DISCORD").map(|(_, v)| v);
        assert_eq!(asked(&Settings::default()).as_deref(), Some("1"));
        assert_eq!(asked(&Settings::parse("discord = off\n")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extra_variables_come_last_and_replace_earlier_ones() {
        let d = scratch("env");
        let mut s = Settings::default();
        s.set("game_dir", "D:\\G");
        s.set("audio_lock", "off");
        s.set("extra", "larp_audio_lock=1; LARP_X = y ;bad=1; LARP_=z; LARP_DSTORAGE_WORKERS=6");
        let e = environment(&s, &layer_in(&d, false, false), true, "20260101-000000");
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("LARP_GAME_DIR"), Some("D:\\G"));
        assert_eq!(get("LARP_AUDIO_LOCK"), Some("1"));
        assert_eq!(get("LARP_X"), Some("y"));
        // The storage workers the launcher may pick give way to `extra`'s.
        assert_eq!(get("LARP_DSTORAGE_WORKERS"), Some("6"));
        assert_eq!(e.iter().filter(|(n, _)| n == "LARP_DSTORAGE_WORKERS").count(), 1);
        // Darner's mouse and keyboard is off by default, and the game reads it from its file: a
        // variable would hold F10's switch. Only without the files is it one.
        assert_eq!(get("LARP_MNK"), None);
        let bare = environment(&s, &layer_in(&d, false, false), false, "x");
        assert!(bare.iter().any(|(n, v)| n == "LARP_MNK" && v == "0"));
        assert_eq!(e.iter().filter(|(n, _)| n.eq_ignore_ascii_case("LARP_AUDIO_LOCK")).count(), 1);
        assert!(get("BAD").is_none() && get("LARP_").is_none());
        let a = arguments(&s);
        assert_eq!(a[0], "run");
        assert_eq!(a[3..5], ["--console".to_owned(), "series-s".to_owned()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_the_f10_menu_changed_is_taken_back_and_unknown_values_leave_the_launchers() {
        let d = scratch("sync");
        let game = d.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>").unwrap();
        let layer = layer_in(&d, true, false);
        let mut s = Settings::default();
        s.set("game_dir", game.display().to_string());
        let data = layer.home.join("data").join("7952987A");
        let (file, menu) = menu_choices(&s, Some(&layer));
        set_ini_values(&data.join("settings.ini"), &file).unwrap();
        set_ini_values(&data.join("menu_style.ini"), &menu).unwrap();
        // What the launcher wrote reads back as it is.
        assert!(sync_from_game(&mut s.clone(), Some(&layer)).is_empty());
        // The F10 menu's changes.
        set_ini_values(
            &data.join("settings.ini"),
            &vec![
                ("upscaler_mode", "quality".into()),
                ("frame_rate", "60".into()),
                ("borderless", "on".into()),
                ("upscaler_sharpening", "0.3".into()),
                ("exposure", "-1.0".into()),
                ("texture_detail", "1 level down".into()),
            ],
        )
        .unwrap();
        set_ini_values(&data.join("menu_style.ini"), &vec![("perf_overlay", "mini".into()), ("prompts", "xbox".into())]).unwrap();
        let before_sharp = s.get("sharpening").to_owned();
        let changed = sync_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("upscaler"), "fsr quality");
        assert_eq!(s.get("frame_rate"), "60");
        assert_eq!(s.get("window_mode"), "borderless");
        assert_eq!(s.get("sharpening"), before_sharp, "0.3 is no launcher choice");
        assert_eq!(exposure(s.get("exposure")), "-1.0");
        assert_eq!(s.get("texture_detail"), "1 level down");
        assert_eq!(s.get("perf_panel"), "compact");
        assert_eq!(s.get("prompts"), "xbox");
        assert!(changed.contains(&"upscaler") && !changed.contains(&"sharpening"));
        // Intel's frame generation is not in the game's files: kept while they say off.
        s.set("frame_generation", "xess 2x");
        sync_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("frame_generation"), "xess 2x");
        // FSR at 3× or 4× in the menu: as picked there, not the launcher's older choice.
        s.set("frame_generation", "mvfg 3x");
        set_ini_values(&data.join("settings.ini"), &vec![("frame_generator", "fsr".into()), ("frame_generation", "4x".into())])
            .unwrap();
        sync_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("frame_generation"), "fsr 4x");
        // Every generator and multiplier of the menu's comes back as picked, and XeSS as the upscaler.
        for (generator, factor) in [("mvfg", "2x"), ("mvfg", "3x"), ("mvfg", "4x"), ("dlss", "2x"), ("dlss", "3x"), ("dlss", "4x")] {
            set_ini_values(&data.join("settings.ini"), &vec![("frame_generator", generator.into()), ("frame_generation", factor.into())])
                .unwrap();
            sync_from_game(&mut s, Some(&layer));
            assert_eq!(s.get("frame_generation"), format!("{generator} {factor}"));
        }
        set_ini_values(&data.join("settings.ini"), &vec![("upscaler", "xess".into()), ("upscaler_mode", "balanced".into())]).unwrap();
        sync_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("upscaler"), "xess balanced");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A game folder, a layer with FSR and the launcher's choices written as PLAY writes them.
    fn played(name: &str, fsr: bool, choices: &[(&str, &str)]) -> (PathBuf, Layer, Settings) {
        let d = scratch(name);
        let game = d.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>").unwrap();
        let layer = layer_in(&d, fsr, false);
        let mut s = Settings::default();
        s.set("game_dir", game.display().to_string());
        for (k, v) in choices {
            s.set(k, *v);
        }
        write_as_play(&mut s, &layer);
        (d, layer, s)
    }

    fn write_as_play(s: &mut Settings, layer: &Layer) {
        write_choices(s, layer, "7952987A").unwrap();
    }

    #[test]
    fn a_choice_made_here_is_written_even_after_closing_and_opening_again() {
        let (d, layer, mut s) = played("due", true, &[("upscaler", "fsr quality")]);
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        s.set("upscaler", "fsr performance");
        s = reopened(&s, &layer);
        s = reopened(&s, &layer);
        write_as_play(&mut s, &layer);
        assert_eq!(ini_values(&ini).get("upscaler_mode").map(String::as_str), Some("performance"));
        // A file taken away is written whole.
        std::fs::remove_file(&ini).unwrap();
        write_as_play(&mut s, &layer);
        assert_eq!(ini_values(&ini).get("upscaler_mode").map(String::as_str), Some("performance"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn f10s_values_with_no_choice_here_stay_until_one_is_made() {
        let (d, layer, mut s) = played("beyond", true, &[("upscaler", "fsr quality"), ("sharpening", "0.2")]);
        let data = layer.home.join("data").join("7952987A");
        set_ini_values(&data.join("settings.ini"), &vec![("upscaler_sharpening", "0.3".into())]).unwrap();
        set_ini_values(&data.join("menu_style.ini"), &vec![("perf_overlay", "mini".into())]).unwrap();
        let value = |file: &str, k: &str| ini_values(&data.join(file)).get(k).cloned().unwrap_or_default();
        for _ in 0..2 {
            s = reopened(&s, &layer);
            write_as_play(&mut s, &layer);
            assert_eq!(value("settings.ini", "upscaler_sharpening"), "0.3");
            assert_eq!(value("menu_style.ini", "perf_overlay"), "mini");
        }
        s.set("sharpening", "0.6");
        s = reopened(&s, &layer);
        write_as_play(&mut s, &layer);
        assert_eq!(value("settings.ini", "upscaler_sharpening"), "0.6");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The shader notice's choice goes to the game's file and comes back from F10's changes there;
    /// it is never sent as a variable, which would hold the F10 row.
    #[test]
    fn the_shader_notice_follows_f10_and_the_launcher_and_holds_no_row() {
        let (d, layer, mut s) = played("shader-notice", true, &[]);
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        let value = || ini_values(&ini).get("shader_notice").cloned();
        assert_eq!(value().as_deref(), Some("default"));
        for (f10, here) in [("off", "off"), ("always", "always"), ("default", "needed"), ("always", "always"), ("needed", "needed")] {
            set_ini_values(&ini, &vec![("shader_notice", f10.into())]).unwrap();
            s = reopened(&s, &layer);
            assert_eq!(s.get("shader_notice"), here);
            write_as_play(&mut s, &layer);
            assert_eq!(value().as_deref(), Some(f10), "not touched here");
        }
        for (here, file) in [("off", "off"), ("always", "always"), ("needed", "default")] {
            s.set("shader_notice", here);
            write_as_play(&mut s, &layer);
            assert_eq!(value().as_deref(), Some(file));
            assert!(environment(&s, &layer, true, "").iter().all(|(n, _)| n != "LARP_SHADER_NOTICE"));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The limit of texture memory likewise.
    #[test]
    fn the_texture_memory_follows_f10_and_the_launcher_and_holds_no_row() {
        let (d, layer, mut s) = played("texture-memory", true, &[]);
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        let value = || ini_values(&ini).get("texture_memory").cloned();
        assert_eq!(value().as_deref(), Some("default"));
        for (f10, here) in [("auto", "auto"), ("800 MB", "800 MB"), ("off", "off"), ("default", "off")] {
            set_ini_values(&ini, &vec![("texture_memory", f10.into())]).unwrap();
            s = reopened(&s, &layer);
            assert_eq!(s.get("texture_memory"), here);
            write_as_play(&mut s, &layer);
            assert_eq!(value().as_deref(), Some(f10), "not touched here");
        }
        for (here, file) in [("auto", "auto"), ("1200 MB", "1200 MB"), ("off", "default")] {
            s.set("texture_memory", here);
            write_as_play(&mut s, &layer);
            assert_eq!(value().as_deref(), Some(file));
            assert!(environment(&s, &layer, true, "").iter().all(|(n, _)| n != "LARP_TEXTURE_LIMIT"));
        }
        // The launcher's numbers are F10's.
        let row = larp_game::settings::SETTINGS.iter().find(|s| s.key == "texture_memory").unwrap();
        assert_eq!(row.choices[2..].iter().map(|c| c.text).collect::<Vec<_>>(), TEXTURE_MEMORY);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Simple lighting goes to the game's file and comes back from F10's changes there, and a choice of the launcher's
    /// from before F10 had the row is written at the next start.
    #[test]
    fn the_light_follows_f10_and_the_launcher_and_holds_no_row() {
        let (d, layer, mut s) = played("lighting", true, &[("simple_light", "on")]);
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        let value = || ini_values(&ini).get("lighting").cloned();
        assert_eq!(value().as_deref(), Some("simple"));
        for (f10, here) in [("normal", "off"), ("simple", "on"), ("default", "off"), ("simple", "on")] {
            set_ini_values(&ini, &vec![("lighting", f10.into())]).unwrap();
            s = reopened(&s, &layer);
            assert_eq!(s.get("simple_light"), here);
            write_as_play(&mut s, &layer);
            assert_eq!(value().as_deref(), Some(f10), "not touched here");
        }
        for (here, file) in [("off", "default"), ("on", "simple")] {
            s.set("simple_light", here);
            write_as_play(&mut s, &layer);
            assert_eq!(value().as_deref(), Some(file));
            assert!(environment(&s, &layer, true, "").iter().all(|(n, _)| n != "LARP_SCREEN_PROBES_LIGHT"));
        }
        // An earlier launcher's: on here, no such line in the file and none noted.
        let without = std::fs::read_to_string(&ini).unwrap().lines().filter(|l| !l.starts_with("lighting")).collect::<Vec<_>>().join("\r\n");
        std::fs::write(&ini, without).unwrap();
        let seen = s.get("game_seen").split(';').filter(|p| !p.contains("f.lighting=")).collect::<Vec<_>>().join(";");
        s.set("game_seen", seen);
        s = reopened(&s, &layer);
        assert_eq!(s.get("simple_light"), "on");
        write_as_play(&mut s, &layer);
        assert_eq!(value().as_deref(), Some("simple"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_mouse_options_f10_wrote_follow_the_launcher_and_back() {
        let (d, layer, mut s) = played("mouse", true, &[]);
        let keys = controls_ini(&layer);
        assert!(!ini_values(&keys).contains_key("sensitivity"), "not put where the game has none");
        set_ini_values(&keys, &vec![("sensitivity", "1.50".into()), ("invert_y", "1".into())]).unwrap();
        s = reopened(&s, &layer);
        assert_eq!((s.get("mouse_sens"), s.get("invert_y")), ("1.5", "on"));
        s.set("mouse_sens", "0.75");
        s = reopened(&s, &layer);
        write_as_play(&mut s, &layer);
        assert_eq!(ini_values(&keys).get("sensitivity").map(String::as_str), Some("0.75"));
        assert_eq!(ini_values(&keys).get("invert_y").map(String::as_str), Some("1"));
        // One the launcher does not offer stays.
        set_ini_values(&keys, &vec![("sensitivity", "3".into())]).unwrap();
        s = reopened(&s, &layer);
        write_as_play(&mut s, &layer);
        assert_eq!(ini_values(&keys).get("sensitivity").map(String::as_str), Some("3"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_players_own_keys_come_back_with_custom() {
        let d = scratch("ownkeys");
        let layer = layer_in(&d, true, false);
        let keys = controls_ini(&layer);
        std::fs::create_dir_all(keys.parent().unwrap()).unwrap();
        std::fs::write(&keys, "profile = custom\r\njump = J\r\nsensitivity = 1\r\n").unwrap();
        let mut s = Settings::default();
        let mut pick = |profile: &str| {
            s.set("keyboard", profile);
            apply_keyboard(&s, &layer).unwrap();
            ini_values(&keys)
        };
        assert!(!pick("classic").contains_key("jump"));
        // The game writes Classic's own keys into the file, and another scheme is taken.
        set_ini_values(&keys, &vec![("jump", "Space".into()), ("sensitivity", "2".into())]).unwrap();
        assert!(!pick("modern").contains_key("jump"));
        let back = pick("custom");
        assert_eq!(back.get("jump").map(String::as_str), Some("J"));
        assert_eq!(back.get("sensitivity").map(String::as_str), Some("2"), "an option, not a key");
        assert_eq!(back.get("profile").map(String::as_str), Some("custom"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The launcher closed and opened again: its choices from the file's text.
    fn reopened(s: &Settings, layer: &Layer) -> Settings {
        let mut s = Settings::parse(&s.text());
        sync_from_game(&mut s, Some(layer));
        s
    }

    #[test]
    fn a_choice_made_after_the_last_run_stays_and_only_f10s_changes_are_taken() {
        let (d, layer, mut s) = played("newer", true, &[("upscaler", "fsr quality"), ("frame_rate", "30")]);
        // Changed here, closed without PLAY.
        s.set("upscaler", "fsr performance");
        s.set("ds_triggers", "off");
        s.set("keyboard", "modern");
        let mut s = reopened(&s, &layer);
        assert_eq!((s.get("upscaler"), s.get("ds_triggers"), s.get("keyboard")), ("fsr performance", "off", "modern"));
        // F10 changes another option: that one is taken, the launcher's stay.
        let ini = layer.home.join("data").join("7952987A").join("settings.ini");
        set_ini_values(&ini, &vec![("frame_rate", "60".into())]).unwrap();
        s = reopened(&s, &layer);
        assert_eq!((s.get("upscaler"), s.get("frame_rate")), ("fsr performance", "60"));
        // The lightest mode is a choice here as well, and goes to the game as it is named there.
        set_ini_values(&ini, &vec![("upscaler_mode", "ultra performance".into())]).unwrap();
        s = reopened(&s, &layer);
        assert_eq!(s.get("upscaler"), "fsr ultra performance");
        s.set("upscaler", "fsr quality");
        write_as_play(&mut s, &layer);
        s.set("upscaler", "fsr ultra performance");
        write_as_play(&mut s, &layer);
        assert_eq!(ini_values(&ini).get("upscaler_mode").map(String::as_str), Some("ultra performance"));
        assert!(environment(&s, &layer, false, "").contains(&("LARP_UPSCALER_SCALE".into(), "ultra performance".into())));
        s.set("upscaler", "fsr performance");
        write_as_play(&mut s, &layer);
        // The same option changed in both: the game's, the later one.
        set_ini_values(&ini, &vec![("upscaler_mode", "balanced".into())]).unwrap();
        s = reopened(&s, &layer);
        assert_eq!(s.get("upscaler"), "fsr balanced");
        // An import takes everything.
        s.set("upscaler", "fsr native");
        take_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("upscaler"), "fsr balanced");
        // A Reset is newer than the files too.
        let dir = s.get("game_dir").to_owned();
        s.set("frame_rate", "60");
        write_as_play(&mut s, &layer);
        s.reset(&dir, &fresh(Some(&layer)));
        assert_eq!(reopened(&s, &layer).get("frame_rate"), "30");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A choice that is not a new install's for every key a Reset puts back.
    const CHANGED: &[(&str, &str)] = &[
        ("console", "ps5-pro"), ("window_mode", "windowed"), ("resolution", "2560x1440"), ("frame_rate", "40"), ("exposure", "1"),
        ("upscaler", "fsr quality"), ("fsr_version", "newest"), ("dlss_model", "k"), ("sharpening", "0.6"), ("frame_generation", "fsr 2x"), ("fg_queue", "on"),
        ("texture_detail", "2 levels down"), ("texture_memory", "800 MB"), ("texture_auto", "was"), ("stream_budget", "2500"), ("budget_raised", "2000"), ("input", "pad"), ("keyboard", "modern"),
        ("darner_mouse", "on"), ("mouse_sens", "1.5"), ("invert_y", "on"), ("prompts", "xbox"), ("ds_triggers", "off"), ("first_person", "on"),
        ("perf_panel", "on"), ("shader_notice", "always"), ("audio_lock", "off"), ("pipelines_at_menu", "on"), ("pipeline_wait", "8"),
        ("cpu_reuse", "off"), ("mesh_defer", "off"), ("simple_light", "on"), ("recording_threads", "5"), ("async_compute", "on"),
        ("world_lod", "keep"), ("draw_scale", "60%"), ("crowd_density", "50%"), ("traffic_density", "25%"),
        ("title_options", "rt_local_shadows=low;local_shadow_quality=high"), ("check_seen", "x"), ("mfg_seen", "on"), ("files_seen", "x"),
        ("extra", "LARP_X=1"), ("hide_on_play", "off"), ("skip_intro", "off"), ("achievement_popup", "off"), ("achievement_place", "top"), ("achievement_size", "large"),
    ];

    /// The game's files as F10 leaves them with nothing at its default: every option of the
    /// title's at its last choice, the menu's own and the keyboard's lines.
    fn all_changed_in_f10(layer: &Layer) -> (PathBuf, PathBuf) {
        let data = layer.home.join("data").join("7952987A");
        let (ini, menu) = (data.join("settings.ini"), data.join("menu_style.ini"));
        let all: Values = larp_game::settings::SETTINGS.iter().map(|o| (o.key, o.choices.last().unwrap().text.to_owned())).collect();
        set_ini_values(&ini, &all).unwrap();
        std::fs::write(
            &menu,
            "advisor = 0\ncard_budget = 4096\nconsole = series-x\ncontrols = pad\nds_triggers = 0\nfg_present_queue = 1\nmfg_unlocker = 1\nperf_overlay = 1\n\
             prompts = keys\nsee = 40\nstream_budget = 4000\nstretch = 1\n",
        )
        .unwrap();
        std::fs::write(controls_ini(layer), "profile = custom\r\njump = J\r\nsensitivity = 3\r\ninvert_y = 1\r\n").unwrap();
        (ini, menu)
    }

    /// Every option of the title's as the launcher's defaults have it in its file, or at the title's own.
    fn assert_default(ini: &Path, layer: &Layer) {
        let (now, own) = (ini_values(ini), setting_defaults(layer));
        let own = crate::profiles::decode(&own);
        for o in larp_game::settings::SETTINGS.iter().filter(|o| o.key != "language") {
            let want = own.iter().find(|(k, _)| k == o.key).map_or("default", |(_, v)| v);
            assert_eq!(now.get(o.key).map_or("default", String::as_str), want, "{}", o.key);
        }
    }

    /// Every key a Reset puts back.
    fn put_back() -> impl Iterator<Item = &'static str> {
        crate::settings::DEFAULTS.iter().map(|(k, _)| *k).filter(|k| !crate::settings::RESET_KEEPS.contains(k))
    }

    /// One "default": a new install opened for the first time and played, a Reset in the launcher
    /// and F10's built-in defaults give the same choices, files, variables and command line,
    /// whichever upscalers are here and whatever the card's memory.
    #[test]
    fn a_reset_gives_what_a_new_install_gives() {
        let hosts = [(true, false), (true, true), (false, false), (false, true)];
        for (gb, (fsr, dlss)) in [0.0, 4.0, 6.0, 16.0].into_iter().flat_map(|gb| hosts.map(|h| (gb, h))) {
            CARD_GB.set(gb);
            let new = scratch("fresh-new");
            std::fs::create_dir_all(new.join("game")).unwrap();
            std::fs::write(new.join("game").join("MicrosoftGame.config"), "<Game><TitleId>7952987A</TitleId></Game>").unwrap();
            // (HelixSR's DLSS, which runs on any card.)
            let layer_with = |home: &Path| {
                let layer = layer_in(home, fsr, false);
                if dlss {
                    std::fs::create_dir_all(layer.bin.join("helixsr")).unwrap();
                    write_dll(&layer.bin.join("helixsr").join("helixsr.dll"));
                }
                layer
            };
            let new_layer = layer_with(&new);
            let mut first = load_settings(&new.join("launcher.ini"), Some(&new_layer));
            let mode = match gb {
                4.0 => "ultra performance",
                6.0 => "performance",
                _ => "balanced",
            };
            let upscaler = format!("{} {mode}", if dlss { "dlss" } else { "fsr" });
            assert_eq!(first.get("upscaler"), upscaler, "{gb} GB");
            first.set("game_dir", new.join("game").display().to_string());
            sync_from_game(&mut first, Some(&new_layer));
            apply_keyboard(&first, &new_layer).unwrap();
            write_as_play(&mut first, &new_layer);
            let data = |layer: &Layer, file: &str| ini_values(&layer.home.join("data").join("7952987A").join(file));
            // Paths apart, by which the two folders differ.
            let variables = |s: &Settings, layer: &Layer| {
                let mut e = environment(s, layer, true, "");
                e.iter_mut().for_each(|(_, v)| *v = v.replace(&*layer.home.display().to_string(), ""));
                e
            };

            for by_f10 in [false, true] {
                let (d, layer, _) = played("fresh-reset", fsr, &[]);
                layer_with(&d);
                let mut s = Settings::default();
                s.set("game_dir", d.join("game").display().to_string());
                for (k, v) in CHANGED {
                    s.set(k, *v);
                }
                write_as_play(&mut s, &layer);
                let (ini, menu) = all_changed_in_f10(&layer);
                // Not kept apart here: a new install has no keys or language of the player's.
                set_ini_values(&ini, &vec![("language", "default".into())]).unwrap();
                std::fs::write(controls_ini(&layer), "sensitivity = 3\r\n").unwrap();
                s = reopened(&s, &layer);
                if by_f10 {
                    write_as_play(&mut s, &layer);
                    restored_in_f10(&ini, &menu, &layer, "1");
                } else {
                    reset(&mut s, Some(&layer)).unwrap();
                }
                s = reopened(&s, &layer);
                apply_keyboard(&s, &layer).unwrap();
                write_as_play(&mut s, &layer);
                for key in put_back().filter(|k| !by_f10 || F10_HAS.contains(k) || *k == "keyboard") {
                    assert_eq!(s.get(key), first.get(key), "{key}, {gb} GB, fsr {fsr}, dlss {dlss}, F10 {by_f10}");
                }
                // (F10 has no switch for the intro movie: there the launcher's stands.)
                let line = |s: &Settings| arguments(s).into_iter().skip(2).take_while(|a| !by_f10 || a != "--").collect::<Vec<_>>();
                assert_eq!(line(&s), line(&first));
                let (now, want) = (data(&layer, "settings.ini"), data(&new_layer, "settings.ini"));
                for o in larp_game::settings::SETTINGS {
                    let of = |m: &std::collections::HashMap<String, String>| m.get(o.key).cloned().unwrap_or_else(|| "default".into());
                    assert_eq!(of(&now), of(&want), "{}, {gb} GB, F10 {by_f10}", o.key);
                }
                if !by_f10 {
                    assert_eq!(data(&layer, "menu_style.ini"), data(&new_layer, "menu_style.ini"));
                    assert_eq!(variables(&s, &layer), variables(&first, &new_layer));
                }
                let _ = std::fs::remove_dir_all(&d);
            }
            let _ = std::fs::remove_dir_all(&new);
        }
    }

    /// Smoother frame generation: off unless chosen, one choice with F10's, the player's variable first.
    #[test]
    fn smoother_frame_generation_is_the_players_choice_only() {
        assert_eq!((Settings::default().get("fg_queue"), fresh(None).get("fg_queue")), ("off", "off"));
        assert!(crate::profiles::PROFILES.iter().all(|p| p.values.iter().all(|(k, _)| *k != "fg_queue")));
        let (d, layer, mut s) = played("fg-queue", true, &[("frame_generation", "fsr 2x")]);
        let menu = layer.home.join("data").join("7952987A").join("menu_style.ini");
        let kept = || ini_values(&menu).remove("fg_present_queue");
        let variable = |s: &Settings, written: bool| {
            environment(s, &layer, written, "").into_iter().find(|(k, _)| k == "LARP_FG_PRESENT_QUEUE").map(|(_, v)| v)
        };
        assert_eq!(kept().as_deref(), Some("0"));
        // A launcher.ini of an earlier version names none, and starts none.
        std::fs::write(d.join("old.ini"), "frame_generation = fsr 2x\n").unwrap();
        assert_eq!(load_settings(&d.join("old.ini"), Some(&layer)).get("fg_queue"), "off");
        s.set("fg_queue", "on");
        write_as_play(&mut s, &layer);
        assert_eq!((kept().as_deref(), variable(&s, true), variable(&s, false).as_deref()), (Some("1"), None, Some("1")));
        s.set("extra", "LARP_FG_PRESENT_QUEUE=0");
        assert_eq!((variable(&s, true).as_deref(), variable(&s, false).as_deref()), (Some("0"), Some("0")));
        s.set("extra", "");
        // Off in F10 (no line), on there, and off here again after a start that failed.
        std::fs::write(&menu, "").unwrap();
        s = reopened(&s, &layer);
        assert_eq!(s.get("fg_queue"), "off");
        write_as_play(&mut s, &layer);
        set_ini_values(&menu, &vec![("fg_present_queue", "1".into())]).unwrap();
        s = reopened(&s, &layer);
        assert_eq!(s.get("fg_queue"), "on");
        s.set("fg_queue", "off");
        write_as_play(&mut s, &layer);
        assert_eq!((kept().as_deref(), reopened(&s, &layer).get("fg_queue")), (Some("0"), "off"));
        // Where it does something.
        for (choice, nvidia, applies) in [
            ("off", true, false), ("fsr 2x", false, true), ("mvfg 4x", false, true), ("dlss 2x", true, true), ("dlss 3x", false, true), ("xess 2x", false, false),
        ] {
            assert_eq!(fg_queue_applies(&fg_actual(choice, nvidia, None, true, true).0), applies, "{choice}");
        }
        assert!(!fg_queue_applies(&fg_actual("fsr 2x", false, None, true, false).0), "no upscaler");
        // Another program's dxgi.dll beside larp.exe.
        let bin = layer.exe.parent().unwrap();
        assert_eq!(other_dxgi(Some(&layer)), None);
        for dll in ["d3d12.dll", "dxgi.dll"] {
            std::fs::write(bin.join(dll), "x").unwrap();
            assert_eq!(other_dxgi(Some(&layer)), Some(dll));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The automatic texture limit that 1.0.12 saved as its default is off, in the launcher's file
    /// and the game's, and the game's log says so once; an amount of MB stays, and `auto` chosen since.
    #[test]
    fn the_automatic_texture_limit_that_was_the_default_is_off_once() {
        for in_game in ["default", "auto"] {
            let (d, layer, _) = played("texture-auto", true, &[]);
            let ini = d.join("launcher.ini");
            let file = layer.home.join("data").join("7952987A").join("settings.ini");
            let game = d.join("game").display().to_string();
            let held = || ini_values(&file).get("texture_memory").cloned().unwrap();
            let saved = |v: &str| std::fs::write(&ini, format!("game_dir = {game}\ntexture_memory = {v}\n")).unwrap();
            let open = || {
                let mut s = load_settings(&ini, Some(&layer));
                let base = s.clone();
                sync_from_game(&mut s, Some(&layer));
                (s, base)
            };

            saved("auto");
            set_ini_values(&file, &vec![("texture_memory", in_game.into())]).unwrap();
            // Opened and closed before the start, and opened again.
            let (mut s, mut base) = open();
            assert_eq!(s.get("texture_memory"), "off");
            keep(&mut s, &mut base, &ini).unwrap();
            let (mut s, mut base) = open();
            assert_eq!(s.get("texture_memory"), "off");
            write_as_play(&mut s, &layer);
            assert_eq!(held(), "default");
            assert!(texture_note(&mut s).is_some_and(|n| n.contains("off now")));
            keep(&mut s, &mut base, &ini).unwrap();
            let (mut s, mut base) = open();
            assert_eq!(texture_note(&mut s), None, "said once");
            assert_eq!(s.get("texture_memory"), "off");

            // Chosen since, here or in F10, it stays.
            s.set("texture_memory", "auto");
            write_as_play(&mut s, &layer);
            keep(&mut s, &mut base, &ini).unwrap();
            assert_eq!((held().as_str(), open().0.get("texture_memory")), ("auto", "auto"));
            let (mut s, mut base) = open();
            s.set("texture_memory", "off");
            write_as_play(&mut s, &layer);
            keep(&mut s, &mut base, &ini).unwrap();
            set_ini_values(&file, &vec![("texture_memory", "auto".into())]).unwrap();
            assert_eq!(open().0.get("texture_memory"), "auto");

            // A number that was saved stays.
            saved("800 MB");
            set_ini_values(&file, &vec![("texture_memory", "800 MB".into())]).unwrap();
            let (mut s, _) = open();
            write_as_play(&mut s, &layer);
            assert_eq!((s.get("texture_memory").to_owned(), held(), texture_note(&mut s)), ("800 MB".into(), "800 MB".into(), None));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// Under 2500 MB no streaming budget is kept on a card of 5 GB or more, or one not known,
    /// whether the launcher saved it or F10; the game's log says so once.
    #[test]
    fn a_saved_streaming_budget_too_low_for_the_card_is_automatic() {
        for (gb, kept) in [(4.0, true), (4.99, true), (5.0, false), (6.0, false), (8.0, false), (0.0, false)] {
            CARD_GB.set(gb);
            assert_eq!(stream_budgets().contains(&"2000"), kept, "{gb} GB");
            assert!(stream_budgets().starts_with(&["3500", "3000", "2500"]));
            let (d, layer, _) = played("budget-floor", true, &[]);
            let ini = d.join("launcher.ini");
            let menu = layer.home.join("data").join("7952987A").join("menu_style.ini");
            let game = d.join("game").display().to_string();
            let saved = |mb: &str| std::fs::write(&ini, format!("game_dir = {game}\nstream_budget = {mb}\n")).unwrap();
            let sent = |s: &Settings| arguments(s).windows(2).find(|a| a[0] == "--stream-budget").unwrap()[1].clone();

            saved("2000");
            let mut s = load_settings(&ini, Some(&layer));
            let mut base = s.clone();
            let want = if kept { "2000" } else { "auto" };
            assert_eq!((s.get("stream_budget"), sent(&s).as_str()), (want, want), "{gb} GB");
            // The window saves before the start, and may be closed and opened again before it.
            keep(&mut s, &mut base, &ini).unwrap();
            let mut s = load_settings(&ini, Some(&layer));
            let mut base = s.clone();
            write_as_play(&mut s, &layer);
            let note = budget_note(&mut s);
            assert_eq!(note.is_none(), kept, "{gb} GB");
            assert!(note.is_none_or(|n| n.contains("2000 MB was saved, auto is used") && n.contains("2500 MB")));
            keep(&mut s, &mut base, &ini).unwrap();
            let mut s = load_settings(&ini, Some(&layer));
            assert_eq!(s.get("stream_budget"), want);
            assert_eq!(budget_note(&mut s), None, "said once");

            // Lower still, which only a file edited by hand has: no more kept than 2000.
            saved("1500");
            assert_eq!(load_settings(&ini, Some(&layer)).get("stream_budget"), if kept { "1500" } else { "auto" });
            for mb in ["2500", "3000", "3500", "default", "auto"] {
                saved(mb);
                let mut s = load_settings(&ini, Some(&layer));
                assert_eq!(s.get("stream_budget"), mb, "{gb} GB");
                assert_eq!(budget_note(&mut s), None, "{gb} GB, {mb}");
            }

            // F10's own, which goes before the launcher's automatic one.
            for (mb, stays) in [("2000", kept), ("3000", true)] {
                saved("auto");
                let mut s = load_settings(&ini, Some(&layer));
                set_ini_values(&menu, &vec![("stream_budget", mb.into())]).unwrap();
                write_as_play(&mut s, &layer);
                assert_eq!(ini_values(&menu).get("stream_budget").is_some_and(|v| v == mb), stays, "{gb} GB, F10 {mb}");
                assert_eq!(budget_note(&mut s).is_none(), stays);
                write_as_play(&mut s, &layer);
                assert_eq!(budget_note(&mut s), None, "said once");
            }
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A small card starts lighter; any other, and one not known, as before. A launcher.ini that
    /// is there is not touched by it.
    #[test]
    fn a_new_install_goes_by_the_cards_memory() {
        let d = scratch("fresh-card");
        let layer = layer_in(&d, true, false);
        let mut reference = Settings::default();
        reference.apply_16gb(false);
        let on = |gb: f64| {
            CARD_GB.set(gb);
            fresh(Some(&layer))
        };
        for gb in [0.0, 7.0, 8.0, 16.0, 32.0] {
            assert_eq!(on(gb), reference, "{gb} GB");
        }
        let all = [
            ("sharpening", "0.4"), ("texture_detail", "2 levels down"), ("world_lod", "default"), ("simple_light", "on"),
        ];
        for (gb, mode, world) in [
            (6.0, "fsr performance", ["60%", "50%", "50%"]),
            (5.0, "fsr performance", ["60%", "50%", "50%"]),
            (4.0, "fsr ultra performance", ["40%", "25%", "25%"]),
        ] {
            let mut want = reference.clone();
            want.set("upscaler", mode);
            for (k, v) in all.into_iter().chain(["draw_scale", "crowd_density", "traffic_density"].into_iter().zip(world)) {
                want.set(k, v);
            }
            // Nothing else: FSR 3.1, 30 FPS, borderless, no frame generation, the automatic budget, Series S.
            assert_eq!(on(gb), want, "{gb} GB");
        }
        let ini = d.join("launcher.ini");
        std::fs::write(&ini, "frame_rate = 60\ntexture_detail = full\n").unwrap();
        let (mut seen, mut sent) = (Vec::new(), Vec::new());
        for gb in [0.0, 4.0, 6.0] {
            CARD_GB.set(gb);
            let s = load_settings(&ini, Some(&layer));
            let mut e = environment(&s, &layer, true, "");
            e.retain(|(k, _)| k != "LARP_SETTING_DEFAULTS");
            seen.push(s);
            sent.push(e);
        }
        assert!(seen.iter().all(|s| *s == seen[0]) && sent.iter().all(|e| *e == sent[0]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_reset_leaves_nothing_of_the_launchers_or_f10s_for_the_next_start() {
        for key in put_back() {
            assert!(CHANGED.iter().any(|(k, v)| *k == key && *v != fresh(None).get(key)), "{key}");
        }
        for reopen_first in [false, true] {
            let (d, layer, mut s) = played("reset-all", true, CHANGED);
            let (ini, menu) = all_changed_in_f10(&layer);
            let (old_ini, old_menu) = (std::fs::read(&ini).unwrap(), std::fs::read(&menu).unwrap());
            let saves = ini.with_file_name("saves");
            std::fs::create_dir_all(&saves).unwrap();
            std::fs::write(saves.join("slot"), "save").unwrap();
            if reopen_first {
                s = reopened(&s, &layer);
            }
            let language = larp_game::settings::SETTINGS.iter().find(|o| o.key == "language").unwrap().choices.last().unwrap().text;
            assert_eq!(reset(&mut s, Some(&layer)), Ok(2));
            assert!(!ini.exists() && !menu.exists());
            assert_eq!(std::fs::read(ini.with_file_name("settings.old1.ini")).unwrap(), old_ini);
            assert_eq!(std::fs::read(ini.with_file_name("menu_style.old1.ini")).unwrap(), old_menu);
            // Opened again, played, opened again and played again.
            for _ in 0..2 {
                s = reopened(&s, &layer);
                apply_keyboard(&s, &layer).unwrap();
                write_as_play(&mut s, &layer);
                assert_default(&ini, &layer);
                let mut new = fresh(Some(&layer));
                for key in put_back() {
                    assert_eq!(s.get(key), if key == "keyboard" { "custom" } else { new.get(key) }, "{key}");
                }
                assert_eq!(s.get("language"), language);
                let menu = ini_values(&menu);
                let mut lines: Vec<(&str, &str)> = menu.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                lines.sort_unstable();
                assert_eq!(lines, [("controls", "auto"), ("ds_triggers", "auto"), ("fg_present_queue", "0"), ("perf_overlay", "0"), ("prompts", "auto")]);
                // The variables and the command line are those of a new install.
                new.set("game_dir", s.get("game_dir"));
                assert_eq!(environment(&s, &layer, true, ""), environment(&new, &layer, true, ""));
                assert_eq!(arguments(&s), arguments(&new));
            }
            let keys = ini_values(&controls_ini(&layer));
            let key = |k: &str| keys.get(k).map(String::as_str);
            assert_eq!((key("jump"), key("profile"), key("sensitivity"), key("invert_y")), (Some("J"), Some("custom"), Some("1.0"), Some("0")));
            assert_eq!(std::fs::read_to_string(saves.join("slot")).unwrap(), "save");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn a_reset_that_cannot_set_a_file_aside_says_which_and_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let (d, layer, mut s) = played("reset-held", true, CHANGED);
        let (ini, menu) = all_changed_in_f10(&layer);
        s = reopened(&s, &layer);
        let (before, keys) = (s.clone(), std::fs::read(controls_ini(&layer)).unwrap());
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&menu).unwrap();
        let why = reset(&mut s, Some(&layer)).unwrap_err();
        assert!(why.contains("menu_style.ini"), "{why}");
        assert_eq!(s, before);
        assert!(ini.is_file() && menu.is_file() && !ini.with_file_name("settings.old1.ini").exists());
        assert_eq!(std::fs::read(controls_ini(&layer)).unwrap(), keys);
        drop(held);
        // Read-only is no hindrance, nor is a game folder not chosen yet.
        let mut only_read = std::fs::metadata(&ini).unwrap().permissions();
        only_read.set_readonly(true);
        std::fs::set_permissions(&ini, only_read.clone()).unwrap();
        s.set("game_dir", "");
        assert_eq!(reset(&mut s, Some(&layer)), Ok(2));
        assert_eq!((s.get("game_seen"), s.get("game_dir")), ("", ""));
        #[expect(clippy::permissions_set_readonly_false)]
        only_read.set_readonly(false);
        std::fs::set_permissions(ini.with_file_name("settings.old1.ini"), only_read).unwrap();
        // With no layer there are the launcher's own choices only.
        s.set("upscaler", "fsr quality");
        assert_eq!(reset(&mut s, None), Ok(0));
        assert_eq!(s.get("upscaler"), "fsr balanced");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The launcher's defaults that F10 is given are options and values of its own.
    #[test]
    fn f10_takes_the_launchers_defaults() {
        let d = scratch("setting-defaults");
        for (fsr, gb) in [(true, 0.0), (false, 0.0), (true, 6.0), (true, 4.0)] {
            CARD_GB.set(gb);
            let given = crate::profiles::decode(&setting_defaults(&layer_in(&d, fsr, false)));
            assert!(given.iter().any(|(k, v)| k == "upscaler" && v == if fsr { "fsr" } else { "off" }));
            assert!(given.iter().any(|(k, v)| k == "frame_rate" && v == "30"));
            for (k, v) in given {
                let row = larp_game::settings::SETTINGS.iter().find(|o| o.key == k).unwrap_or_else(|| panic!("{k}"));
                assert!(row.choices.iter().any(|c| c.text == v), "{k} = {v}");
            }
            let _ = std::fs::remove_dir_all(d.join("bin"));
        }
        for key in F10_HAS {
            assert!(crate::settings::DEFAULTS.iter().any(|(k, _)| k == key) && !crate::settings::RESET_KEEPS.contains(key), "{key}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The game's files after F10's "Restore built-in defaults", at the time `at`.
    fn restored_in_f10(ini: &Path, menu: &Path, layer: &Layer, at: &str) {
        let own = crate::profiles::decode(&setting_defaults(layer));
        let all: Values = larp_game::settings::SETTINGS
            .iter()
            .filter(|o| o.key != "language")
            .map(|o| (o.key, own.iter().find(|(k, _)| k == o.key).map_or("default", |(_, v)| v).to_owned()))
            .collect();
        set_ini_values(ini, &all).unwrap();
        std::fs::write(menu, format!("restored = {at}\nsee = 40\n")).unwrap();
        set_ini_values(&controls_ini(layer), &vec![("sensitivity", "1".into()), ("invert_y", "0".into())]).unwrap();
    }

    #[test]
    fn f10s_built_in_defaults_put_the_launchers_choices_back_too() {
        for fsr in [true, false] {
            let (d, layer, mut s) = played("reset-f10", fsr, CHANGED);
            let (ini, menu) = all_changed_in_f10(&layer);
            s = reopened(&s, &layer);
            write_as_play(&mut s, &layer);
            restored_in_f10(&ini, &menu, &layer, "1");
            for _ in 0..2 {
                s = reopened(&s, &layer);
                for key in F10_HAS {
                    assert_eq!(s.get(key), fresh(Some(&layer)).get(key), "{key}");
                }
                assert_eq!(s.get("keyboard"), "custom", "the keys stay");
                assert_eq!((s.get("audio_lock"), s.get("extra")), ("off", "LARP_X=1"), "F10 has neither");
                write_as_play(&mut s, &layer);
                assert_default(&ini, &layer);
                let menu = ini_values(&menu);
                for (key, default) in [("prompts", "auto"), ("controls", "auto"), ("ds_triggers", "auto"), ("perf_overlay", "0"), ("fg_present_queue", "0")] {
                    assert_eq!(menu.get(key).map_or(default, String::as_str), default, "{key}");
                }
                assert_eq!(arguments(&s)[4..], ["series-s", "--stream-budget", "auto"]);
                assert!(environment(&s, &layer, true, "").iter().all(|(n, _)| !n.starts_with("LARP_MOUSE_")));
            }
            // It counts once: what is chosen later stays.
            s.set("console", "series-x");
            s = reopened(&s, &layer);
            write_as_play(&mut s, &layer);
            assert_eq!(reopened(&s, &layer).get("console"), "series-x");
            // And what F10 changed after restoring again, in the same session, is taken.
            restored_in_f10(&ini, &menu, &layer, "2");
            set_ini_values(&ini, &vec![("frame_rate", "60".into()), ("upscaler_sharpening", "0.4".into())]).unwrap();
            s = reopened(&s, &layer);
            assert_eq!((s.get("console"), s.get("frame_rate"), s.get("sharpening")), ("series-s", "60", "0.4"));
            // An import is the player's choice, whatever was restored before it.
            s.set("console", "series-x");
            take_from_game(&mut s, Some(&layer));
            assert_eq!(s.get("console"), "series-x");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// F10 takes the line of a menu option at its default out: the launcher's older choice does
    /// not come back for it.
    #[test]
    fn a_menu_option_put_back_in_f10_stays_so() {
        let (d, layer, mut s) = played("menu-default", true, &[("prompts", "xbox"), ("input", "pad"), ("perf_panel", "on")]);
        let menu = layer.home.join("data").join("7952987A").join("menu_style.ini");
        std::fs::write(&menu, "see = 40\n").unwrap();
        s = reopened(&s, &layer);
        assert_eq!((s.get("prompts"), s.get("input"), s.get("perf_panel")), ("auto", "auto", "off"));
        write_as_play(&mut s, &layer);
        assert_eq!(ini_values(&menu).get("prompts").map(String::as_str), Some("auto"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_run_without_fsrs_files_does_not_become_the_choice() {
        let (d, layer, s) = played("without", false, &[("upscaler", "fsr quality"), ("frame_generation", "fsr 2x")]);
        let ini = ini_values(&layer.home.join("data").join("7952987A").join("settings.ini"));
        assert_eq!(ini.get("upscaler").map(String::as_str), Some("off"));
        let layer = layer_in(&d, true, false);
        let s = reopened(&s, &layer);
        assert_eq!((s.get("upscaler"), s.get("frame_generation")), ("fsr quality", "fsr 2x"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn dualsense_triggers_off_is_off_and_an_earlier_launchers_off_is_not() {
        let (d, layer, mut s) = played("triggers", true, &[("ds_triggers", "off")]);
        let ini = layer.home.join("data").join("7952987A").join("menu_style.ini");
        assert_eq!(ini_values(&ini).get("ds_triggers").map(String::as_str), Some("0"));
        assert_eq!(reopened(&s, &layer).get("ds_triggers"), "off");
        // F10's Automatic takes the line out.
        std::fs::write(&ini, "prompts = auto\r\n").unwrap();
        assert_eq!(reopened(&s, &layer).get("ds_triggers"), "on");
        // An earlier launcher's files: its "off" did nothing.
        set_ini_values(&ini, &vec![("ds_triggers", "0".into())]).unwrap();
        let old = s.text().lines().filter(|l| !l.starts_with("game_seen")).collect::<Vec<_>>().join("\n");
        s = Settings::parse(&old);
        sync_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("ds_triggers"), "on");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_keyboard_scheme_chosen_writes_the_profile_and_keeps_the_options() {
        let d = scratch("keyboard");
        let layer = layer_in(&d, true, false);
        let path = controls_ini(&layer);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "sensitivity = 0.25\r\nkeyboard_driving = 1\r\njump = J\r\nprofile = custom\r\n").unwrap();
        let mut s = Settings::default();
        assert_eq!(s.get("keyboard"), "classic");
        assert!(apply_keyboard(&s, &layer).unwrap());
        let t = std::fs::read_to_string(&path).unwrap();
        assert!(t.contains("sensitivity = 0.25") && t.contains("keyboard_driving = 1") && t.contains("profile = classic"), "{t}");
        assert!(!t.contains("jump"), "{t}");
        let kept = path.parent().unwrap().join("controls.custom.ini");
        assert!(kept.is_file());
        // Already Classic: nothing written.
        assert!(!apply_keyboard(&s, &layer).unwrap());
        // Another scheme over that one leaves the player's keys kept, and Custom has them back.
        std::fs::write(&path, "sensitivity = 0.5\r\njump = K\r\nprofile = other\r\n").unwrap();
        assert!(apply_keyboard(&s, &layer).unwrap());
        assert!(std::fs::read_to_string(&kept).unwrap().contains("jump = J"));
        s.set("keyboard", "custom");
        assert!(apply_keyboard(&s, &layer).unwrap());
        let t = std::fs::read_to_string(&path).unwrap();
        assert!(t.contains("jump = J") && t.contains("sensitivity = 0.5") && t.contains("profile = custom"), "{t}");
        // Darner's: the file is left alone, and its switch goes on.
        s.set("keyboard", "darner");
        assert!(!apply_keyboard(&s, &layer).unwrap());
        let (file, _) = menu_choices(&s, Some(&layer));
        assert!(file.contains(&("darner_mouse", "on".into())));
        let e = environment(&s, &layer, true, "x");
        assert!(!e.iter().any(|(n, _)| n == "LARP_MNK"));
        assert!(environment(&s, &layer, false, "x").iter().any(|(n, v)| n == "LARP_MNK" && v == "1"));
        assert!(e.iter().any(|(n, v)| n == "LARP_CONTROLS_INI" && *v == path.display().to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_custom_controls_file_in_ansi_or_utf16_keeps_its_keys() {
        let d = scratch("keyboard-encodings");
        let layer = layer_in(&d, true, false);
        let path = controls_ini(&layer);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut s = Settings::default();
        s.set("keyboard", "custom");
        // Notepad's "ANSI": "ñ" is the one byte 0xF1, not UTF-8.
        let ansi = b"; teclas de Mu\xF1oz\r\njump = J\r\nflashlight = L\r\nprofile = classic\r\n";
        std::fs::write(&path, ansi).unwrap();
        assert!(apply_keyboard(&s, &layer).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"; teclas de Mu\xF1oz\r\njump = J\r\nflashlight = L\r\nprofile = custom\r\n");
        // UTF-16 with its mark (Notepad's "Unicode"): kept so, keys and comment as they were.
        let text = "; Configuração\r\njump = J\r\nprofile = classic\r\n";
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        std::fs::write(&path, &utf16).unwrap();
        assert!(apply_keyboard(&s, &layer).unwrap());
        let back = std::fs::read(&path).unwrap();
        assert_eq!(read_ini(&path).unwrap(), ("; Configuração\r\njump = J\r\nprofile = custom\r\n".to_owned(), IniEncoding::Utf16Le));
        assert_eq!(&back[..2], &[0xFF, 0xFE]);
        // A file that cannot be read is an error, and nothing is written over it.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(apply_keyboard(&s, &layer).is_err());
        assert!(set_ini_values(&path, &vec![("profile", "custom".into())]).is_err());
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_older_launcher_file_keeps_darners_scheme() {
        assert_eq!(Settings::parse("darner_mouse = on\r\n").get("keyboard"), "darner");
        assert_eq!(Settings::parse("darner_mouse = off\r\n").get("keyboard"), "classic");
        assert_eq!(Settings::parse("darner_mouse = on\r\nkeyboard = modern\r\n").get("keyboard"), "modern");
    }
}

#[cfg(test)]
mod frame_generation_tests {
    use super::{Values, fg_actual, fg_label, fg_remapped, frame_generation_on};

    /// With an NVIDIA card every choice is written as picked (this PC's own card does not
    /// matter: `nvidia` is given).
    #[test]
    fn every_picker_choice_names_its_generator_and_factor() {
        for generator in ["dlss", "mvfg", "fsr"] {
            for factor in &["2x", "3x", "4x"] {
                let mut file = Values::new();
                frame_generation_on(&mut file, &format!("{generator} {factor}"), true);
                assert_eq!(file, [("frame_generator", generator.to_owned()), ("frame_generation", (*factor).to_owned())]);
            }
        }
        for choice in ["off", "xess 2x", "anything"] {
            let mut file = Values::new();
            frame_generation_on(&mut file, choice, true);
            assert_eq!(file, [("frame_generation", "off".to_owned())], "{choice}");
        }
    }

    /// Without one, DLSS's frame generation cannot run: 2x goes to FSR, 3x and 4x to motion
    /// vectors, which run on any card.
    #[test]
    fn dlss_choices_fall_back_on_a_card_without_it() {
        for (choice, generator, factor) in [("dlss 2x", "fsr", "2x"), ("dlss 3x", "mvfg", "3x"), ("dlss 4x", "mvfg", "4x")] {
            let mut file = Values::new();
            frame_generation_on(&mut file, choice, false);
            assert_eq!(file, [("frame_generator", generator.to_owned()), ("frame_generation", factor.to_owned())], "{choice}");
        }
    }

    #[test]
    fn requested_is_never_rewritten_to_actual() {
        // DLSS on a card without it, FSR/XeSS past what they make, XeSS with
        // no runtime, any FG with no layer upscaler: actual + reason named.
        let cases = [
            ("dlss 2x", false, Some(false), true, true, "fsr 2x"),
            ("dlss 4x", false, Some(false), true, true, "mvfg 4x"),
            ("dlss 4x", true, Some(false), true, true, "dlss 4x"),
            ("fsr 4x", false, Some(false), true, true, "fsr 2x"),
            ("xess 4x", false, Some(false), true, true, "xess 2x"),
            ("xess 4x", false, Some(true), true, true, "xess 4x"),
            ("xess 4x", false, None, true, true, "xess 4x"),
            ("xess 2x", false, Some(false), false, true, "off"),
            ("mvfg 3x", false, Some(false), true, false, "off"),
            ("mvfg 3x", false, Some(false), true, true, "mvfg 3x"),
            ("off", false, Some(false), false, false, "off"),
        ];
        for (choice, nvidia, intel, runtime, upscaler, actual) in cases {
            let (got, reason) = fg_actual(choice, nvidia, intel, runtime, upscaler);
            assert_eq!(got, actual, "{choice}");
            assert_eq!(reason.is_some(), got != choice, "{choice}: {reason:?}");
        }
        assert_eq!(fg_label("dlss 4x"), "DLSS 4\u{d7}");
    }

    /// A choice that will not run as picked is the one passed to the
    /// game for disclosure; a choice that runs as picked is not.
    #[test]
    fn remapped_choices_are_the_ones_disclosed() {
        assert!(fg_remapped("dlss 2x", false, false, true));
        assert!(fg_remapped("dlss 4x", false, false, true));
        assert!(!fg_remapped("dlss 2x", true, false, true));
        assert!(fg_remapped("xess 3x", false, false, true));
        assert!(!fg_remapped("xess 3x", false, true, true));
        assert!(fg_remapped("fsr 2x", false, false, false));
        assert!(fg_remapped("mvfg 3x", false, false, false));
        assert!(!fg_remapped("fsr 2x", false, false, true));
        assert!(!fg_remapped("mvfg 4x", false, false, true));
        assert!(!fg_remapped("off", false, false, false));
    }
}

#[cfg(test)]
mod xess_upscaler_tests {
    use super::{menu_choices, mode_of};
    use crate::settings::Settings;

    #[test]
    fn a_xess_choice_without_the_runtime_is_the_same_mode_by_fsr_or_nothing() {
        assert_eq!(mode_of("xess quality", "xess "), Some("quality"));
        let mut s = Settings::parse("");
        s.set("upscaler", "xess quality");
        let (file, _) = menu_choices(&s, None);
        assert!(file.contains(&("upscaler", "off".to_owned())), "{file:?}");
    }
}

#[cfg(test)]
mod world_load_tests {
    use super::{WORLD_LOAD, menu_choices};
    use crate::settings::Settings;

    #[test]
    fn the_world_load_is_written_only_where_a_choice_was_made() {
        let mut s = Settings::default();
        let (file, _) = menu_choices(&s, None);
        for (key, _) in WORLD_LOAD {
            assert!(!file.iter().any(|(k, _)| k == key), "{key} is `keep`: the title's own stays");
        }
        s.set("draw_scale", "60%");
        s.set("crowd_density", "50%");
        let (file, _) = menu_choices(&s, None);
        assert!(file.contains(&("draw_scale", "60%".to_owned())));
        assert!(file.contains(&("crowd_density", "50%".to_owned())));
        assert!(!file.iter().any(|(k, _)| *k == "traffic_density"));
    }
}
