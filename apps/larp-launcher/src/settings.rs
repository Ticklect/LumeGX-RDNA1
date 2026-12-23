//! `launcher.ini`: the launcher's choices, as `launcher.ps1` kept them (the same keys, defaults,
//! order and format, so that an update keeps every choice). A line `key = value`; unknown keys
//! are dropped, a key missing takes its default.

use std::path::Path;

/// Every key with what it is where a file does not name it, in the order they are written. What a
/// new install and a Reset give is `play::fresh`.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("game_dir", ""),
    ("console", "series-s"),
    ("language", "auto"),
    ("window_mode", "windowed"),
    ("resolution", "default"),
    ("frame_rate", "60"),
    ("exposure", "0"),
    ("upscaler", "fsr balanced"),
    ("fsr_version", "newest"),
    ("dlss_model", "e"),
    ("sharpening", "0.2"),
    ("frame_generation", "off"),
    // The pictures of frame generation through a queue of their own: the player's choice only, as
    // the card is lost with it on some PCs (no profile or suggestion sets it).
    ("fg_queue", "off"),
    ("texture_detail", "full"),
    // The limit of the textures' memory: off (the game's default), auto or MB.
    ("texture_memory", "off"),
    // Hidden: `was` where 1.0.12 had saved `auto`, its default, until the game's log has said that
    // it is off now. A file without this key is of an earlier launcher.
    ("texture_auto", ""),
    ("stream_budget", "auto"),
    // Hidden: a saved streaming budget in MB that was too low for the card and is automatic now,
    // until the game's log has said so (see `play::budget_floor`).
    ("budget_raised", ""),
    ("input", "auto"),
    ("keyboard", "classic"),
    ("darner_mouse", "off"),
    ("mouse_sens", "1.0"),
    ("invert_y", "off"),
    ("prompts", "auto"),
    ("ds_triggers", "on"),
    ("first_person", "off"),
    ("perf_panel", "off"),
    // The notice in play that shaders are being compiled: off, needed (the game's default) or always.
    ("shader_notice", "needed"),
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
    // The player was told that MFG Unlocker is on without its DLL (see `play::mfg_missing`).
    ("mfg_seen", "off"),
    // The game's archives found missing or short that the player chose to start with (see `gamefiles`).
    ("files_seen", ""),
    ("extra", ""),
    // The window minimized while the game runs, back when it ends. (Was `close_on_play`: see `parse`.)
    ("hide_on_play", "on"),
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
    // The game's intro movie left out (`-skipToIIS`, `play::arguments`).
    ("skip_intro", "on"),
    // LumeGX and the game on the player's Discord profile, with nothing to set up, as on a console.
    ("discord", "on"),
    ("saves_import", "ask"),
    // Hidden: what the game's own files held of these choices when they were last written or read
    // here (`play::sync_from_game`), so that only what F10 changed since is taken from them.
    ("game_seen", ""),
    ("crash_seen", "0"),
    // Hidden: the last log (its time) that said the card's memory was full and was told of, and the
    // upscaler choice it was told for: each choice is told of once (see `App::offer_lighter`).
    ("full_told", ""),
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

/// The keys a Reset (`play::reset`) leaves; it puts the others back to their defaults: every choice of the pages (the game folder is
/// kept by the caller) but the language, as its question says; the hidden keys are not touched. Nor is the player's answer about
/// automated logs, nor a Discord profile turned off: a Reset must not turn them back on.
pub const RESET_KEEPS: &[&str] = &["music", "music_volume", "music_cap", "game_dir", "language", "nv_heap", "nv_heap_crash", "update_check", "auto_install", "update_skip", "update_done", "saves_import", "crash_seen", "full_told", "share_logs", "install_id", "logs_sent", "logs_notice", "discord", "game_seen"];

/// Keys of earlier launchers that nothing reads any more: a file that has them loads as without
/// them, and the next save leaves them out (they are not kept as another launcher's options).
pub const RETIRED: &[&str] = &["ui_language", "screen_size", "hdr", "metrics", "last_tab", "pipelines_all", "mesh_batch", "cpu_workers", "close_on_play"];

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
        let (mut seen, mut limit) = (false, false);
        let (mut keyboard, mut threads, mut async_compute) = (false, false, false);
        let (mut old, mut hide, mut close) = (None, false, None);
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}');
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim();
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                continue;
            }
            keyboard |= key == "keyboard";
            seen |= key == "game_seen";
            limit |= key == "texture_auto";
            threads |= key == "recording_threads";
            async_compute |= key == "async_compute";
            hide |= key == "hide_on_play";
            if key == "cpu_workers" {
                old = Some(value.trim());
            }
            if key == "close_on_play" {
                close = Some(value.trim());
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
        // 1.0.12 wrote its default of the textures' limit into every file, chosen or not. It made
        // textures very coarse on full cards: off now, once; chosen from here on it stays.
        if !limit && s.get("texture_memory") == "auto" {
            s.set("texture_memory", "off");
            s.set("texture_auto", "was");
        }
        // `close_on_play` was on by default, in every file whether chosen or not: those hide now.
        // Off can only have been chosen, to keep the window where it is: it stays.
        if !hide && close == Some("off") {
            s.set("hide_on_play", "off");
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

    /// The choices back to `fresh`, a new install's (`play::fresh`), but the game folder
    /// (`game_dir`) and what [`RESET_KEEPS`] names.
    pub fn reset(&mut self, game_dir: &str, fresh: &Settings) {
        for (k, v) in &fresh.values {
            if !RESET_KEEPS.contains(k) {
                self.set(k, v.as_str());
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
    fn the_automatic_texture_limit_of_an_older_file_is_off_once() {
        for (text, is, was) in [
            ("", "off", ""),
            ("console = series-s\n", "off", ""),
            ("texture_memory = auto\n", "off", "was"),
            ("texture_memory = off\n", "off", ""),
            ("texture_memory = 800 MB\n", "800 MB", ""),
            ("texture_memory = auto\ntexture_auto = \n", "auto", ""),
        ] {
            let s = Settings::parse(text);
            assert_eq!((s.get("texture_memory"), s.get("texture_auto")), (is, was), "{text}");
            assert_eq!(Settings::parse(&s.text()), s, "{text}");
        }
        // Chosen since, it stays.
        let mut s = Settings::parse("texture_memory = auto\n");
        s.set("texture_memory", "auto");
        assert_eq!(Settings::parse(&s.text()).get("texture_memory"), "auto");
    }

    #[test]
    fn a_window_kept_open_on_play_stays_and_any_other_hides() {
        let of = |text: &str| Settings::parse(text).get("hide_on_play").to_owned();
        assert_eq!(of(""), "on");
        assert_eq!(of("close_on_play = on\r\n"), "on", "the old default, chosen or not");
        assert_eq!(of("close_on_play = off\r\n"), "off", "chosen: the window stays");
        // The new key wins, whatever an older launcher left beside it.
        assert_eq!(of("close_on_play = off\r\nhide_on_play = on\r\n"), "on");
        assert_eq!(of("hide_on_play = off\r\nclose_on_play = on\r\n"), "off");
        // What it was taken as stays through a save.
        assert_eq!(of(&Settings::parse("close_on_play = off\r\n").text()), "off");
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
        let mut fresh = Settings::default();
        fresh.apply_16gb(false);
        s.reset("C:\\g", &fresh);
        assert!(!s.on("discord"), "a Reset does not put a profile turned off back on Discord");
        assert_eq!(s.get("share_logs"), "off", "a Reset does not turn automated logs on");
        assert_eq!(s.get("logs_notice"), "answered", "nor ask again");
        assert_eq!(s.get("upscaler"), "fsr balanced");
        assert_eq!(s.get("language"), "pt-BR", "the question says it is kept");
        assert_eq!(s.get("crash_seen"), "42");
        assert_eq!(s.get("nv_heap"), "2048");
        assert_eq!(s.get("game_dir"), "C:\\g");
        // Only the pipelines play needs made at the menu, and the rest of a new install's profile.
        assert!(!s.on("pipelines_at_menu"));
        assert_eq!((s.get("frame_rate"), s.get("window_mode")), ("30", "borderless"));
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
        let old = "ui_language = pt\r\nscreen_size = off\r\nhdr = on\r\nmetrics = on\r\nlast_tab = advanced\r\nmesh_batch = 032\r\n\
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
