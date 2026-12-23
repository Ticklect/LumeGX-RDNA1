//! The marks a run leaves in its play log, and the play logs kept of runs
//! that ended badly.
//!
//! The launcher sends the game's error output to `logs\play.log`, one file
//! that each start writes anew. `larp run` marks in it where the run starts
//! ([`started`]), where it ends in order ([`ended`]) and that a crash record
//! was written ([`record_written`]). The next start reads the marks before it
//! writes the file anew ([`keep_if_bad`]): a log with a crash record, or with
//! no end mark (the process was killed, the power went, the driver took the
//! PC down), is kept as `play-<run>.log`, the newest [`KEPT`] of them. The
//! run's name is the launcher's ([`RUN`]), and every crash record has it, so
//! a record names its log.
//!
//! A run that ends in order with no crash record also leaves the time of it in
//! a file of its own ([`ended_file`]), so that a start knows whether a failure
//! in the crash log is the last that happened ([`last_end`]).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// The variable the launcher gives the run's name in. A game that starts
/// itself again hands it on: the two write one play log.
pub const RUN: &str = "LARP_RUN";

/// How many play logs of runs that ended badly are kept. `larp zip-logs`
/// packs them all, so few: a session's log is some 5 to 10 MB, a tenth of it
/// in the zip.
pub const KEPT: usize = 3;

const STARTED: &str = "run: started ";
/// The legal notice under it. NOTICE has its text in full, with the additional terms under sections 7(b) and 7(c) of the
/// GPL: a modified version keeps the copyright line and the project's address.
const NOTICE: &str = "\
LumeGX         Copyright (C) 2026 the LumeGX contributors, https://github.com/gabztoo/LumeGX-RDNA1
               Free software without warranty, GPL-3.0-or-later with additional terms: see LICENSE and NOTICE
";
const ENDED: &str = "run: ended";
const RECORD: &str = "run: a crash record was written";
/// The launcher's own words of a game's end ([`process_ended`], [`ended_by_launcher`]).
const PROCESS: &str = "run: the game's process ";
/// Added to a kept log that has neither end mark nor crash record.
const CUT: &str = "run: this log has no end mark and no crash record: the game was killed, the power went, or Windows or the driver went down";

/// `seconds` since 1970 as `YYYYMMDD-HHMMSS`, in UTC: a run's name. Such
/// names sort by time.
pub fn name_at(seconds: u64) -> String {
    let (days, day) = (seconds / 86_400, seconds % 86_400);
    // Days to a civil date (H. Hinnant's `civil_from_days`, for days from 1970 on).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{:02}-{:02}{:02}{:02}",
        doy - (153 * mp + 2) / 5 + 1,
        day / 3_600,
        day / 60 % 60,
        day % 60
    )
}

/// A name for a run that starts now.
pub fn new_name() -> String {
    name_at(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// Whether `name` is a run's name as [`name_at`] makes it: it becomes part of
/// a file's name, and comes from a file or a variable.
pub fn valid(name: &str) -> bool {
    name.len() == 15 && name.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() })
}

/// The name of the kept play log of `run`.
pub fn kept_name(run: &str) -> String {
    format!("play-{run}.log")
}

/// This run's name, and whether the launcher gave it (its play log is then
/// kept if the run ends badly).
pub fn this_run() -> &'static (String, bool) {
    static THIS: OnceLock<(String, bool)> = OnceLock::new();
    THIS.get_or_init(|| match std::env::var(RUN).ok().filter(|n| valid(n)) {
        Some(name) => (name, true),
        None => (new_name(), false),
    })
}

/// Whether this process has a run to end: marked started, not yet ended.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Whether this run wrote a crash record.
static RECORDED: AtomicBool = AtomicBool::new(false);

/// Where a run in order leaves its end's time ([`ended_file`]).
static ENDED_FILE: OnceLock<PathBuf> = OnceLock::new();

/// This run's end, in order and with no crash record, is kept in `file`.
pub fn ended_file(file: PathBuf) {
    let _ = ENDED_FILE.set(file);
}

/// When a run last ended in order, in seconds since 1970, as `file` has it.
pub fn last_end(file: &Path) -> Option<u64> {
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

/// Leaves the end's time in `file`, unless the run wrote a crash record: a
/// process that ends after a failure goes through the same way out.
fn keep_end(file: &Path, recorded: bool) {
    if !recorded && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        let _ = std::fs::write(file, format!("{}\n", now.as_secs()));
    }
}

/// A mark as one line in one write; an error output that is gone is no error.
fn mark(line: &str) {
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// Marks where this run starts, with `build` (what LumeGX it is), and says whose work it is.
pub fn started(build: &str) {
    mark(&format!("{STARTED}{}, {build}\n{NOTICE}", this_run().0));
    RUNNING.store(true, Ordering::SeqCst);
}

/// Marks that this run ends in order. The first call only; nothing where no
/// run was started.
pub fn ended() {
    crate::logqueue::settle();
    if RUNNING.swap(false, Ordering::SeqCst) {
        mark("run: ended\n");
        if let Some(file) = ENDED_FILE.get() {
            keep_end(file, RECORDED.load(Ordering::SeqCst));
        }
    }
}

/// Marks that this run ends because it could not be set up: its error is the
/// log's last line, and the log is not kept.
pub fn did_not_start() {
    crate::logqueue::settle();
    if RUNNING.swap(false, Ordering::SeqCst) {
        mark("run: ended before the game was started\n");
    }
}

/// Marks that a crash record of this run was written. For a crash handler:
/// one write of a fixed text.
pub fn record_written() {
    RECORDED.store(true, Ordering::SeqCst);
    mark("run: a crash record was written\n");
}

/// Whether `line` of a play log is one of the marks above, not something the
/// game said.
pub fn is_mark(line: &str) -> bool {
    line.starts_with("run: ")
}

/// Whether `line` of a play log says that the run was over, or ended with a
/// crash record, whatever became of the PC after it.
pub fn is_end(line: &str) -> bool {
    line.starts_with(ENDED) || line.starts_with(RECORD) || line.starts_with(PROCESS)
}

/// The launcher saw the game's process `id` end with `code`: said in `logs\play.log`,
/// where a game that was killed says nothing. Not for a game that started itself
/// again: that one still writes the file.
pub fn process_ended(logs: &Path, id: u32, code: Option<i32>) {
    let code = code.map_or_else(|| "a code that could not be read".to_owned(), |c| format!("code {:#x}", c as u32));
    note(logs, &format!("{PROCESS}{id} ended with {code}"));
}

/// Whether the run `logs\play.log` is of wrote a crash record.
pub fn recorded(logs: &Path) -> bool {
    std::fs::read(logs.join("play.log")).is_ok_and(|log| read(&log).ending == Ending::Recorded)
}

/// `words`, Windows' own of an end that left no crash record, after what `logs\play.log` holds.
pub fn said_by_windows(logs: &Path, words: &str) {
    note(logs, &format!("run: {words}"));
}

/// The launcher ended the game's process `id`, as the player asked.
pub fn ended_by_launcher(logs: &Path, id: u32) {
    note(logs, &format!("{PROCESS}{id} was ended by the launcher, as the player asked"));
}

/// `line` after what `logs\play.log` holds; a log that is not there is not made.
fn note(logs: &Path, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(logs.join("play.log")) {
        let _ = f.write_all(format!("\n{line}\n").as_bytes());
    }
}

/// What a play log's marks say of its run.
#[derive(Debug, PartialEq, Eq)]
struct Read {
    /// The run's name, where the log has a start mark.
    run: Option<String>,
    ending: Ending,
}

#[derive(Debug, PartialEq, Eq)]
enum Ending {
    /// An end mark and no crash record.
    InOrder,
    /// A crash record was written.
    Recorded,
    /// Neither.
    Cut,
}

fn read(log: &[u8]) -> Read {
    let (mut run, mut open, mut recorded) = (None, false, false);
    // For the logs of builds without marks: what they say as they end.
    let (mut closed, mut last): (bool, &[u8]) = (false, b"");
    for line in log.split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(STARTED.as_bytes()) {
            open = true;
            let name = rest.split(|&b| b == b',').next().and_then(|n| std::str::from_utf8(n).ok());
            run = run.or(name.map(str::trim).filter(|n| valid(n)).map(str::to_owned));
        } else if line.starts_with(ENDED.as_bytes()) {
            open = false;
            closed = true;
        } else if line.starts_with(RECORD.as_bytes()) {
            recorded = true;
        } else if run.is_none() {
            closed |= has(line, b"title: ending (") || has(line, b"process exit: ");
        }
        if !line.trim_ascii().is_empty() && !line.starts_with(b"run: ") {
            last = line;
        }
    }
    let in_order = !open && (closed || last.is_empty() || last.starts_with(b"Error: "));
    let ending = match (recorded, in_order) {
        (true, _) => Ending::Recorded,
        (false, true) => Ending::InOrder,
        (false, false) => Ending::Cut,
    };
    Read { run, ending }
}

fn has(line: &[u8], what: &[u8]) -> bool {
    line.windows(what.len()).any(|w| w == what)
}

/// Before `logs\play.log` is written anew: if the run it is of ended badly,
/// it becomes `play-<run>.log`, and of the logs kept so far all but the
/// newest [`KEPT`] go. The kept log, if there is one. A log that cannot be
/// read or moved is left where it is.
pub fn keep_if_bad(logs: &Path) -> Option<PathBuf> {
    let log = logs.join("play.log");
    let read = read(&std::fs::read(&log).ok()?);
    if read.ending == Ending::InOrder {
        return None;
    }
    // A log without a start mark is an older build's: named by its last write.
    let run = read.run.or_else(|| {
        let written = std::fs::metadata(&log).ok()?.modified().ok()?;
        Some(name_at(written.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()))
    })?;
    let kept = logs.join(kept_name(&run));
    std::fs::rename(&log, &kept).ok()?;
    if read.ending == Ending::Cut
        && let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&kept)
    {
        let _ = f.write_all(format!("\n{CUT}\n").as_bytes());
    }
    let mut all: Vec<PathBuf> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            name.to_str()
                .and_then(|n| n.strip_prefix("play-")?.strip_suffix(".log"))
                .is_some_and(valid)
        })
        .map(|e| e.path())
        .collect();
    all.sort_unstable();
    for old in all.iter().rev().skip(KEPT) {
        let _ = std::fs::remove_file(old);
    }
    Some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Logs(PathBuf);

    impl Logs {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("larp-runlog-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Logs(dir)
        }
        fn play(&self, text: &str) -> Option<String> {
            std::fs::write(self.0.join("play.log"), text).unwrap();
            keep_if_bad(&self.0).map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> =
                std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Logs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const START: &str = "mod loaded\nrun: started 20261222-084348, LumeGX 1.0.12 (0123456789ab)\n  INFO a line\n";

    #[test]
    fn names_are_utc_times_that_sort() {
        assert_eq!(name_at(0), "19700101-000000");
        assert_eq!(name_at(951_782_399), "20000228-235959");
        assert_eq!(name_at(951_782_400), "20000229-000000");
        assert_eq!(name_at(1_797_926_089), "20261222-075449");
        assert!(valid(&new_name()));
        for bad in ["", "out", "20261222-08434", "20261222_084348", "../61222-084348", "20261222-084348-1"] {
            assert!(!valid(bad), "{bad}");
        }
    }

    #[test]
    fn only_an_end_without_a_crash_record_is_kept() {
        let logs = Logs::new("end");
        let file = logs.0.join("last-end.txt");
        assert_eq!(last_end(&file), None);
        keep_end(&file, true);
        assert_eq!(last_end(&file), None, "a run that failed");
        keep_end(&file, false);
        assert!(last_end(&file).is_some_and(|t| t > 1_797_926_089));
        std::fs::write(&file, "half").unwrap();
        assert_eq!(last_end(&file), None);
    }

    #[test]
    fn a_run_that_ended_in_order_keeps_no_log() {
        let logs = Logs::new("order");
        assert_eq!(logs.play(&format!("{START}run: ended\nlate line\n")), None);
        assert_eq!(logs.play(&format!("{START}run: ended before the game was started\nError: no game\n")), None);
        assert_eq!(logs.play(""), None, "a start that never came to run");
        assert_eq!(logs.names(), ["play.log"]);
    }

    #[test]
    fn a_crash_keeps_its_log_under_the_name_its_record_has() {
        let logs = Logs::new("crash");
        let text = format!("{START}larp: host GPU failure: x\nrun: a crash record was written\n");
        assert_eq!(logs.play(&text), Some(kept_name("20261222-084348")));
        assert_eq!(std::fs::read_to_string(logs.0.join("play-20261222-084348.log")).unwrap(), text);
        // A record of a thread that did not end the run counts too.
        assert!(logs.play(&format!("{START}run: a crash record was written\nrun: ended\n")).is_some());
    }

    #[test]
    fn a_log_with_no_end_mark_is_kept_and_says_so() {
        let logs = Logs::new("cut");
        assert!(logs.play(START).is_some());
        let kept = std::fs::read_to_string(logs.0.join("play-20261222-084348.log")).unwrap();
        assert!(kept.starts_with(START) && kept.trim_end().ends_with(CUT));
        // Cut in the middle of a line, with the zeros a power cut leaves.
        assert!(logs.play(&format!("{START}  INFO half\0\0\0")).is_some());
    }

    #[test]
    fn what_the_launcher_says_of_the_end_changes_nothing_of_what_is_kept() {
        let logs = Logs::new("launcher");
        let file = logs.0.join("play.log");
        process_ended(&logs.0, 1, Some(0));
        assert!(!file.exists(), "no log is made for it");
        for (text, kept) in [
            (START.to_owned(), true),
            (format!("{START}run: ended\n"), false),
            ("Error: no game\n".to_owned(), false),
            ("line\nlast line\n".to_owned(), true),
        ] {
            std::fs::write(&file, &text).unwrap();
            ended_by_launcher(&logs.0, 7);
            process_ended(&logs.0, 7, Some(-1_073_741_819));
            let said = std::fs::read_to_string(&file).unwrap();
            assert!(said.starts_with(&text) && said.ends_with("\nrun: the game's process 7 ended with code 0xc0000005\n"), "{said}");
            assert_eq!(said.lines().filter(|l| is_mark(l) && is_end(l)).count(), 2 + usize::from(text.contains("run: ended")));
            assert_eq!(keep_if_bad(&logs.0).is_some(), kept, "{text}");
        }
    }

    #[test]
    fn a_game_started_again_by_itself_is_one_log() {
        let logs = Logs::new("again");
        let again = "run: started 20261222-084348, LumeGX 1.0.12 (0123456789ab)\n";
        assert_eq!(logs.play(&format!("{START}run: ended\n{again}run: ended\n")), None);
        assert!(logs.play(&format!("{START}run: ended\n{again}line\n")).is_some(), "the second did not end");
    }

    #[test]
    fn logs_of_builds_without_marks() {
        let logs = Logs::new("older");
        assert_eq!(logs.play("line\n  INFO lifecycle: title: ending (suspended)\nmore\n"), None);
        assert_eq!(logs.play("line\nError: no game\n"), None);
        let kept = logs.play("line\nlast line\n").unwrap();
        assert!(kept.strip_prefix("play-").and_then(|k| k.strip_suffix(".log")).is_some_and(valid), "{kept}");
    }

    #[test]
    fn only_the_newest_are_kept_and_other_files_stay() {
        let logs = Logs::new("limit");
        for other in ["play-out.log", "play-notes.log", "larp-logs-1.zip"] {
            std::fs::write(logs.0.join(other), "x").unwrap();
        }
        for n in 1..=5 {
            assert!(logs.play(&format!("run: started 20261222-00000{n}, LumeGX\n")).is_some());
        }
        assert_eq!(
            logs.names(),
            [
                "larp-logs-1.zip",
                "play-20261222-000003.log",
                "play-20261222-000004.log",
                "play-20261222-000005.log",
                "play-notes.log",
                "play-out.log"
            ]
        );
    }
}
