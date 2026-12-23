//! Building the effective-settings truth table (`larp_core::effective`)
//! from the launcher's choices and what PLAY will actually write.
//!
//! The requested side is `launcher.ini` as stored (with provenance: a key
//! absent from the file is a default inherited, not a choice); the
//! effective side is `play::menu_choices`, the exact values written to the
//! title's `settings.ini`, plus the environment-only XeSS frame generation.
//! So every rewrite PLAY performs — a missing upscaler substituted, frame
//! generation remapped or switched off, `keep` leaving the title's own
//! value — appears as a row with its reason, instead of the game log only
//! ever seeing the rewritten request. Disclosure only: no value changes.

use larp_core::effective::{
    Row, Source, Table, Verdict, percent_verdict, render_scale, scale_verdict,
};

use crate::paths::Layer;
use crate::play;
use crate::profiles::{self, Host, Id, Pc};
use crate::settings::Settings;

/// The profiles' display names, as the Quality page shows them: the names
/// state the picture cost (preset-honesty), so the truth table and the
/// buttons tell one story. Ids are unchanged; labels only.
fn profile_name(id: Id) -> &'static str {
    match id {
        Id::Optimized => "Fast \u{b7} picture cuts",
        Id::Balanced => "Balanced \u{b7} smaller world",
        Id::High => "High Quality \u{b7} heaviest",
    }
}

/// Recognise a selected legacy 16 GB set separately from an inherited first run.
fn is_16gb(s: &Settings) -> bool {
    s.get("console") == "series-s"
        && s.get("world_lod") == "0.5"
        && s.get("texture_detail") == "1 level down"
        && s.get("frame_rate") == "30"
        && s.get("fsr_version") == "3.1"
}

const KEYS_16GB: &[&str] = &[
    "console",
    "upscaler",
    "world_lod",
    "texture_detail",
    "frame_rate",
    "fsr_version",
    "sharpening",
    "frame_generation",
];

fn source_of(s: &Settings, host: &Host, key: &str) -> Source {
    if s.is_fresh_start() && !s.stored(key) {
        return if KEYS_16GB.contains(&key) {
            Source::Profile("fresh-install default: v1.0.11 (not chosen)".into())
        } else {
            Source::Default
        };
    }
    if let Some(id) = profiles::detect(s, host) {
        let resolved = profiles::resolve(profiles::profile(id), s, host);
        if resolved.iter().any(|(k, v)| *k == key && v == s.get(key)) {
            return Source::Profile(profile_name(id).into());
        }
    }
    if is_16gb(s) && KEYS_16GB.contains(&key) {
        return Source::Profile("16 GB \u{b7} 4 cores \u{2014} lower picture (one-click)".into());
    }
    if s.stored(key) {
        Source::User
    } else {
        Source::Default
    }
}

/// `LARP_KEEP_GAME_TAA` as the layer will read it on a launcher start:
/// the launcher strips its own `LARP_*` environment before spawning, so
/// the variable reaches the game only through the `extra` field (last
/// value counts, as `play::environment` applies it). `Some(true/false)`
/// for a value the layer takes, `None` for one it names in the game log
/// and does not use; the outer `None` is "not set at all". The value
/// spellings are the layer's (`parse_keep_game_taa` in larp-hle).
fn keep_game_taa(s: &Settings) -> Option<Option<bool>> {
    let value = play::extra_variables(s.get("extra"))
        .filter(|(name, _)| name == "LARP_KEEP_GAME_TAA")
        .last()
        .map(|(_, value)| value.to_owned())?;
    Some(match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    })
}

/// The table for these choices on this PC. `host` is the profile host
/// (what runs here, VRAM, ray queries); `layer` is where the DLLs are.
pub fn table(s: &Settings, layer: Option<&Layer>, host: &Host, _pc: Option<&Pc>) -> Table {
    let who = |key: &str| source_of(s, host, key);
    let (file, _menu) = play::menu_choices(s, layer);
    let written = |key: &str| {
        file.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    };
    let mut t = Table::default();
    let mut row = |key, requested: String, effective: String, source, verdict, reason: String| {
        t.push(Row::new(key, requested, effective, source, verdict, reason));
    };

    // The console preset the title loads: the base picture everything else
    // adjusts. Series S is the lighter preset; that is a cut against the
    // Series X picture whether it was picked or inherited.
    let console = s.get("console");
    let (verdict, reason) = match console {
        "series-x" => (Verdict::Parity, "the title's fuller console preset"),
        "ps5-pro" => (Verdict::Raise, "Series X with the PS5 Pro graphics preset"),
        _ => (
            Verdict::Cut,
            "the lighter console preset (Series X is the fuller picture)",
        ),
    };
    row(
        "console",
        console.into(),
        console.into(),
        who("console"),
        verdict,
        reason.into(),
    );

    // Upscaler: requested family/mode against the family/mode written.
    let up_req = s.get("upscaler");
    let up_eff = match (written("upscaler"), written("upscaler_mode")) {
        (Some(family), Some(mode)) if family != "off" => format!("{family} {mode}"),
        _ => "off (game taa)".to_string(),
    };
    let mode = up_eff.rsplit(' ').next().unwrap_or_default();
    let scale = render_scale(mode);
    let substituted = up_req != up_eff && up_req != "game taa";
    let (source, verdict, reason) = if substituted {
        let missing = play::missing_upscaler(s, layer).unwrap_or("the chosen upscaler");
        (
            Source::Fallback,
            Verdict::Substitution,
            format!(
                "{missing} cannot run here (runtime missing or card cannot), so this runs instead"
            ),
        )
    } else if up_eff == "off (game taa)" {
        (
            who("upscaler"),
            Verdict::Parity,
            "the title's own anti-aliasing at its own 67% render scale".into(),
        )
    } else {
        let scale = scale.unwrap_or(0.0);
        (
            who("upscaler"),
            scale_verdict(scale),
            format!(
                "render scale {:.0}% per side; the title's own is 67%",
                scale * 100.0
            ),
        )
    };
    let upscaling = up_eff != "off (game taa)";
    row("upscaler", up_req.into(), up_eff, source, verdict, reason);

    // TAA: never a launcher choice. Under an external upscaler the layer
    // forces an unchosen taa to 0 — the cut the log census found unchosen
    // in 17 of 22 runs — while a taa chosen in the title's settings or
    // the F10 menu is kept exactly as chosen, and `LARP_KEEP_GAME_TAA`
    // keeps the title's. The launcher cannot read the title's choice, so
    // the row says "if unchosen" rather than labelling a chosen taa
    // forced; the wording is the layer's own (`taa_consequence` in
    // larp-hle), so log, banner and menu note tell one story.
    if upscaling {
        match keep_game_taa(s) {
            Some(Some(true)) => row(
                "taa",
                "title's own (not chosen in the launcher)".into(),
                "title's own (kept)".into(),
                Source::Title,
                Verdict::Parity,
                "taa is unchosen and kept as the title's (LARP_KEEP_GAME_TAA); \
                 a chosen taa is kept exactly as chosen"
                    .into(),
            ),
            keep => row(
                "taa",
                "title's own (not chosen in the launcher)".into(),
                "0 (forced, if unchosen)".into(),
                Source::Layer,
                Verdict::Cut,
                if keep == Some(None) {
                    "taa is unchosen, so it is forced to 0 while the external upscaler \
                     answers; the LARP_KEEP_GAME_TAA value in extra is not one the \
                     layer takes, so it is named in the game log and not used \
                     (choose taa, or LARP_KEEP_GAME_TAA=1, to keep the title's); \
                     a chosen taa is kept exactly as chosen"
                        .into()
                } else {
                    "taa is unchosen, so it is forced to 0 while the external upscaler \
                     answers (choose taa, or LARP_KEEP_GAME_TAA=1, to keep the \
                     title's); a chosen taa is kept exactly as chosen"
                        .into()
                },
            ),
        }
    } else {
        row(
            "taa",
            "title's own".into(),
            "title's own".into(),
            Source::Title,
            Verdict::Parity,
            "no external upscaler, so the title's anti-aliasing stands; \
             an unchosen taa has the title's own value restored"
                .into(),
        );
    }

    // FSR version pin: 3.1 beside a newer FSR is a different upscaler than
    // "newest" asks for (the 16 GB set pins it).
    if upscaling && s.get("upscaler").starts_with("fsr ") {
        let v = s.get("fsr_version");
        row(
            "fsr_version",
            v.into(),
            v.into(),
            who("fsr_version"),
            if v == "3.1" {
                Verdict::Substitution
            } else {
                Verdict::Unknown
            },
            if v == "3.1" {
                "pinned to FSR 3.1 instead of the newest FSR installed".into()
            } else {
                "the FSR build that runs; judged by the upscaler row".into()
            },
        );
    }

    // Frame generation: the written generator/factor, with XeSS's
    // environment-only path counted as running where it will be set.
    let fg_req = s.get("frame_generation");
    let fg_eff = if fg_req.starts_with("xess ") && play::has_xess(layer) && upscaling {
        fg_req.to_owned()
    } else {
        match (written("frame_generator"), written("frame_generation")) {
            (Some(generator), Some(factor)) if factor != "off" => {
                format!("{generator} {factor}")
            }
            _ => "off".to_string(),
        }
    };
    let (source, verdict, reason) = if fg_req == fg_eff {
        (
            who("frame_generation"),
            Verdict::Unknown,
            if fg_req == "off" {
                "no generated frames; the title's frame rate is the frame rate".into()
            } else {
                "generated frames beside the title's; they do not raise the title's frame rate"
                    .into()
            },
        )
    } else if !upscaling && fg_req != "off" {
        (
            Source::Fallback,
            Verdict::Substitution,
            "frame generation needs the layer upscaler's inputs; with game TAA it is switched off"
                .into(),
        )
    } else if fg_req.starts_with("dlss ") {
        (
            Source::Fallback,
            Verdict::Substitution,
            "DLSS frame generation needs an NVIDIA card; this runs instead".into(),
        )
    } else if fg_req.starts_with("xess ") {
        (
            Source::Fallback,
            Verdict::Substitution,
            "XeSS frame generation runtime is not installed; switched off".into(),
        )
    } else {
        (
            Source::Fallback,
            Verdict::Substitution,
            "the requested generator/multiplier cannot run here; this runs instead".into(),
        )
    };
    row(
        "frame_generation",
        fg_req.into(),
        fg_eff,
        source,
        verdict,
        reason,
    );

    // Textures: the stored level, and whether a VRAM floor put it there.
    let tex = s.get("texture_detail");
    let floor = profiles::texture_floor(host.vram_gb);
    let profile_tex = profiles::detect(s, host).and_then(|id| {
        profiles::profile(id)
            .values
            .iter()
            .find(|(k, _)| *k == "texture_detail")
            .map(|(_, v)| profiles::texture_rank(v))
    });
    let (source, reason) = if floor > 0
        && !s.is_fresh_start()
        && profiles::texture_rank(tex) == floor
        && profile_tex.is_some_and(|rank| rank < floor)
    {
        (
            Source::Budget,
            format!(
                "the selected profile asked for fuller textures; the VRAM floor for this card \
                 ({:.0} GB, unknown counts as small) holds them here",
                host.vram_gb
            ),
        )
    } else {
        (
            who("texture_detail"),
            "texture mip level as stored; the runtime budget may demote further \
             under VRAM pressure (the game log says when it does)"
                .into(),
        )
    };
    row(
        "texture_detail",
        tex.into(),
        tex.into(),
        source,
        if profiles::texture_rank(tex) > 0 {
            Verdict::Cut
        } else {
            Verdict::Parity
        },
        reason,
    );

    // World LOD: `keep`/`default` leave the title's; 0.5 halves it.
    let lod = s.get("world_lod");
    let (effective, verdict, reason) = match lod {
        "0.5" => (
            "0.5".to_string(),
            Verdict::Cut,
            "LOD distances halved against the title's own",
        ),
        "default" => (
            "title's default".to_string(),
            Verdict::Parity,
            "the title's own LOD scale",
        ),
        _ => (
            "title's own (keep)".to_string(),
            Verdict::Parity,
            "not overridden; the title's/F10's value stands",
        ),
    };
    row(
        "world_lod",
        lod.into(),
        effective,
        who("world_lod"),
        verdict,
        reason.into(),
    );

    // Draw / crowd / traffic: percentages of the title's own amount.
    for key in ["draw_scale", "crowd_density", "traffic_density"] {
        let value = s.get(key);
        let (effective, verdict, reason) = if value == "keep" {
            (
                "title's own (keep)".to_string(),
                Verdict::Parity,
                "not overridden; the title's/F10's value stands",
            )
        } else {
            (
                value.to_string(),
                percent_verdict(value).unwrap_or(Verdict::Unknown),
                "of the title's own amount (100% is the title's)",
            )
        };
        row(
            key,
            value.into(),
            effective,
            who(key),
            verdict,
            reason.into(),
        );
    }

    // Simple lighting replaces the probe trace with screen light.
    let simple = s.on("simple_light");
    row(
        "simple_light",
        s.get("simple_light").into(),
        s.get("simple_light").into(),
        who("simple_light"),
        if simple {
            Verdict::Cut
        } else {
            Verdict::Parity
        },
        if simple {
            "probes lit from the screen instead of their trace (ignored where ray tracing runs)"
                .into()
        } else {
            "the probes keep their trace".into()
        },
    );

    // Streaming budget: a cap is a budget decision; `auto` defers to the
    // layer, whose demotions belong in the game log.
    let budget = s.get("stream_budget");
    row(
        "stream_budget",
        budget.into(),
        budget.into(),
        if budget == "auto" { Source::Budget } else { who("stream_budget") },
        Verdict::Unknown,
        match budget {
            "auto" => "the layer sizes the texture stream to the card; demotions under pressure are the game log's to name".into(),
            "default" => "the title's own streaming budget".into(),
            mb => format!("texture streaming capped at {mb} MB; textures stream in later or coarser past it"),
        },
    );

    // Sharpening, frame-rate cap, resolution: picture-adjacent, stated so
    // the table is the whole picture story, judged honestly as unknown
    // where the title comparison is not the launcher's to make.
    row(
        "sharpening",
        s.get("sharpening").into(),
        s.get("sharpening").into(),
        who("sharpening"),
        Verdict::Unknown,
        "post-upscale sharpening strength; the title sharpens neither way".into(),
    );
    row(
        "frame_rate",
        s.get("frame_rate").into(),
        s.get("frame_rate").into(),
        who("frame_rate"),
        Verdict::Unknown,
        "frame-rate cap for title frames (generated frames are beside it)".into(),
    );
    let resolution = s.get("resolution");
    row(
        "resolution",
        resolution.into(),
        resolution.into(),
        if resolution == "default" {
            Source::Title
        } else {
            who("resolution")
        },
        Verdict::Unknown,
        if resolution == "default" {
            "the title/display default output size".into()
        } else {
            "output size as stored; render scale is the upscaler row".into()
        },
    );

    // Title options a console preset holds (PS5 Pro's held RT values):
    // each one a row, attributed to the preset, never to the player.
    for (key, value) in profiles::decode(s.get("title_options")) {
        let key: &'static str = match profiles::title_keys().into_iter().find(|k| *k == key) {
            Some(known) => known,
            None => continue,
        };
        row(
            key,
            "title preset's own".into(),
            value,
            Source::ConsolePreset(console.into()),
            Verdict::Unknown,
            "held at the Series X value by the console preset (see profiles::PS5_PRO_HELD)".into(),
        );
    }

    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn layer_with_fsr() -> (PathBuf, Layer) {
        // The test runner is parallel. One test must not delete another's DLL.
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("larp-effective-test-{}-{}",
            std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        // Use the same fixture as PLAY: both files must be whole PE32+ DLLs.
        // The detector checks structure only; nothing fabricated here is executed.
        let layer = play::tests::layer_in(&dir, true, false);
        assert!(play::has_fsr(Some(&layer)), "effective-table fixture must pass the real probe");
        (dir, layer)
    }

    fn host() -> Host {
        Host {
            fsr: true,
            vram_gb: 8.0,
            ..Host::default()
        }
    }

    fn find<'a>(t: &'a Table, key: &str) -> &'a Row {
        t.rows
            .iter()
            .find(|r| r.key == key)
            .unwrap_or_else(|| panic!("no {key} row in {}", t.render_log()))
    }

    #[test]
    fn the_modal_census_stack_is_every_cut_named_with_its_source() {
        // The modal stack from the log census, as a stored file: texture
        // -1, draw 60, crowd/traffic 50, balanced, TAA forced 0.
        let s = Settings::parse(
            "console = series-s\nupscaler = fsr balanced\ntexture_detail = 1 level down\n\
             draw_scale = 60%\ncrowd_density = 50%\ntraffic_density = 50%\nworld_lod = 0.5\n",
        );
        let (dir, layer) = layer_with_fsr();
        let t = table(&s, Some(&layer), &host(), None);
        for key in [
            "console",
            "upscaler",
            "taa",
            "texture_detail",
            "world_lod",
            "draw_scale",
            "crowd_density",
            "traffic_density",
        ] {
            assert_eq!(
                find(&t, key).verdict,
                Verdict::Cut,
                "{key}: {}",
                t.render_log()
            );
        }
        assert_eq!(find(&t, "taa").source, Source::Layer);
        assert_eq!(find(&t, "upscaler").source, Source::User);
        assert!(find(&t, "upscaler").reason.contains("58%"));
        assert!(t.render_ui().contains("taa:"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn defaults_are_not_dressed_as_choices_and_missing_runtimes_substitute() {
        // Nothing stored, no layer: the inherited fsr balanced cannot run,
        // so game TAA runs, and the table says default + fallback, not user.
        let s = Settings::default();
        let t = table(&s, None, &Host::default(), None);
        let up = find(&t, "upscaler");
        assert_eq!(up.requested, "fsr balanced");
        assert_eq!(up.effective, "off (game taa)");
        assert_eq!(up.source, Source::Fallback);
        assert_eq!(up.verdict, Verdict::Substitution);
        assert_eq!(find(&t, "taa").verdict, Verdict::Parity);
        assert_eq!(find(&t, "texture_detail").source, Source::Default);
        assert_eq!(find(&t, "draw_scale").effective, "title's own (keep)");
    }

    #[test]
    fn loader_without_the_upscaler_dll_cannot_supply_fsr_or_frame_generation() {
        let (dir, layer) = layer_with_fsr();
        std::fs::remove_file(layer.bin.join("fsr").join("amd_fidelityfx_upscaler_dx12.dll")).unwrap();
        assert!(!play::has_fsr(Some(&layer)));
        let s = Settings::parse("upscaler = fsr quality\nframe_generation = mvfg 4x\n");
        let t = table(&s, Some(&layer), &host(), None);
        let up = find(&t, "upscaler");
        assert_eq!(up.effective, "off (game taa)");
        assert_eq!(up.source, Source::Fallback);
        assert_eq!(find(&t, "frame_generation").effective, "off");
        assert_eq!(find(&t, "taa").verdict, Verdict::Parity);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dlss_frame_generation_is_kept_on_rtx_or_named_as_a_substitution() {
        let s = Settings::parse("upscaler = fsr quality\nframe_generation = dlss 4x\n");
        let (dir, layer) = layer_with_fsr();
        let t = table(&s, Some(&layer), &host(), None);
        let fg = find(&t, "frame_generation");
        // PLAY uses the real adapter. Pick the expected result from the host,
        // never from the value under test (which used to mask an incorrect DLSS result).
        assert_eq!(fg.requested, "dlss 4x");
        if crate::system::has_rtx() {
            assert_eq!(fg.effective, "dlss 4x");
            assert_eq!(fg.source, Source::User);
        } else {
            assert_eq!(fg.effective, "mvfg 4x");
            assert_eq!(fg.source, Source::Fallback);
            assert!(fg.reason.contains("NVIDIA"), "{}", fg.reason);
        }
        assert_eq!(
            find(&t, "upscaler").verdict,
            Verdict::Parity,
            "quality is title parity"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_profile_and_its_vram_floor_are_attributed() {
        // Balanced on an 8 GB card: textures held a level down by the floor,
        // draw/crowd/traffic by the profile, not by the player.
        let mut s = Settings::default();
        profiles::apply(&mut s, Id::Balanced, &host());
        let (dir, layer) = layer_with_fsr();
        let t = table(&s, Some(&layer), &host(), None);
        assert_eq!(find(&t, "texture_detail").source, Source::Budget);
        assert_eq!(
            find(&t, "draw_scale").source,
            Source::Profile("Balanced \u{b7} smaller world".into())
        );
        assert_eq!(find(&t, "draw_scale").verdict, Verdict::Cut);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_one_click_16gb_set_is_not_the_players_choice_and_not_fresh() {
        let mut s = Settings::default();
        s.apply_16gb(false);
        let (dir, layer) = layer_with_fsr();
        let t = table(&s, Some(&layer), &host(), None);
        for key in ["texture_detail", "world_lod", "upscaler"] {
            assert!(
                matches!(find(&t, key).source, Source::Profile(ref n)
                    if n.contains("lower picture") && n.contains("one-click")
                        && !n.contains("fresh")),
                "{key}: {:?}",
                find(&t, key).source
            );
        }
        assert_eq!(find(&t, "fsr_version").verdict, Verdict::Substitution);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_fresh_install_is_attributed_to_legacy_defaults_not_a_selected_profile() {
        let (dir, layer) = layer_with_fsr();
        let host = Host { fsr: true, vram_gb: 6.0, ..Host::default() };
        let mut s = Settings::fresh_1_0_11(false);
        let t = table(&s, Some(&layer), &host, None);
        for key in ["console", "texture_detail", "world_lod", "upscaler"] {
            assert!(matches!(&find(&t, key).source, Source::Profile(n)
                    if n.contains("v1.0.11 (not chosen)")), "{key}: {}", t.render_log());
        }
        assert_eq!(find(&t, "texture_detail").requested, "1 level down");
        assert_eq!(find(&t, "texture_detail").verdict, Verdict::Cut);
        assert_eq!(find(&t, "draw_scale").requested, "keep");
        s.set("draw_scale", "100%");
        let t = table(&s, Some(&layer), &host, None);
        assert_eq!(find(&t, "draw_scale").source, Source::User);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn taa_wording_matches_the_layer_for_keep_and_mistyped_keep() {
        let (dir, layer) = layer_with_fsr();
        // Unchosen: forced only if unchosen; a chosen taa is kept, said so.
        let s = Settings::parse("upscaler = fsr balanced\n");
        let t = table(&s, Some(&layer), &host(), None);
        let taa = find(&t, "taa");
        assert_eq!(taa.effective, "0 (forced, if unchosen)");
        assert!(
            taa.reason
                .contains("forced to 0 while the external upscaler answers"),
            "{}",
            taa.reason
        );
        assert!(
            taa.reason
                .contains("a chosen taa is kept exactly as chosen"),
            "{}",
            taa.reason
        );
        // Kept through the extra field: not a cut, not forced.
        let s = Settings::parse("upscaler = fsr balanced\nextra = LARP_KEEP_GAME_TAA=1\n");
        let t = table(&s, Some(&layer), &host(), None);
        let taa = find(&t, "taa");
        assert_eq!(taa.verdict, Verdict::Parity);
        assert!(
            taa.reason
                .contains("kept as the title's (LARP_KEEP_GAME_TAA)"),
            "{}",
            taa.reason
        );
        // A mistyped keep value is named as not used, never silently off.
        let s = Settings::parse("upscaler = fsr balanced\nextra = LARP_KEEP_GAME_TAA=keep\n");
        let t = table(&s, Some(&layer), &host(), None);
        let taa = find(&t, "taa");
        assert_eq!(taa.verdict, Verdict::Cut);
        assert!(taa.reason.contains("not one the"), "{}", taa.reason);
        let _ = std::fs::remove_dir_all(dir);
    }
}
