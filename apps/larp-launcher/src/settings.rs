//! `launcher.ini`: the launcher's choices, as `launcher.ps1` kept them (the same keys, defaults,
//! order and format, so that an update keeps every choice). A line `key = value`; unknown keys
//! are dropped, a key missing takes its default.

use std::path::Path;

/// Every key with its default, in the order they are written.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("game_dir", ""),
    ("console", "series-s"),
    ("language", "auto"),
    ("window_mode", "windowed"),
    ("resolution", "default"),
    ("frame_rate", "40"),
    ("exposure", "0"),
    ("upscaler", "fsr balanced"),
    ("fsr_version", "newest"),
    ("dlss_model", "e"),
    ("sharpening", "0.2"),
    ("frame_generation", "off"),
    ("texture_detail", "full"),
    ("stream_budget", "auto"),
    ("input", "auto"),
    ("keyboard", "classic"),
    ("darner_mouse", "off"),
    ("mouse_sens", "1.0"),
    ("invert_y", "off"),
    ("prompts", "auto"),
    ("ds_triggers", "off"),
    ("first_person", "off"),
    ("perf_panel", "off"),
    ("audio_lock", "auto"),
    // Off: a start waits only for the pipelines play is known to ask for, some seconds; `on`
    // waits for all of some 89,000, minutes with a new build. (Was `pipelines_all`, saved as `on`
    // in every file whether chosen or not: retired below.)
    ("pipelines_at_menu", "off"),
    ("pipeline_wait", "auto"),
    ("cpu_reuse", "on"),
    ("mesh_defer", "on"),
    ("simple_light", "off"),
    // `auto`: the layer goes by the PC's processors; or 5 to 8. (Was `cpu_workers`: see `old_threads`.)
    ("recording_threads", "auto"),
    ("async_compute", "off"),
    ("world_lod", "keep"),
    ("draw_scale", "keep"),
    ("crowd_density", "keep"),
    ("traffic_density", "keep"),
    // What the PS5 Pro console set in the title's own settings.ini (`key=value;...`, see `profiles`).
    ("title_options", ""),
    // A hash of the settings-file findings the player chose to leave (see `settings_check`).
    ("check_seen", ""),
    ("extra", ""),
    ("close_on_play", "on"),
    ("music", "on"),
    ("music_volume", "60"),
    // Hidden (no control in the window): how loud the music is at the slider's top, in percent
    // of full. At 35 the slider's 60 % default plays at about a fifth of full.
    ("music_cap", "35"),
    ("nv_heap", "ask"),
    ("nv_heap_crash", "0"),
    ("update_check", "on"),
    ("saves_import", "ask"),
    ("crash_seen", "0"),
    // Off until the player says yes (see `support::may_send`).
    ("share_logs", "off"),
    ("install_id", ""),
    ("logs_sent", "0"),
    // "answered" once the player has said yes or no to automated logs (see `App::answer_logs`).
    ("logs_notice", ""),
];

/// The world-load steps the title offers (`larp-game`'s `draw_scale`, `crowd_density` and
/// `traffic_density` options); `keep` besides them leaves the title's own choice (F10) alone.
pub const DRAW_STEPS: &[&str] = &["20%", "30%", "40%", "50%", "60%", "70%", "80%", "90%", "100%", "125%", "150%"];
pub const DENSITY_STEPS: &[&str] = &["0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%"];

/// The keys a Reset puts back to their defaults: every choice of the pages (the game folder is
/// kept by the caller); the hidden keys are not touched. Nor is the player's answer about
/// automated logs: a Reset must not turn them back on.
pub const RESET_KEEPS: &[&str] = &["music", "music_volume", "music_cap", "game_dir", "nv_heap", "nv_heap_crash", "update_check", "saves_import", "crash_seen", "share_logs", "install_id", "logs_sent", "logs_notice"];

/// Keys of earlier launchers that nothing reads any more: a file that has them loads as without
/// them, and the next save leaves them out (they are not kept as another launcher's options).
pub const RETIRED: &[&str] = &["ui_language", "skip_intro", "screen_size", "hdr", "metrics", "last_tab", "pipelines_all", "mesh_batch", "cpu_workers"];

/// `recording_threads` for the `cpu_workers` of an older file, which every launcher wrote whether
/// the player chose it or not. A value that was once a default, or that the 16 GB profile set,
/// is taken as not chosen: 5 (1.0.10, and the profile before it), and 8 in a file that has
/// `async_compute` too (test builds of 1.0.11 only, which kept a chosen five as "05"). The others
/// can only have been chosen: 6, 7, "05", and 8 without that key (1.0.10's slider).
fn old_threads(value: &str, async_compute: bool) -> &'static str {
    match value {
        "05" => "5",
        "6" => "6",
        "7" => "7",
        "8" if !async_compute => "8",
        _ => "auto",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    values: Vec<(&'static str, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { values: DEFAULTS.iter().map(|&(k, v)| (k, v.to_owned())).collect() }
    }
}

impl Settings {
    pub fn get(&self, key: &str) -> &str {
        self.values.iter().find(|(k, _)| *k == key).map_or("", |(_, v)| v.as_str())
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        if let Some(slot) = self.values.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value.into();
        }
    }

    /// One click changes only these choices. Each remains editable.
    pub fn apply_16gb(&mut self, dlss: bool) {
        let mode = if dlss { "dlss balanced" } else { "fsr balanced" };
        for (key, value) in [
            ("console", "series-s"), ("stream_budget", "auto"), ("upscaler", mode),
            ("world_lod", "0.5"), ("frame_generation", "off"),
            ("recording_threads", "auto"), ("async_compute", "off"), ("cpu_reuse", "on"),
            ("mesh_defer", "on"), ("pipelines_at_menu", "off"), ("pipeline_wait", "auto"),
            ("texture_detail", "1 level down"), ("sharpening", "0.2"), ("frame_rate", "30"),
            ("window_mode", "borderless"), ("dlss_model", "e"), ("fsr_version", "3.1"),
        ] {
            self.set(key, value);
        }
    }

    pub fn on(&self, key: &str) -> bool {
        self.get(key) == "on"
    }

    /// The defaults with every line of `text` that names a known key (`key = value`).
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let (mut keyboard, mut threads, mut async_compute) = (false, false, false);
        let mut old = None;
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}');
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim();
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                continue;
            }
            keyboard |= key == "keyboard";
            threads |= key == "recording_threads";
            async_compute |= key == "async_compute";
            if key == "cpu_workers" {
                old = Some(value.trim());
            }
            s.set(key, value.trim());
        }
        // A file from before the keyboard's scheme was chosen: Darner's where its switch was on.
        if !keyboard && !text.trim().is_empty() {
            s.set("keyboard", if s.on("darner_mouse") { "darner" } else { "classic" });
        }
        if !threads && let Some(old) = old {
            s.set("recording_threads", old_threads(old, async_compute));
        }
        // Older files hold "off", their default, whether it was chosen or not; "never" is chosen.
        if s.get("pipeline_wait") == "off" {
            s.set("pipeline_wait", "auto");
        }
        s
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    pub fn text(&self) -> String {
        let mut out = String::from("; LumeGX launcher settings (written by the LumeGX launcher)\r\n");
        for (k, v) in &self.values {
            out.push_str(k);
            out.push_str(" = ");
            out.push_str(v);
            out.push_str("\r\n");
        }
        out
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        // Keep future upstream options on disk without evaluating them in Vista.
        let mut output = self.text();
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                for line in raw.lines() {
                    let Some((key,_)) = line.trim_start_matches('\u{feff}').split_once('=') else {continue};
                    let key = key.trim();
                    if !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                        && !DEFAULTS.iter().any(|(known,_)| *known == key) && !RETIRED.contains(&key) {
                        output.push_str(line);
                        output.push_str("\r\n");
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        crate::paths::write_whole(path, output)
    }

    /// The choices back to their defaults, but the game folder (`game_dir`) and what
    /// [`RESET_KEEPS`] names.
    pub fn reset(&mut self, game_dir: &str) {
        for (k, v) in DEFAULTS {
            if !RESET_KEEPS.contains(k) {
                self.set(k, *v);
            }
        }
        self.set("game_dir", game_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_keys_are_read_unknown_ones_dropped_and_missing_ones_defaulted() {
        let s = Settings::parse("; comment\r\ngame_dir = D:\\Games\\x \r\nupscaler=dlss quality\nbogus = 1\nKEY = 2\n");
        assert_eq!(s.get("game_dir"), "D:\\Games\\x");
        assert_eq!(s.get("upscaler"), "dlss quality");
        assert_eq!(s.get("console"), "series-s");
        assert_eq!(s.get("bogus"), "");
        let back = Settings::parse(&s.text());
        assert_eq!(back, s);
    }

    #[test]
    fn older_recording_threads_become_auto_unless_they_were_chosen() {
        let of = |text: &str| Settings::parse(text).get("recording_threads").to_owned();
        for (old, now) in [
            ("", "auto"),
            // Before 1.0.10: the default, and what the 16 GB profile set.
            ("cpu_workers = auto\r\n", "auto"),
            ("cpu_workers = 5\r\n", "auto"),
            // 1.0.10's slider, whose default was 5.
            ("cpu_workers = 6\r\n", "6"),
            ("cpu_workers = 7\r\n", "7"),
            ("cpu_workers = 8\r\n", "8"),
            // Test builds of 1.0.11, whose default was 8.
            ("cpu_workers = 8\r\nasync_compute = off\r\n", "auto"),
            ("async_compute = on\r\ncpu_workers = 05\r\n", "5"),
            ("cpu_workers = 6\r\nasync_compute = off\r\n", "6"),
            ("cpu_workers = 12\r\n", "auto"),
            // The new key wins, whatever an older launcher left beside it.
            ("cpu_workers = 7\r\nrecording_threads = auto\r\n", "auto"),
            ("recording_threads = 5\r\ncpu_workers = 8\r\n", "5"),
        ] {
            assert_eq!(of(old), now, "{old}");
        }
        // Any choice made now stays through saves and starts.
        for value in ["auto", "5", "6", "7", "8"] {
            let mut s = Settings::parse("cpu_workers = 5\n");
            s.set("recording_threads", value);
            assert_eq!(of(&Settings::parse(&s.text()).text()), value);
        }
    }

    #[test]
    fn the_old_default_of_the_pipeline_wait_is_the_new_one() {
        for (saved, is) in [("off", "auto"), ("never", "never"), ("8", "8"), ("auto", "auto")] {
            assert_eq!(Settings::parse(&format!("pipeline_wait = {saved}\n")).get("pipeline_wait"), is);
        }
        assert_eq!(Settings::default().get("pipeline_wait"), "auto");
    }

    #[test]
    fn reset_keeps_the_folder_and_the_hidden_keys() {
        let mut s = Settings::default();
        s.set("upscaler", "game taa");
        s.set("crash_seen", "42");
        s.set("nv_heap", "2048");
        s.set("pipelines_at_menu", "on");
        assert_eq!(s.get("share_logs"), "off", "automated logs are off until the player says yes");
        s.set("logs_notice", "answered");
        s.reset("C:\\g");
        assert_eq!(s.get("share_logs"), "off", "a Reset does not turn automated logs on");
        assert_eq!(s.get("logs_notice"), "answered", "nor ask again");
        assert_eq!(s.get("upscaler"), "fsr balanced");
        assert_eq!(s.get("crash_seen"), "42");
        assert_eq!(s.get("nv_heap"), "2048");
        assert_eq!(s.get("game_dir"), "C:\\g");
        // A Reset gives what a new install's profile gives: only the pipelines play needs made at the menu.
        assert!(!s.on("pipelines_at_menu"));
        let mut fresh = Settings::default();
        fresh.apply_16gb(false);
        assert_eq!(fresh.get("pipelines_at_menu"), Settings::default().get("pipelines_at_menu"));
    }

    #[test]
    fn retired_keys_load_as_if_absent_and_are_not_written_back() {
        let path = std::env::temp_dir().join(format!("vista-retired-{}.ini", std::process::id()));
        let old = "ui_language = pt\r\nskip_intro = on\r\nscreen_size = off\r\nhdr = on\r\nmetrics = on\r\nlast_tab = advanced\r\nmesh_batch = 032\r\n\
                   upscaler = fsr quality\r\nfuture_3 = kept\r\n";
        std::fs::write(&path, old).unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.get("upscaler"), "fsr quality");
        for key in RETIRED {
            assert_eq!(s.get(key), "", "{key}");
            assert!(!DEFAULTS.iter().any(|(k, _)| k == key), "{key}");
        }
        // The mesh batch's old values too: none is read or complained of.
        for value in ["32", "032", "64", "128"] {
            assert_eq!(Settings::parse(&format!("{old}mesh_batch = {value}\r\n")), s, "{value}");
        }
        s.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for key in RETIRED {
            assert!(!text.lines().any(|l| l.split('=').next().is_some_and(|k| k.trim() == *key)), "{key}: {text}");
        }
        // Another launcher's option is still kept.
        assert_eq!(text.matches("future_3 = kept").count(), 1);
        assert_eq!(Settings::parse(&text), s);
        std::fs::remove_file(path).unwrap();
    }
}


#[test]
fn existing_install_keeps_unknown_upstream_options_and_custom_quality() {
    let path=std::env::temp_dir().join(format!("vista-settings-{}-{}.ini",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::write(&path,"resolution = 2560x1440\nupscaler = fsr quality\ntexture_detail = full\nfuture_2 = custom\nmesh_defer = off\n").unwrap();
    let mut s=crate::play::load_settings(&path,None);
    assert_eq!(s.get("future_2"),"");
    assert_eq!(s.get("upscaler"),"fsr quality");
    assert_eq!(s.get("texture_detail"),"full");
    assert!(!s.on("mesh_defer"));
    s.apply_16gb(false);
    assert_eq!(s.get("resolution"),"2560x1440");
    s.save(&path).unwrap();
    s.save(&path).unwrap();
    let text=std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("future_2 = custom").count(),1);
    assert_eq!(text.matches("mesh_defer = on").count(),1);
    std::fs::remove_file(path).unwrap();
}
