//! The check of a title's settings files (`larp settings check`), for players
//! who come from another build or an older one with its files: what in them
//! this build does not know or take, what to do about it, and the two ways
//! out, each with the old file kept beside it: the lines that mean nothing
//! here taken out (`larp settings clean`), or everything at its default again
//! (`larp settings reset`). A key no option has is told of only and stays in
//! the file: it is nearly always an option of an older or newer build, which
//! finds the player's choice there when it is run again.
//!
//! A run reads such a file without complaint but for its log: unknown keys
//! and values are passed over there.

use std::path::{Path, PathBuf};

use larp_game::settings::{Page, SETTINGS};

use super::extra::{STARTS, Store};
use super::file::File;
use super::{menu_path, parse, read_text, save};

/// From this many faults on, the file is taken as another program's.
const FOREIGN: usize = 5;

/// What is wrong with a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// A key no option has (stays in the file).
    Unknown,
    /// A value its option does not have.
    Value,
    /// Not a `key = value` line.
    Line,
    /// Bytes that are no text.
    Text,
    /// A key given again further down: the last one counts.
    Again,
    /// A `LARP_*` variable this build does not read.
    Variable,
}

impl Fault {
    fn word(self) -> &'static str {
        match self {
            Fault::Unknown => "unknown",
            Fault::Value => "value",
            Fault::Line => "line",
            Fault::Text => "text",
            Fault::Again => "again",
            Fault::Variable => "variable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    fault: Fault,
    /// From 1; 0 for a variable.
    line: usize,
    key: String,
    value: String,
}

/// The faults of a settings file's text, in the order of its lines.
fn settings_faults(text: &str) -> Vec<Finding> {
    let file = File::parse(text);
    let mut out: Vec<Finding> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let entries: Vec<_> = file.entries().collect();
    for (i, e) in entries.iter().enumerate() {
        let fault = if e.key.contains('\u{FFFD}') || e.value.contains('\u{FFFD}') {
            Fault::Text
        } else {
            match SETTINGS.iter().find(|s| s.key == e.key) {
                // An older build's option left at its default asks for nothing.
                None if e.value.eq_ignore_ascii_case("default") => continue,
                None => Fault::Unknown,
                Some(s) if parse(s, e.value).is_none() => Fault::Value,
                Some(_) if entries[i + 1..].iter().any(|later| later.key == e.key) => Fault::Again,
                Some(_) => continue,
            }
        };
        out.push(Finding { fault, line: e.line, key: e.key.to_owned(), value: e.value.to_owned() });
    }
    for line in file.strays() {
        let value = lines.get(line - 1).map_or("", |l| l.trim()).chars().take(60).collect::<String>();
        let fault = if value.contains(['\u{FFFD}', '\0']) { Fault::Text } else { Fault::Line };
        out.push(Finding { fault, line, key: String::new(), value });
    }
    out.sort_by_key(|f| f.line);
    out
}

/// The faults of the menu's file: only values of the start options it holds
/// that they do not have. (Other keys are the menu's own state.)
fn menu_faults(text: &str) -> Vec<Finding> {
    File::parse(text)
        .entries()
        .filter(|e| {
            STARTS
                .iter()
                .any(|s| s.key == e.key && matches!(s.store, Store::Menu) && !s.values.iter().any(|(v, _)| v.eq_ignore_ascii_case(e.value)))
        })
        // An older name of the compact meter.
        .filter(|e| !(e.key == "perf_overlay" && e.value.eq_ignore_ascii_case("mini")))
        .map(|e| Finding { fault: Fault::Value, line: e.line, key: e.key.to_owned(), value: e.value.to_owned() })
        .collect()
}

/// The `LARP_*` names of `variables` (`NAME=value` parted by `;` or lines)
/// that `program` does not have in it: a name it reads is one of its strings.
fn variable_faults(variables: &str, program: &[u8]) -> Vec<Finding> {
    variables
        .split([';', '\n'])
        .filter_map(|v| v.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim()))
        .filter(|(name, _)| name.starts_with("LARP_") && !has(program, name.as_bytes()))
        .map(|(name, value)| Finding { fault: Fault::Variable, line: 0, key: name.to_owned(), value: value.to_owned() })
        .collect()
}

fn has(program: &[u8], name: &[u8]) -> bool {
    // Every name begins alike: look for the rarer rest at each "LARP_".
    let mut at = 0;
    while let Some(i) = program[at..].iter().position(|&b| b == b'L') {
        at += i;
        if program[at..].starts_with(name) {
            return true;
        }
        at += 1;
    }
    false
}

/// What to do about `faults`, faults in all.
fn verdict(faults: &[Finding]) -> &'static str {
    let own = faults.iter().filter(|f| !matches!(f.fault, Fault::Variable | Fault::Again | Fault::Unknown)).count();
    if faults.iter().any(|f| f.fault == Fault::Text) || own >= FOREIGN {
        "reset"
    } else if faults.iter().any(|f| f.fault != Fault::Unknown) {
        "clean"
    } else if !faults.is_empty() {
        "note"
    } else {
        "ok"
    }
}

/// One field of a line of the report: no tabs or line ends in it.
fn field(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// `larp settings check`: a line per fault (`fault`, file, line, key, value,
/// parted by tabs), how many options are set to other than default, how many
/// of those are of the untested page, and last the verdict: `ok`, `note` (only
/// keys this build does not know), `clean` (take the faulty lines out) or
/// `reset`.
pub(super) fn report(settings: &Path, variables: &str) -> Result<String, String> {
    let read = |path: &Path| match read_text(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    };
    let text = read(settings)?;
    let mut faults: Vec<(&str, Finding)> = settings_faults(&text).into_iter().map(|f| ("settings.ini", f)).collect();
    faults.extend(menu_faults(&read(&menu_path(settings))?).into_iter().map(|f| ("menu_style.ini", f)));
    if !variables.trim().is_empty() {
        let program = std::env::current_exe().and_then(std::fs::read).map_err(|e| format!("larp.exe: {e}"))?;
        faults.extend(variable_faults(variables, &program).into_iter().map(|f| ("variables", f)));
    }
    let (mut set, mut untested) = (0, 0);
    for s in SETTINGS {
        let last = File::parse(&text).entries().filter(|e| e.key == s.key).last().and_then(|e| parse(s, e.value));
        if matches!(last, Some(Some(_))) {
            set += 1;
            untested += usize::from(s.page == Page::Untested);
        }
    }
    let mut out = String::new();
    for (file, f) in &faults {
        out.push_str(&format!("fault\t{}\t{file}\t{}\t{}\t{}\n", f.fault.word(), f.line, field(&f.key), field(&f.value)));
    }
    let faults: Vec<Finding> = faults.into_iter().map(|(_, f)| f).collect();
    out.push_str(&format!("set\t{set}\nuntested\t{untested}\nverdict\t{}", verdict(&faults)));
    Ok(out)
}

/// `path` copied beside itself under a name not taken yet: the copy.
fn keep(path: &Path) -> std::io::Result<PathBuf> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let to = (1..)
        .map(|n| path.with_file_name(format!("{stem}.old{n}.ini")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.with_extension("ini.old"));
    std::fs::copy(path, &to)?;
    Ok(to)
}

/// `text` without the lines of `faults`.
fn without(text: &str, faults: &[Finding]) -> String {
    let mut out: String = text
        .lines()
        .enumerate()
        .filter(|(i, _)| !faults.iter().any(|f| f.line == i + 1))
        .flat_map(|(_, l)| [l, "\n"])
        .collect();
    if out.trim().is_empty() {
        out.clear();
    }
    out
}

/// `larp settings clean`: the faulty lines out of both files, every good one,
/// every unknown key and every comment as it was, the files as they were kept beside them.
pub(super) fn clean(settings: &Path) -> Result<String, String> {
    let mut kept = Vec::new();
    let mut gone = 0;
    let menu = menu_path(settings);
    for (path, faults_of) in [(settings, settings_faults as fn(&str) -> Vec<Finding>), (menu.as_path(), menu_faults)] {
        let Ok(text) = read_text(path) else { continue };
        let mut faults = faults_of(&text);
        faults.retain(|f| f.fault != Fault::Unknown);
        if faults.is_empty() {
            continue;
        }
        let said = |e: std::io::Error| format!("{}: {e}", path.display());
        kept.push(keep(path).map_err(said)?.display().to_string());
        save(path, &without(&text, &faults)).map_err(said)?;
        gone += faults.len();
    }
    Ok(format!("{gone}\t{}", kept.join("\t")))
}

/// `larp settings reset`: both files set aside, so that the next start writes
/// them anew with every option at its default. `controls.ini` (the player's
/// keys) is left alone.
pub(super) fn reset(settings: &Path) -> Result<String, String> {
    let mut kept = Vec::new();
    for path in [settings.to_path_buf(), menu_path(settings)] {
        if !path.exists() {
            continue;
        }
        let said = |e: std::io::Error| format!("{}: {e}", path.display());
        kept.push(keep(&path).map_err(said)?.display().to_string());
        std::fs::remove_file(&path).map_err(said)?;
    }
    Ok(format!("{}\t{}", kept.len(), kept.join("\t")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<(&'static str, usize)> {
        settings_faults(text).iter().map(|f| (f.fault.word(), f.line)).collect()
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-check-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        dir
    }

    /// The file this build writes itself, and an empty one, have no fault.
    #[test]
    fn our_own_file_is_in_order() {
        let ours = super::super::file::default_text();
        assert_eq!(settings_faults(&ours), []);
        assert_eq!(settings_faults(""), []);
        assert_eq!(verdict(&settings_faults(&ours)), "ok");
    }

    #[test]
    fn each_fault_is_named_with_its_line() {
        let text = "; a comment\n[picture]\nlod_scale = 0.5\nframe_rate = 61\nturbo_mode = on\njust words\nlod_scale = 1\n";
        assert_eq!(words(text), [("again", 3), ("value", 4), ("unknown", 5), ("line", 6)]);
        assert_eq!(words("frame_rate = 6\u{FFFD}0\n"), [("text", 1)]);
        assert_eq!(verdict(&settings_faults(text)), "clean");
        assert_eq!(verdict(&settings_faults("frame_rate = 6\u{FFFD}0\n")), "reset");
        assert_eq!(words("an_older_option = default\n"), []);
        // Another program's file; but any number of another build's options is only told of.
        assert_eq!(verdict(&settings_faults(&"just words\n".repeat(FOREIGN))), "reset");
        let other: String = (0..34).map(|i| format!("other_{i} = 1\n")).collect();
        assert_eq!(verdict(&settings_faults(&other)), "note");
    }

    #[test]
    fn the_menus_file_is_checked_for_its_start_options_only() {
        assert_eq!(menu_faults("style = new\nsee = 20\nperf_overlay = compact\ncontrols = pad\n"), []);
        assert_eq!(menu_faults("perf_overlay = mini\n"), []);
        let bad = menu_faults("controls = gamecube\nwhatever = 3\n");
        assert_eq!(bad.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), ["controls"]);
    }

    #[test]
    fn a_variable_the_program_does_not_name_is_a_fault() {
        let program = b"..LARP_RESOLUTIONLARP_LIST_THIN\0L LARP";
        let of = |v: &str| variable_faults(v, program).iter().map(|f| f.key.clone()).collect::<Vec<_>>();
        assert_eq!(of("LARP_RESOLUTION=1920x1080; LARP_LIST_THIN=0"), [""; 0]);
        assert_eq!(of("LARP_GONE=1;PATH=x;LARP_LIST_THIN=0\nLARP_TURBO=2"), ["LARP_GONE", "LARP_TURBO"]);
    }

    /// Cleaning keeps every good line, comment and unknown key, and the old file.
    #[test]
    fn cleaning_takes_out_only_the_faulty_lines() {
        let dir = folder("clean");
        let ini = dir.join("settings.ini");
        let was = "; mine\nlod_scale = 0.5 ; far\nturbo = 1\njust words\n\n[untested]\nframe_rate = 61\n";
        std::fs::write(&ini, was).expect("written");
        let note = clean(&ini).expect("cleaned");
        assert!(note.starts_with("2\t"), "{note}");
        assert_eq!(std::fs::read_to_string(&ini).expect("read"), "; mine\nlod_scale = 0.5 ; far\nturbo = 1\n\n[untested]\n");
        assert_eq!(std::fs::read_to_string(dir.join("settings.old1.ini")).expect("kept"), was);
        // Nothing left to do: no second copy.
        assert_eq!(clean(&ini).expect("again"), "0\t");
        assert!(!dir.join("settings.old2.ini").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A reset sets both files aside and touches nothing else.
    #[test]
    fn a_reset_keeps_the_old_files_and_the_keys() {
        let dir = folder("reset");
        for (name, text) in [("settings.ini", "x = 1\n"), ("menu_style.ini", "style = new\n"), ("controls.ini", "sensitivity = 2\n")] {
            std::fs::write(dir.join(name), text).expect("written");
        }
        std::fs::write(dir.join("settings.old1.ini"), "older").expect("written");
        reset(&dir.join("settings.ini")).expect("reset");
        let mut left: Vec<_> =
            std::fs::read_dir(&dir).expect("read").map(|e| e.expect("entry").file_name().into_string().expect("name")).collect();
        left.sort();
        assert_eq!(left, ["controls.ini", "menu_style.old1.ini", "settings.old1.ini", "settings.old2.ini"]);
        assert_eq!(std::fs::read_to_string(dir.join("settings.old1.ini")).expect("read"), "older");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_report_ends_with_the_verdict() {
        let dir = folder("report");
        let ini = dir.join("settings.ini");
        assert_eq!(report(&ini, "").expect("no file"), "set\t0\nuntested\t0\nverdict\tok");
        std::fs::write(&ini, "lod_scale = 0.5\nturbo\t= a\n").expect("written");
        let said = report(&ini, "").expect("a report");
        assert_eq!(said, "fault\tunknown\tsettings.ini\t2\tturbo\ta\nset\t1\nuntested\t1\nverdict\tnote");
        let _ = std::fs::remove_dir_all(dir);
    }
}
