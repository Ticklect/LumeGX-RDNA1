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
    ("ds_triggers", "on"),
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
    // Preserve the v1.0.11 launcher default. Only explicit auto delegates to the thread budget.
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
    // An achievement unlocked is shown over the game (`LARP_ACHIEVEMENT_POPUP`).
    ("achievement_popup", "on"),
    // Where it stands and how big it is (`LARP_ACHIEVEMENT_PLACE`, `LARP_ACHIEVEMENT_SIZE`).
    ("achievement_place", "bottom"),
    ("achievement_size", "medium"),
    ("music", "on"),
    ("music_volume", "60"),
    // Hidden (no control in the window): how loud the music is at the slider's top, in percent
    // of full. At 35 the slider's 60 % default plays at about a fifth of full.
    ("music_cap", "35"),
    ("nv_heap", "ask"),
    ("nv_heap_crash", "0"),
    ("update_check", "on"),
    // A new version is installed by itself as the launcher opens.
    ("auto_install", "off"),
    // Hidden: the versions not to be told of again, and the last one installed, which is not
    // installed by itself a second time (the player may have gone back from it).
    ("update_skip", ""),
    ("update_done", ""),
    // LumeGX and the game on the player's Discord profile, with nothing to set up, as on a console.
    ("discord", "on"),
    ("saves_import", "ask"),
    // Hidden: what the game's own files held of these choices when they were last written or read
    // here (`play::sync_from_game`), so that only what F10 changed since is taken from them.
    ("game_seen", ""),
    // Hidden: the last PLAY's frame-generation requested-vs-actual where they
    // differed (`play::fg_disclosure`), beside the request in
    // `frame_generation`, which is never rewritten to the actual. Disclosure
    // only: nothing reads this back to choose. Empty where it ran as picked.
    ("frame_generation_actual", ""),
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
/// kept by the caller) but the language, as its question says; the hidden keys are not touched. Nor is the player's answer about
/// automated logs, nor a Discord profile turned off: a Reset must not turn them back on.
pub const RESET_KEEPS: &[&str] = &["music", "music_volume", "music_cap", "game_dir", "language", "nv_heap", "nv_heap_crash", "update_check", "auto_install", "update_skip", "update_done", "saves_import", "crash_seen", "share_logs", "install_id", "logs_sent", "logs_notice", "discord", "game_seen"];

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

#[derive(Clone, Debug, Eq)]
pub struct Settings {
    values: Vec<(&'static str, String)>,
    /// Parallel to `values`: the key was present in the file parsed, or has
    /// been set since. Provenance for the effective-settings table: a value
    /// nobody stored is a default inherited, not a choice made. Not part of
    /// equality (a save writes every key, so a re-read file stores them all).
    stored: Vec<bool>,
    fresh_start: bool,
}

impl PartialEq for Settings {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            values: DEFAULTS.iter().map(|&(k, v)| (k, v.to_owned())).collect(),
            stored: vec![false; DEFAULTS.len()],
            fresh_start: false,
        }
    }
}

impl Settings {
    pub fn get(&self, key: &str) -> &str {
        self.values.iter().find(|(k, _)| *k == key).map_or("", |(_, v)| v.as_str())
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        if let Some(i) = self.values.iter().position(|(k, _)| *k == key) {
            self.values[i].1 = value.into();
            self.stored[i] = true;
        }
    }

    /// Sets `key` as an inherited value nobody chose: a fresh install's
    /// host-aware defaults, a migration, a reset. Provenance only; the
    /// value written is the same either way.
    pub fn set_inherited(&mut self, key: &str, value: impl Into<String>) {
        if let Some(i) = self.values.iter().position(|(k, _)| *k == key) {
            self.values[i].1 = value.into();
            self.stored[i] = false;
        }
    }

    /// Whether `key` was in the file this was read from, or set since:
    /// chosen (by the player, a profile, or an earlier launcher), as against
    /// a default nobody picked.
    pub fn stored(&self, key: &str) -> bool {
        self.values.iter().position(|(k, _)| *k == key).is_some_and(|i| self.stored[i])
    }

    /// Reproduce v1.0.11's missing-file launch, not the newer one-click recommendation.
    /// No display/driver/VRAM heuristic may silently replace the title's retained density.
    pub(crate) fn fresh_1_0_11(dlss: bool) -> Self {
        let mut s = Self::default();
        s.apply_16gb(dlss);
        s.stored.fill(false);
        s.fresh_start = true;
        s
    }

    /// Map the user's stored launcher choice to a draw-skipping budget. Auto
    /// historically sent nothing; a positive *explicit* millisecond value opts in.
    pub(crate) fn pipeline_wait_ms(&self) -> Option<&str> {
        match self.get("pipeline_wait") {
            "" | "auto" | "off" => None,
            "never" => Some("0"),
            ms if ms.bytes().all(|b| b.is_ascii_digit()) && ms.parse::<u64>().is_ok() => Some(ms),
            _ => None,
        }
    }

    pub(crate) fn is_fresh_start(&self) -> bool {
        self.fresh_start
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
        let mut seen = false;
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
            seen |= key == "game_seen";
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
        // Before `game_seen`, "off" was the default and did nothing: the game used the triggers with a
        // DualSense all the same. Now that off is off, what the player had stays.
        if !seen && !text.trim().is_empty() {
            s.set("ds_triggers", "on");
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
        Settings::on_disk(path).unwrap_or_default()
    }

    /// The file's choices, whatever it was saved as (UTF-8, UTF-16, Windows' own code page); none
    /// where there is no file, it cannot be read now, or it is blank.
    pub fn on_disk(path: &Path) -> Option<Settings> {
        let text = crate::play::read_text(path).ok()?;
        (!text.trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{feff}').is_empty()).then(|| Settings::parse(&text))
    }

    /// Takes in what another window of the launcher wrote: `disk` is the file now, `base` as this
    /// one last knew it. A choice changed here since stays; the others are the file's.
    pub fn take_in(&mut self, base: &mut Settings, disk: Settings) {
        for (i, (_, theirs)) in disk.values.iter().enumerate() {
            if self.values[i].1 == base.values[i].1 {
                self.values[i].1.clone_from(theirs);
                self.stored[i] = disk.stored[i];
            }
        }
        *base = disk;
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
        match crate::play::read_text(path) {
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
            Err(e) => return Err(e),
        }
        crate::paths::write_whole(path, output)
    }

    /// The choices back to their defaults, but the game folder (`game_dir`) and what
    /// [`RESET_KEEPS`] names.
    pub fn reset(&mut self, game_dir: &str) {
        for (k, v) in DEFAULTS {
            if !RESET_KEEPS.contains(k) {
                self.set_inherited(k, *v);
            }
        }
        self.set("game_dir", game_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_async_is_off_and_auto_is_a_choice_not_a_migration() {
        assert_eq!(Settings::default().get("async_compute"), "off");
        let partial = Settings::parse("texture_detail = full\nrecording_threads = 5");
        assert_eq!(partial.get("async_compute"), "off");
        assert!(!partial.stored("async_compute"));
        let explicit = Settings::parse("async_compute = auto");
        assert_eq!(Settings::parse(&explicit.text()).get("async_compute"), "auto");
        for dlss in [false, true] {
            let mut chosen = explicit.clone();
            chosen.apply_16gb(dlss);
            assert_eq!(chosen.get("async_compute"), "off");
            assert_eq!(chosen.get("upscaler"), if dlss { "dlss balanced" } else { "fsr balanced" });
        }
    }

    #[test]
    fn the_upscaler_choice_round_trips() {
        // Round-trip fidelity only: the launcher's own default (`fsr
        // balanced`) is PR-10's per-tier decision, not pinned here.
        for value in ["game taa", "fsr quality", "fsr performance", "dlss balanced", "xess quality"] {
            let mut s = Settings::default();
            s.set("upscaler", value);
            assert_eq!(Settings::parse(&s.text()).get("upscaler"), value);
        }
    }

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
        assert!(s.on("discord"), "on without a word from the player");
        s.set("discord", "off");
        s.set("language", "pt-BR");
        s.reset("C:\\g");
        assert!(!s.on("discord"), "a Reset does not put a profile turned off back on Discord");
        assert_eq!(s.get("share_logs"), "off", "a Reset does not turn automated logs on");
        assert_eq!(s.get("logs_notice"), "answered", "nor ask again");
        assert_eq!(s.get("upscaler"), "fsr balanced");
        assert_eq!(s.get("language"), "pt-BR", "the question says it is kept");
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
    fn a_file_in_another_encoding_is_read_whole_and_saved_again() {
        let path = std::env::temp_dir().join(format!("vista-encodings-{}.ini", std::process::id()));
        let text = "game_dir = D:\\Jogos\\\u{c1}rea\r\nupscaler = fsr quality\r\nfuture_4 = kept\r\n";
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        // SAFETY: a plain query.
        let western = unsafe { windows_sys::Win32::Globalization::GetACP() } == 1252;
        let ansi: Vec<u8> = text.chars().map(|c| c as u8).collect();
        let marked = format!("\u{feff}{text}").into_bytes();
        for (bytes, whole) in [(utf16, true), (marked, true), (ansi, western)] {
            std::fs::write(&path, bytes).unwrap();
            let mut s = Settings::load(&path);
            assert_eq!(s.get("upscaler"), "fsr quality");
            if whole {
                assert_eq!(s.get("game_dir"), "D:\\Jogos\\\u{c1}rea");
            }
            s.set("console", "series-x");
            s.save(&path).unwrap();
            let now = std::fs::read_to_string(&path).unwrap();
            assert!(now.contains("future_4 = kept") && now.contains("console = series-x"), "{now}");
            assert_eq!(Settings::load(&path), s);
        }
        std::fs::write(&path, [0; 64]).unwrap();
        assert!(Settings::on_disk(&path).is_none(), "blanked by a power cut");
        std::fs::remove_file(&path).unwrap();
        assert!(Settings::on_disk(&path).is_none());
    }

    #[test]
    fn two_windows_keep_each_others_changes() {
        let path = std::env::temp_dir().join(format!("vista-windows-{}.ini", std::process::id()));
        Settings::default().save(&path).unwrap();
        let open = || (Settings::load(&path), Settings::load(&path));
        let ((mut a, mut a_base), (mut b, mut b_base)) = (open(), open());
        a.set("upscaler", "fsr quality");
        a.set("console", "series-x");
        crate::play::keep(&mut a, &mut a_base, &path).unwrap();
        b.set("frame_rate", "60");
        b.set("console", "series-s");
        b.set("exposure", "1");
        crate::play::keep(&mut b, &mut b_base, &path).unwrap();
        let now = Settings::load(&path);
        assert_eq!((now.get("upscaler"), now.get("frame_rate"), now.get("exposure")), ("fsr quality", "60", "1"));
        assert_eq!(b, now, "and the window shows it");
        // Changed in both: the last one to change it.
        a.set("frame_rate", "30");
        crate::play::keep(&mut a, &mut a_base, &path).unwrap();
        assert_eq!((a.get("frame_rate"), a.get("exposure")), ("30", "1"));
        // The file gone meanwhile: nothing here is lost.
        std::fs::remove_file(&path).unwrap();
        crate::play::keep(&mut b, &mut b_base, &path).unwrap();
        assert_eq!(Settings::load(&path).get("frame_rate"), "60");
        std::fs::remove_file(&path).unwrap();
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

    #[test]
    fn parsing_keeps_the_last_value_and_the_whole_of_it() {
        // A duplicated key: the last line wins, as in the layer's file.
        assert_eq!(Settings::parse("upscaler = fsr quality\nupscaler = dlss quality\n").get("upscaler"), "dlss quality");
        // A value may hold `=` of its own (the `extra` line, a path): only the first splits.
        let s = Settings::parse("extra = LARP_X=1 LARP_Y=2\ngame_dir = D:\\a=b\n");
        assert_eq!((s.get("extra"), s.get("game_dir")), ("LARP_X=1 LARP_Y=2", "D:\\a=b"));
        // An empty value is a value: it replaces the default rather than falling back to it.
        let s = Settings::parse("sharpening =\nconsole =   \n");
        assert_eq!((s.get("sharpening"), s.get("console")), ("", ""));
        // Spacing, blank lines, comments and a section header (this file has none of its own,
        // but a hand-edited one might) do not hide the keys around them.
        let s = Settings::parse("\n; upscaler = dlss quality\n# console = series-x\n[picture]\n  upscaler   =   fsr quality  \nno equals here\n");
        assert_eq!((s.get("upscaler"), s.get("console")), ("fsr quality", "series-s"));
        // A key is lower-case letters and underscores only: anything else is not a key of this
        // file (a future launcher's numbered option is kept on disk by `save`, not read here).
        let s = Settings::parse("UPSCALER = dlss quality\nfuture_2 = kept\nup scaler = dlss quality\nupscaler = fsr quality\n");
        assert_eq!(s.get("upscaler"), "fsr quality");
        assert_eq!(s.get("future_2"), "");
        // Nothing at all, or nothing but space, is the defaults untouched.
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(Settings::parse("  \r\n\r\n"), Settings::default());
    }

    #[test]
    fn the_keyboard_and_trigger_migrations_read_the_old_file() {
        // Before the keyboard's scheme was a choice, Darner's switch said it: an old file with
        // the switch on and no `keyboard` line keeps Darner's scheme, one without it classic.
        assert_eq!(Settings::parse("darner_mouse = on\n").get("keyboard"), "darner");
        assert_eq!(Settings::parse("darner_mouse = off\n").get("keyboard"), "classic");
        assert_eq!(Settings::parse("console = series-x\n").get("keyboard"), "classic");
        // A chosen scheme wins over the old switch, whichever way the switch stands.
        assert_eq!(Settings::parse("keyboard = modern\ndarner_mouse = on\n").get("keyboard"), "modern");
        assert_eq!(Settings::parse("keyboard = darner\ndarner_mouse = off\n").get("keyboard"), "darner");
        // Before `game_seen`, `ds_triggers = off` was the written default and did nothing, so
        // an old file's off is not a choice; beside `game_seen` (even empty) it is one.
        assert_eq!(Settings::parse("ds_triggers = off\n").get("ds_triggers"), "on");
        assert_eq!(Settings::parse("ds_triggers = off\ngame_seen =\n").get("ds_triggers"), "off");
        assert_eq!(Settings::parse("game_seen = x\nds_triggers = off\n").get("ds_triggers"), "off");
    }

    #[test]
    fn the_defaults_table_is_well_formed() {
        let mut seen = Vec::new();
        for &(key, _) in DEFAULTS {
            assert!(!seen.contains(&key), "{key} twice");
            seen.push(key);
            assert!(!key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{key} would not be read back");
        }
        for key in RESET_KEEPS {
            assert!(seen.contains(key), "Reset keeps {key}, which is not a setting");
        }
        for key in RETIRED {
            assert!(!seen.contains(key), "{key} is retired and a setting at once");
        }
        for steps in [DRAW_STEPS, DENSITY_STEPS] {
            let mut seen = Vec::new();
            for step in steps {
                assert!(step.ends_with('%') && !seen.contains(step), "{step}");
                seen.push(step);
            }
        }
        // What is written is what is read back, defaults and all.
        assert_eq!(Settings::parse(&Settings::default().text()), Settings::default());
        // An unknown key is no key: setting it changes nothing, reading it is empty.
        let mut s = Settings::default();
        s.set("not_a_setting", "1");
        assert_eq!(s, Settings::default());
        assert_eq!(s.get("not_a_setting"), "");
        // `on` is the one word, not a family of them.
        for (value, on) in [("on", true), ("off", false), ("ON", false), ("1", false), ("yes", false), ("", false)] {
            s.set("discord", value);
            assert_eq!(s.on("discord"), on, "{value}");
        }
    }

    #[test]
    fn the_16gb_profile_touches_only_its_own_choices() {
        for dlss in [false, true] {
            let mut s = Settings::default();
            let personal = [("language", "pt-BR"), ("resolution", "2560x1440"), ("game_dir", "D:\\Games\\x"), ("keyboard", "modern"), ("exposure", "0.5"), ("extra", "LARP_X=1")];
            for (k, v) in personal {
                s.set(k, v);
            }
            s.apply_16gb(dlss);
            assert_eq!(s.get("upscaler"), if dlss { "dlss balanced" } else { "fsr balanced" });
            for (k, v) in personal {
                assert_eq!(s.get(k), v, "{k} is the player's, not the profile's");
            }
            // Twice is once, and what it wrote is what a restart reads.
            let once = s.clone();
            s.apply_16gb(dlss);
            assert_eq!(s, once);
            assert_eq!(Settings::parse(&s.text()), s);
        }
    }

    #[test]
    fn taking_in_another_windows_file_keeps_this_windows_changes() {
        let mut base = Settings::default();
        let mut here = base.clone();
        here.set("upscaler", "fsr quality");
        let mut disk = base.clone();
        disk.set("upscaler", "dlss quality");
        disk.set("frame_rate", "60");
        here.take_in(&mut base, disk.clone());
        // Changed here since the base: this window's; untouched here: the file's.
        assert_eq!((here.get("upscaler"), here.get("frame_rate")), ("fsr quality", "60"));
        assert_eq!(base, disk, "the base is the file as last seen");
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
