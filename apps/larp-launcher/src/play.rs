//! PLAY: the choices as the game's own files take them (`settings.ini`, `menu_style.ini` in the
//! title's data folder), the environment `larp.exe` is started with, and the start.

use std::path::Path;

use crate::paths::{GAME_EXE, Layer};
use crate::settings::Settings;

pub fn has_fsr(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| l.bin.join("fsr").join("amd_fidelityfx_loader_dx12.dll").is_file())
}

/// HelixSR's FSR 4 beside AMD's files (`bin\helixsr-fsr`, made by the Get it button): the folder.
pub fn helix_fsr_dir(layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    let dir = layer?.bin.join("helixsr-fsr");
    ["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_upscaler_dx12.dll", "amd_fidelityfx_upscaler_dx12.amd.dll"]
        .iter()
        .all(|n| dir.join(n).is_file())
        .then_some(dir)
}

pub fn has_dlss(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| l.bin.join("dlss").join("nvngx_dlss.dll").is_file())
}

/// HelixSR's DLSS (`bin\helixsr\helixsr.dll`, the HelixSR folder its setup built on this PC; not
/// in the package: neither its license nor NVIDIA's network allow that): NGX's exports, so the
/// layer runs DLSS through it on cards without NVIDIA's (`LARP_NGX_CORE`).
pub fn helixsr_dll(layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    layer.map(|l| l.bin.join("helixsr").join("helixsr.dll")).filter(|p| p.is_file())
}

/// HelixSR's Preset K (`bin\helixsr\k`, built by its setup with `--preset-k`): NVIDIA's DLSS 4
/// transformer network, its own DLL beside its shaders and weights; chosen by `dlss_model = k` in
/// place of the Model E network of `helixsr_dll`.
pub fn helixsr_k_dll(layer: Option<&Layer>) -> Option<std::path::PathBuf> {
    let k = layer?.bin.join("helixsr").join("k");
    let built = ["helixsr.dll", "helixsr_modelk_kernels.pak", "helixsr_modelk_weights.bin"]
        .iter()
        .all(|n| std::fs::metadata(k.join(n)).is_ok_and(|m| m.is_file() && m.len() > 0));
    built.then(|| k.join("helixsr.dll"))
}

/// NVIDIA's DLSS can run: its DLL fetched and an NVIDIA card in the PC. The DLL stays in `bin\dlss`
/// after a card change; on another card it cannot run and must not stand in HelixSR's way.
pub fn nvidia_dlss(layer: Option<&Layer>) -> bool {
    has_dlss(layer) && crate::system::has_nvidia()
}

/// DLSS can run: NVIDIA's (see [`nvidia_dlss`]), or HelixSR's.
pub fn dlss_runs(layer: Option<&Layer>) -> bool {
    nvidia_dlss(layer) || helixsr_dll(layer).is_some()
}

/// Start a fresh install on the reference profile. An existing file, even
/// a partial one, is a user's choice. F10 changes still sync at startup.
pub fn load_settings(path: &Path, layer: Option<&Layer>) -> Settings {
    let mut s = Settings::load(path);
    if !path.is_file() {
        s.apply_16gb(dlss_runs(layer));
    }
    s
}

/// Intel's XeSS upscaler (`bin\xess\libxess.dll`), apart from its frame generation ([`has_xess`]).
pub fn has_xess_sr(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| l.bin.join("xess").join("libxess.dll").is_file())
}

pub fn has_xess(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| l.bin.join("xess").join("libxess_fg.dll").is_file() && l.bin.join("xess").join("libxell.dll").is_file())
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

pub fn has_agility(layer: Option<&Layer>) -> bool {
    layer.is_some_and(|l| l.bin.join("D3D12").join("D3D12Core.dll").is_file())
}

/// An ordered list of `key = value` choices.
pub type Values = Vec<(&'static str, String)>;

fn mode_of(upscaler: &str, prefix: &str) -> Option<&'static str> {
    let mode = upscaler.strip_prefix(prefix)?;
    ["native", "quality", "balanced", "performance"].into_iter().find(|m| *m == mode)
}

fn frame_generation(file: &mut Values, choice: &str) {
    frame_generation_on(file, choice, crate::system::has_nvidia());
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
    // The F10 menu keeps its own switch in the same file and applies it over LARP_MNK: the
    // launcher's choice goes there too.
    file.push(("darner_mouse", if s.get("keyboard") == "darner" { "on" } else { "off" }.into()));
    file.push(("borderless", if s.get("window_mode") == "windowed" { "off" } else { "on" }.into()));
    menu.push(("prompts", s.get("prompts").into()));
    menu.push(("controls", s.get("input").into()));
    menu.push(("ds_triggers", if s.on("ds_triggers") { "1" } else { "0" }.into()));
    let meter = match s.get("perf_panel") {
        "compact" => "compact",
        "on" => "1",
        _ => "0",
    };
    menu.push(("perf_overlay", meter.into()));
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
    if profile != "custom" && lines.iter().any(|l| is_key(l)) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::copy(&path, dir.join(format!("controls.before-{profile}.ini")));
        }
        lines.retain(|l| !is_key(l));
    }
    let mut out = lines.join("\r\n");
    if !out.is_empty() {
        out.push_str("\r\n");
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::paths::write_whole(&path, encode_ini(&out, encoding))?;
    set_ini_values(&path, &vec![("profile", profile.to_owned())])?;
    Ok(true)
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

/// What the game's own files hold of the launcher's choices ([`menu_choices`] in reverse): a
/// change made in the F10 menu, which writes them while the game runs, is taken into `s`, so
/// that the launcher shows it and PLAY does not write it back over. A value the launcher has no
/// choice for (a sharpening of 0.3, an upscaler mode of ultra performance) leaves the launcher's
/// own. `default` in the world's load is `keep`, so that a profile's value does not come back;
/// in the options PS5 Pro holds it is no choice of the player's, and they stay held. Intel XeSS
/// frame generation, which the game's files do not hold, stays while they say the game's own is
/// off. The keys changed, in order.
pub fn sync_from_game(s: &mut Settings, layer: Option<&Layer>) -> Vec<&'static str> {
    let Some(layer) = layer else { return Vec::new() };
    let Some(id) = crate::paths::title_id(s.get("game_dir")) else { return Vec::new() };
    let data = layer.home.join("data").join(id);
    let file = ini_values(&data.join("settings.ini"));
    let menu = ini_values(&data.join("menu_style.ini"));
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
    if let Some(v) = get(&file, "language") {
        put(s, "language", if v == "default" { "auto".to_owned() } else { v.to_owned() });
    }
    if let Some(v) = get(&file, "resolution") {
        put(s, "resolution", v.to_owned());
    }
    if let Some(v) = get(&file, "frame_rate").filter(|v| matches!(*v, "30" | "40" | "60")) {
        put(s, "frame_rate", v.to_owned());
    }
    if s.get("world_lod") != "keep" && let Some(v) = get(&file, "lod_scale") {
        put(s, "world_lod", if matches!(v, "0.5" | "default") { v } else { "keep" }.to_owned());
    }
    match (get(&file, "upscaler"), get(&file, "upscaler_mode")) {
        (Some(up @ ("fsr" | "dlss")), Some(mode)) if mode_of(&format!("x {mode}"), "x ").is_some() => {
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
        (Some(n @ ("2x" | "3x" | "4x")), Some(g @ ("fsr" | "dlss" | "mvfg"))) if g == "mvfg" || n == "2x" => {
            put(s, "frame_generation", format!("{g} {n}"));
        }
        // FSR makes one picture to each frame whatever the factor (the F10 row's own note), so
        // the menu's FSR 3× or 4× is the launcher's FSR 2×. Left out, the launcher's older choice
        // stayed and was written over the menu's at the next start.
        (Some("3x" | "4x"), Some("fsr")) => put(s, "frame_generation", "fsr 2x".to_owned()),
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
            let controls = ini_values(&controls_ini(layer));
            let profile = match get(&controls, "profile") {
                Some(p @ ("classic" | "modern" | "custom")) => p.to_owned(),
                // A file with no profile line reads as Classic PC (the layer's default) unless it binds keys.
                _ if controls.keys().all(|k| CONTROL_OPTIONS.contains(&k.as_str())) => "classic".to_owned(),
                _ => "custom".to_owned(),
            };
            put(s, "keyboard", profile);
        }
        _ => {}
    }
    match get(&file, "borderless") {
        Some("off") => put(s, "window_mode", "windowed".to_owned()),
        Some("on") if s.get("window_mode") == "windowed" => put(s, "window_mode", "borderless".to_owned()),
        _ => {}
    }
    if let Some(v) = get(&menu, "prompts").filter(|v| matches!(*v, "xbox" | "auto" | "playstation" | "keys")) {
        put(s, "prompts", v.to_owned());
    }
    if let Some(v) = get(&menu, "controls").filter(|v| matches!(*v, "auto" | "mnk" | "pad")) {
        put(s, "input", v.to_owned());
    }
    match get(&menu, "ds_triggers") {
        Some("1") => put(s, "ds_triggers", "on".to_owned()),
        Some("0") => put(s, "ds_triggers", "off".to_owned()),
        _ => {}
    }
    match get(&menu, "perf_overlay") {
        Some("0") => put(s, "perf_panel", "off".to_owned()),
        Some("compact" | "mini") => put(s, "perf_panel", "compact".to_owned()),
        Some("1") => put(s, "perf_panel", "on".to_owned()),
        _ => {}
    }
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
    set(&mut e, "LARP_GAME_DIR", s.get("game_dir").trim().to_owned());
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
    if let Some(factor) = xess_factor(s.get("frame_generation"))
        && has_xess(Some(layer))
    {
        set(&mut e, "LARP_XESS_FG", factor.into());
    }
    if has_xess(Some(layer)) || has_xess_sr(Some(layer)) {
        set(&mut e, "LARP_XESS_PATH", bin.join("xess").display().to_string());
    }
    if has_fsr(Some(layer)) {
        // HelixSR's folder lists its FSR 4 first, so it is what runs unless a version is named.
        let folder = helix_fsr_dir(Some(layer)).filter(|_| s.get("fsr_version") == "helix");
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
            ("draw_scale", "LARP_DRAW_SCALE"),
            ("crowd_density", "LARP_CROWD_DENSITY"),
            ("traffic_density", "LARP_TRAFFIC_DENSITY"),
            ("first_person", "LARP_FIRST_PERSON"),
            ("display_mode", "LARP_DISPLAY_MODE"),
            ("prompts", "LARP_PROMPTS"),
            ("controls", "LARP_CONTROLS"),
            ("ds_triggers", "LARP_DS_TRIGGERS"),
            ("perf_overlay", "LARP_PERF_OVERLAY"),
        ];
        for (k, v) in file.iter().chain(menu.iter()) {
            if *k == "upscaler_mode" {
                let scale = match v.as_str() {
                    "native" => "1",
                    "quality" => "0.667",
                    "balanced" => "0.58",
                    "performance" => "0.5",
                    _ => continue,
                };
                set(&mut e, "LARP_UPSCALER_SCALE", scale.into());
                continue;
            }
            if v != "default"
                && let Some((_, name)) = names.iter().find(|(n, _)| n == k)
            {
                set(&mut e, name, v.clone());
            }
        }
    }
    set(&mut e, "LARP_MNK", if s.get("keyboard") == "darner" { "1" } else { "0" }.into());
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
    // The probes lit softly by the light on screen in place of their trace, on cards running without
    // ray tracing; the layer ignores it where ray tracing is used.
    if s.on("simple_light") {
        set(&mut e, "LARP_SCREEN_PROBES_LIGHT", "simple".into());
    }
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
    e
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
    a
}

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
/// The game's process: `larp.exe` is the game itself (it starts no other), so it ends when the
/// game does.
pub fn start(s: &Settings, layer: &Layer) -> anyhow::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    for d in ["data", "cache", "logs"] {
        std::fs::create_dir_all(layer.home.join(d))?;
    }
    apply_keyboard(s, layer)?;
    let id = crate::paths::title_id(s.get("game_dir"));
    if let Some(id) = &id {
        let (file, menu) = menu_choices(s, Some(layer));
        let data = layer.home.join("data").join(id);
        set_ini_values(&data.join("settings.ini"), &file)?;
        set_ini_values(&data.join("menu_style.ini"), &menu)?;
    }
    let env = environment(s, layer, id.is_some(), &crate::paths::stamp_now());
    let logs = layer.home.join("logs");
    let err = std::fs::File::create(logs.join("play.log"))?;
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
    let game = cmd.spawn()?;
    crate::paths::game_started(game.id());
    Ok(game)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn layer_in(dir: &Path, fsr: bool, dlss: bool) -> Layer {
        let bin = dir.join("bin");
        if fsr {
            std::fs::create_dir_all(bin.join("fsr")).unwrap();
            std::fs::write(bin.join("fsr").join("amd_fidelityfx_loader_dx12.dll"), b"x").unwrap();
        }
        if dlss {
            std::fs::create_dir_all(bin.join("dlss")).unwrap();
            std::fs::write(bin.join("dlss").join("nvngx_dlss.dll"), b"x").unwrap();
        }
        Layer { exe: bin.join("larp.exe"), bin, replace: None, home: dir.to_path_buf() }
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
        std::fs::write(&dll, b"x").unwrap();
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
        std::fs::write(&dll, b"x").unwrap();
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
        std::fs::write(helixsr.join("helixsr.dll"), b"x").unwrap();
        let core = |s: &Settings| {
            environment(s, &layer, true, "20260101-000000").into_iter().find(|(n, _)| n == "LARP_NGX_CORE").map(|(_, v)| v)
        };
        let model_e = Some(helixsr.join("helixsr.dll").display().to_string());
        // Chosen, not built (its DLL without its weights): Model E.
        s.set("dlss_model", "k");
        std::fs::write(k.join("helixsr.dll"), b"x").unwrap();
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
        std::fs::write(xess.join("libxess_fg.dll"), b"x").unwrap();
        std::fs::write(xess.join("libxell.dll"), b"x").unwrap();
        let e = environment(&s, &layer_in(&d, true, false), true, "20260101-000000");
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("LARP_XESS_FG"), Some("3"));
        assert_eq!(get("LARP_XESS_PATH"), Some(xess.display().to_string().as_str()));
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
        std::fs::write(hx.join("helixsr.dll"), b"x").unwrap();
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
        assert!(arguments(&reference).ends_with(&["--stream-budget".into(), "auto".into()]));
        assert_eq!(fresh.get("stream_budget"), "auto");
        assert!(arguments(&fresh).ends_with(&["--stream-budget".into(), "auto".into()]));
        assert!(arguments(&Settings::parse("stream_budget = 2500\n")).ends_with(&["--stream-budget".into(), "2500".into()]));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn simple_lighting_is_off_by_default_and_asks_for_the_simple_light() {
        let d = scratch("simple-light");
        let layer = layer_in(&d, true, false);
        for (ini, on) in [("", false), ("simple_light = on\n", true)] {
            let env = environment(&Settings::parse(ini), &layer, true, "");
            assert_eq!(env.contains(&("LARP_SCREEN_PROBES_LIGHT".into(), "simple".into())), on, "{ini}");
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
        // An older file's switch for the intro movie, which nothing reads: not sent.
        let old = Settings::parse("skip_intro = on\r\n");
        for files_written in [false, true] {
            for env in [environment(&s, &layer, files_written, ""), environment(&old, &layer, files_written, "")] {
                for key in ["LARP_DSTORAGE_WORKERS", "LARP_PIPELINE_BACKGROUND_THREADS", "LARP_SKIP_INTRO"] {
                    assert!(!env.iter().any(|(k, _)| k == key), "{key}");
                }
            }
        }
        s.set("extra", "LARP_DSTORAGE_WORKERS=4; LARP_PIPELINE_BACKGROUND_THREADS=3");
        let env = environment(&s, &layer, true, "");
        assert!(env.contains(&("LARP_DSTORAGE_WORKERS".into(), "4".into())));
        assert!(env.contains(&("LARP_PIPELINE_BACKGROUND_THREADS".into(), "3".into())));
        let _ = std::fs::remove_dir_all(&dir);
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
        // Darner's mouse and keyboard is off by default: the built-in one (Classic PC) is the keyboard.
        assert_eq!(get("LARP_MNK"), Some("0"));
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
        // FSR at 3× or 4× in the menu: FSR 2×, what it makes, not the launcher's older choice.
        s.set("frame_generation", "mvfg 3x");
        set_ini_values(&data.join("settings.ini"), &vec![("frame_generator", "fsr".into()), ("frame_generation", "4x".into())])
            .unwrap();
        sync_from_game(&mut s, Some(&layer));
        assert_eq!(s.get("frame_generation"), "fsr 2x");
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
        assert!(path.parent().unwrap().join("controls.before-classic.ini").is_file());
        // Already Classic: nothing written.
        assert!(!apply_keyboard(&s, &layer).unwrap());
        // Darner's: the file is left alone, and its switch goes on.
        s.set("keyboard", "darner");
        assert!(!apply_keyboard(&s, &layer).unwrap());
        let (file, _) = menu_choices(&s, Some(&layer));
        assert!(file.contains(&("darner_mouse", "on".into())));
        let e = environment(&s, &layer, true, "x");
        assert!(e.iter().any(|(n, v)| n == "LARP_MNK" && v == "1"));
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
    use super::{Values, frame_generation_on};

    /// With an NVIDIA card every choice is written as picked (this PC's own card does not
    /// matter: `nvidia` is given).
    #[test]
    fn every_picker_choice_names_its_generator_and_factor() {
        for generator in ["dlss", "mvfg", "fsr"] {
            let factors: &[&str] = if generator == "fsr" { &["2x"] } else { &["2x", "3x", "4x"] };
            for factor in factors {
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
