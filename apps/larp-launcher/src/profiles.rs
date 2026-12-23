//! The quality profiles of the Quality page, and the "recommend for this PC" rules.
//!
//! A profile is one row of [`PROFILES`]: a name, a tooltip (both text keys) and the launcher
//! settings it sets. Adding a profile is one more row. Nothing outside a row's keys is touched,
//! so frame generation, language, paths, key bindings and every other personal choice stay.
//!
//! Two values depend on the PC, so a row names them by a token that [`resolve`] turns into
//! a value for the host:
//! - `upscaler`: `@<mode>` is that mode of the upscaler available here (DLSS on an NVIDIA card
//!   that has it, or the family already chosen if it still runs; else FSR; else XeSS); with no
//!   upscaler at all the upscaler lines are left out;
//! - `texture_detail`: never fuller than the card's memory allows (a level down under 9 GB,
//!   two under 7 GB, one when unknown).
//!
//! A profile is how fast the game runs. How it looks is the console, a choice of its own that no
//! profile touches: Series S, Series X, or [`PS5_PRO`], a Series X with the PS5 Pro graphics
//! preset the title has in its files. Its lamps' shadows are held at the Series X's
//! ([`PS5_PRO_HELD`]), and on a card without ray queries its other ray-traced options too: they
//! go to the title's `settings.ini` and are recorded in the launcher key `title_options`
//! (`key=value;...`), so that leaving that console takes back exactly those (the value `default`)
//! and no other key of the file.
//!
//! For players and maintainers: `docs/launcher-profiles.md`.

use crate::settings::Settings;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Id {
    Optimized,
    Balanced,
    High,
}

pub struct Profile {
    pub id: Id,
    /// Text keys: the button's label and its tooltip.
    pub name: &'static str,
    pub tip: &'static str,
    /// The icon of the button (Segoe MDL2).
    pub glyph: &'static str,
    pub values: &'static [(&'static str, &'static str)],
}

/// Optimized trades picture for speed; Balanced is the default's own look with a lighter
/// world; High Quality is a farther draw distance at the sharpest upscaler mode.
pub const PROFILES: &[Profile] = &[
    Profile {
        id: Id::Optimized,
        name: "prof_optimized",
        tip: "prof_optimized_tip",
        glyph: "\u{e945}",
        values: &[
            ("upscaler", "@performance"),
            ("fsr_version", "newest"),
            ("sharpening", "0.4"),
            ("frame_rate", "60"),
            ("texture_detail", "1 level down"),
            ("stream_budget", "auto"),
            ("world_lod", "default"),
            ("draw_scale", "60%"),
            ("crowd_density", "50%"),
            ("traffic_density", "50%"),
            ("simple_light", "on"),
        ],
    },
    Profile {
        id: Id::Balanced,
        name: "prof_balanced",
        tip: "prof_balanced_tip",
        glyph: "\u{e9d9}",
        values: &[
            ("upscaler", "@balanced"),
            ("fsr_version", "newest"),
            ("sharpening", "0.2"),
            ("frame_rate", "40"),
            ("texture_detail", "full"),
            ("stream_budget", "auto"),
            ("world_lod", "default"),
            ("draw_scale", "80%"),
            ("crowd_density", "65%"),
            ("traffic_density", "65%"),
            ("simple_light", "off"),
        ],
    },
    Profile {
        id: Id::High,
        name: "prof_high",
        tip: "prof_high_tip",
        glyph: "\u{e735}",
        values: &[
            ("upscaler", "@native"),
            ("fsr_version", "newest"),
            ("sharpening", "0.2"),
            ("frame_rate", "60"),
            ("texture_detail", "full"),
            ("stream_budget", "auto"),
            ("world_lod", "default"),
            ("draw_scale", "125%"),
            ("crowd_density", "100%"),
            ("traffic_density", "100%"),
            ("simple_light", "off"),
        ],
    },
];

/// The console value for the title's own PS5 Pro graphics (`larp.exe run --console ps5-pro`).
pub const PS5_PRO: &str = "ps5-pro";
/// What of that preset is held at the Series X's values on every card: the lamps' ray-traced
/// shadows. No Xbox runs them, and this executable's are unfinished (their denoiser sums nine
/// samples without dividing, and the lighting reads its packed result as a plain one: bands and
/// blocks), so the lamps keep their shadow maps, at the quality the Series X gives them.
pub const PS5_PRO_HELD: &[(&str, &str)] = &[("rt_local_shadows", "low"), ("local_shadow_quality", "high")];
/// What else it sets above the Series X's that needs ray queries, at the Series X's values: for a
/// card without them, where those shadows would be missing.
pub const PS5_PRO_NO_RT: &[(&str, &str)] = &[
    ("bvh_quality", "high"),
    ("rt_directional_shadows", "low"),
    ("rt_lod_light_shadows", "off"),
];

pub fn profile(id: Id) -> &'static Profile {
    PROFILES.iter().find(|p| p.id == id).expect("every id has a row")
}

/// What the PC can run, as far as a profile cares.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host {
    /// An NVIDIA card is in the PC.
    pub nvidia: bool,
    /// DLSS can run (NVIDIA's DLL, or HelixSR's), FSR's DLLs are there, XeSS's runtime is there.
    pub dlss: bool,
    pub fsr: bool,
    pub xess: bool,
    /// The card's memory in GB; 0 when not known.
    pub vram_gb: f64,
    /// The card has ray queries (by its name: NVIDIA RTX, AMD RX 6000 and later, Intel Arc B).
    pub rt: bool,
}

const MODES: [&str; 4] = ["native", "quality", "balanced", "performance"];

fn family_of(upscaler: &str) -> Option<&'static str> {
    ["dlss", "fsr", "xess"].into_iter().find(|f| upscaler.strip_prefix(f).is_some_and(|r| r.starts_with(' ')))
}

fn runs(host: &Host, family: &str) -> bool {
    match family {
        "dlss" => host.dlss,
        "fsr" => host.fsr,
        "xess" => host.xess,
        _ => false,
    }
}

/// The upscaler family a profile uses on this host: DLSS on an NVIDIA card that has it, else
/// the one chosen now if it still runs (a HelixSR DLSS on a Radeon stays), else FSR, else what
/// is left.
pub fn family(s: &Settings, host: &Host) -> Option<&'static str> {
    if host.nvidia && host.dlss {
        return Some("dlss");
    }
    if let Some(f) = family_of(s.get("upscaler")).filter(|f| runs(host, f)) {
        return Some(f);
    }
    ["fsr", "dlss", "xess"].into_iter().find(|f| runs(host, f))
}

pub(crate) fn texture_rank(v: &str) -> u8 {
    match v {
        "1 level down" => 1,
        "2 levels down" => 2,
        _ => 0,
    }
}

/// The least a card of `vram_gb` should take off the textures (AURIX's memory tiers: under 9 GB
/// a level, under 7 GB two; unknown is taken as 8 GB, since smaller textures are safe on a
/// bigger card and full ones are not on a smaller).
pub(crate) fn texture_floor(vram_gb: f64) -> u8 {
    if !vram_gb.is_finite() || vram_gb <= 0.0 {
        1 // Unknown: same conservative tier as an 8 GB card.
    } else if vram_gb < 7.0 {
        2
    } else if vram_gb < 9.0 {
        1
    } else {
        0
    }
}

fn texture_text(rank: u8) -> &'static str {
    ["full", "1 level down", "2 levels down"][rank.min(2) as usize]
}

/// The values `profile` sets on this host, in the row's order. `s` tells which upscaler family
/// is in use now.
pub fn resolve(p: &Profile, s: &Settings, host: &Host) -> Vec<(&'static str, String)> {
    let family = family(s, host);
    let mut out = Vec::new();
    for &(key, value) in p.values {
        match key {
            "upscaler" => {
                if let (Some(f), Some(mode)) = (family, value.strip_prefix('@')) {
                    out.push((key, format!("{f} {mode}")));
                }
            }
            // FSR's own version choice; DLSS and XeSS have none of it. HelixSR's FSR 4 stays where it
            // is chosen: "newest" is FSR 3.1 on the cards it is for.
            "fsr_version" => {
                if family == Some("fsr") && s.get("fsr_version") != "helix" {
                    out.push((key, value.to_owned()));
                }
            }
            "sharpening" => {
                if family.is_some() {
                    out.push((key, value.to_owned()));
                }
            }
            "texture_detail" => out.push((key, texture_text(texture_rank(value).max(texture_floor(host.vram_gb))).to_owned())),
            _ => out.push((key, value.to_owned())),
        }
    }
    out
}

/// The title's own options a console sets beside its preset.
pub fn console_title(console: &str, host: &Host) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    if console == PS5_PRO {
        out.extend(PS5_PRO_HELD);
        if !host.rt {
            out.extend(PS5_PRO_NO_RT);
        }
    }
    out
}

/// Every title option a console sets (the only keys of `settings.ini` this module ever writes).
pub fn title_keys() -> Vec<&'static str> {
    PS5_PRO_HELD.iter().chain(PS5_PRO_NO_RT).map(|(k, _)| *k).collect()
}

/// `key=value;key=value`, the form of the launcher key `title_options`.
pub fn encode(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";")
}

pub fn decode(text: &str) -> Vec<(String, String)> {
    text.split(';').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).collect()
}

/// The profile whose values `s` holds on this host, or `None` (Custom).
pub fn detect(s: &Settings, host: &Host) -> Option<Id> {
    PROFILES.iter().find(|p| resolve(p, s, host).iter().all(|(k, v)| s.get(k) == v)).map(|p| p.id)
}

/// Sets the profile's values and nothing else.
pub fn apply(s: &mut Settings, id: Id, host: &Host) {
    for (k, v) in resolve(profile(id), s, host) {
        s.set(k, v);
    }
}

/// Sets the console and nothing else; returns the title options the one before had set that this
/// one does not (the caller puts `default` back for them in `settings.ini`).
pub fn set_console(s: &mut Settings, console: &str, host: &Host) -> Vec<String> {
    let new = console_title(console, host);
    let gone = decode(s.get("title_options")).into_iter().map(|(k, _)| k).filter(|k| !new.iter().any(|(n, _)| n == k)).collect();
    s.set("console", console);
    s.set("title_options", encode(&new));
    gone
}

/// The card is known now: PS5 Pro was chosen before it was, or on another card. `None` when its
/// options for ray queries are as this card needs them; nothing else is touched, so an option the
/// player changed since stays theirs.
pub fn settle(s: &mut Settings, host: &Host) -> Option<Vec<String>> {
    if s.get("console") != PS5_PRO {
        return None;
    }
    let is_rt = |k: &str| PS5_PRO_NO_RT.iter().any(|(n, _)| *n == k);
    let have = decode(s.get("title_options"));
    if have.iter().any(|(k, _)| is_rt(k)) != host.rt {
        return None;
    }
    let (gone, mut kept): (Vec<_>, Vec<_>) = have.into_iter().partition(|(k, _)| is_rt(k));
    if !host.rt {
        kept.extend(PS5_PRO_NO_RT.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
    }
    let kept: Vec<(&str, &str)> = kept.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    s.set("title_options", encode(&kept));
    Some(gone.into_iter().map(|(k, _)| k).collect())
}

// ---------------------------------------------------------------------------------------------
// Recommend for this PC: by specs, not by a benchmark.

/// What is read of the PC.
#[derive(Clone, Debug)]
pub struct Pc {
    pub gpu: String,
    pub vram_gb: f64,
    pub ram_gb: f64,
    pub cores: u32,
    pub threads: u32,
    pub screen_h: u32,
}

impl Pc {
    pub fn of(hw: &crate::system::Hardware) -> Pc {
        Pc { gpu: hw.gpu.clone(), vram_gb: hw.vram_gb, ram_gb: hw.ram_gb, cores: hw.cpu_cores, threads: hw.cpu_threads, screen_h: hw.screen_h }
    }
}

/// The recommendation: a profile, the changes made to its values for this PC, and the text keys
/// of the reasons (the first is the profile's own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advice {
    pub profile: Id,
    pub why: Vec<&'static str>,
    /// Values set over the profile's (key, value).
    pub tweaks: Vec<(&'static str, String)>,
}

/// A processor of six cores or fewer: what the title's recording threads (six or eight, then
/// the layer's own) run short of. Unknown (0) counts as strong.
fn weak_cpu(pc: &Pc) -> bool {
    let n = cores(pc);
    n > 0 && n <= 6
}

/// The physical cores; half the logical processors when Windows gave only those.
fn cores(pc: &Pc) -> u32 {
    if pc.cores > 0 { pc.cores } else { pc.threads / 2 }
}

/// CPU headroom for the title's own crowd/traffic density: eight physical
/// cores and sixteen threads or more, with the RAM the far world is kept
/// in. Density is simulation and draw load, so the processor (not the card)
/// is the axis; unknown counts (0) are not headroom. This only ever feeds
/// an opt-in offer below: nothing is raised by itself.
pub fn cpu_headroom(pc: &Pc) -> bool {
    cores(pc) >= 8 && pc.threads >= 16 && pc.ram_gb >= 16.0
}

/// The opt-in restoration the recommendation offers on a PC with CPU
/// headroom: crowd and traffic back at 100%, the title's own density,
/// instead of the Balanced profile's 65% cut. Empty where there is no
/// headroom, or where the advised profile is Optimized (a deliberate light
/// profile for a small card or weak PC is not overridden; the pickers still
/// offer 100% by hand). The recommendation dialog/strip shows the change
/// (e.g. Pedestrians: 65% -> 100%) and applies nothing until accepted.
pub fn density_restoration(pc: &Pc, advised: Id) -> Vec<(&'static str, String)> {
    if advised == Id::Optimized || !cpu_headroom(pc) {
        return Vec::new();
    }
    vec![
        ("crowd_density", "100%".to_owned()),
        ("traffic_density", "100%".to_owned()),
    ]
}

fn lighter(p: Id) -> Id {
    match p {
        Id::High => Id::Balanced,
        _ => Id::Optimized,
    }
}

/// The rules, in order; the first that fits gives the profile. Memory of the card is the main
/// axis (the title is memory-bound first), the processor the second (it is the frame's limit
/// on every card), then RAM caps what the first two allow.
pub fn advise(pc: &Pc) -> Advice {
    let g = pc.gpu.to_ascii_uppercase();
    let v = pc.vram_gb;
    let (mut id, mut why) = if !v.is_finite() || v <= 0.0 || g.trim() == "?" || g.trim().is_empty() {
        (Id::Balanced, vec!["rec_unknown"])
    } else if v < 7.0 {
        (Id::Optimized, vec!["rec_small_card"])
    } else if v < 9.0 {
        if weak_cpu(pc) { (Id::Optimized, vec!["rec_8gb_weak_cpu"]) } else { (Id::Balanced, vec!["rec_8gb"]) }
    } else if v < 15.0 {
        if weak_cpu(pc) { (Id::Optimized, vec!["rec_mid_weak_cpu"]) } else { (Id::Balanced, vec!["rec_mid"]) }
    } else if cores(pc) >= 8 && pc.ram_gb >= 24.0 {
        (Id::High, vec!["rec_big"])
    } else {
        (Id::Balanced, vec!["rec_big_limited"])
    };
    // The RAM the far world, people and cars are kept in (AURIX's rule).
    if pc.ram_gb > 0.0 && pc.ram_gb < 16.0 {
        let l = lighter(id);
        if l != id || id == Id::Optimized {
            id = l;
            why.push("rec_ram");
        }
    } else if pc.ram_gb > 0.0 && pc.ram_gb < 24.0 && id == Id::High {
        id = Id::Balanced;
        why.push("rec_ram");
    }
    let mut tweaks = Vec::new();
    if crate::system::no_mesh_shaders(&g) {
        // Cards that draw mesh programs as compute: the frame rate they reach is the lower one,
        // an even 30 is what the earlier suggestion gave them too.
        tweaks.push(("frame_rate", "30".to_owned()));
        why.push("rec_no_mesh");
        if id == Id::High {
            id = Id::Balanced;
        }
    }
    if pc.screen_h >= 2160 {
        why.push("rec_4k");
    }
    Advice { profile: id, why, tweaks }
}

/// The values the recommendation sets: the profile's (resolved for the host), the PC's tweaks,
/// at 2160 lines or more the upscaler one mode lighter, and the console: Series X with High
/// Quality (a card of 15 GB or more), else Series S. PS5 Pro is a look, not a matter of specs:
/// never suggested, and left where it was chosen if the card has the memory.
pub fn advised_values(pc: &Pc, s: &Settings, host: &Host) -> (Advice, Vec<(&'static str, String)>) {
    let advice = advise(pc);
    let mut values = resolve(profile(advice.profile), s, host);
    if pc.screen_h >= 2160
        && let Some(slot) = values.iter_mut().find(|(k, _)| *k == "upscaler")
        && let Some((family, mode)) = slot.1.split_once(' ')
        && let Some(i) = MODES.iter().position(|m| *m == mode)
    {
        slot.1 = format!("{family} {}", MODES[(i + 1).min(MODES.len() - 1)]);
    }
    for (k, v) in &advice.tweaks {
        match values.iter_mut().find(|(key, _)| key == k) {
            Some(slot) => slot.1 = v.clone(),
            None => values.push((k, v.clone())),
        }
    }
    // Quality restoration, opt-in: with CPU headroom the recommendation
    // offers the title's own crowd/traffic (100%) over the profile's cut.
    // Shown as a change in the dialog/strip; never applied silently here
    // beyond what accepting the recommendation already means.
    for (k, v) in density_restoration(pc, advice.profile) {
        match values.iter_mut().find(|(key, _)| *key == k) {
            Some(slot) => slot.1 = v,
            None => values.push((k, v)),
        }
    }
    if s.get("console") != PS5_PRO || pc.vram_gb < 15.0 {
        values.push(("console", if advice.profile == Id::High { "series-x" } else { "series-s" }.to_owned()));
    }
    (advice, values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(vram: f64) -> Host {
        Host { nvidia: false, dlss: false, fsr: true, xess: false, vram_gb: vram, rt: false }
    }

    fn pc(gpu: &str, vram: f64, ram: f64, cores: u32, h: u32) -> Pc {
        Pc { gpu: gpu.into(), vram_gb: vram, ram_gb: ram, cores, threads: cores * 2, screen_h: h }
    }

    fn allowed(key: &str, value: &str) -> bool {
        let one = |list: &[&str]| list.contains(&value);
        match key {
            "console" => one(&["series-s", "series-x", PS5_PRO]),
            "upscaler" => value.split_once(' ').is_some_and(|(f, m)| ["dlss", "fsr", "xess"].contains(&f) && MODES.contains(&m)),
            "fsr_version" => one(&["newest", "3.1"]),
            "sharpening" => one(&["default", "off", "0.2", "0.4", "0.6", "0.8", "1"]),
            "frame_rate" => one(&["30", "40", "60"]),
            "texture_detail" => one(&["full", "1 level down", "2 levels down"]),
            "stream_budget" => one(&["auto", "default", "3500", "3000", "2500", "2000"]),
            "world_lod" => one(&["keep", "default", "0.5"]),
            "simple_light" => one(&["on", "off"]),
            "draw_scale" => crate::settings::DRAW_STEPS.contains(&value),
            "crowd_density" | "traffic_density" => crate::settings::DENSITY_STEPS.contains(&value),
            _ => false,
        }
    }

    #[test]
    fn every_row_names_known_options_with_valid_values() {
        for p in PROFILES {
            let mut seen = Vec::new();
            for &(key, value) in p.values {
                assert!(crate::settings::DEFAULTS.iter().any(|(k, _)| *k == key), "{key} is not a launcher option");
                assert!(!seen.contains(&key), "{key} twice in {}", p.name);
                seen.push(key);
                let ok = if key == "upscaler" {
                    value.starts_with('@') && MODES.contains(&&value[1..])
                } else {
                    allowed(key, value)
                };
                assert!(ok, "{}: {key} = {value}", p.name);
            }
            // Personal choices are never in a profile.
            for key in ["console", "frame_generation", "language", "game_dir", "keyboard", "resolution", "window_mode", "input", "extra"] {
                assert!(!seen.contains(&key), "{key} must stay the player's");
            }
        }
        // Resolved, on every kind of host, the values are valid too.
        for h in [host(0.0), host(6.0), host(8.0), host(12.0), host(16.0), Host { nvidia: true, dlss: true, ..host(24.0) }] {
            for p in PROFILES {
                for (k, v) in resolve(p, &Settings::default(), &h) {
                    assert!(allowed(k, &v), "{}: {k} = {v}", p.name);
                }
            }
        }
    }

    #[test]
    fn applying_a_profile_is_detected_as_that_profile() {
        for h in [host(0.0), host(8.0), host(16.0), Host { nvidia: true, dlss: true, ..host(12.0) }, Host { fsr: false, ..host(8.0) }] {
            for p in PROFILES {
                let mut s = Settings::default();
                apply(&mut s, p.id, &h);
                assert_eq!(detect(&s, &h), Some(p.id), "{} on {h:?}", p.name);
            }
        }
    }

    #[test]
    fn the_profiles_differ_from_each_other() {
        let h = host(16.0);
        let sets: Vec<_> = PROFILES.iter().map(|p| resolve(p, &Settings::default(), &h)).collect();
        for i in 0..sets.len() {
            for j in i + 1..sets.len() {
                assert_ne!(sets[i], sets[j]);
            }
        }
    }

    #[test]
    fn one_changed_value_is_custom() {
        let h = host(16.0);
        for p in PROFILES {
            let want = resolve(p, &Settings::default(), &h);
            for (key, _) in &want {
                let mut s = Settings::default();
                apply(&mut s, p.id, &h);
                let other = if s.get(key) == "xx" { "yy" } else { "xx" };
                s.set(key, other);
                assert_eq!(detect(&s, &h), None, "{}: {key}", p.name);
            }
        }
        assert_eq!(detect(&Settings::default(), &h), None, "a new file's defaults are no profile");
    }

    #[test]
    fn unrelated_keys_survive() {
        let h = Host { nvidia: true, dlss: true, ..host(16.0) };
        let mut s = Settings::default();
        let personal = [
            ("frame_generation", "mvfg 2x"), ("language", "pt-BR"), ("game_dir", "D:\\Games\\x"), ("keyboard", "modern"),
            ("resolution", "2560x1440"), ("window_mode", "fullscreen"), ("exposure", "0.5"), ("extra", "LARP_X=1"),
            ("recording_threads", "7"), ("dlss_model", "k"), ("mouse_sens", "1.5"),
        ];
        for (k, v) in personal {
            s.set(k, v);
        }
        let before = s.clone();
        for p in PROFILES {
            apply(&mut s, p.id, &h);
            for (k, v) in personal {
                assert_eq!(s.get(k), v, "{} changed {k}", p.name);
            }
        }
        // And only the row's keys changed at all.
        let mut t = before.clone();
        apply(&mut t, Id::Optimized, &h);
        let keys: Vec<_> = profile(Id::Optimized).values.iter().map(|v| v.0).collect();
        for (k, _) in crate::settings::DEFAULTS {
            if !keys.contains(k) {
                assert_eq!(t.get(k), before.get(k), "{k}");
            }
        }
    }

    #[test]
    fn the_upscaler_follows_what_the_host_has() {
        let mut s = Settings::default();
        // No upscaler runs: its lines are left alone, the rest is applied.
        let none = Host { fsr: false, ..host(8.0) };
        s.set("upscaler", "game taa");
        apply(&mut s, Id::Optimized, &none);
        assert_eq!(s.get("upscaler"), "game taa");
        assert_eq!(s.get("sharpening"), "0.2");
        assert_eq!(s.get("draw_scale"), "60%");
        // FSR where no DLSS; DLSS on an NVIDIA card that has it.
        let mut s = Settings::default();
        apply(&mut s, Id::High, &host(8.0));
        assert_eq!(s.get("upscaler"), "fsr native");
        let mut s = Settings::default();
        apply(&mut s, Id::High, &Host { nvidia: true, dlss: true, ..host(8.0) });
        assert_eq!(s.get("upscaler"), "dlss native");
        // A HelixSR DLSS chosen on a Radeon stays DLSS; it is not forced to FSR.
        let mut s = Settings::default();
        s.set("upscaler", "dlss quality");
        apply(&mut s, Id::Balanced, &Host { dlss: true, ..host(8.0) });
        assert_eq!(s.get("upscaler"), "dlss balanced");
        // A DLSS choice with no DLSS here becomes FSR.
        let mut s = Settings::default();
        s.set("upscaler", "dlss quality");
        apply(&mut s, Id::Balanced, &host(8.0));
        assert_eq!(s.get("upscaler"), "fsr balanced");
    }

    #[test]
    fn the_host_limits_textures() {
        for (vram, detail) in [(16.0, "full"), (8.0, "1 level down"), (6.0, "2 levels down"), (0.0, "1 level down")] {
            let mut s = Settings::default();
            apply(&mut s, Id::Balanced, &host(vram));
            assert_eq!(s.get("texture_detail"), detail, "{vram} GB");
        }
    }

    /// The console and the profile are two choices: neither changes the other, in any order.
    #[test]
    fn console_and_profile_do_not_touch_each_other() {
        let h = host(16.0);
        for console in ["series-s", "series-x", PS5_PRO] {
            for p in PROFILES {
                let (mut a, mut b) = (Settings::default(), Settings::default());
                set_console(&mut a, console, &h);
                apply(&mut a, p.id, &h);
                apply(&mut b, p.id, &h);
                set_console(&mut b, console, &h);
                assert_eq!(a, b, "{} and {console}", p.name);
                assert_eq!((a.get("console"), detect(&a, &h)), (console, Some(p.id)));
                assert_eq!(a.get("title_options").is_empty(), console != PS5_PRO);
            }
        }
    }

    #[test]
    fn leaving_ps5_pro_takes_back_what_it_set() {
        // A card with ray queries: only the lamps' shadows are held.
        let mut s = Settings::default();
        assert!(set_console(&mut s, PS5_PRO, &host_rt(16.0)).is_empty());
        assert_eq!(s.get("title_options"), encode(PS5_PRO_HELD));
        assert_eq!(set_console(&mut s, "series-x", &host_rt(16.0)).len(), PS5_PRO_HELD.len());
        // One without: the ray-traced options held, and taken back after.
        assert!(set_console(&mut s, PS5_PRO, &host(16.0)).is_empty());
        assert_eq!(decode(s.get("title_options")).len(), title_keys().len());
        // One the player changed since is theirs (no longer in the record) and stays.
        s.set("title_options", encode(&console_title(PS5_PRO, &host(16.0))[1..]));
        let gone = set_console(&mut s, "series-x", &host(16.0));
        assert_eq!((gone.len(), s.get("title_options")), (title_keys().len() - 1, ""));
        assert!(!gone.contains(&PS5_PRO_HELD[0].0.to_owned()));
        assert!(set_console(&mut s, "series-s", &host(16.0)).is_empty());
    }

    #[test]
    fn the_card_known_later_changes_only_what_hangs_on_it() {
        let (rt, no) = (host_rt(16.0), host(16.0));
        // Chosen before the card was known: its ray-traced options are given back.
        let mut s = Settings::default();
        set_console(&mut s, PS5_PRO, &no);
        assert_eq!(settle(&mut s, &no), None);
        assert_eq!(settle(&mut s, &rt).map(|g| g.len()), Some(PS5_PRO_NO_RT.len()));
        assert_eq!(s.get("title_options"), encode(PS5_PRO_HELD));
        assert_eq!(settle(&mut s, &rt), None);
        // The player took the lamps' shadows over in F10: a later start leaves them.
        s.set("title_options", encode(&PS5_PRO_HELD[1..]));
        assert_eq!(settle(&mut s.clone(), &rt), None);
        // Another card without ray queries: held now, and still not the player's.
        assert_eq!(settle(&mut s, &no), Some(Vec::new()));
        assert!(s.get("title_options").contains("bvh_quality=high") && !s.get("title_options").contains("rt_local_shadows"));
        s.set("console", "series-x");
        assert_eq!(settle(&mut s, &rt), None);
    }

    /// The names and tooltips must carry the quality cost, and keep carrying it if a row's
    /// values change: a profile that cuts must say so where it is picked, not only in docs.
    /// Display text only — ids, keys and stored values are unchanged, so existing
    /// `launcher.ini` files detect exactly as before.
    #[test]
    fn profile_names_and_tips_state_the_quality_cost() {
        use crate::texts::{Lang, text};
        let en = |k: &str| text(Lang::En, k);
        assert!(en("prof_optimized").contains("picture cuts"), "{}", en("prof_optimized"));
        assert!(en("prof_balanced").contains("smaller world"), "{}", en("prof_balanced"));
        assert!(en("prof_high").contains("heaviest"), "{}", en("prof_high"));
        for (tip, needles) in [
            ("prof_optimized_tip", &["Performance", "60%", "50%", "one level down"][..]),
            ("prof_balanced_tip", &["80%", "65%", "9 GB"][..]),
            ("prof_high_tip", &["125%", "100%", "9 GB", "console"][..]),
            ("prof_ps5pro_tip", &["lamp shadows always", "without ray tracing"][..]),
            ("beta_profile_note", &["quality-cutting", "FSR 3.1", "Model E", "async compute off"][..]),
        ] {
            for needle in needles {
                assert!(en(tip).contains(needle), "{tip} must disclose {needle:?}: {}", en(tip));
            }
        }
        // Every number a tooltip claims is the row's own value, so the two cannot drift apart.
        for p in PROFILES {
            for &(key, value) in p.values {
                if key.ends_with("_scale") || key.ends_with("_density") {
                    assert!(en(p.tip).contains(value), "{}: {key} = {value} not in its tooltip", p.name);
                }
            }
        }
    }

    fn values(pc: &Pc, h: &Host) -> Vec<(&'static str, String)> {
        advised_values(pc, &Settings::default(), h).1
    }

    fn value<'a>(v: &'a [(&'static str, String)], key: &str) -> &'a str {
        v.iter().find(|(k, _)| *k == key).map_or("", |(_, v)| v.as_str())
    }

    #[test]
    fn typical_pcs() {
        // RX 5700 XT, 8 GB, six cores, 1080p: Optimized, an even 30 (no mesh shaders).
        let p = pc("AMD Radeon RX 5700 XT", 8.0, 16.0, 6, 1080);
        let a = advise(&p);
        assert_eq!(a.profile, Id::Optimized);
        let v = values(&p, &host(8.0));
        assert_eq!(value(&v, "frame_rate"), "30");
        assert_eq!(value(&v, "upscaler"), "fsr performance");
        assert_eq!(value(&v, "texture_detail"), "1 level down");
        // The same card with eight cores and 32 GB: Balanced.
        assert_eq!(advise(&pc("AMD Radeon RX 5700 XT", 8.0, 32.0, 8, 1080)).profile, Id::Balanced);
        // RX 9070 XT class, 16 GB, 1440p, eight cores, 32 GB RAM: High Quality, Series X.
        let p = pc("AMD Radeon RX 9070 XT", 16.0, 32.0, 8, 1440);
        assert_eq!(advise(&p).profile, Id::High);
        let v = values(&p, &host(16.0));
        assert_eq!(value(&v, "console"), "series-x");
        assert_eq!(value(&v, "upscaler"), "fsr native");
        assert_eq!(value(&v, "frame_rate"), "60");
        // A 32 GB card at 4K with a very strong PC: the same, the upscaler a mode lighter.
        let p = pc("NVIDIA GeForce RTX 5090", 32.0, 64.0, 16, 2160);
        let h = Host { nvidia: true, dlss: true, ..host(32.0) };
        assert_eq!(advise(&p).profile, Id::High);
        assert_eq!(value(&values(&p, &h), "upscaler"), "dlss quality");
        // PS5 Pro chosen by the player is left alone, but not on a card too small for a Series X.
        let mut s = Settings::default();
        s.set("console", PS5_PRO);
        assert_eq!(value(&advised_values(&p, &s, &h).1, "console"), "");
        assert_eq!(value(&advised_values(&pc("x", 8.0, 32.0, 8, 1080), &s, &host(8.0)).1, "console"), "series-s");
        // A 6 GB card: Optimized, textures two levels down.
        let p = pc("NVIDIA GeForce RTX 2060", 6.0, 16.0, 8, 1080);
        assert_eq!(advise(&p).profile, Id::Optimized);
        assert_eq!(value(&values(&p, &host(6.0)), "texture_detail"), "2 levels down");
        // A 12 GB card with a good processor: Balanced.
        assert_eq!(advise(&pc("AMD Radeon RX 6700 XT", 12.0, 32.0, 8, 1440)).profile, Id::Balanced);
        // An unknown card: Balanced, nothing else said.
        let a = advise(&pc("?", 0.0, 16.0, 8, 1080));
        assert_eq!((a.profile, a.why.as_slice()), (Id::Balanced, ["rec_unknown"].as_slice()));
        // Little RAM lightens it a step; a big card with 16 GB of RAM is not High.
        assert_eq!(advise(&pc("AMD Radeon RX 9070 XT", 16.0, 16.0, 8, 1440)).profile, Id::Balanced);
        assert_eq!(advise(&pc("AMD Radeon RX 6700 XT", 12.0, 12.0, 8, 1080)).profile, Id::Optimized);
    }

    /// The title's option table of `larp-game`: (choices as text, when).
    fn title_option(key: &str) -> Option<(Vec<String>, String)> {
        let src = include_str!("../../../crates/larp-game/src/settings.rs");
        let at = src.find(&format!("untested(\"{key}\"")).or_else(|| src.find(&format!("key: \"{key}\",")))?;
        let end = src[at..].find("When::").map(|i| at + i)?;
        let def = &src[at..end];
        let when: String = src[end + 6..].chars().take_while(|c| c.is_alphabetic()).collect();
        let choices = if def.contains("QUALITY") {
            ["low", "medium", "high", "ultra"].map(String::from).to_vec()
        } else if def.contains("SWITCH") {
            ["off", "on"].map(String::from).to_vec()
        } else {
            def.split("c(\"").skip(1).filter_map(|s| s.split('"').next()).map(String::from).collect()
        };
        Some((choices, when))
    }

    #[test]
    fn every_title_option_exists_in_the_title_options_with_a_valid_value() {
        for &(key, value) in PS5_PRO_HELD.iter().chain(PS5_PRO_NO_RT) {
            let (choices, _) = title_option(key).unwrap_or_else(|| panic!("{key} is not an option of larp-game"));
            assert!(choices.iter().any(|c| c == value), "{key} = {value} not in {choices:?}");
        }
    }

    fn host_rt(vram: f64) -> Host {
        Host { rt: true, ..host(vram) }
    }

    #[test]
    fn ray_queries_by_the_card_name() {
        for (name, rt) in [
            ("NVIDIA GeForce RTX 4060", true), ("NVIDIA GeForce GTX 1660", false), ("AMD Radeon RX 9070 XT", true),
            ("AMD Radeon RX 6700 XT", true), ("AMD Radeon RX 5700 XT", false), ("AMD Radeon RX 580", false),
            ("AMD Radeon AI PRO R9700", true), ("Intel(R) Arc(TM) B580 Graphics", true), ("Intel(R) Arc(TM) A770", false), ("?", false),
        ] {
            assert_eq!(crate::system::ray_queries(name), rt, "{name}");
        }
    }
    #[test]
    fn density_restoration_needs_cpu_headroom_and_is_opt_in_shaped() {
        // 8 GB card, strong CPU: Balanced advised, density restored to title.
        let strong = pc("RX 5700 XT", 8.0, 32.0, 8, 1080);
        assert!(cpu_headroom(&strong));
        let (advice, values) = advised_values(&strong, &Settings::default(), &host(8.0));
        assert_eq!(advice.profile, Id::Balanced);
        for k in ["crowd_density", "traffic_density"] {
            assert_eq!(values.iter().find(|(key, _)| *key == k).map(|(_, v)| v.as_str()), Some("100%"), "{k}");
        }
        // No CPU headroom leaves the *selected* row alone: six cores select
        // Optimized (50%); seven select Balanced (65%) but do not qualify for restoration.
        for (cores, expected_profile, density) in [(6, Id::Optimized, "50%"), (7, Id::Balanced, "65%")] {
            let weak = pc("RX 5700 XT", 8.0, 32.0, cores, 1080);
            assert!(!cpu_headroom(&weak));
            let (advice, values) = advised_values(&weak, &Settings::default(), &host(8.0));
            assert_eq!(advice.profile, expected_profile);
            for k in ["crowd_density", "traffic_density"] {
                assert_eq!(values.iter().find(|(key, _)| *key == k).map(|(_, v)| v.as_str()), Some(density), "{cores} cores: {k}");
            }
        }
        // Optimized (small card) is never overridden, however strong the CPU.
        assert!(density_restoration(&strong, Id::Optimized).is_empty());
        let small = pc("RX 5600 XT", 6.0, 32.0, 8, 1080);
        let (advice, values) = advised_values(&small, &Settings::default(), &host(6.0));
        assert_eq!(advice.profile, Id::Optimized);
        assert_eq!(
            values.iter().find(|(k, _)| *k == "crowd_density").map(|(_, v)| v.as_str()),
            Some("50%")
        );
        // Unknown CPU/RAM is not headroom.
        assert!(!cpu_headroom(&pc("?", 8.0, 0.0, 0, 1080)));
        assert!(!cpu_headroom(&pc("RX 5700 XT", 8.0, 8.0, 8, 1080)));
    }

    #[test]
    fn the_texture_floor_at_its_tier_edges() {
        for unknown in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(texture_floor(unknown), 1);
        }
        // Under 7 GB two levels down, under 9 one, 9 and over full; unknown (0, or a nonsense
        // negative) is taken as a small card, never as a big one.
        for (vram, floor) in [(6.0, 2), (6.99, 2), (7.0, 1), (8.0, 1), (8.99, 1), (9.0, 0), (12.0, 0), (16.0, 0), (0.0, 1), (-1.0, 1)] {
            assert_eq!(texture_floor(vram), floor, "{vram} GB");
        }
        assert_eq!((texture_rank("full"), texture_rank("1 level down"), texture_rank("2 levels down"), texture_rank("banana")), (0, 1, 2, 0));
        assert_eq!((texture_text(0), texture_text(1), texture_text(2), texture_text(9)), ("full", "1 level down", "2 levels down", "2 levels down"));
        // A profile's textures are lowered to the card's floor, never raised past the row:
        // Optimized on a big card keeps its level down, Balanced on a 6 GB card takes two.
        let detail = |id: Id, vram: f64| {
            resolve(profile(id), &Settings::default(), &host(vram)).into_iter().find(|(k, _)| *k == "texture_detail").map(|(_, v)| v).unwrap()
        };
        assert_eq!(detail(Id::Optimized, 16.0), "1 level down");
        assert_eq!(detail(Id::Balanced, 6.0), "2 levels down");
        assert_eq!(detail(Id::High, 8.0), "1 level down");
        assert_eq!(detail(Id::Balanced, 9.0), "full");
        assert_eq!(detail(Id::High, 0.0), "1 level down");
    }

    #[test]
    fn the_upscaler_family_is_resolved_in_order() {
        let chosen = |upscaler: &str| {
            let mut s = Settings::default();
            s.set("upscaler", upscaler);
            s
        };
        // DLSS on an NVIDIA card that has it, whatever was chosen before.
        assert_eq!(family(&chosen("fsr quality"), &Host { nvidia: true, dlss: true, ..host(8.0) }), Some("dlss"));
        // An NVIDIA card without DLSS here falls through to what runs.
        assert_eq!(family(&chosen("dlss quality"), &Host { nvidia: true, ..host(8.0) }), Some("fsr"));
        // Else the family already chosen, where it still runs: a HelixSR DLSS on a Radeon, an
        // XeSS beside FSR, FSR beside DLSS — none is switched for another that also runs.
        assert_eq!(family(&chosen("dlss quality"), &Host { dlss: true, ..host(8.0) }), Some("dlss"));
        assert_eq!(family(&chosen("xess quality"), &Host { xess: true, ..host(8.0) }), Some("xess"));
        assert_eq!(family(&chosen("fsr quality"), &Host { dlss: true, xess: true, ..host(8.0) }), Some("fsr"));
        // A choice that cannot run here (or the title's own) takes what is left, FSR first.
        assert_eq!(family(&chosen("dlss quality"), &host(8.0)), Some("fsr"));
        assert_eq!(family(&chosen("game taa"), &Host { fsr: false, dlss: true, xess: true, ..host(8.0) }), Some("dlss"));
        assert_eq!(family(&chosen("game taa"), &Host { fsr: false, xess: true, ..host(8.0) }), Some("xess"));
        assert_eq!(family(&chosen("game taa"), &Host { fsr: false, ..host(8.0) }), None);
        // A malformed choice names no family: no mode, a longer word, capitals.
        for bad in ["fsr", "fsrx balanced", "FSR balanced", "dlss", ""] {
            assert_eq!(family_of(bad), None, "{bad}");
            assert_eq!(family(&chosen(bad), &host(8.0)), Some("fsr"), "{bad}");
        }
        assert_eq!(family_of("xess quality"), Some("xess"));
    }

    #[test]
    fn resolving_without_an_upscaler_leaves_its_lines_out() {
        let none = Host { fsr: false, ..host(8.0) };
        let keys: Vec<&str> = resolve(profile(Id::Optimized), &Settings::default(), &none).iter().map(|(k, _)| *k).collect();
        for key in ["upscaler", "fsr_version", "sharpening"] {
            assert!(!keys.contains(&key), "{key} has nothing to set it on");
        }
        for key in ["texture_detail", "draw_scale", "frame_rate"] {
            assert!(keys.contains(&key), "{key} is still the profile's");
        }
        // FSR's version is FSR's alone: DLSS and XeSS resolutions carry no such line, and a
        // chosen HelixSR FSR 4 is not put back to the row's version.
        for h in [Host { nvidia: true, dlss: true, ..host(8.0) }, Host { fsr: false, xess: true, ..host(8.0) }] {
            let keys: Vec<&str> = resolve(profile(Id::Balanced), &Settings::default(), &h).iter().map(|(k, _)| *k).collect();
            assert!(!keys.contains(&"fsr_version"), "{h:?}");
            assert!(keys.contains(&"sharpening"), "{h:?}");
        }
        let mut s = Settings::default();
        s.set("fsr_version", "helix");
        assert!(!resolve(profile(Id::Balanced), &s, &host(8.0)).iter().any(|(k, _)| *k == "fsr_version"));
        apply(&mut s, Id::Balanced, &host(8.0));
        assert_eq!(s.get("fsr_version"), "helix");
    }

    #[test]
    fn title_options_encode_and_decode_whole() {
        assert_eq!(encode(&[]), "");
        assert_eq!(decode(""), Vec::<(String, String)>::new());
        assert_eq!(
            decode("a=1;;b = 2 ; stray ;c=x=y"),
            [("a", "1"), ("b", "2"), ("c", "x=y")].map(|(k, v)| (k.to_owned(), v.to_owned()))
        );
        for pairs in [PS5_PRO_HELD, PS5_PRO_NO_RT] {
            let back: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            assert_eq!(decode(&encode(pairs)), back);
        }
        // Leaving PS5 Pro for a console nobody named still takes back what it set.
        let mut s = Settings::default();
        set_console(&mut s, PS5_PRO, &host(16.0));
        let gone = set_console(&mut s, "series-z", &host(16.0));
        assert_eq!(gone.len(), title_keys().len());
        assert_eq!((s.get("console"), s.get("title_options")), ("series-z", ""));
        // Settling a console already right for the card changes nothing, either way round.
        let mut s = Settings::default();
        set_console(&mut s, PS5_PRO, &host(16.0));
        assert_eq!(settle(&mut s, &host(16.0)), None);
    }

    #[test]
    fn the_recommendation_at_its_tier_edges() {
        let gpu = "AMD Radeon RX 6700 XT";
        // Card memory is the main axis, at 7, 9 and 15 GB; the processor breaks the middle.
        for (vram, cores, want, why) in [
            (6.99, 8, Id::Optimized, "rec_small_card"),
            (7.0, 6, Id::Optimized, "rec_8gb_weak_cpu"),
            (7.0, 8, Id::Balanced, "rec_8gb"),
            (8.99, 8, Id::Balanced, "rec_8gb"),
            (9.0, 6, Id::Optimized, "rec_mid_weak_cpu"),
            (9.0, 8, Id::Balanced, "rec_mid"),
            (14.99, 8, Id::Balanced, "rec_mid"),
            (15.0, 8, Id::High, "rec_big"),
            (15.0, 7, Id::Balanced, "rec_big_limited"),
        ] {
            let a = advise(&pc(gpu, vram, 32.0, cores, 1080));
            assert_eq!((a.profile, a.why[0]), (want, why), "{vram} GB, {cores} cores");
        }
        // Unknown is Balanced with the one reason, however big the rest claims to be.
        for p in [pc(gpu, 0.0, 64.0, 16, 1080), pc("?", 16.0, 64.0, 16, 1080), pc(" ? ", 16.0, 64.0, 16, 1080), pc("", 16.0, 64.0, 16, 1080)] {
            let a = advise(&p);
            assert_eq!((a.profile, a.why.as_slice()), (Id::Balanced, ["rec_unknown"].as_slice()), "{p:?}");
        }
        // RAM caps the rest: under 16 GB a step lighter, under 24 no High, unknown no cap.
        let a = advise(&pc(gpu, 12.0, 15.99, 8, 1080));
        assert_eq!((a.profile, a.why.contains(&"rec_ram")), (Id::Optimized, true));
        let a = advise(&pc(gpu, 16.0, 23.99, 8, 1080));
        assert_eq!(a.profile, Id::Balanced);
        let a = advise(&pc(gpu, 12.0, 0.0, 8, 1080));
        assert_eq!((a.profile, a.why.contains(&"rec_ram")), (Id::Balanced, false));
        // Only logical processors known: half of them are the cores the rule reads.
        let threads_only = |threads: u32| Pc { gpu: gpu.into(), vram_gb: 8.0, ram_gb: 32.0, cores: 0, threads, screen_h: 1080 };
        assert_eq!(advise(&threads_only(12)).profile, Id::Optimized, "six cores' worth");
        assert_eq!(advise(&threads_only(16)).profile, Id::Balanced, "eight cores' worth");
        // A card without mesh shaders is never High, and its frame rate is the even 30.
        let a = advise(&pc("AMD Radeon RX 5700 XT", 16.0, 32.0, 8, 1080));
        assert_eq!(a.profile, Id::Balanced);
        assert!(a.why.contains(&"rec_no_mesh") && a.tweaks.contains(&("frame_rate", "30".to_owned())));
    }

    #[test]
    fn the_recommended_values_at_2160_lines() {
        // One mode lighter at 2160 lines, and no lighter than performance.
        let p = pc("AMD Radeon RX 6700 XT", 12.0, 32.0, 8, 2160);
        assert_eq!(value(&values(&p, &host(12.0)), "upscaler"), "fsr performance", "Balanced one lighter");
        let p = pc("AMD Radeon RX 6700 XT", 12.0, 32.0, 8, 2159);
        assert_eq!(value(&values(&p, &host(12.0)), "upscaler"), "fsr balanced");
        assert!(!advise(&p).why.contains(&"rec_4k"));
        let p = pc("NVIDIA GeForce RTX 2060", 6.0, 32.0, 8, 2160);
        assert_eq!(value(&values(&p, &host(6.0)), "upscaler"), "fsr performance", "already the lightest");
        assert!(advise(&p).why.contains(&"rec_4k"));
        // The tweak wins over the profile's own frame rate (Balanced's 40, here).
        let p = pc("AMD Radeon RX 5700 XT", 8.0, 32.0, 8, 1080);
        let v = values(&p, &host(8.0));
        assert_eq!((value(&v, "upscaler"), value(&v, "frame_rate")), ("fsr balanced", "30"));
    }

    #[test]
    fn the_launcher_steps_are_the_titles_choices() {
        use larp_game::settings::SETTINGS;
        let texts = |key: &str| {
            SETTINGS.iter().find(|s| s.key == key).unwrap_or_else(|| panic!("{key}")).choices.iter().map(|c| c.text).collect::<Vec<_>>()
        };
        assert_eq!(texts("draw_scale"), crate::settings::DRAW_STEPS);
        assert_eq!(texts("crowd_density"), crate::settings::DENSITY_STEPS);
        assert_eq!(texts("traffic_density"), crate::settings::DENSITY_STEPS);
        assert_eq!(texts("texture_detail"), ["full", "1 level down", "2 levels down"]);
        // Every mode a profile can name is a mode the title's option takes.
        for mode in MODES {
            assert!(texts("upscaler_mode").contains(&mode), "{mode}");
        }
    }
}
