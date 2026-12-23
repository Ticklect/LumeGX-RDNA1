//! The layer's settings for the title (`larp_game::settings`): the
//! settings file beside the saves, the values it gives put into the
//! title's settings blocks at the title's own points, and the menu over
//! the game that changes them (F10, [`input`]).
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`larp_game::settings::When::Reset`).

mod check;
mod extra;
mod file;
mod look;
mod menu;
pub(crate) mod popup;
mod restore;
mod share;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use larp_game::hooks::SettingsManager;
use larp_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Setting, Target, When, size, size_of};

pub use menu::{
    BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, TOGGLE, UP, from_pad,
    input_with_state, is_open,
};
#[cfg(test)]
pub(crate) use menu::{SWALLOW_MAX, Swallow};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
}

impl Opt {
    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
    }

    /// When a change takes effect in this run. One of the layer's own
    /// options does not go through the title's settings manager.
    fn when(&self, live: bool) -> When {
        match self.def.when {
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale) && !larp_gpu::dlss::live() => {
                When::Start("neither DLSS nor FSR is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None if self.def.key == "taa" && larp_gpu::dlss::external_active() && !keep_game_taa() => {
                "default (0)".to_owned()
            }
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// Display text for the F10 overlay menu (localised, unlike [`Self::text`]).
    fn display_text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => display_choice(self.def.target, self.def.choices[i].text),
            None if let Some(ours) = self.def.target.layer_default() => {
                let default_word = larp_core::i18n::text("menu.value.default");
                let ours_label = match self.def.target {
                    Target::Upscaler => larp_core::i18n::text("menu.default.dlss_or_fsr").to_owned(),
                    Target::FrameGenerator => larp_core::i18n::text("menu.default.generator").to_owned(),
                    _ => display_choice(self.def.target, ours),
                };
                format!("{default_word} ({ours_label})")
            }
            None if self.def.key == "taa" && larp_gpu::dlss::external_active() && !keep_game_taa() => {
                format!("{} (0)", larp_core::i18n::text("menu.value.default"))
            }
            None => {
                let title_word = larp_core::i18n::text("menu.value.title");
                match self.title {
                    Some(v) => format!("{title_word} ({})", self.number(v)),
                    None => title_word.to_owned(),
                }
            }
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
    /// What this session started with, taken once when the settings were
    /// loaded (`restore`).
    launch: restore::Snapshot,
    /// The options' defaults, by position ([`defaults`]).
    defaults: Vec<Pick>,
}

impl State {
    /// What a reset gives option `o`.
    fn default_pick(&self, o: usize) -> Pick {
        self.defaults.get(o).copied().flatten()
    }
}

/// The options' defaults where the launcher has its own for them
/// (`LARP_SETTING_DEFAULTS`: `key=value`s as the settings file takes them,
/// parted by `;`), so that a reset in the menu gives what one in the launcher
/// does; `None`, the title's or the layer's, for every other option.
fn defaults(text: &str) -> Vec<Pick> {
    let mut picks = vec![None; SETTINGS.len()];
    for (key, value) in text.split(';').filter_map(|p| p.split_once('=')) {
        let at = SETTINGS.iter().position(|s| s.key == key.trim());
        match at.and_then(|i| Some((i, parse(&SETTINGS[i], value.trim())?))) {
            Some((i, pick)) => picks[i] = pick,
            None => tracing::warn!("settings: LARP_SETTING_DEFAULTS: {key}={value} is no value of an option, not used"),
        }
    }
    picks
}

/// A state of the options as the file at its defaults gives them, with no
/// title and no file: for the menu's tests.
#[cfg(test)]
pub(crate) fn test_state() -> State {
    let opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt { def, wanted: None, running: None, queued: None, title: None, env: None })
        .collect();
    let launch = restore::Snapshot {
        picks: vec![None; opts.len()],
        starts: vec![0; extra::STARTS.len()],
        unlisted: vec![None; extra::STARTS.len()],
        console: None,
        keyboard_driving: false,
        restored: None,
    };
    State {
        path: PathBuf::new(),
        file: file::File::parse(""),
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
        launch,
        defaults: vec![None; SETTINGS.len()],
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// The title's settings manager update's condition was hooked: a change
/// made while the title runs takes effect at once, and [`asking`] runs
/// every frame (the LOD scale's hold rides on it).
static LIVE: AtomicBool = AtomicBool::new(false);
/// The world LOD scale the `lod_scale` option asked for, as f32 bits (`0` =
/// nothing asked): the title's LOD start-up stores 1.0 over it and a
/// subsystem init 0.0, and its per-frame consumer divides by it, so
/// [`lod_scale_once`] puts the asked value back.
static LOD_WANT: AtomicU32 = AtomicU32::new(0);
/// Where the title keeps that scale in the image (the table's global; `0`
/// until `apps/larp` `hooks.rs` `lod_scale` installed it).
static LOD_SCALE_AT: AtomicUsize = AtomicUsize::new(0);
/// Corrections said so far, to the log's sixteen lines a run.
static LOD_SAID: AtomicU8 = AtomicU8::new(0);
/// `LARP_KEEP_GAME_TAA` as written: `Some(true/false)` for a value this
/// option takes, `None` for one it does not (said in the log, not silently
/// read as off -- a mistyped opt-out must not become a silent TAA 0).
fn parse_keep_game_taa(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Opt-in (`LARP_KEEP_GAME_TAA=1`) to keep the title's own TAA pass enabled
/// when DLSS, FSR, or DittoSR is active instead of bypassing it.
fn keep_game_taa() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| match std::env::var("LARP_KEEP_GAME_TAA") {
        Ok(v) => parse_keep_game_taa(&v).unwrap_or_else(|| {
            tracing::warn!(
                "settings: LARP_KEEP_GAME_TAA={v} is not a value this option takes \
                 (1/true/on/yes or 0/false/off/no), not used: the title's TAA is \
                 still forced to 0 under an external upscaler unless taa is chosen"
            );
            false
        }),
        Err(_) => false,
    })
}

fn effective_block_value(
    key: &str,
    explicit: Option<f64>,
    external_upscaler_active: bool,
    keep_taa: bool,
) -> Option<f64> {
    if explicit.is_some() {
        return explicit;
    }
    if key == "taa" && external_upscaler_active && !keep_taa {
        return Some(0.0);
    }
    None
}

/// Whether an apply may learn the title's own value of `key` from the block.
/// For `taa` only the first apply may: later blocks can carry the 0 this
/// layer forced under an external upscaler (or a value the user chose and
/// then unchose), and learning that back as "the title's" would restore
/// TAA 0 -- no anti-aliasing at all -- when the user switches back to the
/// title's own upscaler. The first-read value is the title's, kept.
fn learn_title(key: &str, first: bool, known: bool, draw_scale_guarded: bool) -> bool {
    if key == "taa" && known {
        return false;
    }
    first || !known || !draw_scale_guarded
}

/// The value a queued unchosen `taa` is given when neither the layer nor a
/// remembered title value supplies one and no external upscaler answers:
/// on (1), never a leftover forced 0. Only reachable before the title's
/// first apply has been seen; the title's own value replaces it then.
fn taa_restored(key: &str, external_upscaler_active: bool) -> Option<f64> {
    (key == "taa" && !external_upscaler_active).then_some(1.0)
}

/// Whether the F10 settings menu overlay is currently open (lock-free read).
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

pub(super) fn menu_open() -> bool {
    MENU_OPEN.load(Ordering::Relaxed)
}

pub(super) fn set_menu_open(open: bool) {
    MENU_OPEN.store(open, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn set_menu_open_for_test(open: bool) {
    set_menu_open(open);
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn output_size_alias(text: &str) -> &str {
    let t = text.trim();
    if t.eq_ignore_ascii_case("4k") || t.eq_ignore_ascii_case("2160p") {
        "3840x2160"
    } else if t.eq_ignore_ascii_case("1440p") {
        "2560x1440"
    } else if t.eq_ignore_ascii_case("1080p") {
        "1920x1080"
    } else if t.eq_ignore_ascii_case("936p") {
        "1664x936"
    } else if t.eq_ignore_ascii_case("720p") {
        "1280x720"
    } else {
        t
    }
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    let lookup = if matches!(s.target, Target::OutputSize { .. }) {
        output_size_alias(value)
    } else {
        value
    };
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(lookup))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

fn parse_scale_env(text: &str, min: f64, max: f64) -> Option<f64> {
    let t = text.trim();
    let v = if let Some(pct) = t.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.0
    } else {
        t.parse::<f64>().ok()?
    };
    (v.is_finite() && (min..=max).contains(&v)).then_some(v)
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    let text = if matches!(s.target, Target::OutputSize { .. }) {
        ["LARP_NATIVE_OUTPUT", "LARP_NATIVE_SIZE", var]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())?
    } else {
        std::env::var(var).ok()?
    };
    let value = match s.target {
        // One of the option's own values, by its text (as `settings.ini`
        // takes it), or a part of the output's size.
        Target::UpscalerScale => {
            let t = text.trim();
            s.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| parse_scale_env(t, 0.33, 1.0))
        }
        Target::Field { .. } => text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
            .map(f64::from),
        // One of the option's own values, by its text, or its number; off
        // (`off` or `0`) also leaves the title's upscaler unhooked
        // (`larp_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            // The numbers the layer itself uses: XeSS 4, MVFG 3.
            "4" if s.target == Target::Upscaler => Some(4.0),
            "3" if s.target == Target::FrameGenerator => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        Target::Borderless => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Exposure => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (-2.0..=2.0).contains(v)),
        },
        // One of the option's own values, by its text.
        Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // `off`, `auto`, `share` or any number of MB.
        Target::TextureMemory => larp_gpu::pager::limit::value_of(&text),
        // The same, or its number.
        Target::ShaderNotice | Target::Lighting => parse(s, text.trim()).flatten().map(|i| s.choices[i].value),
        // Also the switch's old numbers, which the documented variable
        // takes: 0 off, 1 on.
        Target::AntiLag2 => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three, 5 four, 6 five.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            "5" => Some(4.0),
            "6" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`) or shorthand (`1440p`).
        Target::OutputSize { .. } => {
            let key = output_size_alias(&text);
            s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(key)).map(|c| c.value)
        }
        // The levels down, 0 to 2 (0 or 1 for a switch), or one of the
        // option's own values.
        Target::TextureDetail
        | Target::FirstPerson
        | Target::DarnerMouse
        | Target::Vignette
        | Target::FilmGrain
        | Target::LensFlares => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::DrawScale => parse_scale_env(&text, 0.20, 1.50),
        Target::CrowdDensity | Target::TrafficDensity => parse_scale_env(&text, 0.0, 1.50),
        Target::Language => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
                Some(-1.0)
            } else {
                larp_core::i18n::language_tag(trimmed)
                    .and_then(|tag| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(tag)))
                    .map(|c| c.value)
            }
        }
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use larp_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::AntiLag2 => larp_gpu::antilag::set(value == Some(1.0)),
        Target::FrameGeneration => {
            larp_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => larp_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => larp_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::Sharpening => larp_gpu::sharpen::ask(value.unwrap_or(0.0)),
        Target::Exposure => larp_gpu::planes::ask_exposure(value.unwrap_or(0.0)),
        Target::Borderless => larp_gpu::ask_borderless(value.map(|v| v >= 0.5)),
        Target::FrameGenerator => larp_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => larp_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::TextureMemory => larp_gpu::pager::limit::ask(value.unwrap_or(larp_gpu::pager::limit::AUTO_VALUE)),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        Target::DarnerMouse => crate::modules::gameinput::mnk::set_enabled(value == Some(1.0)),
        Target::CrowdDensity => crate::population::set_crowd(value.map(|v| v as f32)),
        Target::TrafficDensity => crate::population::set_traffic(value.map(|v| v as f32)),
        Target::Vignette => crate::screenfx::set(crate::screenfx::Effect::Vignette, value == Some(0.0)),
        Target::FilmGrain => crate::screenfx::set(crate::screenfx::Effect::FilmGrain, value == Some(0.0)),
        Target::LensFlares => crate::screenfx::set(crate::screenfx::Effect::LensFlares, value == Some(0.0)),
        Target::ShaderNotice => {
            use larp_gpu::pipeline::notice::{self, Choice};
            notice::set(match value {
                Some(0.0) => Choice::Off,
                Some(2.0) => Choice::Always,
                _ => Choice::Needed,
            });
        }
        Target::Lighting => {
            use larp_gpu::lighting::{self, Light};
            lighting::ask(if value == Some(1.0) { Light::Simple } else { Light::Normal });
        }
        Target::Language => {
            const LANG_TAGS: [&str; 11] =
                ["en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru", "it"];
            let tag = match value {
                Some(v) if v >= 0.0 => LANG_TAGS.get(v as usize).copied(),
                _ => None,
            };
            larp_core::i18n::set_language(tag);
        }
        Target::Field { .. } | Target::OutputSize { .. } | Target::DrawScale => {}
    }
}

fn display_choice(target: Target, text: &str) -> String {
    if target == Target::Language {
        return larp_core::i18n::language_name(text).unwrap_or(text).to_owned();
    }
    let key = match text {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "low" => Some("menu.choice.low"),
        "medium" => Some("menu.choice.medium"),
        "high" => Some("menu.choice.high"),
        "ultra" => Some("menu.choice.ultra"),
        "native" => Some("menu.choice.native"),
        "quality" => Some("menu.choice.quality"),
        "balanced" => Some("menu.choice.balanced"),
        "performance" => Some("menu.choice.performance"),
        "ultra performance" => Some("menu.choice.ultra_performance"),
        "boost" => Some("menu.choice.boost"),
        "full" => Some("menu.choice.full"),
        "1 level down" => Some("menu.choice.1_level_down"),
        "2 levels down" => Some("menu.choice.2_levels_down"),
        "auto" => Some("menu.choice.auto"),
        "needed" => Some("menu.choice.needed"),
        "always" => Some("menu.choice.always"),
        "normal" => Some("menu.choice.normal"),
        "simple" => Some("menu.choice.simple"),
        _ => None,
    };
    key.map_or_else(|| text.to_owned(), |k| larp_core::i18n::text(k).to_owned())
}

/// How one of the layer's own options stands, where it can say: a line
/// for the menu, empty with nothing to say.
fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => larp_gpu::reflex::status(),
        // The menu's line for Anti-Lag 2 comes with its status text.
        Target::AntiLag2 => String::new(),
        Target::FrameGeneration => larp_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => larp_gpu::dlss::status(),
        Target::Sharpening => larp_gpu::sharpen::status(),
        Target::Exposure => larp_gpu::planes::exposure_status(),
        Target::Borderless => larp_gpu::borderless_status(),
        Target::FrameGenerator => larp_gpu::dlssfg::status(),
        Target::TextureDetail => larp_gpu::cardmem::texture_drop_status(),
        Target::TextureMemory => match larp_gpu::pager::limit::now() {
            Some((used, Some(limit))) => larp_core::i18n::format("status.texture_memory", &[&used, &limit]),
            Some((used, None)) => larp_core::i18n::format("status.texture_memory_free", &[&used]),
            None => String::new(),
        },
        Target::CrowdDensity | Target::TrafficDensity => crate::population::status(),
        Target::Lighting => larp_gpu::lighting::status(),
        Target::Language
        | Target::FirstPerson
        | Target::DarnerMouse
        | Target::DrawScale
        | Target::Vignette
        | Target::FilmGrain
        | Target::LensFlares
        | Target::ShaderNotice
        | Target::Field { .. }
        | Target::OutputSize { .. } => {
            String::new()
        }
    }
}

pub use extra::{set_by_menu, shader_heap_is};

/// The menu's own file beside the settings file (`menu::menu_file`).
fn menu_path(settings: &Path) -> PathBuf {
    settings.with_file_name("menu_style.ini")
}

/// A settings file's text, decoded as `controls.ini` is
/// (`mouse::decode_controls`): UTF-16 by its byte order mark, else UTF-8
/// with any byte that is not (a code page's accented letter in a comment)
/// replaced, and without a leading byte order mark. Read as strict UTF-8,
/// such a file was refused whole: none of its values was used, and the
/// menu's next change wrote it anew from what it had, nothing.
fn read_text(path: &Path) -> std::io::Result<String> {
    let text = crate::modules::gameinput::mouse::decode_controls(&std::fs::read(path)?);
    Ok(match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_owned(),
        None => text,
    })
}

/// The menu's own file as key and value.
fn menu_values(settings: &Path) -> std::collections::BTreeMap<String, String> {
    let text = read_text(&menu_path(settings)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect()
}

/// A value of the menu's own file beside `settings`.
pub fn menu_value(settings: &Path, key: &str) -> Option<String> {
    menu_values(settings).remove(key)
}

/// The console chosen in the settings menu for the next start: true for
/// Series S, false for Series X, none if not chosen.
pub fn chosen_console(settings: &Path) -> Option<bool> {
    match menu_value(settings, "console")?.as_str() {
        "series-s" => Some(true),
        "series-x" => Some(false),
        _ => None,
    }
}

static CONSOLE_FROM_COMMAND_LINE: AtomicBool = AtomicBool::new(false);

/// Whether the command line chose the console (the menu's choice is then
/// not used).
pub fn console_from_command_line(given: bool) {
    CONSOLE_FROM_COMMAND_LINE.store(given, Ordering::Relaxed);
}

/// Writes the file's text, through a new file put in its place.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
/// Returns the explicitly requested output resolution `(width, height)` from
/// `LARP_RESOLUTION` or `settings.ini`, or `None` when left at default.
pub fn requested_resolution() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    for o in &s.opts {
        if matches!(o.def.target, Target::OutputSize { .. }) {
            let val = o
                .env
                .as_ref()
                .map(|(_, v)| *v)
                .or_else(|| o.running.map(|i| o.def.choices[i].value));
            if let Some(v) = val {
                return Some(size_of(v));
            }
        }
    }
    None
}

/// A key as comparisons see it: lower case, every run of characters that
/// are not letters or digits one `_`, none at either end. So
/// `Upscaler-Mode`, `upscaler mode` and `upscaler_mode` are one key.
fn normalised_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for c in key.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_owned()
}

/// How many single-character edits turn `a` into `b` (Levenshtein).
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            next.push((row[j] + cost).min(row[j + 1] + 1).min(next[j] + 1));
        }
        row = next;
    }
    row[b.len()]
}

/// The known key an unknown one most likely meant, for a warning only:
/// the suggestion is never applied, the unknown key stays ignored and
/// the option keeps whatever it already had. A key that is a known one
/// but for case or separators, the menu label of one written as a key
/// (another build's file: `texture_distance_all` for the option this
/// build keys `tex_lod_scale_global` and labels "Texture distance,
/// all"), a whole trailing part of one (`sharpening` for
/// `upscaler_sharpening`), or within a few edits of exactly one known
/// key or label is suggested; anything further, or as close to two
/// known keys as to one (`shadow_quality`), suggests nothing rather
/// than guess. `known` is each option's key and label.
fn suggest_key<'a>(
    unknown: &str,
    known: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<&'a str> {
    let want = normalised_key(unknown);
    if want.is_empty() {
        return None;
    }
    let known: Vec<(&'a str, String, String)> = known
        .into_iter()
        .map(|(k, label)| (k, normalised_key(k), normalised_key(label)))
        .collect();
    if let Some((k, _, _)) = known
        .iter()
        .find(|(_, n, label)| *n == want || *label == want)
    {
        return Some(k);
    }
    // A whole trailing part of exactly one known key.
    let suffix: Vec<&'a str> = known
        .iter()
        .filter(|(_, n, _)| {
            n.len() > want.len()
                && n.ends_with(&want)
                && n.as_bytes()[n.len() - want.len() - 1] == b'_'
        })
        .map(|(k, _, _)| *k)
        .collect();
    if suffix.len() == 1 {
        return Some(suffix[0]);
    }
    if suffix.len() > 1 {
        return None;
    }
    // A few edits from exactly one known key or label, starting with
    // the same letter: without that, another build's `hud_scale` is
    // two edits from `lod_scale` and would be offered as its typo.
    // The allowance grows with the key, so a short key is not matched
    // to a different short one.
    let allowance = (want.len() / 4).clamp(1, 3);
    let mut best: Option<(usize, &'a str)> = None;
    let mut tied = false;
    for (k, n, label) in &known {
        let near = |candidate: &str| {
            if candidate.as_bytes().first() == want.as_bytes().first() {
                edit_distance(&want, candidate)
            } else {
                usize::MAX
            }
        };
        let d = near(n).min(near(label));
        if d > allowance {
            continue;
        }
        match best {
            Some((bd, _)) if d > bd => {}
            Some((bd, _)) if d == bd => tied = true,
            _ => {
                best = Some((d, k));
                tied = false;
            }
        }
    }
    if tied { None } else { best.map(|(_, k)| k) }
}

/// The unknown keys of a settings file as warning lines: how many there
/// were in all, then each distinct key once with the lines it was on
/// and, where one is close, the known key it may have meant. A file
/// from another build can carry dozens; one line each buried the rest
/// of the start-up log, and none of them was applied either way.
fn unknown_key_warnings(path: &Path, unknown: &[(usize, String)]) -> Vec<String> {
    if unknown.is_empty() {
        return Vec::new();
    }
    let mut distinct: Vec<(&str, Vec<usize>)> = Vec::new();
    for (line, key) in unknown {
        match distinct.iter_mut().find(|(k, _)| *k == key) {
            Some((_, lines)) => lines.push(*line),
            None => distinct.push((key, vec![*line])),
        }
    }
    let known = || SETTINGS.iter().map(|s| (s.key, s.label));
    let named: Vec<String> = distinct
        .iter()
        .map(|(key, lines)| {
            let lines: Vec<String> = lines.iter().map(usize::to_string).collect();
            match suggest_key(key, known()) {
                Some(meant) => format!(
                    "`{key}` (line {}; did you mean `{meant}`? not applied)",
                    lines.join(", ")
                ),
                None => format!("`{key}` (line {})", lines.join(", ")),
            }
        })
        .collect();
    let mut out = vec![format!(
        "settings: {}: {} unknown key{} ignored ({} distinct); no value from them is used, and a suggestion is never applied for you",
        path.display(),
        unknown.len(),
        if unknown.len() == 1 { "" } else { "s" },
        distinct.len()
    )];
    // A few to a line, so the whole list stays in the log without one
    // line running to the length of the file it came from.
    for chunk in named.chunks(6) {
        out.push(format!(
            "settings: unknown keys ignored: {}",
            chunk.join(", ")
        ));
    }
    out
}

pub fn load(path: PathBuf) {
    let text = match read_text(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    // Read lossily: a menu change saves the file as UTF-8, and such a byte
    // stays U+FFFD from then on, so say where it is while it can be fixed.
    for (i, line) in text.lines().enumerate() {
        if line.contains('\u{FFFD}') {
            tracing::warn!(
                "settings: {} line {}: a byte that is not text in UTF-8 or UTF-16, read as U+FFFD (a change in the menu saves it that way)",
                path.display(),
                i + 1
            );
        }
    }
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env(def),
        })
        .collect();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    // Unknown keys are gathered and said together below, with a did-you-mean
    // where one is close: a file from another build can carry dozens, and a
    // warning each buried the start-up log. None of them is applied.
    let mut unknown: Vec<(usize, String)> = Vec::new();
    for e in file.entries() {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            // (an older build's option left at its default asks for nothing, as in `check`)
            if !e.value.eq_ignore_ascii_case("default") {
                unknown.push((e.line, e.key.to_owned()));
            }
            continue;
        };
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    for line in unknown_key_warnings(&path, &unknown) {
        tracing::warn!("{line}");
    }
    for o in &mut opts {
        o.running = o.wanted;
        if o.def.target != Target::Language || o.written().is_some() {
            ours(o.def.target, o.written());
        }
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.len(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    println!("upscaler       {}", upscaler_line(&opts));
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        let given = match (&o.env, o.running) {
            (Some((_, v)), _) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            (None, Some(i)) => format!("{} from {}", o.def.choices[i].text, path.display()),
            (None, None) => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    let mut loaded = State {
        path,
        file,
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
        launch: restore::Snapshot::default(),
        defaults: defaults(&std::env::var("LARP_SETTING_DEFAULTS").unwrap_or_default()),
    };
    // What this session started with, before any change in the menu.
    loaded.launch = restore::read(&loaded);
    *state() = Some(loaded);
    larp_gpu::on_presenter_message(Some(presenter_message));
}

/// What the run begins with of the upscaler, its render size and the title's
/// own anti-aliasing, the defaults too.
fn upscaler_line(opts: &[Opt]) -> String {
    let of = |key: &str| {
        let o = opts.iter().find(|o| o.def.key == key);
        let text = o.map_or_else(String::new, |o| o.env.as_ref().map_or_else(|| o.text(o.running), |(t, _)| t.clone()));
        (text, o.and_then(Opt::written))
    };
    let ((upscaler, _), (mode, scale), (taa, chosen)) = (of("upscaler"), of("upscaler_mode"), of("taa"));
    // (0.5: what `larp_gpu::dlss` renders at with nothing asked.)
    let scale = scale.unwrap_or(0.5);
    let taa = match chosen {
        Some(_) => format!("{taa}, chosen"),
        None if keep_game_taa() => "kept beside it".to_owned(),
        None => "off beside one of the layer's".to_owned(),
    };
    format!("asked {upscaler}; mode {mode}, {scale:.3} of the output size each way; the title's TAA {taa}")
}

/// The title's layer settings at `settings` read as a run reads them, with no
/// title running (`larp settings`): the title's storage beside them, so that
/// `controls.ini` is looked for where a run looks.
fn load_offline(settings: PathBuf) {
    crate::runtime::set_title(crate::runtime::Title { storage: settings.with_file_name("storage"), ..Default::default() });
    load(settings);
}

/// `larp settings export`: what F10 > Export settings writes, for the title
/// whose layer settings are `settings` (the menu's file beside them, its
/// `controls.ini` where a run finds it), written to `out` with the game not
/// running. The note the menu shows.
pub fn export_to(settings: PathBuf, out: &Path) -> Result<String, String> {
    load_offline(settings);
    let guard = state();
    let s = guard.as_ref().ok_or("the settings were not read")?;
    share::export_to(s, out)
}

/// `larp settings check`: what in the title's settings files this build does not know or take
/// (`check`), and what to do about it. `variables`: the `LARP_*` ones the player sets, checked too.
pub fn check(settings: &Path, variables: &str) -> Result<String, String> {
    check::report(settings, variables)
}

/// `larp settings clean`: the faulty lines out, the files as they were kept beside them.
pub fn clean(settings: &Path) -> Result<String, String> {
    check::clean(settings)
}

/// `larp settings reset`: the files set aside, everything at its default at the next start.
pub fn reset(settings: &Path) -> Result<String, String> {
    check::reset(settings)
}

/// `larp settings import`: `file`, an export, applied as F10 > Import
/// settings applies it (each value saved where the menu saves it), with the
/// game not running. The note the menu shows.
pub fn import_from(settings: PathBuf, file: &Path) -> Result<String, String> {
    load_offline(settings);
    let mut guard = state();
    let s = guard.as_mut().ok_or("the settings were not read")?;
    // No title runs: all of it is taken at the next start, so nothing "needs a restart".
    share::import_checked(s, file).map(|mut outcome| {
        outcome.restart = false;
        outcome.note()
    })
}

/// The layer's own window's messages, as the title's window gives them (`lifecycle`): its close
/// ends the title; the others are for the built-in mouse and keyboard (`gameinput::mouse`), none
/// while Darner's mouse and keyboard is on.
fn presenter_message(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    use crate::modules::gameinput::{mnk, mouse};
    if crate::modules::lifecycle::own_window_closed(message, wparam) {
        return true;
    }
    if is_open() {
        // As `lifecycle` does for the title's window: the mouse let go first, then the menu's.
        if !mnk::enabled() {
            mouse::handle_window_message(hwnd, 0, 0, 0);
        }
        if menu_mouse(hwnd, message, wparam, lparam).is_some() {
            return true;
        }
    }
    !mnk::enabled() && mouse::handle_window_message(hwnd, message, wparam, lparam)
}

/// A window's mouse message while the menu is open: the answer to give the system, or `None`
/// for a message that goes its usual way (all of them with the menu closed). The mouse is let go
/// for the menu before (`gameinput`), so the system's cursor is over the picture.
pub(crate) fn menu_mouse(hwnd: windows_sys::Win32::Foundation::HWND, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    use look::Pointer;
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    static LAST: AtomicU32 = AtomicU32::new(u32::MAX);
    static WHEEL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    if !is_open() {
        return None;
    }
    if message == wm::WM_SETCURSOR && (lparam & 0xFFFF) as u32 == wm::HTCLIENT {
        // SAFETY: the system's arrow, set on the window's thread.
        unsafe { wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)) };
        return Some(1);
    }
    if !matches!(message, wm::WM_MOUSEMOVE | wm::WM_LBUTTONDOWN | wm::WM_LBUTTONUP | wm::WM_LBUTTONDBLCLK | wm::WM_RBUTTONDOWN | wm::WM_MOUSEWHEEL) {
        return None;
    }
    let mut at = POINT { x: i32::from(lparam as u16 as i16), y: i32::from((lparam >> 16) as u16 as i16) };
    let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain queries of the window whose message this is.
    unsafe {
        if message == wm::WM_MOUSEWHEEL {
            ScreenToClient(hwnd, &mut at);
        }
        if wm::GetClientRect(hwnd, &mut client) == 0 || client.right <= 0 || client.bottom <= 0 {
            return None;
        }
    }
    // The picture covers the window, whatever its own size.
    let (x, y) = ((at.x as f32 + 0.5) / client.right as f32, (at.y as f32 + 0.5) / client.bottom as f32);
    let taken = match message {
        wm::WM_MOUSEMOVE => {
            // The system sends moves of a mouse that did not move (a window shown, a cursor set).
            LAST.swap(lparam as u32, Ordering::Relaxed) == lparam as u32 || menu::pointer(x, y, Pointer::Moved)
        }
        wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => menu::pointer(x, y, Pointer::Pressed),
        // Of a press the menu took: the title sees neither.
        wm::WM_LBUTTONUP => menu::pointer_taken(),
        wm::WM_RBUTTONDOWN => menu::pointer_back(),
        _ => {
            let turned = WHEEL.fetch_add(i32::from((wparam >> 16) as u16 as i16), Ordering::Relaxed) + i32::from((wparam >> 16) as u16 as i16);
            let notches = turned / 120;
            WHEEL.fetch_sub(notches * 120, Ordering::Relaxed);
            notches == 0 || menu::pointer(x, y, Pointer::Wheel(notches))
        }
    };
    taken.then_some(0)
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    LIVE.store(live, Ordering::Relaxed);
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        larp_gpu::on_report(count::report);
    }
}

/// Whether the title's update's condition is hooked: a change made while
/// the title runs takes effect at once, and [`asking`] (with the LOD
/// scale's hold in it) runs every frame.
pub fn live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

/// Where the title keeps its world LOD scale, in the image
/// (`larp_game::hooks::LodScale`).
pub fn lod_scale_at(at: usize) {
    LOD_SCALE_AT.store(at, Ordering::Relaxed);
}

/// The value the `lod_scale` option asks this run for, `None` for the
/// title's own: as much of it as the hold needs (`0` = nothing asked).
fn lod_want(want: Option<f64>) {
    LOD_WANT.store(want.map_or(0, |v| (v as f32).to_bits()), Ordering::Relaxed);
}

/// One look at the title's world LOD scale and its correction: the value
/// found before the write, when it wrote. Nothing is touched while nothing
/// is asked for, and an equal value is not written again.
fn lod_hold(want: u32, at: usize) -> Option<u32> {
    if want == 0 || at == 0 {
        return None;
    }
    // SAFETY: the global the table names, in the image at `at` (the caller
    // stored the table's RVA plus the base, before the title ran): a f32,
    // read and written here as the u32 the title's own store makes it.
    let was = unsafe { (at as *const u32).read_volatile() };
    if was == want {
        return None;
    }
    // SAFETY: as above; the same width and alignment the title stores it with.
    unsafe { (at as *mut u32).write_volatile(want) };
    Some(was)
}

/// Whether a correction may be said: sixteen lines a run, then silence.
fn lod_say(said: &AtomicU8) -> bool {
    let n = said.load(Ordering::Relaxed);
    if n >= 16 {
        return false;
    }
    said.store(n + 1, Ordering::Relaxed);
    true
}

/// One hold of the title's world LOD scale: what the `lod_scale` option
/// asked for is put back whenever the title has replaced it (its LOD
/// start-up stores 1.0 at +0x1df504d, a subsystem init 0.0 at +0x5c7c855,
/// and the per-frame consumer divides by it, so 0.0 is worse than 1.0).
///
/// Called at the entry of the settings manager update's condition, which
/// the title asks every frame in the world, so the correction lands before
/// the next frame; from a thread's loop when that condition is not watched
/// (no hook of it in this build).
pub fn lod_scale_once() {
    let want = LOD_WANT.load(Ordering::Relaxed);
    let Some(was) = lod_hold(want, LOD_SCALE_AT.load(Ordering::Relaxed)) else {
        return;
    };
    if lod_say(&LOD_SAID) {
        tracing::info!(
            "settings: object detail distance put back to {} (the title's LOD start-up stored {})",
            f32::from_bits(want),
            f32::from_bits(was)
        );
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use larp_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::Upscaler
            | Target::Sharpening
            | Target::Exposure
            | Target::Borderless
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::TextureMemory
            | Target::FirstPerson
            | Target::DarnerMouse
            | Target::Language
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::Vignette
            | Target::FilmGrain
            | Target::LensFlares
            | Target::ShaderNotice
            | Target::Lighting => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
                // When rendering below 4K (e.g. 2560x1440 or 1920x1080 on Series X), enable
                // the title's legacy 4K UI layout flag (+0x638) and size (+0x63C/+0x640) so
                // HUD/menus scale properly and match the patched UI memory pool (Issues #7, #14).
                if (w, h) != (3840, 2160) {
                    write(block, 0x638, Kind::Bool, 1.0);
                    write(block, 0x63C, Kind::U32, 3840.0);
                    write(block, 0x640, Kind::U32, 2160.0);
                }
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::Upscaler
            | Target::Sharpening
            | Target::Exposure
            | Target::Borderless
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::TextureMemory
            | Target::FirstPerson
            | Target::DarnerMouse
            | Target::Language
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::Vignette
            | Target::FilmGrain
            | Target::LensFlares
            | Target::ShaderNotice
            | Target::Lighting => {}
        }
    }
}

fn is_draw_scale_controlled(key: &str) -> bool {
    matches!(key, "lod_scale" | "grass_lod" | "small_cull_threshold")
}

fn draw_scale_value(opts: &[Opt]) -> Option<f64> {
    opts.iter()
        .find(|o| o.def.target == Target::DrawScale)
        .and_then(Opt::written)
}

/// Scales un-overridden draw-distance fields (`lod_scale`, `grass_lod`,
/// and inverse `small_cull_threshold` for `< 1.0`) from their captured base `o.title`,
/// or restores `o.title` when `scale` is `None`.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn apply_draw_scale(block: *mut u8, opts: &[Opt], scale: Option<f64>) {
    for o in opts {
        if !is_draw_scale_controlled(o.def.key) || o.written().is_some() {
            continue;
        }
        let Some(base) = o.title else {
            continue;
        };
        let val = match scale {
            None => base,
            Some(s) => match o.def.key {
                "lod_scale" => {
                    if base > 0.0 {
                        (base * s).clamp(0.15, 4.0)
                    } else {
                        base
                    }
                }
                "grass_lod" => {
                    if base > 0.0 {
                        (base * s).clamp(0.10, 4.0)
                    } else {
                        base
                    }
                }
                "small_cull_threshold" => {
                    if s < 1.0 {
                        if base > 0.0 {
                            (base / s).min(4.0)
                        } else {
                            ((1.0 - s) * 2.5).clamp(0.0, 4.0)
                        }
                    } else {
                        base
                    }
                }
                _ => base,
            },
        };
        // SAFETY: `o.def.target` is a valid `Target::Field` within `BLOCK_SIZE` bytes of `block`.
        unsafe { put(block, o.def.target, val) };
    }
}

/// The title's settings that change its light, its shadows or what our own lighting reads of them, in the order the log
/// gives them (those players change most come first).
const LIGHT_SETTINGS: [&str; 26] = [
    "global_illumination_quality",
    "lighting_quality",
    "directional_shadow_quality",
    "local_shadow_quality",
    "shadow_soft_shadows",
    "reflection_quality",
    "volumetrics_quality",
    "volumetrics_lighting_quality",
    "rt_local_shadows",
    "rt_directional_shadows",
    "rt_lod_light_shadows",
    "rt_dynamic_shadows",
    "shadow_particle_shadows",
    "directional_screen_space_shadow_quality",
    "world_height_shadow_quality",
    "alpha_transmission",
    "ssro_sample_count",
    "bvh_quality",
    "mirror_quality",
    "timecycle_quality",
    "vrs_enabled",
    "gamma",
    "exposure",
    "resolution",
    "upscaler",
    "upscaler_mode",
];

/// The light settings a block holds, those of ours (the upscaler) as this run has them; `*` behind a value the player or
/// a variable set.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn light_line(block: *const u8, opts: &[Opt]) -> String {
    let one = |key: &&str| {
        let o = opts.iter().find(|o| o.def.key == *key)?;
        // SAFETY: the caller's block.
        let v = unsafe { get(block, o.def.target) }.or_else(|| o.written());
        let own = if o.written().is_some() { "*" } else { "" };
        Some(format!("{key} {}{own}", v.map_or("default".to_owned(), |v| o.number(v))))
    };
    LIGHT_SETTINGS.iter().filter_map(one).collect::<Vec<_>>().join(", ")
}

/// Whether `line` is another than the last given (which it then becomes).
fn light_changed(last: &Mutex<String>, line: &str) -> bool {
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    if *last == line {
        return false;
    }
    line.clone_into(&mut last);
    true
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    let external_upscaler = larp_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    let draw_scale = draw_scale_value(&s.opts);
    let mut ours = Vec::new();
    for o in &mut s.opts {
        if o.def.key == "lod_scale" {
            lod_want(o.written());
        }
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        match effective_block_value(o.def.key, o.written(), external_upscaler, keep_taa) {
            None => {
                if learn_title(
                    o.def.key,
                    first,
                    o.title.is_some(),
                    draw_scale.is_some() && is_draw_scale_controlled(o.def.key),
                ) {
                    o.title = Some(was);
                }
            }
            Some(v) => {
                if first {
                    o.title = Some(was);
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("LARP_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (LARP_FRAME_RATE)"
                    );
                }
            }
        }
    }
    if let Some(scale) = draw_scale {
        // SAFETY: `block` is writable (`BLOCK_SIZE` bytes) per caller contract.
        unsafe { apply_draw_scale(block, &s.opts, Some(scale)) };
        if first {
            ours.push(format!("draw_scale {}%", (scale * 100.0).round() as u32));
        }
    }
    // The cap the title is about to run with, ours or its own: the frame clock keeps it.
    if let Some(o) = s.opts.iter().find(|o| o.def.key == "frame_rate") {
        // SAFETY: the caller's block.
        if let Some(rate) = unsafe { get(block, o.def.target) } {
            larp_gpu::frame::set_rate(rate as u32);
        }
    }
    if first {
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
        // What tells the graphics presets apart: bvh_quality 0 Series S, 2 Series X, 3 PS5 Pro.
        let own: Vec<String> = ["bvh_quality", "rt_local_shadows", "rt_directional_shadows", "global_illumination_quality"]
            .iter()
            .filter_map(|k| s.opts.iter().find(|o| o.def.key == *k))
            .filter_map(|o| Some(format!("{} {}", o.def.key, o.number(o.title?))))
            .collect();
        println!("settings       the graphics preset the title loaded: {}", own.join(", "));
    }
    static LIGHT: Mutex<String> = Mutex::new(String::new());
    // SAFETY: the caller's block.
    let light = unsafe { light_line(block, &s.opts) };
    if light_changed(&LIGHT, &light) {
        println!("settings       the light settings in force (* set by the player): {light}");
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`larp_game::settings::When::Reset`).
///
/// The frame's ask is also where the world LOD scale is held
/// ([`lod_scale_once`]): before any return, so a frame that hands nothing
/// over still corrects the scale the title's LOD start-up or its
/// subsystem init has replaced.
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    // (before any return: a frame that hands nothing over still corrects the
    // scale the title's LOD start-up or its subsystem init replaced)
    lod_scale_once();
    #[cfg(feature = "diagnostics")]
    count::asked();
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    if QUEUED.load(Ordering::Acquire) {
        count::waiting();
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // A change that needs a frame reset, and maybe more to come: all of them
    // with the one reset.
    if larp_gpu::dlss::reset_waits() && s.opts.iter().any(|o| o.queued.is_some() && o.def.when == When::Reset) {
        return;
    }
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        if QUEUED.load(Ordering::Acquire) {
            count::held();
        }
        return;
    }
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    let mut given = Vec::new();
    let external_upscaler = larp_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    let mut recalc_draw_scale = false;
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        if o.def.target == Target::DrawScale {
            recalc_draw_scale = true;
            given.push(format!(
                "draw_scale={}",
                pick.map_or("default", |i| o.def.choices[i].text)
            ));
        } else if o.def.target.in_block()
            && let Some(v) = effective_block_value(
                o.def.key,
                pick.map(|i| o.def.choices[i].value),
                external_upscaler,
                keep_taa,
            )
            .or(o.title)
            .or_else(|| taa_restored(o.def.key, external_upscaler))
        {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, v) };
            given.push(format!("{}={}", o.def.key, o.number(v)));
            if is_draw_scale_controlled(o.def.key) && pick.is_none() {
                recalc_draw_scale = true;
            }
        }
    }
    if recalc_draw_scale {
        let scale = draw_scale_value(&s.opts);
        // SAFETY: our copy, BLOCK_SIZE bytes.
        unsafe { apply_draw_scale(block, &s.opts, scale) };
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

#[cfg(test)]
mod close_tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SC_CLOSE, WM_CLOSE, WM_SYSCOMMAND};

    use crate::modules::lifecycle::RegisterAppStateChangeNotification;

    const CHILD: &str = "LARP_TEST_CLOSE_CHILD";

    extern "system" fn suspend(_: u8, _: *mut std::ffi::c_void) {
        println!("suspend routine");
        // Closed once more while the title is ending.
        assert!(larp_gpu::dispatch_presenter_message(std::ptr::null_mut(), WM_CLOSE, 0, 0));
    }

    /// In a process of its own, which the close ends.
    #[test]
    fn closing_the_layers_own_window_suspends_the_title_once_and_ends_it() {
        if let Ok(how) = std::env::var(CHILD) {
            let mut id = 0usize;
            assert_eq!(RegisterAppStateChangeNotification(Some(suspend), std::ptr::null_mut(), &mut id), 0);
            larp_gpu::on_presenter_message(Some(super::presenter_message));
            // The low four bits are the system's own.
            let (message, wparam) = if how == "button" { (WM_SYSCOMMAND, SC_CLOSE as usize | 2) } else { (WM_CLOSE, 0) };
            for _ in 0..2 {
                assert!(larp_gpu::dispatch_presenter_message(std::ptr::null_mut(), message, wparam, 0));
            }
            std::thread::sleep(std::time::Duration::from_secs(20));
            panic!("the title was not ended");
        }
        for how in ["button", "message"] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "settings::close_tests::closing_the_layers_own_window_suspends_the_title_once_and_ends_it", "--nocapture"])
                .env(CHILD, how)
                .env("LARP_CACHE_DIR", std::env::temp_dir().join(format!("larp-close-test-{}", std::process::id())))
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{how}: {text}");
            assert_eq!(text.matches("suspend routine").count(), 1, "{how}: {text}");
            // Ended by the close, not by the test's end.
            assert!(!text.contains("test result"), "{how}: {text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log names every light setting of the table, marks the player's own, and says a set of values once.
    #[test]
    fn the_light_settings_are_said_once_a_change() {
        let mut s = test_state();
        let at = |key: &str| SETTINGS.iter().position(|d| d.key == key).unwrap();
        for key in LIGHT_SETTINGS {
            at(key);
        }
        let mut block = vec![0u8; BLOCK_SIZE];
        let gi = at("global_illumination_quality");
        let low = parse(&SETTINGS[gi], "low").unwrap();
        // SAFETY: a block of ours, of the size asked.
        let line = |b: &[u8], s: &State| unsafe { light_line(b.as_ptr(), &s.opts) };
        let before = line(&block, &s);
        assert_eq!(before.split(", ").count(), LIGHT_SETTINGS.len(), "{before}");
        assert!(!before.contains('*'), "{before}");
        s.opts[gi].running = low;
        // SAFETY: as above.
        unsafe { put(block.as_mut_ptr(), SETTINGS[gi].target, SETTINGS[gi].choices[low.unwrap()].value) };
        let after = line(&block, &s);
        assert!(after.starts_with("global_illumination_quality low*, "), "{after}");
        let last = Mutex::new(String::new());
        assert_eq!([&before, &before, &after, &after, &before].map(|l| light_changed(&last, l)), [true, false, true, false, true]);
    }

    /// A change of an option that waits for the next start is kept for it alone: the title's
    /// settings go on with the value it started with, at every apply.
    #[test]
    fn a_change_for_the_next_start_leaves_the_running_value() {
        let mut s = test_state();
        s.live = true;
        s.path = std::env::temp_dir().join(format!("lumegx-next-start-{}.ini", std::process::id()));
        let at = |key: &str| SETTINGS.iter().position(|d| d.key == key).unwrap();
        let shadows = at("rt_local_shadows");
        let high = parse(&SETTINGS[shadows], "high").unwrap();
        menu::change(&mut s, shadows, high);
        let _ = std::fs::remove_file(&s.path);
        let o = &s.opts[shadows];
        assert_eq!((o.wanted, o.running), (high, None));
        assert!(o.queued.is_none() && o.written().is_none());
    }

    #[test]
    fn taa_bypass_follows_external_upscaler_and_explicit_overrides() {
        // Default TAA is bypassed to 0 when an external upscaler (DLSS/FSR/DittoSR) is active.
        assert_eq!(effective_block_value("taa", None, true, false), Some(0.0));
        // Title's own upscaler leaves TAA untouched so the title's default (1) applies.
        assert_eq!(effective_block_value("taa", None, false, false), None);
        // Explicit user choice (menu or options.ini) always wins over automatic bypass.
        assert_eq!(effective_block_value("taa", Some(1.0), true, false), Some(1.0));
        assert_eq!(effective_block_value("taa", Some(2.0), true, false), Some(2.0));
        // LARP_KEEP_GAME_TAA=1 opt-out preserves the title's TAA pass even with external upscaling.
        assert_eq!(effective_block_value("taa", None, true, true), None);
        // Other settings are unaffected.
        assert_eq!(effective_block_value("sharpen", None, true, false), None);
    }

    #[test]
    fn a_forced_taa_zero_is_never_learned_back_as_the_titles() {
        assert!(learn_title("taa", true, false, false));
        assert!(!learn_title("taa", false, true, false));
        assert!(!learn_title("taa", true, true, false));
        assert!(learn_title("motion_blur", false, true, false));
        assert!(!learn_title("lod_scale", false, true, true));
    }

    #[test]
    fn unchosen_taa_restores_on_without_an_external_upscaler() {
        assert_eq!(taa_restored("taa", false), Some(1.0));
        assert_eq!(taa_restored("taa", true), None);
        assert_eq!(taa_restored("motion_blur", false), None);
    }

    #[test]
    fn keep_game_taa_values_are_taken_or_named_not_silently_off() {
        for v in ["1", " true ", "ON", "yes"] {
            assert_eq!(parse_keep_game_taa(v), Some(true), "{v}");
        }
        for v in ["0", "false", "off", "No"] {
            assert_eq!(parse_keep_game_taa(v), Some(false), "{v}");
        }
        for v in ["", "2", "keep", "enabled"] {
            assert_eq!(parse_keep_game_taa(v), None, "{v}");
        }
    }

    /// The limit of texture memory, by its name from the file, any number of MB by the variable,
    /// and none of ours fixes the row.
    #[test]
    fn the_texture_memorys_choice_comes_back_from_the_file() {
        let s = SETTINGS.iter().find(|s| s.key == "texture_memory").expect("the option");
        assert_eq!((s.when, s.env, s.target.layer_default()), (When::Now, Some("LARP_TEXTURE_LIMIT"), Some("auto")));
        for (i, c) in s.choices.iter().enumerate() {
            let mut file = file::File::parse(&file::default_text());
            file.set(s.key, c.text, s.page);
            let again = file::File::parse(&file.text());
            let kept = again.entries().filter(|e| e.key == s.key).last().expect("written");
            assert_eq!(parse(s, kept.value), Some(Some(i)), "{}", c.text);
            assert_eq!(larp_gpu::pager::limit::value_of(c.text), Some(c.value), "{}", c.text);
        }
        assert_eq!(parse(s, "default"), Some(None));
        let opt = test_state().opts.into_iter().find(|o| o.def.key == s.key).expect("a row");
        assert!(opt.env.is_none() && opt.wanted.is_none());
    }

    /// The notice's choice, by its name or its number, is the same again from the file it is
    /// written to, and no choice at all is the default: nothing of ours fixes the row.
    #[test]
    fn the_shader_notices_choice_comes_back_from_the_file() {
        let s = SETTINGS.iter().find(|s| s.key == "shader_notice").expect("the notice's option");
        assert_eq!((s.when, s.env), (When::Now, Some("LARP_SHADER_NOTICE")));
        for (i, name) in ["off", "needed", "always"].into_iter().enumerate() {
            assert_eq!((parse(s, name), parse(s, &i.to_string())), (Some(Some(i)), Some(Some(i))), "{name}");
            let mut file = file::File::parse(&file::default_text());
            file.set(s.key, name, s.page);
            let again = file::File::parse(&file.text());
            let kept = again.entries().filter(|e| e.key == s.key).last().expect("written");
            assert_eq!(parse(s, kept.value), Some(Some(i)), "{name}");
        }
        assert_eq!(parse(s, "default"), Some(None));
        assert_eq!(parse(s, "sometimes"), None);
        let opt = test_state().opts.into_iter().find(|o| o.def.key == s.key).expect("a row");
        assert!(opt.env.is_none() && opt.wanted.is_none());
        assert_eq!(opt.when(false), When::Now);
    }

    /// The light's choice, by its name or its number, is the same again from the file it is written to; no choice is the
    /// normal light and holds no row. Only the variable does, by either name.
    #[test]
    fn the_lights_choice_comes_back_from_the_file_and_only_the_variable_holds_it() {
        let s = SETTINGS.iter().find(|s| s.key == "lighting").expect("the light's option");
        assert_eq!((s.when, s.env), (When::Now, Some("LARP_SCREEN_PROBES_LIGHT")));
        for (i, name) in ["normal", "simple"].into_iter().enumerate() {
            assert_eq!((parse(s, name), parse(s, &i.to_string())), (Some(Some(i)), Some(Some(i))), "{name}");
            let mut file = file::File::parse(&file::default_text());
            file.set(s.key, name, s.page);
            let again = file::File::parse(&file.text());
            let kept = again.entries().filter(|e| e.key == s.key).last().expect("written");
            assert_eq!(parse(s, kept.value), Some(Some(i)), "{name}");
        }
        assert_eq!((parse(s, "default"), parse(s, "trace")), (Some(None), None));
        let mut opt = test_state().opts.into_iter().find(|o| o.def.key == s.key).expect("a row");
        assert!(opt.env.is_none() && opt.wanted.is_none() && opt.written().is_none());
        assert_eq!(opt.when(false), When::Now);
        // From the file alone it is what runs, and nothing is fixed.
        opt.running = Some(1);
        assert_eq!((opt.written(), opt.env.is_none()), (Some(1.0), true));
        // Set by hand it goes before the file.
        opt.env = Some(("normal".to_owned(), 0.0));
        assert_eq!(opt.written(), Some(0.0));
    }

    #[test]
    fn antilag2_takes_its_two_values_by_text_or_number() {
        let s = SETTINGS.iter().find(|s| s.key == "antilag2").expect("the anti-lag option");
        assert_eq!(parse(s, "off"), Some(Some(0)));
        assert_eq!(parse(s, "on"), Some(Some(1)));
        assert_eq!(parse(s, "0"), Some(Some(0)));
        assert_eq!(parse(s, "1"), Some(Some(1)));
        assert_eq!(parse(s, "boost"), None);
    }

    #[test]
    fn parse_scale_env_accepts_percent_and_float_and_rejects_out_of_range() {
        assert_eq!(parse_scale_env("50%", 0.20, 1.50), Some(0.5));
        assert_eq!(parse_scale_env(" 125 % ", 0.20, 1.50), Some(1.25));
        assert_eq!(parse_scale_env("0.75", 0.20, 1.50), Some(0.75));
        assert_eq!(parse_scale_env("0%", 0.20, 1.50), None);
        assert_eq!(parse_scale_env("0%", 0.0, 1.50), Some(0.0));
        assert_eq!(parse_scale_env("1.5", 0.0, 1.50), Some(1.5));
        assert_eq!(parse_scale_env("200%", 0.0, 1.50), None);
        assert_eq!(parse_scale_env("2", 0.20, 1.50), None);
        assert_eq!(parse_scale_env("-0.5", 0.0, 1.50), None);
        assert_eq!(parse_scale_env("NaN", 0.0, 1.50), None);
        assert_eq!(parse_scale_env("abc", 0.0, 1.50), None);
    }

    #[test]
    fn a_suggestion_is_a_close_known_key_or_label_and_never_a_guess() {
        let known = || SETTINGS.iter().map(|s| (s.key, s.label));
        // Case and separators alone.
        assert_eq!(suggest_key("Upscaler-Mode", known()), Some("upscaler_mode"));
        assert_eq!(suggest_key("FRAME RATE", known()), Some("frame_rate"));
        // Another build's label written as a key.
        assert_eq!(
            suggest_key("texture_distance_all", known()),
            Some("tex_lod_scale_global")
        );
        assert_eq!(
            suggest_key("object_detail_distance", known()),
            Some("lod_scale")
        );
        assert_eq!(
            suggest_key("people_texture_limit", known()),
            Some("ped_max_texture_quality")
        );
        assert_eq!(
            suggest_key("decoration_texture_shift", known()),
            Some("decoration_resolution_shift")
        );
        assert_eq!(
            suggest_key("texture_distance_far_1", known()),
            Some("tex_lod_scale_slod1")
        );
        assert_eq!(
            suggest_key("vehicle_texture_limit", known()),
            Some("vehicle_max_texture_quality")
        );
        assert_eq!(
            suggest_key("texture_level_bias", known()),
            Some("manual_mip_bias")
        );
        // A whole trailing part of one key, and a near miss of one.
        assert_eq!(
            suggest_key("sharpening", known()),
            Some("upscaler_sharpening")
        );
        assert_eq!(suggest_key("upscaler_mod", known()), Some("upscaler_mode"));
        assert_eq!(
            suggest_key("upscaler_sharpener", known()),
            Some("upscaler_sharpening")
        );
        assert_eq!(suggest_key("lod_scal", known()), Some("lod_scale"));
        // Another build's options and inventions: nothing close, no guess.
        for unknown in [
            "hud_scale",
            "hdr_peak_nits",
            "overlay_opacity",
            "turbo_mode",
            "pipeline_cache_dir",
            "",
        ] {
            assert_eq!(suggest_key(unknown, known()), None, "{unknown}");
        }
        // As close to two keys as to one: no guess between them.
        assert_eq!(suggest_key("shadow_quality", known()), None);
        // Every known key is itself, never a suggestion of another.
        for s in SETTINGS {
            assert_eq!(suggest_key(s.key, known()), Some(s.key), "{}", s.key);
        }
    }

    #[test]
    fn unknown_keys_are_warned_about_together_once_each() {
        let unknown: Vec<(usize, String)> = (0..34)
            .map(|i| (i + 2, format!("other_{i}")))
            .chain([
                (40, "upscaler_mod".to_owned()),
                (41, "upscaler_mod".to_owned()),
            ])
            .collect();
        let lines = unknown_key_warnings(Path::new("settings.ini"), &unknown);
        // The count, then six distinct keys to a line: 36 entries,
        // 35 distinct, in seven lines rather than thirty-six.
        assert_eq!(lines.len(), 1 + 35_usize.div_ceil(6));
        assert!(
            lines[0].contains("36 unknown keys ignored (35 distinct)"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("never applied"), "{}", lines[0]);
        let all = lines.join("\n");
        assert!(
            all.contains("`upscaler_mod` (line 40, 41; did you mean `upscaler_mode`? not applied)"),
            "{all}"
        );
        assert!(all.contains("`other_33` (line 35)"), "{all}");
        assert!(unknown_key_warnings(Path::new("settings.ini"), &[]).is_empty());
    }

    #[test]
    fn draw_scale_scales_restores_and_respects_overrides() {
        let find = |key: &str| SETTINGS.iter().find(|s| s.key == key).expect(key);
        let draw_def = find("draw_scale");
        let lod_def = find("lod_scale");
        let grass_def = find("grass_lod");
        let cull_def = find("small_cull_threshold");

        let half_pick = draw_def.choices.iter().position(|c| c.text == "50%");
        let boost_pick = draw_def.choices.iter().position(|c| c.text == "125%");
        assert!(half_pick.is_some() && boost_pick.is_some());

        let mut opts = vec![
            Opt { def: draw_def, wanted: half_pick, running: half_pick, queued: None, title: None, env: None },
            Opt { def: lod_def, wanted: None, running: None, queued: None, title: Some(1.0), env: None },
            Opt { def: grass_def, wanted: None, running: None, queued: None, title: Some(1.0), env: None },
            Opt { def: cull_def, wanted: None, running: None, queued: None, title: Some(0.0), env: None },
        ];

        let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = copy.as_mut_ptr().cast::<u8>();

        // 50% draw scale with base cull=0.0 raises small_cull_threshold and halves lod/grass.
        unsafe {
            apply_draw_scale(block, &opts, Some(0.5));
            assert!((get(block, lod_def.target).unwrap() - 0.5).abs() < 1e-6);
            assert!((get(block, grass_def.target).unwrap() - 0.5).abs() < 1e-6);
            assert!((get(block, cull_def.target).unwrap() - 1.25).abs() < 1e-6);
            // Re-applying is idempotent and leaves o.title untouched.
            apply_draw_scale(block, &opts, Some(0.5));
            assert_eq!(opts[1].title, Some(1.0));
            assert!((get(block, lod_def.target).unwrap() - 0.5).abs() < 1e-6);
        }

        // Base cull > 0 scales inversely for < 1.0, and stays at base for >= 1.0.
        opts[3].title = Some(1.0);
        unsafe {
            apply_draw_scale(block, &opts, Some(0.5));
            assert!((get(block, cull_def.target).unwrap() - 2.0).abs() < 1e-6);
            apply_draw_scale(block, &opts, Some(1.25));
            assert!((get(block, lod_def.target).unwrap() - 1.25).abs() < 1e-6);
            assert!((get(block, cull_def.target).unwrap() - 1.0).abs() < 1e-6);
        }

        // Explicit lod_scale override wins over draw_scale while grass/cull still scale.
        let lod_2x = lod_def.choices.iter().position(|c| (c.value - 2.0).abs() < 1e-6);
        opts[1].wanted = lod_2x;
        opts[1].running = lod_2x;
        unsafe {
            put(block, lod_def.target, 2.0);
            apply_draw_scale(block, &opts, Some(0.5));
            assert!((get(block, lod_def.target).unwrap() - 2.0).abs() < 1e-6);
            assert!((get(block, grass_def.target).unwrap() - 0.5).abs() < 1e-6);
        }

        // Restoring draw_scale to None restores un-overridden fields back to base o.title.
        opts[1].wanted = None;
        opts[1].running = None;
        unsafe {
            apply_draw_scale(block, &opts, None);
            assert!((get(block, lod_def.target).unwrap() - 1.0).abs() < 1e-6);
            assert!((get(block, grass_def.target).unwrap() - 1.0).abs() < 1e-6);
            assert!((get(block, cull_def.target).unwrap() - 1.0).abs() < 1e-6);
        }
    }
}
