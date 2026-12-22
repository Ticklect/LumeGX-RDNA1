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
    // A full crash (the PC went down) leaves no line in `crashes.log`: the newer of the two.
    // A crash the game wrote in that same session keeps its own error line: `play.log` is
    // written a moment after `crashes.log`, which alone would make the full crash the newer.
    let best = match (best, full_crash(layer?)) {
        (Some(c), Some(f)) => Some(if f.when > c.when + 120 { f } else { c }),
        (c, f) => c.or(f),
    }?;
    (crate::paths::unix_now() - best.when <= 3 * 24 * 3600).then_some(best)
}

/// What a full crash says in place of the error line.
pub const FULL_CRASH: &str = "Windows went down without shutting down after the game's last log line (no error was written).";

/// The game's last session, if Windows went down without shutting down after it: the PC booted
/// since `play.log` was last written, and its last clean shutdown came before that write. Windows
/// writes `ShutdownTime` only on a clean shutdown, so a crash, a hang ended by the power button or
/// a power cut leave it older. Its time is `play.log`'s. Not when the log shows the game had
/// already closed ([`ended`]): a power cut hours after the player quit is not the game's.
pub fn full_crash(layer: &Layer) -> Option<Crash> {
    let log = crate::support::play_log_time(layer)?;
    if !went_down_after(log, boot_time()?, last_clean_shutdown()?) {
        return None;
    }
    let tail = log_tail(&layer.home.join("logs").join("play.log"), 32 << 10)?;
    (!ended(&tail)).then(|| Crash { when: log, what: FULL_CRASH.to_owned() })
}

/// Whether the end of a `play.log` shows the game closing by itself: the line larp writes when
/// the title is told to end (`title: ending (...)`, after the window is closed or the game is
/// quit), or a failure of its own that ended it (`larp: ...`, which `crashes.log` has too).
/// A log that just stops has neither.
fn ended(tail: &str) -> bool {
    tail.contains("title: ending (") || tail.lines().rev().take(3).any(|l| l.starts_with("larp: "))
}

/// The last `most` bytes of the file at `path`, as text (bytes that are not UTF-8 replaced).
fn log_tail(path: &Path, most: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(most))).ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn went_down_after(log: i64, boot: i64, shutdown: i64) -> bool {
    // A minute's slack each way: the boot time comes from a tick count, and a log written in
    // the last moments of a clean shutdown is no crash.
    boot > log + 60 && shutdown + 60 < log
}

/// When Windows last started, in unix seconds.
fn boot_time() -> Option<i64> {
    // SAFETY: no arguments.
    let up = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 1000;
    Some(crate::paths::unix_now() - up as i64)
}

/// When Windows last shut down cleanly, in unix seconds (`ShutdownTime`, a FILETIME).
fn last_clean_shutdown() -> Option<i64> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RegGetValueW};
    let key: Vec<u16> = "SYSTEM\\CurrentControlSet\\Control\\Windows\0".encode_utf16().collect();
    let name: Vec<u16> = "ShutdownTime\0".encode_utf16().collect();
    let mut ft = [0u8; 8];
    let mut size = 8u32;
    // SAFETY: wide NUL-ended names; a buffer of `size` bytes.
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_BINARY, std::ptr::null_mut(), ft.as_mut_ptr().cast(), &mut size)
    };
    if r != 0 || size != 8 {
        return None;
    }
    // FILETIME: 100 ns steps since 1601.
    Some((u64::from_le_bytes(ft) / 10_000_000) as i64 - 11_644_473_600)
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
/// crash (`crash`, with its time as shown), and the fetched DLLs found replaced (`dlls`, see
/// [`crate::deps::report_line`]; left out when empty). The rest stays for the player: what
/// happens (the form's list), what they were doing, and the zip, which a link cannot carry.
pub fn report_url(crash: Option<(&Crash, &str)>, version: &str, card: &str, system: &str, dlls: &str) -> String {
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
    field("dlls", dlls);
    url
}

/// The logs' zip that `larp.exe zip-logs` makes now; none when it made none.
///
/// It says where it put the zip (`Logs zipped (… KB, …): <path>`), which is `logs` or, with no
/// `logs` folder, the game folder itself; with no logs at all it makes an empty zip and says
/// "No log files found yet.". The zip is taken from that line, so that a failed run, or one with
/// nothing to zip, does not hand an older zip from `logs` to a new report. An older `larp.exe`
/// that says nothing: the newest zip in `logs`, if made by this run.
pub fn make_log_zip(layer: &Layer) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    let started = std::time::SystemTime::now();
    let out = crate::paths::helper_output(
        std::process::Command::new(&layer.exe)
            .arg("zip-logs")
            .current_dir(&layer.home)
            .env("LARP_DATA_DIR", layer.home.join("data"))
            .creation_flags(CREATE_NO_WINDOW),
    )
    .ok()
        .filter(|o| o.status.success())?;
    let zip = match zip_made(&String::from_utf8_lossy(&out.stdout)) {
        Made::Zip(path) => layer.home.join(path),
        Made::Empty => return None,
        Made::Unsaid => newest_zip_since(&layer.home.join("logs"), started)?,
    };
    zip.is_file().then_some(zip)
}

/// The last thing the game said in `play.log`: its error where it gave one, without the
/// terminal's colours, some 300 letters at most.
pub fn last_words(layer: &Layer) -> Option<String> {
    let bytes = std::fs::read(layer.home.join("logs").join("play.log")).ok()?;
    let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(64 << 10)..]).into_owned();
    let plain = |line: &str| {
        let mut out = String::new();
        let mut parts = line.split('\u{1b}');
        out.push_str(parts.next().unwrap_or_default());
        for part in parts {
            out.push_str(part.split_once('m').map_or("", |(_, rest)| rest));
        }
        out.trim().chars().take(300).collect::<String>()
    };
    let lines: Vec<String> = text.lines().map(plain).filter(|l| !l.is_empty()).collect();
    lines.iter().rfind(|l| l.starts_with("Error:")).or(lines.last()).cloned()
}

/// What `larp.exe zip-logs` said it made.
#[derive(Debug, PartialEq, Eq)]
enum Made {
    Zip(PathBuf),
    /// A zip with nothing in it: there were no logs.
    Empty,
    /// Neither (an older `larp.exe`).
    Unsaid,
}

fn zip_made(said: &str) -> Made {
    if said.lines().any(|l| l.trim() == "No log files found yet.") {
        return Made::Empty;
    }
    said.lines()
        .filter_map(|l| l.trim().strip_prefix("Logs zipped (")?.split_once("): ").map(|(_, path)| path.trim()))
        .rfind(|path| !path.is_empty())
        .map_or(Made::Unsaid, |path| Made::Zip(PathBuf::from(path)))
}

/// The newest zip in `dir` written at `since` or later (a second's slack for the file times).
fn newest_zip_since(dir: &Path, since: std::time::SystemTime) -> Option<PathBuf> {
    let since = since.checked_sub(std::time::Duration::from_secs(1)).unwrap_or(since);
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")))
        .filter_map(|e| Some((e.metadata().and_then(|m| m.modified()).ok()?, e.path())))
        .filter(|(when, _)| *when >= since)
        .max_by_key(|(when, _)| *when)
        .map(|(_, path)| path)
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

/// Every file and folder in `cache` deleted; `progress` is told the files removed so far. A
/// game's cache holds some 150,000 files, which takes half a minute or more: the caller runs this
/// on a thread of its own. The number of files removed.
pub fn clear_cache(layer: &Layer, progress: &dyn Fn(u64)) -> u64 {
    fn clear(dir: &Path, n: &mut u64, progress: &dyn Fn(u64)) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let p = e.path();
            // A link is removed itself, never followed.
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                clear(&p, n, progress);
                let _ = std::fs::remove_dir(&p);
            } else if std::fs::remove_file(&p).is_ok() || std::fs::remove_dir(&p).is_ok() {
                *n += 1;
                if n.is_multiple_of(500) {
                    progress(*n);
                }
            }
        }
    }
    let mut n = 0;
    clear(&layer.home.join("cache"), &mut n, progress);
    progress(n);
    n
}

/// NVIDIA's shader heap for `larp.exe` in MiB as `larp.exe nv-profile` reads it (512, the
/// driver's, where no profile sets it); `None` where it cannot be asked.
pub fn nv_heap_mb(layer: &Layer) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    let out = crate::paths::helper_output(std::process::Command::new(&layer.exe).arg("nv-profile").creation_flags(CREATE_NO_WINDOW)).ok()?;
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

/// Sets NVIDIA's shader heap for `larp.exe` to 2048 MiB, which Windows asks the player's
/// permission for; its size after.
pub fn set_nv_heap(layer: &Layer) -> Option<u32> {
    crate::paths::helper_elevated(&layer.exe, "nv-profile --mb 2048");
    nv_heap_mb(layer)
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
    fn a_full_crash_is_windows_down_after_the_log_without_a_clean_shutdown() {
        // Played until 1000; the last clean shutdown at 500.
        assert!(went_down_after(1000, 2000, 500), "booted since, no clean shutdown since: down mid-game");
        assert!(!went_down_after(1000, 2000, 1500), "shut down cleanly after playing");
        assert!(!went_down_after(1000, 900, 500), "this boot's own session: the PC hasn't gone down since");
        assert!(!went_down_after(1000, 1030, 500), "a boot within the minute: not told apart");
        assert!(!went_down_after(1000, 2000, 970), "a clean shutdown in the log's last minute");
    }

    #[test]
    fn a_log_that_shows_the_game_closing_is_no_full_crash() {
        let running = "2026-12-19T20:00:01Z  INFO larp_gpu::draw: frame 120\n2026-12-19T20:00:02Z  INFO larp_gpu::draw: frame 121\n";
        assert!(!ended(running), "a log that just stops: the PC went down mid-game");
        let quit = format!("{running}2026-12-19T20:00:03Z  INFO \u{1b}[2mlarp_hle::modules::lifecycle\u{1b}[0m\u{1b}[2m:\u{1b}[0m title: ending (suspended)\n");
        assert!(ended(&quit), "the game was quit; what happened to the PC later is not its crash");
        let failed = format!("{running}larp: host GPU failure: host GPU device removed after 2 submissions\n");
        assert!(ended(&failed), "the game's own failure, which crashes.log tells");
        assert!(!ended(""), "an empty log shows nothing");
    }

    #[test]
    fn the_tail_of_a_log_is_its_last_bytes() {
        let path = std::env::temp_dir().join(format!("larp-launcher-tail-{}.log", std::process::id()));
        std::fs::write(&path, "first line\nlast line\n").unwrap();
        assert_eq!(log_tail(&path, 10).as_deref(), Some("last line\n"));
        assert_eq!(log_tail(&path, 1000).as_deref(), Some("first line\nlast line\n"));
        let _ = std::fs::remove_file(&path);
        assert_eq!(log_tail(&path, 10), None, "no file");
    }

    #[test]
    fn this_pc_answers_boot_and_shutdown_times() {
        let now = crate::paths::unix_now();
        let boot = boot_time().expect("a boot time");
        let shutdown = last_clean_shutdown().expect("Windows keeps ShutdownTime");
        assert!(boot <= now && boot > now - 365 * 24 * 3600, "{boot}");
        assert!(shutdown <= now && shutdown > 1_262_304_000, "after 2010: {shutdown}");
    }

    #[test]
    fn the_launcher_never_holds_the_bucket_address() {
        // Uploads go to the intake Worker only; R2's S3 address and keys stay on Cloudflare.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            let text = std::fs::read_to_string(f.path()).unwrap_or_default();
            let needle = ["r2.cloudflare", "storage.com"].concat();
            assert!(!text.contains(&needle), "{} names the bucket's S3 address", f.path().display());
        }
    }

    #[test]
    fn the_zip_is_the_one_zip_logs_says_it_made() {
        let said = "in the zip: logs/play.log\nLogs zipped (12 KB, Windows username stripped): C:\\Games\\LumeGX\\logs\\larp-logs-5.zip\n";
        assert_eq!(zip_made(said), Made::Zip(PathBuf::from("C:\\Games\\LumeGX\\logs\\larp-logs-5.zip")));
        // No logs: an empty zip is made, and it is no report's zip.
        let said = "No log files found yet.\nLogs zipped (1 KB, Windows username stripped): C:\\x\\larp-logs-6.zip\n";
        assert_eq!(zip_made(said), Made::Empty);
        assert_eq!(zip_made(""), Made::Unsaid);
    }

    #[test]
    fn an_older_zip_is_not_taken_for_a_new_one() {
        let dir = std::env::temp_dir().join(format!("vista-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("larp-logs-1.zip"), b"old").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(newest_zip_since(&dir, later), None);
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        assert_eq!(newest_zip_since(&dir, earlier), Some(dir.join("larp-logs-1.zip")));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        let url = report_url(Some((&c, "08/12/2026 12:00")), "1.5.6", "AMD Radeon RX 7800 XT, 16 GB", "32 GB, Windows 11 24H2 (26100)", "");
        assert!(url.starts_with("https://github.com/gabztoo/LumeGX-RDNA1/issues/new?template=bug_report.yml&title=%5BBug%5D%20Crash%3A%20unhandled%20exception%200x80000003&what="));
        assert!(url.contains("%60%60%60%0Alarp%3A%20unhandled%20exception%200x80000003%0A%60%60%60"));
        assert!(url.contains("&version=1.5.6&card=AMD%20Radeon%20RX%207800%20XT%2C%2016%20GB&system=32%20GB%2C%20Windows%2011"));
        assert_eq!(escape("a b~é"), "a%20b~%C3%A9");
    }

    #[test]
    fn a_report_without_a_crash_leaves_the_story_to_the_player() {
        let url = report_url(None, "1.0.9", "AMD Radeon RX 5700 XT, 8 GB", "", "");
        assert_eq!(url, "https://github.com/gabztoo/LumeGX-RDNA1/issues/new?template=bug_report.yml&version=1.0.9&card=AMD%20Radeon%20RX%205700%20XT%2C%208%20GB");
    }

    #[test]
    fn the_cache_is_emptied_and_its_files_counted() {
        let home = std::env::temp_dir().join(format!("larp-clear-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let blobs = home.join("cache").join("pipelines").join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        for i in 0..1200 {
            std::fs::write(blobs.join(format!("{i}.bin")), b"x").unwrap();
        }
        std::fs::write(home.join("cache").join("index"), b"x").unwrap();
        let layer = Layer { exe: home.join("larp.exe"), bin: home.join("bin"), replace: None, home: home.clone() };
        let told = std::cell::RefCell::new(Vec::new());
        let n = clear_cache(&layer, &|k| told.borrow_mut().push(k));
        assert_eq!(n, 1201);
        assert_eq!(*told.borrow(), vec![500, 1000, 1201]);
        assert!(home.join("cache").is_dir());
        assert_eq!(std::fs::read_dir(home.join("cache")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn replaced_dlls_go_into_their_own_field() {
        let url = report_url(None, "1.0.9", "", "", "FSR: amd_fidelityfx_upscaler_dx12.dll (another build)");
        assert!(url.ends_with("&version=1.0.9&dlls=FSR%3A%20amd_fidelityfx_upscaler_dx12.dll%20%28another%20build%29"), "{url}");
    }
}
