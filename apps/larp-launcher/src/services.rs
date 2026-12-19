//! The launcher's other services: the last crash and its report on GitHub, the logs' zip, the
//! saves of a LumeGX folder beside this one, the shader cache, NVIDIA's shader heap.

use std::path::{Path, PathBuf};

use crate::paths::{Layer, Root};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The newest crash `crashes.log` holds (`unix time <n>, process <pid>` and the next line), if
/// it is under three days old.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    pub when: i64,
    pub what: String,
}

pub fn last_crash(layer: Option<&Layer>) -> Option<Crash> {
    let data = layer?.home.join("data");
    let mut best: Option<Crash> = None;
    for title in std::fs::read_dir(&data).ok()?.flatten() {
        let Ok(text) = std::fs::read_to_string(title.path().join("crashes.log")) else { continue };
        if let Some(c) = newest_in(&text)
            && best.as_ref().is_none_or(|b| c.when > b.when)
        {
            best = Some(c);
        }
    }
    let best = best?;
    (crate::paths::unix_now() - best.when <= 3 * 24 * 3600).then_some(best)
}

fn newest_in(text: &str) -> Option<Crash> {
    let lines: Vec<&str> = text.lines().collect();
    for i in (0..lines.len()).rev() {
        if let Some(rest) = lines[i].strip_prefix("unix time ")
            && let Some((n, _)) = rest.split_once(',')
            && let Ok(when) = n.trim().parse::<i64>()
        {
            return Some(Crash { when, what: lines.get(i + 1).map_or(String::new(), |l| l.trim().to_owned()) });
        }
    }
    None
}

/// `text` percent-encoded as .NET's `Uri.EscapeDataString` does (unreserved characters kept).
pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The project's bug report form (`.github/ISSUE_TEMPLATE`), whose fields a link can fill by id.
const REPORT_FORM: &str = "bug_report.yml";

/// The address of the project's bug report form, filled in with what the launcher knows: the
/// version, `card` and `system` (see [`crate::system::report_lines`]) and, after a crash, the
/// crash (`crash`, with its time as shown). The rest stays for the player: what happens (the
/// form's list), what they were doing, and the zip, which a link cannot carry.
pub fn report_url(crash: Option<(&Crash, &str)>, version: &str, card: &str, system: &str) -> String {
    let mut url = format!("{}/issues/new?template={REPORT_FORM}", crate::paths::REPO_URL);
    let mut field = |id: &str, value: &str| {
        if !value.trim().is_empty() {
            url.push_str(&format!("&{id}={}", escape(value)));
        }
    };
    if let Some((crash, when)) = crash {
        let mut what = crash.what.trim_start();
        if what.len() >= 5 && what[..5].eq_ignore_ascii_case("larp:") {
            what = what[5..].trim_start();
        }
        let title: String = format!("[Bug] Crash: {what}").chars().take(120).collect();
        field("title", &title);
        field("what", &format!("The game closed with an error ({when}):\n\n```\n{}\n```\n\nWhat I was doing: ", crash.what));
    }
    field("version", version);
    field("card", card);
    field("system", system);
    url
}

/// The logs' zip (`larp.exe zip-logs`), the newest in `logs`; shown in Explorer.
pub fn log_zip(layer: &Layer) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new(&layer.exe)
        .arg("zip-logs")
        .current_dir(&layer.home)
        .env("LARP_DATA_DIR", layer.home.join("data"))
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    let zip = std::fs::read_dir(layer.home.join("logs"))
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())?
        .path();
    crate::paths::show_in_folder(&zip);
    Some(zip)
}

/// The save files under `data\<title>\saves`, and the newest one's time.
fn saves_in(data: &Path) -> (usize, Option<std::time::SystemTime>) {
    fn walk(d: &Path, n: &mut usize, newest: &mut Option<std::time::SystemTime>) {
        let Ok(entries) = std::fs::read_dir(d) else { return };
        for e in entries.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path(), n, newest),
                Ok(_) => {
                    *n += 1;
                    if let Ok(m) = e.metadata().and_then(|m| m.modified())
                        && newest.is_none_or(|x| m > x)
                    {
                        *newest = Some(m);
                    }
                }
                Err(_) => {}
            }
        }
    }
    let (mut n, mut newest) = (0, None);
    let Ok(titles) = std::fs::read_dir(data) else { return (0, None) };
    for t in titles.flatten() {
        walk(&t.path().join("saves"), &mut n, &mut newest);
    }
    (n, newest)
}

/// A LumeGX folder beside this one with saves, when this one has none: (folder, files, newest).
pub fn other_saves(root: &Root) -> Option<(PathBuf, usize, i64)> {
    let layer = root.layer.as_ref()?;
    if !root.packaged || saves_in(&layer.home.join("data")).0 > 0 {
        return None;
    }
    let parent = root.dir.parent()?;
    let mut best: Option<(PathBuf, usize, std::time::SystemTime)> = None;
    for e in std::fs::read_dir(parent).ok()?.flatten() {
        let p = e.path();
        if p == root.dir || !p.join("bin").join("larp.exe").is_file() {
            continue;
        }
        let (n, newest) = saves_in(&p.join("data"));
        if let Some(t) = newest
            && n > 0
            && best.as_ref().is_none_or(|b| t > b.2)
        {
            best = Some((p, n, t));
        }
    }
    let (p, n, t) = best?;
    let unix = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    Some((p, n, unix))
}

/// `robocopy from to` with the flags given and no listing; the exit code (8 or more is failure).
pub fn robocopy(from: &Path, to: &Path, flags: &[&str]) -> i32 {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("robocopy")
        .arg(from)
        .arg(to)
        .args(flags)
        .args(["/NFL", "/NDL", "/NJH", "/NJS", "/NP", "/R:2", "/W:1"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_or(16, |s| s.code().unwrap_or(16))
}

/// Every file and folder in `cache` deleted.
pub fn clear_cache(layer: &Layer) {
    if let Ok(entries) = std::fs::read_dir(layer.home.join("cache")) {
        for e in entries.flatten() {
            let p = e.path();
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
}

/// NVIDIA's shader heap for `larp.exe` in MiB as `larp.exe nv-profile` reads it (512, the
/// driver's, where no profile sets it); `None` where it cannot be asked.
pub fn nv_heap_mb(layer: &Layer) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new(&layer.exe).arg("nv-profile").creation_flags(CREATE_NO_WINDOW).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mb = text
        .split("shader heap ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(512);
    Some(mb)
}

/// Whether `what` says the card stopped (device removed, a list that did not reset).
pub fn is_gpu_crash(what: &str) -> bool {
    let w = what.to_ascii_lowercase();
    w.contains("device removed") || w.contains("did not reset") || ["0x887a0005", "0x887a0006", "0x887a0007"].iter().any(|c| w.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_crash_of_a_log() {
        let text = "unix time 100, process 1\nlarp: old\nunix time 200, process 2\nlarp: host GPU failure: device removed\n";
        assert_eq!(newest_in(text), Some(Crash { when: 200, what: "larp: host GPU failure: device removed".into() }));
        assert!(is_gpu_crash("larp: host GPU failure: device removed after 1 submissions"));
        assert!(is_gpu_crash("A instância (0x887A0005)"));
        assert!(!is_gpu_crash("larp: unhandled exception 0xc0000005"));
    }

    #[test]
    fn a_crash_report_fills_the_form() {
        let c = Crash { when: 0, what: "larp: unhandled exception 0x80000003".into() };
        let url = report_url(Some((&c, "08/12/2026 12:00")), "1.5.6", "AMD Radeon RX 7800 XT, 16 GB", "32 GB, Windows 11 24H2 (26100)");
        assert!(url.starts_with("https://github.com/gabztoo/LumeGX-RDNA1/issues/new?template=bug_report.yml&title=%5BBug%5D%20Crash%3A%20unhandled%20exception%200x80000003&what="));
        assert!(url.contains("%60%60%60%0Alarp%3A%20unhandled%20exception%200x80000003%0A%60%60%60"));
        assert!(url.contains("&version=1.5.6&card=AMD%20Radeon%20RX%207800%20XT%2C%2016%20GB&system=32%20GB%2C%20Windows%2011"));
        assert_eq!(escape("a b~é"), "a%20b~%C3%A9");
    }

    #[test]
    fn a_report_without_a_crash_leaves_the_story_to_the_player() {
        let url = report_url(None, "1.0.9", "AMD Radeon RX 5700 XT, 8 GB", "");
        assert_eq!(url, "https://github.com/gabztoo/LumeGX-RDNA1/issues/new?template=bug_report.yml&version=1.0.9&card=AMD%20Radeon%20RX%205700%20XT%2C%208%20GB");
    }
}
