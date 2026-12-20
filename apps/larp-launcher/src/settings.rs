//! `launcher.ini`: the launcher's choices, as `launcher.ps1` kept them (the same keys, defaults,
//! order and format, so that an update keeps every choice). A line `key = value`; unknown keys
//! are dropped, a key missing takes its default.

use std::path::Path;

/// Every key with its default, in the order they are written.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("ui_language", ""),
    ("game_dir", ""),
    ("console", "series-s"),
    ("language", "auto"),
    ("skip_intro", "off"),
    ("window_mode", "windowed"),
    ("resolution", "default"),
    ("screen_size", "on"),
    ("frame_rate", "40"),
    ("hdr", "off"),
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
    ("metrics", "off"),
    ("pipelines_all", "off"),
    ("pipeline_wait", "off"),
    ("mesh_batch", "128"),
    ("cpu_reuse", "on"),
    ("mesh_defer", "on"),
    ("simple_light", "off"),
    ("cpu_workers", "5"),
    ("world_lod", "keep"),
    ("extra", ""),
    ("close_on_play", "on"),
    ("last_tab", "game"),
    ("nv_heap", "ask"),
    ("nv_heap_crash", "0"),
    ("update_check", "on"),
    ("saves_import", "ask"),
    ("crash_seen", "0"),
];

/// The keys a Reset puts back to their defaults: every choice of the pages (the game folder is
/// kept by the caller); the language of the launcher and the hidden keys are not touched.
pub const RESET_KEEPS: &[&str] = &["ui_language", "game_dir", "last_tab", "nv_heap", "nv_heap_crash", "update_check", "saves_import", "crash_seen"];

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
            ("world_lod", "0.5"), ("frame_generation", "off"), ("mesh_batch", "128"),
            ("cpu_workers", "5"), ("cpu_reuse", "on"),
            ("mesh_defer", "on"), ("pipelines_all", "on"), ("pipeline_wait", "off"),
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
        let mut keyboard = false;
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}');
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim();
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                continue;
            }
            keyboard |= key == "keyboard";
            s.set(key, value.trim());
        }
        // A file from before the keyboard's scheme was chosen: Darner's where its switch was on.
        if !keyboard && !text.trim().is_empty() {
            s.set("keyboard", if s.on("darner_mouse") { "darner" } else { "classic" });
        }
        // Older files keep "32" for the batch's first choice, the layer's own 128; 32 itself is kept as "032".
        if s.get("mesh_batch") == "32" {
            s.set("mesh_batch", "128");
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
                        && !DEFAULTS.iter().any(|(known,_)| *known == key) {
                        output.push_str(line);
                        output.push_str("\r\n");
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::write(path, output)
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
    fn reset_keeps_the_folder_and_the_hidden_keys() {
        let mut s = Settings::default();
        s.set("upscaler", "game taa");
        s.set("crash_seen", "42");
        s.set("ui_language", "pt");
        s.reset("C:\\g");
        assert_eq!(s.get("upscaler"), "fsr balanced");
        assert_eq!(s.get("crash_seen"), "42");
        assert_eq!(s.get("ui_language"), "pt");
        assert_eq!(s.get("game_dir"), "C:\\g");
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
