//! The new look's rows for what the layer reads at its start from
//! elsewhere than the settings file: the start options kept in the menu's
//! own file (read by `larp run` before the title starts, the environment
//! and the command line going first), the mouse and camera lines of
//! `controls.ini` (read by `crate::modules::gameinput`), and NVIDIA's
//! shader heap (read at the start, set by `larp nv-profile` as
//! Administrator).

use std::sync::Mutex;

use super::State;
use super::menu;
use crate::modules::gameinput::mouse;

/// Where a start option is kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Store {
    /// The menu's own file, by its key.
    Menu,
    /// `controls.ini`, by its key.
    Controls,
}

/// A row the layer takes at its next start.
pub(super) struct Start {
    pub(super) key: &'static str,
    pub(super) store: Store,
    /// Its values as kept and the message key of each one's name (or the
    /// name itself when it has no key); the first is the default.
    pub(super) values: &'static [(&'static str, &'static str)],
    /// The variable or option of the command line that goes first.
    pub(super) first: Option<&'static str>,
}

const OFF_ON: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on")];
const ON_OFF: &[(&str, &str)] = &[("1", "menu.choice.on"), ("0", "menu.choice.off")];

/// Whether the menu offers `value` of the option `key` on a card of `dedicated_mb` MB of its own
/// memory (0: not known). A streaming budget under 2500 MB only on one of less than 5 GB: on
/// others the game's loads are refused for so long with it that models and menus are missing.
/// (The launcher offers no less either.)
fn offers(key: &str, value: &str, dedicated_mb: u64) -> bool {
    key != "stream_budget" || (1..5 * 1024).contains(&dedicated_mb) || value.parse::<u64>().map_or(true, |mb| mb >= 2500)
}

/// The values the menu lists for a start option on this card, as indices into its `values`: those
/// it [`offers`], and the one kept now.
pub(super) fn listed(s: &State, i: usize) -> Vec<usize> {
    let (o, now, card) = (&STARTS[i], current(s, i), larp_gpu::card_memory_mb());
    (0..o.values.len()).filter(|&j| j == now || offers(o.key, o.values[j].0, card)).collect()
}

/// Smoother frame generation, which is told of as it is turned on.
pub(super) const FG_QUEUE: &str = "fg_present_queue";

/// Every start option, by its key in `LAYOUT` (`+key`).
pub(super) const STARTS: &[Start] = &[
    Start {
        key: "vehicle_auto_center",
        store: Store::Controls,
        values: &[("1", "menu.choice.on"), ("auto", "menu.choice.auto"), ("0", "menu.choice.off")],
        first: Some("LARP_VEHICLE_AUTO_CENTER"),
    },
    Start {
        key: "sensitivity",
        store: Store::Controls,
        values: &[("1", "1"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1.25", "1.25"), ("1.5", "1.5"), ("2", "2"), ("3", "3")],
        first: Some("LARP_MOUSE_SENS"),
    },
    Start { key: "invert_y", store: Store::Controls, values: OFF_ON, first: Some("LARP_MOUSE_INVERT_Y") },
    Start { key: "wheel_invert", store: Store::Controls, values: OFF_ON, first: Some("LARP_WHEEL_SCROLL_INVERT") },
    Start {
        key: "controls",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("mnk", "look.controls.mnk"), ("pad", "look.controls.pad")],
        first: Some("LARP_CONTROLS"),
    },
    Start {
        key: "prompts",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("xbox", "Xbox"), ("playstation", "PlayStation"), ("keys", "look.prompts.keys")],
        first: Some("LARP_PROMPTS"),
    },
    Start {
        key: "ds_triggers",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LARP_DS_TRIGGERS"),
    },
    Start { key: "mfg_unlocker", store: Store::Menu, values: OFF_ON, first: Some("LARP_MFG_UNLOCKER") },
    // The graphics card's own queue for the pictures of frame generation (`larp_gpu`'s
    // `presentqueue`): off, as the card was lost with it on some PCs.
    Start { key: FG_QUEUE, store: Store::Menu, values: OFF_ON, first: Some("LARP_FG_PRESENT_QUEUE") },
    Start {
        key: "perf_overlay",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("compact", "look.perf.compact"), ("1", "look.perf.medium")],
        first: Some("LARP_PERF_OVERLAY"),
    },
    Start { key: "advisor", store: Store::Menu, values: ON_OFF, first: Some("LARP_NO_ADVISOR") },
    Start { key: "stretch", store: Store::Menu, values: OFF_ON, first: Some("LARP_STRETCH") },
    Start {
        key: "stream_budget",
        store: Store::Menu,
        values: &[("", "menu.value.default"), ("2000", "2000 MB"), ("2500", "2500 MB"), ("3000", "3000 MB"), ("4000", "4000 MB"), ("5000", "5000 MB"), ("6000", "6000 MB")],
        first: Some("--stream-budget"),
    },
    Start {
        key: "card_budget",
        store: Store::Menu,
        values: &[("", "menu.value.default"), ("4096", "4096 MB"), ("6144", "6144 MB"), ("8192", "8192 MB"), ("10240", "10240 MB"), ("12288", "12288 MB")],
        first: Some("--card-budget"),
    },
];

pub(super) fn start(key: &str) -> Option<usize> {
    STARTS.iter().position(|s| s.key == key)
}

/// A value's name as shown.
pub(super) fn name(text: &'static str) -> &'static str {
    larp_core::i18n::lookup(text).unwrap_or(text)
}

fn controls_value(key: &str) -> Option<String> {
    controls_value_at(&mouse::controls_path(), key)
}

/// `key`'s value in the `controls.ini` at `path`, decoded as the game reads
/// it (UTF-16 or a code page too).
fn controls_value_at(path: &std::path::Path, key: &str) -> Option<String> {
    controls_value_in(&crate::modules::gameinput::mouse::decode_controls(&std::fs::read(path).ok()?), key)
}

/// `key`'s value in a `controls.ini` text as the game reads it
/// (`crate::modules::gameinput::mouse`): its last line, empty values and a
/// byte order mark skipped.
fn controls_value_in(text: &str, key: &str) -> Option<String> {
    crate::modules::gameinput::mouse::parse_ini_text(text).remove(&key.to_ascii_lowercase())
}

/// `key = to` in `controls.ini`, its other lines kept.
fn set_controls_value(key: &str, to: &str) -> std::io::Result<()> {
    set_controls_value_at(&mouse::controls_path(), key, to)?;
    mouse::line_written(key, to);
    Ok(())
}

/// `key = to` in the `controls.ini` at `path`, decoded as the game reads it
/// (UTF-16 or a code page too). A file that is there but cannot be read is
/// left as it is: written from nothing, it would lose every other line.
fn set_controls_value_at(path: &std::path::Path, key: &str, to: &str) -> std::io::Result<()> {
    let text = match std::fs::read(path) {
        Ok(bytes) => crate::modules::gameinput::mouse::decode_controls(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "controls.ini not read, so not written");
            return Err(e);
        }
    };
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            let k = l.split([';', '#']).next().unwrap_or("").split_once('=').map(|(k, _)| k.trim().to_owned());
            // (A byte order mark before the first key is kept, not taken as part of it.)
            if k.is_some_and(|k| k.trim_start_matches('\u{FEFF}').eq_ignore_ascii_case(key)) {
                found = true;
                let bom = if l.starts_with('\u{FEFF}') { "\u{FEFF}" } else { "" };
                format!("{bom}{key} = {to}")
            } else {
                l.to_owned()
            }
        })
        .collect();
    if !found {
        out.push(format!("{key} = {to}"));
    }
    std::fs::write(path, out.join("\r\n") + "\r\n")
}

/// A start option's text as kept. Of `controls.ini`, whose lines go before
/// the variables: its line, by either name of the sensitivity, else the variable.
fn kept(s: &State, i: usize) -> Option<String> {
    let o = &STARTS[i];
    match o.store {
        Store::Menu => menu::value(s, o.key),
        Store::Controls => controls_value(o.key)
            .or_else(|| (o.key == "sensitivity").then(|| controls_value("mouse_sensitivity")).flatten())
            .or_else(|| o.first.and_then(|var| std::env::var(var).ok()).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())),
    }
}

/// Whether `kept` is the value `v`: `1.00`, as the menu's other rows write it, is `1`.
fn is_value(v: &str, kept: &str) -> bool {
    v == kept || v.parse::<f64>().is_ok_and(|v| kept.parse::<f64>() == Ok(v))
}

/// Whether a start option is at its default.
pub(super) fn is_default(s: &State, i: usize) -> bool {
    current(s, i) == 0 && unlisted(s, i).is_none()
}

/// The index of a start option's value as kept (0, the default, when not kept).
pub(super) fn current(s: &State, i: usize) -> usize {
    kept(s, i).and_then(|k| STARTS[i].values.iter().position(|(v, _)| is_value(v, &k))).unwrap_or(0)
}

/// A start option's text as kept where its list has no such value (written by hand).
pub(super) fn unlisted(s: &State, i: usize) -> Option<String> {
    kept(s, i).filter(|k| STARTS[i].values.iter().all(|(v, _)| !is_value(v, k)))
}

/// A start option set back to a text its list does not have ([`unlisted`]).
pub(super) fn set_unlisted(s: &mut State, i: usize, to: &str) {
    let o = &STARTS[i];
    match o.store {
        Store::Menu => menu::set_value(s, o.key, Some(to)),
        Store::Controls => {
            if let Err(e) = set_controls_value(o.key, to) {
                println!("settings       menu: controls.ini not written ({e})");
            }
        }
    }
    println!("settings       menu: {} at the next start -> {to}", o.key);
}

/// Whether what goes first (the environment, the command line) fixes the
/// option. Nothing does one of `controls.ini`: a line there goes before the variable.
pub(super) fn fixed(i: usize) -> bool {
    match STARTS[i].first {
        _ if STARTS[i].store == Store::Controls => false,
        Some(first) if first.starts_with("--") => given(std::env::args(), first),
        Some(var) => std::env::var_os(var).is_some_and(|v| !v.is_empty()) && !SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).contains(&var),
        None => false,
    }
}

/// Whether the command line `args` gives `option` a value of its own: with
/// `auto` (what the launcher says for its default) the menu's goes first.
fn given(args: impl Iterator<Item = String>, option: &str) -> bool {
    let mut args = args.skip_while(|a| a != option && !a.starts_with(&format!("{option}=")));
    let Some(arg) = args.next() else { return false };
    let value = arg.split_once('=').map(|(_, v)| v.to_owned()).or_else(|| args.next());
    value.is_none_or(|v| !v.trim().eq_ignore_ascii_case("auto"))
}

/// The variables `larp run` set from the menu's file (not fixed by the user).
static SET_BY_MENU: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Notes that `var` was set from the menu's file at the start.
pub fn set_by_menu(var: &'static str) {
    SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).push(var);
}

/// A start option set to its value `to` and kept.
pub(super) fn set(s: &mut State, i: usize, to: usize) {
    if let Err(e) = keep(s, i, to) {
        println!("settings       menu: {e}");
    }
}

/// [`set`], for a caller that tells the player when the file is not written.
pub(super) fn keep(s: &mut State, i: usize, to: usize) -> Result<(), String> {
    let o = &STARTS[i];
    let value = o.values[to].0;
    println!("settings       menu: {} at the next start -> {}", o.key, name(o.values[to].1));
    match o.store {
        Store::Menu => menu::keep_value(s, o.key, (to != 0 && !value.is_empty()).then_some(value)).map_err(|e| format!("menu_style.ini: {e}")),
        Store::Controls => set_controls_value(o.key, value).map_err(|e| format!("controls.ini: {e}")),
    }
}

// ---------------------------------------------------------------- restart

/// Starts larp again with the same command line and ends this run. The
/// variables `larp run` set from the menu's file are left out, so the new
/// run reads that file again. False if the new run could not be started.
pub(super) fn restart() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1));
    for var in SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env_remove(var);
    }
    match cmd.spawn() {
        Ok(_) => {
            // At once: the new run marks its start in the same log.
            larp_core::runlog::ended();
            println!("settings       menu: restarting");
            crate::modules::gameinput::shutdown();
            std::process::exit(0);
        }
        Err(e) => {
            println!("settings       menu: restart not started ({e})");
            false
        }
    }
}

// ------------------------------------------------------------ shader heap

/// NVIDIA's shader heap for larp.exe as read at the start: none if it
/// could not be read (no NVIDIA driver), else the profile's size in MiB
/// (none: the driver's default, 512).
static HEAP: Mutex<Option<Option<u32>>> = Mutex::new(None);

/// The shader heap as `larp run` read it at the start; said in the log, as
/// device-removed reports need it (the driver's 512 MiB default is a known
/// cause of 0x887A0005, #2925).
pub fn shader_heap_is(read: Option<Option<u32>>) {
    if let Some(line) = heap_line(read) {
        println!("nvidia         {line}");
    }
    *HEAP.lock().unwrap_or_else(|e| e.into_inner()) = read;
}

/// The log's line for the heap read at the start (`None`: no NVIDIA driver,
/// nothing to say).
fn heap_line(read: Option<Option<u32>>) -> Option<String> {
    Some(match read? {
        None => "shader heap: 512 MiB, the driver's default (`larp nv-profile` raises it)".to_owned(),
        Some(mb) => format!("shader heap: {mb} MiB, from the driver profile"),
    })
}

pub(super) fn heap() -> Option<Option<u32>> {
    *HEAP.lock().unwrap_or_else(|e| e.into_inner())
}

/// The sizes `larp nv-profile` sets.
pub(super) const HEAPS: [u32; 2] = [1024, 2048];

/// The heap's size asked of `larp nv-profile` in this run, if any.
static ASKED: Mutex<Option<u32>> = Mutex::new(None);

pub(super) fn asked() -> Option<u32> {
    *ASKED.lock().unwrap_or_else(|e| e.into_inner())
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

/// Runs `larp nv-profile --mb <mb>` as Administrator (Windows asks first)
/// for larp.exe and the title's executable. True if it was started.
pub(super) fn set_heap(mb: u32) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut params = format!("nv-profile --mb {mb}");
    // `larp run <title exe> ...`: the title's executable by its name.
    if let Some(title) = std::env::args().nth(2).as_deref().and_then(|a| std::path::Path::new(a).file_name().map(|n| n.to_string_lossy().into_owned()))
        && title.to_ascii_lowercase().ends_with(".exe")
    {
        params.push_str(&format!(" --exe \"{title}\""));
    }
    let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(&params));
    // SAFETY: zero-ended strings that live through the call; no window.
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), 0) };
    let started = r > 32;
    if started {
        *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(mb);
    }
    println!("settings       menu: shader heap {mb} MiB {}", if started { "asked as Administrator" } else { "not asked (refused)" });
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heap's size reaches the log at the start (#2925), and nothing is
    /// said without an NVIDIA driver.
    #[test]
    fn heap_line_says_the_size_and_nothing_without_an_nvidia_driver() {
        assert_eq!(heap_line(None), None);
        assert_eq!(
            heap_line(Some(None)).as_deref(),
            Some("shader heap: 512 MiB, the driver's default (`larp nv-profile` raises it)")
        );
        assert_eq!(heap_line(Some(Some(2048))).as_deref(), Some("shader heap: 2048 MiB, from the driver profile"));
    }

    /// A start option toggled in a UTF-16 controls.ini (PowerShell 5's `>`)
    /// changes its line and keeps the others, instead of writing a file of
    /// that one line.
    #[test]
    fn a_toggle_in_a_utf16_controls_ini_keeps_its_other_lines() {
        let dir = std::env::temp_dir().join(format!("larp-extra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("controls.ini");
        let text = "jump = E\r\nkeyboard_driving = 0\r\nsensitivity = 2\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, bytes).expect("the file written");
        set_controls_value_at(&path, "keyboard_driving", "1").expect("written");
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            after,
            "jump = E\r\nkeyboard_driving = 1\r\nsensitivity = 2\r\n"
        );
    }

    /// A start option's row reads a UTF-16 controls.ini, and a first key
    /// after a UTF-8 byte order mark, as the game does: the value in the
    /// file, not the default.
    #[test]
    fn a_row_reads_its_value_from_a_utf16_or_bom_controls_ini() {
        let dir = std::env::temp_dir().join(format!("larp-extra-read16-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let wide = dir.join("wide.ini");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("jump = E\r\nsensitivity = 2\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&wide, bytes).expect("the file written");
        let bom = dir.join("bom.ini");
        std::fs::write(&bom, "\u{FEFF}sensitivity = 1.5\r\njump = E\r\n").expect("the file written");
        let (from_wide, from_bom) = (controls_value_at(&wide, "sensitivity"), controls_value_at(&bom, "sensitivity"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_wide.as_deref(), Some("2"));
        assert_eq!(from_bom.as_deref(), Some("1.5"));
    }

    /// A key on the first line of a controls.ini saved as UTF-8 with a byte
    /// order mark is changed in place, not written a second time at the end.
    #[test]
    fn a_toggle_of_the_first_key_after_a_bom_changes_that_line() {
        let dir = std::env::temp_dir().join(format!("larp-extra-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("controls.ini");
        std::fs::write(&path, "\u{FEFF}sensitivity = 2\r\njump = E\r\n").expect("the file written");
        set_controls_value_at(&path, "sensitivity", "3").expect("written");
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after, "\u{FEFF}sensitivity = 3\r\njump = E\r\n");
    }

    /// A missing controls.ini is made with the one line; one that is there
    /// but cannot be read (here a folder by that name) is not written over.
    #[test]
    fn a_controls_ini_that_cannot_be_read_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("larp-extra-unread-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder.ini")).expect("a scratch folder");
        let missing = dir.join("missing.ini");
        set_controls_value_at(&missing, "keyboard_driving", "1").expect("made");
        let made = std::fs::read_to_string(&missing).unwrap_or_default();
        let refused = set_controls_value_at(&dir.join("folder.ini"), "keyboard_driving", "1");
        let still_a_folder = dir.join("folder.ini").is_dir();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(made, "keyboard_driving = 1\r\n");
        assert!(refused.is_err());
        assert!(still_a_folder);
    }

    #[test]
    fn a_controls_row_shows_the_value_the_game_reads() {
        // `crate::modules::gameinput::mouse` takes a key's last line, skips
        // empty values and a byte order mark; the row must show the same.
        let text = "\u{FEFF}sensitivity = 2\ninvert_y = 1\nINVERT_Y = 0\nwheel_invert = 1\nwheel_invert =\n";
        assert_eq!(controls_value_in(text, "sensitivity").as_deref(), Some("2"));
        assert_eq!(controls_value_in(text, "invert_y").as_deref(), Some("0"));
        assert_eq!(controls_value_in(text, "wheel_invert").as_deref(), Some("1"));
        assert_eq!(controls_value_in(text, "vehicle_auto_center"), None);
    }

    /// The launcher always names the streaming budget, `auto` for its
    /// default, and the menu's number then counts: its row is not fixed.
    #[test]
    fn only_a_number_on_the_command_line_fixes_a_budget() {
        let given = |line: &str| given(line.split(' ').map(str::to_owned), "--stream-budget");
        assert!(!given("larp run --console series-s"));
        assert!(!given("larp run --stream-budget auto --execute") && !given("larp run --stream-budget=AUTO"));
        assert!(given("larp run --stream-budget 3000") && given("larp run --stream-budget=3000"));
        assert!(is_value("1", "1.00") && !is_value("1", "1.1") && is_value("auto", "auto") && !is_value("", "auto"));
    }

    /// The first value of each is what the layer does with nothing kept.
    #[test]
    fn the_first_value_of_every_start_option_is_its_default() {
        let first: Vec<(&str, &str)> = STARTS.iter().map(|o| (o.key, o.values[0].0)).collect();
        assert_eq!(
            first,
            [
                ("vehicle_auto_center", "1"),
                ("sensitivity", "1"),
                ("invert_y", "0"),
                ("wheel_invert", "0"),
                ("controls", "auto"),
                ("prompts", "auto"),
                ("ds_triggers", "auto"),
                ("mfg_unlocker", "0"),
                ("fg_present_queue", "0"),
                ("perf_overlay", "0"),
                ("advisor", "1"),
                ("stretch", "0"),
                ("stream_budget", ""),
                ("card_budget", ""),
            ]
        );
    }

    /// Under 2500 MB only on a card known to have less than 5 GB; one kept before is shown until
    /// another is chosen.
    #[test]
    fn the_streaming_budgets_go_by_the_cards_memory() {
        for (mb, low) in [(4096, true), (5119, true), (5120, false), (6128, false), (8150, false), (16_384, false), (0, false)] {
            assert_eq!(offers("stream_budget", "2000", mb), low, "{mb} MB");
            assert!(["", "2500", "3000", "6000"].iter().all(|v| offers("stream_budget", v, mb)), "{mb} MB");
            assert!(offers("card_budget", "2000", mb));
        }
        // (No card in the tests: not known.)
        let mut s = crate::settings::test_state();
        s.menu.values = Some(Default::default());
        let i = start("stream_budget").unwrap();
        let shown = |s: &State| listed(s, i).iter().map(|&j| STARTS[i].values[j].0).collect::<Vec<_>>();
        assert_eq!(shown(&s), ["", "2500", "3000", "4000", "5000", "6000"]);
        s.menu.values = Some([("stream_budget".to_owned(), "2000".to_owned())].into());
        assert_eq!(shown(&s), ["", "2000", "2500", "3000", "4000", "5000", "6000"]);
        assert_eq!(listed(&s, start("card_budget").unwrap()).len(), 6);
    }

    #[test]
    fn every_start_option_has_a_default_first_and_distinct_values() {
        for o in STARTS {
            let mut seen: Vec<&str> = Vec::new();
            for (v, _) in o.values {
                assert!(!seen.contains(v), "{}: {v} twice", o.key);
                seen.push(v);
            }
        }
    }
}
