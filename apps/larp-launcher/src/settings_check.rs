//! The check of the title's settings files at launcher start (`larp.exe settings check`), for
//! players who bring files from another build: its output read, the findings put in plain words
//! by the caller, "leave as is" remembered by a hash of the findings, and the launcher's own
//! `extra` variables cleaned of the ones the build does not read.

use std::ffi::OsString;
use std::path::Path;

/// What is wrong with a line (the second field of a `fault` line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Unknown,
    Value,
    Line,
    Text,
    Again,
    Variable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Only options this build does not know: told of, and left in the file.
    Note,
    Clean,
    Reset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: Kind,
    pub file: String,
    pub line: u32,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub faults: Vec<Finding>,
    pub set: u32,
    pub untested: u32,
    pub verdict: Verdict,
}

/// The output of `settings check`; `None` when it does not end in a verdict (a failed command
/// or an older program), so that the launcher stays silent.
pub fn parse(out: &str) -> Option<Report> {
    let mut faults = Vec::new();
    let (mut set, mut untested, mut verdict) = (0, 0, None);
    for line in out.lines() {
        let f: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        match f.as_slice() {
            ["fault", kind, file, n, key, rest @ ..] => {
                let kind = match *kind {
                    "unknown" => Kind::Unknown,
                    "value" => Kind::Value,
                    "line" => Kind::Line,
                    "text" => Kind::Text,
                    "again" => Kind::Again,
                    "variable" => Kind::Variable,
                    _ => continue,
                };
                faults.push(Finding {
                    kind,
                    file: (*file).to_owned(),
                    line: n.parse().unwrap_or(0),
                    key: (*key).to_owned(),
                    value: rest.join("\t"),
                });
            }
            ["set", n] => set = n.parse().unwrap_or(0),
            ["untested", n] => untested = n.parse().unwrap_or(0),
            ["verdict", v] => {
                verdict = match *v {
                    "ok" => Some(Verdict::Ok),
                    "note" => Some(Verdict::Note),
                    "clean" => Some(Verdict::Clean),
                    "reset" => Some(Verdict::Reset),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    Some(Report { faults, set, untested, verdict: verdict? })
}

/// A hash of the findings (their kinds, files, lines, keys and values), the same for the same
/// findings in any order: what "leave as is" remembers. Of an unknown option only its name
/// counts: it stays in the file, whose other lines come and go.
pub fn fingerprint(r: &Report) -> String {
    let mut lines: Vec<String> = r
        .faults
        .iter()
        .map(|f| match f.kind {
            Kind::Unknown => format!("{:?}\t{}\t{}", f.kind, f.file, f.key),
            _ => format!("{:?}\t{}\t{}\t{}\t{}", f.kind, f.file, f.line, f.key, f.value),
        })
        .collect();
    lines.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in lines.join("\n").bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Whether to ask: something is found, and not these very findings were left as they are.
pub fn should_ask(r: &Report, seen: &str) -> bool {
    r.verdict != Verdict::Ok && !r.faults.is_empty() && fingerprint(r) != seen
}

/// How many unknown options are named; the rest are counted.
const NAMED: usize = 12;

/// The unknown options' names, parted by commas, and how many more there are.
pub fn unknown_options(r: &Report) -> (String, usize) {
    let mut names: Vec<&str> = Vec::new();
    for f in r.faults.iter().filter(|f| f.kind == Kind::Unknown) {
        if !names.contains(&f.key.as_str()) {
            names.push(&f.key);
        }
    }
    (names[..names.len().min(NAMED)].join(", "), names.len().saturating_sub(NAMED))
}

/// The names of the unknown variables among the findings.
pub fn unknown_variables(r: &Report) -> Vec<String> {
    r.faults.iter().filter(|f| f.kind == Kind::Variable).map(|f| f.key.clone()).collect()
}

fn valid_name(name: &str) -> bool {
    name.len() > 5
        && name.as_bytes()[..5].eq_ignore_ascii_case(b"LARP_")
        && name[5..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The launcher's own `extra` list (`A=1;B=2`) as the check takes it: the player's variables only.
pub fn variables_arg(extra: &str) -> String {
    extra
        .split(';')
        .filter_map(|p| p.split_once('='))
        .filter(|(n, _)| valid_name(n.trim()))
        .map(|(n, v)| format!("{}={}", n.trim().to_ascii_uppercase(), v.trim()))
        .collect::<Vec<_>>()
        .join(";")
}

/// `extra` without the entries named in `names` (compared without case); the others as they were.
pub fn without_variables(extra: &str, names: &[String]) -> String {
    extra
        .split(';')
        .filter(|p| {
            let name = p.split_once('=').map_or(*p, |(n, _)| n).trim();
            !names.iter().any(|n| n.eq_ignore_ascii_case(name))
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn run(layer: &crate::paths::Layer, args: Vec<OsString>, data: &Path, ini: &Path) -> Option<std::process::Output> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new(&layer.exe);
    cmd.args(args).current_dir(&layer.home).stdin(std::process::Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("LARP_") {
            cmd.env_remove(&k);
        }
    }
    cmd.env("LARP_DATA_DIR", data).env("LARP_CONTROLS_INI", crate::play::controls_ini(layer));
    let _ = ini;
    crate::paths::helper_output(&mut cmd).ok()
}

fn words(cmd: &str, ini: &Path, extra: Option<&str>) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["settings".into(), cmd.into(), "--settings".into(), ini.into()];
    if let Some(v) = extra {
        a.push("--variables".into());
        a.push(v.into());
    }
    a
}

/// The check, run by `larp.exe` (call it off the UI thread). `None`: no title folder, no
/// settings.ini yet, a failed command or a program without the command.
pub fn check(layer: &crate::paths::Layer, game_dir: &str, extra: &str) -> Option<Report> {
    let id = crate::paths::title_id(game_dir)?;
    let data = layer.home.join("data");
    let ini = data.join(&id).join("settings.ini");
    if !ini.exists() {
        return None;
    }
    let out = run(layer, words("check", &ini, Some(&variables_arg(extra))), &data, &ini)?;
    if !out.status.success() {
        return None;
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

/// `clean` or `reset` of the title's files (the old ones are kept beside them).
pub fn fix(layer: &crate::paths::Layer, game_dir: &str, reset: bool) -> Result<(), String> {
    let id = crate::paths::title_id(game_dir).ok_or_else(String::new)?;
    let data = layer.home.join("data");
    let ini = data.join(&id).join("settings.ini");
    let out = run(layer, words(if reset { "reset" } else { "clean" }, &ini, None), &data, &ini).ok_or_else(String::new)?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
        Err(last.strip_prefix("Error: ").unwrap_or(last).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "fault\tunknown\tsettings.ini\t2\tturbo\ta\nfault\tvalue\tsettings.ini\t5\tframe_rate\t61\nfault\tvariable\tvariables\t0\tLARP_OLD\t1\nset\t7\nuntested\t3\nverdict\tclean\n";

    #[test]
    fn the_output_is_read() {
        let r = parse(OUT).expect("report");
        assert_eq!((r.set, r.untested, r.verdict), (7, 3, Verdict::Clean));
        assert_eq!(r.faults.len(), 3);
        assert_eq!((r.faults[0].kind, r.faults[0].line, r.faults[0].key.as_str(), r.faults[0].value.as_str()), (Kind::Unknown, 2, "turbo", "a"));
        assert_eq!(r.faults[2].kind, Kind::Variable);
        assert_eq!(unknown_variables(&r), ["LARP_OLD"]);
        assert_eq!(parse("set\t0\nuntested\t0\nverdict\tok").map(|r| r.verdict), Some(Verdict::Ok));
        assert_eq!(parse("verdict\treset\r\n").map(|r| r.verdict), Some(Verdict::Reset));
    }

    #[test]
    fn unknown_options_are_named_and_the_rest_counted() {
        let out: String = (0..14).map(|i| format!("fault\tunknown\tsettings.ini\t{i}\to{i}\t1\n")).collect();
        let r = parse(&format!("{out}fault\tunknown\tsettings.ini\t20\to0\t2\nset\t0\nuntested\t0\nverdict\tnote\n")).expect("report");
        assert_eq!(r.verdict, Verdict::Note);
        assert_eq!(unknown_options(&r), ("o0, o1, o2, o3, o4, o5, o6, o7, o8, o9, o10, o11".to_owned(), 2));
        assert!(should_ask(&r, "") && !should_ask(&r, &fingerprint(&r)));
    }

    #[test]
    fn no_verdict_means_silence() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("fault\tunknown\tsettings.ini\t2\tturbo\ta\n"), None);
        assert_eq!(parse("verdict\tmaybe"), None);
    }

    #[test]
    fn leave_as_is_holds_until_the_findings_change() {
        let r = parse(OUT).expect("report");
        assert!(should_ask(&r, ""));
        let seen = fingerprint(&r);
        assert!(!should_ask(&r, &seen));
        // Same findings in another order: still left.
        let mut shuffled = r.clone();
        shuffled.faults.reverse();
        assert_eq!(fingerprint(&shuffled), seen);
        assert!(!should_ask(&shuffled, &seen));
        // A new finding, or a changed value: asked again.
        let mut more = r.clone();
        more.faults.push(Finding { kind: Kind::Unknown, file: "settings.ini".into(), line: 9, key: "x".into(), value: "1".into() });
        assert!(should_ask(&more, &seen));
        let mut other = r.clone();
        other.faults[1].value = "b".into();
        assert!(should_ask(&other, &seen));
        // (An unknown option stays in the file: it moves and is no news.)
        let mut moved = r.clone();
        (moved.faults[0].line, moved.faults[0].value) = (40, "b".into());
        assert!(!should_ask(&moved, &seen));
        // Nothing found: never.
        let ok = parse("set\t1\nuntested\t0\nverdict\tok").expect("report");
        assert!(!should_ask(&ok, ""));
    }

    #[test]
    fn variables_go_out_and_the_rest_stays() {
        let extra = "LARP_A=1; larp_old=2 ;LARP_B=3;junk";
        assert_eq!(variables_arg(extra), "LARP_A=1;LARP_OLD=2;LARP_B=3");
        assert_eq!(variables_arg(""), "");
        assert_eq!(without_variables(extra, &["LARP_OLD".to_owned()]), "LARP_A=1;LARP_B=3;junk");
        assert_eq!(without_variables(extra, &[]), extra);
        assert_eq!(without_variables("LARP_OLD=2", &["LARP_OLD".to_owned()]), "");
    }
}
