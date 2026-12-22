//! "Support us with automated logs": the same zip "Report a problem" makes (`larp.exe zip-logs`:
//! logs, settings and crash notes, user and computer names stripped) is sent after a session to
//! the project's log intake, a Cloudflare Worker that keeps it in R2, so that patterns across
//! cards and settings show. Off until the player says yes ([`may_send`]): the launcher
//! asks with a card on Home, at each open until it is answered, and no answer is not a
//! yes. The switch on the Tools page changes the answer at any time, and a Reset
//! leaves it alone. Nothing is sent while the game runs: PLAY stops an upload
//! under way. Each upload carries a random install id, made at the first upload and kept only in
//! `launcher.ini`: it groups this PC's uploads. The bucket keeps them 90 days.
//!
//! A session is sent when the game ends while the launcher watches, or, the launcher having
//! closed on PLAY (the default) or the PC having gone down, the next time the launcher starts:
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

/// A session not yet sent: its `play.log` time, newer than `sent` (the last one sent), and why.
/// A crash counts if `crashes.log` says it came after `sent`.
pub fn unsent(layer: &Layer, sent: i64) -> Option<(i64, Reason)> {
    unsent_by(play_log_time(layer)?, crate::services::last_crash(Some(layer)).map(|c| c.when), sent)
}

fn unsent_by(log_time: i64, crash: Option<i64>, sent: i64) -> Option<(i64, Reason)> {
    if log_time <= sent {
        return None;
    }
    let reason = if crash.is_some_and(|when| when > sent) { Reason::Crash } else { Reason::Session };
    Some((log_time, reason))
}

/// What goes with the zip, besides it: the launcher's and the game's versions, and the same card
/// and system lines the bug report form gets (see [`crate::system::report_lines`]).
pub struct About {
    pub launcher: String,
    pub game: String,
    pub card: String,
    pub system: String,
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
        assert_eq!(unsent_by(100, None, 0), Some((100, Reason::Session)), "never sent");
        assert_eq!(unsent_by(100, None, 100), None, "this log was sent");
        assert_eq!(unsent_by(90, None, 100), None, "an older log");
        assert_eq!(unsent_by(200, Some(150), 100), Some((200, Reason::Crash)), "a crash since");
        assert_eq!(unsent_by(200, Some(50), 100), Some((200, Reason::Session)), "the crash was already sent");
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
