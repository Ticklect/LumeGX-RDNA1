//! How long the graphics driver takes for a title pipeline, so that the start makes the longest
//! ones the title is held for first (`super::make::Queue`): one compile of minutes begun last
//! holds the title for all of it, with the other workers done.
//!
//! In this order: what it took on this PC ([`FILE`], beside the lists of `super::created`), what
//! it took where the shipped list was gathered (`super::shipped`), and an estimate by the size of
//! its programs ([`estimate`]). A time only orders the queue: a wrong one costs time at the menu
//! and nothing else.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A line for each pipeline: its key and the driver's milliseconds, the longest first.
const FILE: &str = "compile-times.txt";
/// Shorter ones are not kept: made from its blob a pipeline takes a millisecond, and among the
/// short ones the order says little.
const KEPT_FROM_MS: u32 = 250;
/// Shorter ones of a pipeline made from its blob are not kept either: those may have waited
/// for the disk or each other, with nothing compiled.
const KEPT_FROM_BLOB_MS: u32 = 1000;
/// The most lines, the longest.
const CAP: usize = 20_000;
/// A line above this is damaged.
const MOST_MS: u32 = 3_600_000;

#[derive(Default)]
struct Times {
    ms: HashMap<String, u32>,
    /// It holds what the file does not.
    changed: bool,
}

static TIMES: Mutex<Option<Times>> = Mutex::new(None);

/// Whether `key` has the form of a pipeline's (`super::make::key_of`).
pub(super) fn is_key(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads a `<key> <ms>` line; `None` for one of another form.
pub(super) fn line(line: &str) -> Option<(&str, u32)> {
    let (key, ms) = line.trim().split_once(' ')?;
    let ms = ms.parse().ok().filter(|ms| (1..=MOST_MS).contains(ms))?;
    is_key(key).then_some((key, ms))
}

fn parse(bytes: &[u8]) -> HashMap<String, u32> {
    String::from_utf8_lossy(bytes).lines().filter_map(line).map(|(key, ms)| (key.to_owned(), ms)).collect()
}

fn text(times: &HashMap<String, u32>, cap: usize) -> String {
    let mut lines: Vec<(&String, &u32)> = times.iter().collect();
    lines.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    lines.truncate(cap);
    lines.iter().map(|(key, ms)| format!("{key} {ms}\n")).collect()
}

fn with<T>(f: impl FnOnce(&mut Times) -> T) -> T {
    let mut times = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    f(times.get_or_insert_with(|| {
        let read = super::blobs::dir().and_then(|dir| std::fs::read(dir.join(FILE)).ok()).unwrap_or_default();
        let ms = parse(&read);
        tracing::info!(count = ms.len(), "pipelines: compile times kept from earlier starts, the longest are made first");
        Times { ms, changed: false }
    }))
}

/// The driver took `us` for the pipeline with `key`, made from its blob or not.
pub(super) fn note(key: &str, us: u64, from_blob: bool) {
    let ms = u32::try_from(us / 1000).unwrap_or(MOST_MS).min(MOST_MS);
    if ms < if from_blob { KEPT_FROM_BLOB_MS } else { KEPT_FROM_MS } {
        return;
    }
    with(|times| {
        if !(from_blob && times.ms.contains_key(key)) {
            times.changed |= times.ms.insert(key.to_owned(), ms) != Some(ms);
        }
    });
}

/// The milliseconds the pipeline with `key` took on this PC, if it was one of the long ones.
pub(super) fn known(key: &str) -> Option<u32> {
    with(|times| times.ms.get(key).copied())
}

/// The milliseconds the pipeline with `key` took where a time is known
/// for it, here or where the shipped list was gathered; `None` where
/// only the estimate by size would say. A known time means it was made
/// before, so a blob most likely stands for it (`super::make`'s
/// warm-known tier).
pub(super) fn known_or_shipped(key: &str) -> Option<u32> {
    known(key).or_else(|| super::shipped::list().ms.get(key).copied())
}

/// Writes the file if a time is new (the writer of `super::blobs`).
pub(super) fn save() {
    let Some(dir) = super::blobs::dir() else { return };
    let text = with(|times| std::mem::take(&mut times.changed).then(|| text(&times.ms, CAP)));
    if let Some(text) = text
        && let Err(e) = write(dir, &text)
    {
        tracing::debug!(error = %e, "pipelines: the compile times are not kept for the next start");
    }
}

/// Under another name first: a run ended meanwhile leaves the old file.
fn write(dir: &Path, text: &str) -> std::io::Result<()> {
    let new = dir.join(format!("{FILE}.new"));
    std::fs::write(&new, text)?;
    std::fs::rename(&new, dir.join(FILE))
}

/// The milliseconds to expect for a pipeline of `programs` (their stages and containers' bytes),
/// known by the first of `keys` that has a time: its own, and that of the pipeline it is a quad
/// mask variant of.
pub(super) fn expected<'a>(
    keys: impl Iterator<Item = &'a str> + Clone,
    programs: impl Iterator<Item = (&'static str, usize)>,
) -> u32 {
    let shipped = &super::shipped::list().ms;
    with(|times| keys.clone().find_map(|key| times.ms.get(key).copied()))
        .or_else(|| keys.clone().find_map(|key| shipped.get(key).copied()))
        .unwrap_or_else(|| estimate(programs))
}

/// By the size of the title's programs, fitted to an AMD driver's times: a compute program
/// of 20 KB takes 0.75 s and one of 100 KB 10 s, a pixel program 0.34 s and 11 s. What it cannot
/// see is a small program whose loops the compiler unrolls (the two worst are told apart in the
/// translation, `larp_shader`'s `KEPT_LOOPS`). A mesh program is taken as a compute one (it is
/// one, where it runs as records).
fn estimate(programs: impl Iterator<Item = (&'static str, usize)>) -> u32 {
    let ms = |(stage, bytes): (&str, usize)| {
        let size = bytes as f64 / 20_000.0;
        match stage {
            "compute" | "mesh" => 750.0 * size.powf(1.64),
            "pixel" => 340.0 * size.powf(2.18),
            _ => 0.0,
        }
    };
    programs.map(ms).sum::<f64>().min(60_000.0) as u32
}

/// What the workers did while the title was held (`super::make::progress`).
pub(super) struct Hold {
    /// The pipelines it was held for that took longest: the driver's us, when they were begun
    /// (ms of the hold), and their programs.
    longest: Vec<(u64, u64, String)>,
    /// The last begun: when, and the driver's us.
    last: (u64, u64),
}

const LONGEST: usize = 10;

static HOLD: Mutex<Hold> = Mutex::new(Hold::new());
/// Of the rest, made meanwhile, and the workers' time for them in us.
static REST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Hold {
    const fn new() -> Hold {
        Hold { longest: Vec::new(), last: (0, 0) }
    }

    fn add(&mut self, us: u64, began_ms: u64, named: impl FnOnce() -> String) {
        if began_ms >= self.last.0 {
            self.last = (began_ms, us);
        }
        let at = self.longest.partition_point(|l| l.0 >= us);
        if at < LONGEST {
            self.longest.insert(at, (us, began_ms, named()));
            self.longest.truncate(LONGEST);
        }
    }

    fn text(&self) -> String {
        let s = |us: u64| us as f64 / 1e6;
        let lines = self.longest.iter().map(|(us, began, named)| {
            format!("{:.1} s from {:.1} s {named}", s(*us), *began as f64 / 1e3)
        });
        lines.collect::<Vec<_>>().join("; ")
    }
}

/// A pipeline the title is held for is made: the driver's `us`, begun `began_ms` into the hold.
pub(super) fn held_for(us: u64, began_ms: u64, named: impl FnOnce() -> String) {
    HOLD.lock().unwrap_or_else(|e| e.into_inner()).add(us, began_ms, named);
}

/// One of the rest is made while the title is held, in `us` of a worker.
pub(super) fn rest(us: u64) {
    REST[0].fetch_add(1, Relaxed);
    REST[1].fetch_add(us, Relaxed);
}

/// The line at the hold's end.
pub(super) fn say(held_ms: u64, workers: u64) {
    let hold = std::mem::replace(&mut *HOLD.lock().unwrap_or_else(|e| e.into_inner()), Hold::new());
    tracing::info!(
        held_ms,
        last_begun_ms = hold.last.0,
        last_took_ms = hold.last.1 / 1000,
        longest = %hold.text(),
        workers,
        rest_made_meanwhile = REST[0].load(Relaxed),
        rest_worker_s = %format!("{:.1}", REST[1].load(Relaxed) as f64 / 1e6),
        "pipelines: the hold, its longest compiles, and what of the rest was made meanwhile"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: char) -> String {
        c.to_string().repeat(32)
    }

    #[test]
    fn times_read_back_the_longest_kept() {
        let times = HashMap::from([(key('a'), 300), (key('b'), 120_000), (key('c'), 700)]);
        assert_eq!(parse(text(&times, CAP).as_bytes()), times);
        assert_eq!(text(&times, 2), format!("{} 120000\n{} 700\n", key('b'), key('c')));
    }

    /// A line of another form is left out, whatever the rest of the file is.
    #[test]
    fn a_damaged_file_gives_what_is_whole_in_it() {
        assert!(parse(b"").is_empty());
        assert!(parse(&[0xff, 0, 0x80, b'\n', 7]).is_empty());
        let (a, b) = (key('a'), key('b'));
        let text = format!("{a} 900\r\n{b} -4\n{b} 99999999999\n{b} 0\n{b}\n{b} 3600001\nzz 5\n{} 5\n{b} 12", key('Z'));
        assert_eq!(parse(text.as_bytes()), HashMap::from([(a.clone(), 900), (b, 12)]));
        // Cut short within a key.
        assert_eq!(parse(&format!("{a} 900\n{a}")[..50].as_bytes()), HashMap::from([(a, 900)]));
    }

    #[test]
    fn the_file_is_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("larp-took-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), [0u8; 64]).unwrap();
        write(&dir, &format!("{} 5000\n", key('a'))).unwrap();
        assert_eq!(parse(&std::fs::read(dir.join(FILE)).unwrap()), HashMap::from([(key('a'), 5000)]));
        assert!(!dir.join(format!("{FILE}.new")).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn larger_programs_are_expected_to_take_longer() {
        let one = |stage, bytes| estimate([(stage, bytes)].into_iter());
        assert_eq!(one("compute", 20_000), 750);
        assert!(one("compute", 100_000) > 10_000 && one("compute", 5_000) < 100);
        assert!(one("pixel", 20_000) < one("compute", 20_000));
        assert_eq!(one("vertex", 50_000), 0);
        assert_eq!(one("compute", usize::MAX), 60_000);
        assert_eq!(estimate([("mesh", 20_000), ("pixel", 20_000)].into_iter()), 1090);
    }

    #[test]
    fn the_hold_keeps_its_ten_longest_and_the_last_begun() {
        let mut hold = Hold::new();
        for i in 0..30u64 {
            hold.add((i * 7 % 30) * 1_000_000, i * 100, || format!("p{i}"));
        }
        assert_eq!(hold.longest.len(), LONGEST);
        assert!(hold.longest.windows(2).all(|w| w[0].0 >= w[1].0));
        assert_eq!((hold.longest[0].0, hold.longest[9].0), (29_000_000, 20_000_000));
        assert_eq!(hold.last, (2900, 23_000_000));
        assert!(hold.text().starts_with("29.0 s from 1.7 s p17; 28.0 s from "));
    }
}
