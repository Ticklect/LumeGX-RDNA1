//! "Support us with automated logs": the same zip "Report a problem" makes (`larp.exe zip-logs`:
//! logs, settings and crash notes, user and computer names stripped), with a few lines about the
//! upload added ([`ABOUT`]), is sent after a session to
//! the project's log intake, a Cloudflare Worker that keeps it in R2, so that patterns across
//! cards and settings show. Off until the player says yes ([`may_send`]): the launcher
//! asks with a card on Home, at each open until it is answered, and no answer is not a
//! yes. The switch on the Tools page changes the answer at any time, and a Reset
//! leaves it alone. Nothing is sent while the game runs: PLAY stops an upload
//! under way. Each upload carries a random install id, made at the first upload and kept only in
//! `launcher.ini`: it groups this PC's uploads. The bucket keeps them 90 days.
//!
//! A session is sent when the game ends while the launcher watches (hidden, by default), or, the
//! launcher having been closed or the PC having gone down, the next time the launcher starts:
//! whenever `play.log` is newer than the last one sent.
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};

use crate::paths::Layer;

/// The project's log intake. It is no secret: it only takes a zip, and the bucket's keys stay
/// with the Worker.
const INTAKE: &str = "https://lumegx-logs.lumeperformanceforeveryday.workers.dev/v1/logs";

/// The intake's address. Every build has one, so a release needs nothing set to offer automated
/// logs. `LUMEGX_LOGS_URL`, given when the launcher is built, names another intake for a test;
/// given empty, it builds a launcher with no intake, where the switch is not shown and nothing
/// is ever sent.
pub const URL: Option<&str> = match option_env!("LUMEGX_LOGS_URL") {
    None => Some(INTAKE),
    Some(other) if other.is_empty() => None,
    Some(other) => Some(other),
};

/// `logs_notice` once the player has answered, on the card or with the Tools switch.
pub const ANSWERED: &str = "answered";

/// Whether the player has said yes or no to automated logs.
pub fn answered(s: &crate::settings::Settings) -> bool {
    s.get("logs_notice") == ANSWERED
}

/// Whether logs may be sent: the player was asked and said yes. The choice alone is not enough:
/// earlier builds had it on without an answer.
pub fn may_send(s: &crate::settings::Settings) -> bool {
    answered(s) && s.on("share_logs")
}

/// What a session is sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Session,
    /// `crashes.log` holds a crash newer than the last zip sent.
    Crash,
}

impl Reason {
    fn word(self) -> &'static str {
        match self {
            Reason::Session => "session",
            Reason::Crash => "crash",
        }
    }
}

/// A new install id: 16 random bytes from the system's generator, as 32 lower-case hex digits.
pub fn new_install_id() -> Option<String> {
    larp_net::random_hex(16).ok()
}

/// Whether `id` is an install id as made by [`new_install_id`].
pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// When `play.log` was last written, in unix seconds; none without one.
pub fn play_log_time(layer: &Layer) -> Option<i64> {
    let modified = std::fs::metadata(layer.home.join("logs").join("play.log")).ok()?.modified().ok()?;
    Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// When the session `play.log` holds began, in unix seconds: the time its first dated line
/// starts with. None for a log with no such line near its start.
pub fn play_log_start(layer: &Layer) -> Option<i64> {
    use std::io::Read;
    let mut head = Vec::new();
    let log = std::fs::File::open(layer.home.join("logs").join("play.log")).ok()?;
    log.take(64 << 10).read_to_end(&mut head).ok()?;
    String::from_utf8_lossy(&head).lines().find_map(line_time)
}

/// The unix time a log line starts with (`2026-12-22T08:27:21.790676Z`, always UTC), past the
/// colour codes larp writes before it.
fn line_time(line: &str) -> Option<i64> {
    let mut s = line;
    while let Some(code) = s.strip_prefix('\u{1b}') {
        s = &code[code.find('m')? + 1..];
    }
    let b = s.as_bytes();
    if b.len() < 19 || [b[4], b[7], b[10], b[13], b[16]] != *b"--T::" {
        return None;
    }
    let n = |at: usize, len: usize| s.get(at..at + len)?.parse::<i64>().ok();
    let (year, month, day) = (n(0, 4)?, n(5, 2)?, n(8, 2)?);
    // Days since 1970 of a date, counted in years that start in March.
    let y = if month <= 2 { year - 1 } else { year };
    let (era, in_era) = (y.div_euclid(400), y.rem_euclid(400));
    let in_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + in_era * 365 + in_era / 4 - in_era / 100 + in_year - 719_468;
    Some(days * 86_400 + n(11, 2)? * 3600 + n(14, 2)? * 60 + n(17, 2)?)
}

/// A session not yet sent: its `play.log` time, newer than `sent` (the last one sent), and why.
/// A crash counts if it came in that session: after `sent`, and not before the log began. An
/// older crash is in the zip all the same (`crashes.log` goes with every upload), but the
/// session sent is not the one it ended.
pub fn unsent(layer: &Layer, sent: i64) -> Option<(i64, Reason)> {
    let crash = crate::services::last_crash(Some(layer)).map(|c| c.when);
    unsent_by(play_log_time(layer)?, play_log_start(layer), crash, sent)
}

/// `start` unknown (a log with no dated line) leaves the crash counted by `sent` alone.
fn unsent_by(log_time: i64, start: Option<i64>, crash: Option<i64>, sent: i64) -> Option<(i64, Reason)> {
    if log_time <= sent {
        return None;
    }
    let reason = if crash.is_some_and(|when| in_session(when, start, sent)) { Reason::Crash } else { Reason::Session };
    Some((log_time, reason))
}

fn in_session(when: i64, start: Option<i64>, sent: i64) -> bool {
    when > sent && start.is_none_or(|start| when >= start)
}

/// How a session ended, as its files tell. It goes in the zip only ([`about_text`]): the intake
/// knows no reason but [`Reason`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The game was told to end, by its window or its menu, and did.
    Closed,
    /// It wrote a crash down.
    Crashed,
    /// Neither: its log just stops. The process was killed, the PC went down, or it never got as
    /// far as either.
    Stopped,
}

impl Ended {
    fn word(self) -> &'static str {
        match self {
            Ended::Closed => "closed",
            Ended::Crashed => "crashed",
            Ended::Stopped => "stopped",
        }
    }
}

/// How the session `play.log` holds ended. `sent` is the last one sent, as for [`unsent`].
pub fn ended(layer: &Layer, sent: i64) -> Ended {
    let tail = crate::services::log_tail(&layer.home.join("logs").join("play.log"), 32 << 10).unwrap_or_default();
    ended_by(&tail, play_log_start(layer), crate::services::written_crash(layer).map(|c| c.when), sent)
}

/// How many lines a `play.log` may have after `title: ending`. larp writes some three (the shader
/// cache saved). F10's restart goes on in the same log, with far more, and that session is the
/// one that ended.
const AFTER_ENDING: usize = 20;

/// `crash` is the newest one written down, and it counts as in [`unsent_by`]. With both, the later
/// one is how it ended: larp also notes failures in `crashes.log` that the game lives through,
/// and a game told to end can crash on its way out. In the same second it closed.
fn ended_by(tail: &str, start: Option<i64>, crash: Option<i64>, sent: i64) -> Ended {
    let closed = tail.lines().rev().take(AFTER_ENDING + 1).find(|l| l.contains("title: ending ("));
    let crash = crash.filter(|&when| in_session(when, start, sent));
    match (closed, crash) {
        (Some(line), Some(when)) if line_time(line).is_some_and(|at| when > at) => Ended::Crashed,
        (Some(_), _) => Ended::Closed,
        (None, Some(_)) => Ended::Crashed,
        (None, None) => Ended::Stopped,
    }
}

/// What goes with the zip, besides it and in it ([`ABOUT`]): the launcher's and the game's versions, and the same card
/// and system lines the bug report form gets (see [`crate::system::report_lines`]).
pub struct About {
    pub launcher: String,
    pub game: String,
    pub card: String,
    pub system: String,
    /// In the zip only.
    pub ended: Ended,
}

/// The text file added to an upload's zip, so that a zip kept without what was sent beside it
/// still says what it is of.
pub const ABOUT: &str = "about.txt";

/// What [`ABOUT`] says: the values sent beside the zip and how the session ended, each as it is sent
/// ([`header_safe`]). None of them holds the Windows user's or the computer's name.
fn about_text(reason: Reason, about: &About) -> String {
    [
        ("LumeGX", about.game.as_str()),
        ("Launcher", about.launcher.as_str()),
        ("Reason", reason.word()),
        ("Ended", about.ended.word()),
        ("Card", about.card.as_str()),
        ("System", about.system.as_str()),
    ]
    .map(|(name, value)| format!("{name}: {}\r\n", header_safe(value)))
    .concat()
}

/// The zip `zip` with one more file, `name`, stored as it is, after those it has, which are not
/// touched. None where `zip` does not end as `larp.exe zip-logs` ends one (its last record, with
/// no comment), or has that file: it is then sent as it is.
fn with_file(zip: &[u8], name: &str, data: &[u8]) -> Option<Vec<u8>> {
    let end = zip.len().checked_sub(22)?;
    let u16_at = |at: usize| Some(u16::from_le_bytes(zip.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(zip.get(at..at + 4)?.try_into().ok()?));
    let (count, size, start) = (u16_at(end + 10)?, u32_at(end + 12)?, u32_at(end + 16)?);
    let listed = start as usize..end;
    if u32_at(end)? != 0x0605_4B50 || u16_at(end + 20)? != 0 || (start as usize).checked_add(size as usize)? != end {
        return None;
    }
    let list = zip.get(listed)?;
    if list.windows(name.len()).any(|w| w == name.as_bytes()) {
        return None;
    }
    // What the file's own header and its line in the list both say, from the version needed on.
    let mut both = Vec::new();
    for v in [20u16, 0, 0, 0, 0] {
        both.extend_from_slice(&v.to_le_bytes());
    }
    for v in [crc32(data), data.len() as u32, data.len() as u32] {
        both.extend_from_slice(&v.to_le_bytes());
    }
    both.extend_from_slice(&(name.len() as u16).to_le_bytes());
    both.extend_from_slice(&[0; 2]);

    let mut out = zip[..start as usize].to_vec();
    out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
    out.extend_from_slice(&both);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(data);
    let list_at = u32::try_from(out.len()).ok()?;
    out.extend_from_slice(list);
    out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&both);
    // No comment, the first disk, no attributes; then where its header is.
    out.extend_from_slice(&[0; 10]);
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    let list_size = u32::try_from(out.len()).ok()? - list_at;
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    for _ in 0..2 {
        out.extend_from_slice(&count.checked_add(1)?.to_le_bytes());
    }
    out.extend_from_slice(&list_size.to_le_bytes());
    out.extend_from_slice(&list_at.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    Some(out)
}

/// The CRC-32 a zip keeps of each file.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, &b| (0..8).fold(crc ^ u32::from(b), |c, _| if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }))
}

/// The one name an upload's zip has in `logs`: a launcher closed in the middle of an upload
/// leaves at most this one file, written over by the next upload.
pub const UPLOAD_ZIP: &str = "larp-logs-upload.zip";

/// Makes the zip and sends it; the zip is removed from `logs` whether the intake took it or
/// not (a failed upload is made again from the logs). `stop` set (PLAY was pressed) ends it
/// at once: no zip is made after that, and no more of one is sent.
pub fn send(layer: &Layer, install: &str, reason: Reason, about: &About, stop: &AtomicBool) -> Result<()> {
    let url = URL.context("no log intake in this build")?;
    ensure!(valid_id(install), "no install id");
    ensure!(!stop.load(Ordering::Relaxed), "stopped");
    let made = crate::services::make_log_zip(layer).context("no zip was made")?;
    let zip = made.with_file_name(UPLOAD_ZIP);
    let zip = if std::fs::rename(&made, &zip).is_ok() { zip } else { made };
    let sent = if stop.load(Ordering::Relaxed) { Err(anyhow::anyhow!("stopped")) } else { post(url, &zip, install, reason, about, stop) };
    let _ = std::fs::remove_file(&zip);
    sent
}

fn post(url: &str, zip: &Path, install: &str, reason: Reason, about: &About, stop: &AtomicBool) -> Result<()> {
    let bytes = std::fs::read(zip).with_context(|| format!("reading {}", zip.display()))?;
    let bytes = with_file(&bytes, ABOUT, about_text(reason, about).as_bytes()).unwrap_or(bytes);
    let headers = [
        ("Content-Type", "application/zip"),
        ("X-Install-Id", install),
        ("X-Reason", reason.word()),
        ("X-Launcher-Version", about.launcher.as_str()),
        ("X-Larp-Version", about.game.as_str()),
        ("X-Card", about.card.as_str()),
        ("X-System", about.system.as_str()),
    ]
    .map(|(name, value)| (name, header_safe(value)));
    let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let (status, answer) = larp_net::send_until(url, "POST", &headers, &bytes, &|| stop.load(Ordering::Relaxed))?;
    if status != 201 {
        bail!("the log intake answered {status}: {}", answer.trim());
    }
    Ok(())
}

/// `value` as a header may carry it: printable ASCII, at most 160 characters.
fn header_safe(value: &str) -> String {
    value.chars().filter(|c| (' '..='~').contains(c)).take(160).collect::<String>().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_sent_once_and_a_crash_after_the_last_send_counts() {
        assert_eq!(unsent_by(100, None, None, 0), Some((100, Reason::Session)), "never sent");
        assert_eq!(unsent_by(100, None, None, 100), None, "this log was sent");
        assert_eq!(unsent_by(90, None, None, 100), None, "an older log");
        assert_eq!(unsent_by(200, None, Some(150), 100), Some((200, Reason::Crash)), "a crash since");
        assert_eq!(unsent_by(200, None, Some(50), 100), Some((200, Reason::Session)), "the crash was already sent");
    }

    #[test]
    fn a_crash_counts_only_in_the_session_sent() {
        assert_eq!(unsent_by(200, Some(140), Some(150), 100), Some((200, Reason::Crash)), "in the session");
        assert_eq!(unsent_by(200, Some(140), Some(140), 100), Some((200, Reason::Crash)), "at its start");
        assert_eq!(unsent_by(200, Some(160), Some(150), 100), Some((200, Reason::Session)), "in an earlier one, not sent");
        assert_eq!(unsent_by(200, Some(160), Some(150), 0), Some((200, Reason::Session)), "an old crash at the first send");
        assert_eq!(unsent_by(200, Some(140), Some(50), 100), Some((200, Reason::Session)), "the crash was already sent");
    }

    fn an_about() -> About {
        About {
            launcher: "3.1.2".into(),
            game: "1.0.11".into(),
            card: "AMD Radeon RX 5700 XT, 8 GB".into(),
            system: "AMD Ryzen 7 5800X, 32 GB,\r\nWindows 10 Pro 21H2 (19044)".into(),
            ended: Ended::Stopped,
        }
    }

    #[test]
    fn a_session_closed_crashed_or_just_stopped() {
        // 2026-12-22T14:25:54Z
        const AT: i64 = 1_797_949_554;
        let line = |said: &str| format!("\u{1b}[2m2026-12-22T14:25:54.222986Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mlarp_hle::modules::lifecycle\u{1b}[0m\u{1b}[2m:\u{1b}[0m {said}\n");
        let playing = line("frame threads window: on");
        let closing = playing.clone() + &line("title: ending (suspended)") + &line("shader cache: the writer drained").repeat(2);
        let start = Some(AT - 600);
        assert_eq!(ended_by(&closing, start, None, 0), Ended::Closed);
        assert_eq!(ended_by(&playing, start, None, 0), Ended::Stopped, "the log just stops");
        assert_eq!(ended_by("", None, None, 0), Ended::Stopped);
        assert_eq!(ended_by(&playing, start, Some(AT), 0), Ended::Crashed);
        assert_eq!(ended_by(&playing, start, Some(AT - 601), 0), Ended::Stopped, "a crash of an earlier session");
        assert_eq!(ended_by(&playing, None, Some(AT - 601), AT - 601), Ended::Stopped, "a crash already sent");
        assert_eq!(ended_by(&closing, start, Some(AT - 300), 0), Ended::Closed, "a failure it lived through");
        assert_eq!(ended_by(&closing, start, Some(AT), 0), Ended::Closed, "in the same second");
        assert_eq!(ended_by(&closing, start, Some(AT + 2), 0), Ended::Crashed, "on its way out");
        // F10's restart: the first game ended, and the one after it was killed.
        assert_eq!(ended_by(&(closing + &playing.repeat(40)), start, None, 0), Ended::Stopped);
    }

    #[test]
    fn the_upload_says_what_it_is_of_a_line_each() {
        assert_eq!(
            about_text(Reason::Crash, &an_about()),
            "LumeGX: 1.0.11\r\nLauncher: 3.1.2\r\nReason: crash\r\nEnded: stopped\r\nCard: AMD Radeon RX 5700 XT, 8 GB\r\n\
             System: AMD Ryzen 7 5800X, 32 GB,Windows 10 Pro 21H2 (19044)\r\n"
        );
    }

    /// An empty zip, then one file, then a second beside it: Windows' own `tar` reads each back.
    #[test]
    fn a_file_is_added_to_a_zip_and_the_others_stay() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926, "the CRC's own check value");
        let empty = [&0x0605_4B50u32.to_le_bytes()[..], &[0; 18]].concat();
        let log = b"INFO larp: a line\n".repeat(500);
        let one = with_file(&empty, "logs/play.log", &log).expect("a zip of one");
        let two = with_file(&one, ABOUT, b"LumeGX: 1.0.11\r\n").expect("a zip of two");
        let kept = one.len() - 22 - (46 + "logs/play.log".len());
        assert_eq!(two[..kept], one[..kept], "what was there is as it was");
        assert!(with_file(&two, ABOUT, b"again").is_none(), "it has one");
        assert!(with_file(&two[..two.len() - 1], "x", b"").is_none(), "cut short");
        assert!(with_file(b"", "x", b"").is_none());

        let path = std::env::temp_dir().join(format!("larp-about-{}.zip", std::process::id()));
        std::fs::write(&path, &two).unwrap();
        let tar = |args: &[&str]| {
            let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
            let out = std::process::Command::new(Path::new(&system).join("System32").join("tar.exe")).arg(args[0]).arg(&path).args(&args[1..]).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            out.stdout
        };
        let names = String::from_utf8(tar(&["-tf"])).unwrap();
        assert_eq!(names.lines().map(str::trim).collect::<Vec<_>>(), ["logs/play.log", ABOUT]);
        assert_eq!(tar(&["-xOf", "logs/play.log"]), log);
        assert_eq!(tar(&["-xOf", ABOUT]), b"LumeGX: 1.0.11\r\n");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_log_line_gives_its_time() {
        assert_eq!(line_time("2026-12-22T08:27:21.790676Z  INFO larp::mods: mod loaded"), Some(1_797_928_041));
        assert_eq!(line_time("\u{1b}[2m2026-12-22T08:27:21.557257Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m"), Some(1_797_928_041));
        assert_eq!(line_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(line_time("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        assert_eq!(line_time("[advisor] Desktop RAM is running at 2400 MT/s"), None);
        assert_eq!(line_time("Mod Kerosene loaded (D:\\Games\\mods\\Kerosene.asi)."), None);
        assert_eq!(line_time(""), None);
    }

    #[test]
    fn nothing_is_sent_before_a_yes() {
        let mut s = crate::settings::Settings::default();
        assert!(!answered(&s) && !may_send(&s), "never asked");
        // What an earlier build left: on by default, the card shown and closed unanswered.
        s.set("share_logs", "on");
        s.set("logs_notice", "shown");
        assert!(!answered(&s) && !may_send(&s), "shown is not answered");
        s.set("logs_notice", ANSWERED);
        assert!(may_send(&s), "yes");
        s.set("share_logs", "off");
        assert!(answered(&s) && !may_send(&s), "no");
    }

    #[test]
    fn install_ids_are_32_hex_and_random() {
        let a = new_install_id().expect("an id");
        let b = new_install_id().expect("an id");
        assert!(valid_id(&a) && valid_id(&b), "{a} {b}");
        assert_ne!(a, b);
        assert!(!valid_id("0123456789ABCDEF0123456789ABCDEF"), "upper case");
        assert!(!valid_id("../0123456789abcdef0123456789ab"), "not hex");
        assert!(!valid_id(""));
    }

    #[test]
    fn header_values_stay_on_one_line() {
        assert_eq!(header_safe("AMD Radeon\r\nX-Evil: 1"), "AMD RadeonX-Evil: 1");
        assert_eq!(header_safe("GeForce RTX 4070 é"), "GeForce RTX 4070");
        assert_eq!(header_safe(&"x".repeat(500)).len(), 160);
    }
}
