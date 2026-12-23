//! Whether the driver still has the code of the pipelines earlier starts made, and how long it
//! takes to make it.
//!
//! On AMD cards a pipeline's blob of ours (`super::blobs`) holds no compiled code: that is in the
//! driver's own cache, which a driver update, a cleaning tool or its size limit empties. A start
//! passes over what has a blob and nothing asked for (`super::make`), so with that cache gone a
//! draw in play stood for a whole compile, up to two seconds each.
//!
//! - Before the listed pipelines are queued a handful are made on one thread, the workers held
//!   back meanwhile (`super::make::probe_driver`): ones this PC compiled before, and each is
//!   judged by what it took then (`super::took`). With the driver's cache a compile of a second
//!   comes back in milliseconds, so the two are not mixed up ([`compiled`]). What has no blob or
//!   no time of this PC's says nothing, and with no such pipeline nothing is said. Creations are
//!   not judged by a fixed limit, nor while the workers run: the first of a start can be slow with
//!   the driver's cache there.
//! - If the driver has lost them, all that was passed over is made after all, as at a first
//!   start. The first of those with a time are judged once more ([`again`]), and if they come
//!   back quickly the rest is passed over again. A start that made them all and finds as much
//!   lost at the next one has a cache too small for them, and does not do it again.
//! - The driver's version is kept beside the blobs ([`FILE`]) with what is known of it. Another
//!   version is no verdict while the handful can tell; where they cannot, it has lost them.
//!
//! (To look at a few at the start is larp-amd's idea, 5414ec2.)
//!
//! The same times say whether this driver's compiles are slow, so that a draw in play is better
//! left out than waited for (`super::make`, with `LARP_PIPELINE_WAIT_MS=auto`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

/// Under this a creation was not a compile: the driver had the code.
const COMPILE_FROM: Duration = Duration::from_millis(5);
/// A compile this long is a freeze anyone sees; one this long in play is enough to say so.
const SLOW: Duration = Duration::from_millis(100);
const SLOW_IN_PLAY: Duration = Duration::from_millis(250);
/// Compiles before a verdict on their times.
const ENOUGH: u64 = 32;
/// Pipelines tried at the start that must agree.
const AGREE: u32 = 3;
/// Of those made again with a time of this PC's, how many are judged together.
const AGAIN: u32 = 16;

/// The file beside the blobs.
const FILE: &str = "host-driver.txt";

/// What earlier starts left.
#[derive(Clone, Default, PartialEq, Debug)]
struct Kept {
    /// The adapter's ids and its driver's version.
    driver: String,
    /// The last start found pipelines lost and made them all again.
    remade: bool,
    /// Compiles of graphics pipelines with this driver, and the slow ones.
    compiles: u64,
    slow: u64,
}

impl Kept {
    fn parse(text: &str) -> Option<Kept> {
        let mut kept = Kept::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let value = value.trim();
            match key.trim() {
                "driver" => value.clone_into(&mut kept.driver),
                "remade" => kept.remade = value == "1",
                "compiles" => kept.compiles = value.parse().unwrap_or(0),
                "slow" => kept.slow = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        (!kept.driver.is_empty()).then_some(kept)
    }

    fn text(&self) -> String {
        format!(
            "driver={}\nremade={}\ncompiles={}\nslow={}\n",
            self.driver,
            u8::from(self.remade),
            self.compiles,
            self.slow
        )
    }
}

/// Whether so many slow ones among the compiles make a slow driver.
fn slow_of(compiles: u64, slow: u64) -> bool {
    compiles >= ENOUGH && slow * 10 >= compiles
}

/// Whether a creation in `took_ms` was a compile, of a pipeline (or several, their sums) whose
/// compile took `kept_ms` here before: a quarter of it, as that one may have had fewer
/// processors to itself.
fn compiled(kept_ms: u64, took_ms: u64) -> bool {
    took_ms * 4 >= kept_ms
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    /// Not known: passed over.
    Open,
    /// The driver has them, or cannot keep them: passed over.
    Fine,
    /// Everything is made again.
    Lost,
}

struct Watch {
    kept: Kept,
    verdict: Verdict,
    /// Of the pipelines tried at the start, those the driver had and those it compiled.
    tried: [u32; 2],
    /// Of those made again: how many were judged, their times here before and now (ms).
    again: (u32, u64, u64),
    /// What the file ([`FILE`]) says now, if it is of this driver.
    saved: Option<Kept>,
    /// The last start was with another driver.
    changed: bool,
}

impl Watch {
    /// At a start with `driver`, by what the file says.
    fn new(driver: String, file: Option<Kept>) -> Watch {
        match file {
            Some(kept) if kept.driver == driver => Watch::of(kept.clone(), Some(kept)),
            other => Watch { changed: other.is_some(), ..Watch::of(Kept { driver, ..Kept::default() }, None) },
        }
    }

    fn of(kept: Kept, saved: Option<Kept>) -> Watch {
        Watch { kept, verdict: Verdict::Open, tried: [0; 2], again: (0, 0, 0), saved, changed: false }
    }

    /// One tried at the start: whether that settled it.
    fn tried(&mut self, kept_ms: u32, took: Duration) -> bool {
        let anew = compiled(kept_ms.into(), took.as_millis() as u64);
        self.tried[usize::from(anew)] += 1;
        if self.verdict != Verdict::Open || self.tried[usize::from(anew)] < AGREE {
            return false;
        }
        if anew && !self.kept.remade {
            self.verdict = Verdict::Lost;
        } else {
            self.verdict = Verdict::Fine;
            self.kept.remade = anew;
        }
        true
    }

    /// None is tried any more: with another driver all are made again unless they said something.
    /// ([`Watch::again`] ends that if it kept them.)
    fn tried_all(&mut self) {
        if self.verdict == Verdict::Open && self.changed {
            self.verdict = Verdict::Lost;
        }
    }

    /// One made again: whether the first of them say that the driver has them after all.
    fn again(&mut self, kept_ms: u32, took: Duration) -> bool {
        let (of, kept, now) = &mut self.again;
        if self.verdict != Verdict::Lost || *of >= AGAIN {
            return false;
        }
        *of += 1;
        *kept += u64::from(kept_ms);
        *now += took.as_millis() as u64;
        if *of < AGAIN || compiled(*kept, *now) {
            return false;
        }
        self.verdict = Verdict::Fine;
        true
    }
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
/// [`Verdict::Lost`], for the workers.
static MAKE_ALL: AtomicBool = AtomicBool::new(false);
/// Compiles of graphics pipelines in this run, and the slow ones.
static COMPILES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Compiles are slow here ([`slow`]).
static SLOW_HOST: AtomicBool = AtomicBool::new(false);

fn file() -> Option<PathBuf> {
    super::blobs::entries().map(|dir| dir.join(FILE))
}

/// The start begins to queue its pipelines.
pub(super) fn begin() {
    let Some(host) = crate::host::host() else { return };
    let (vendor, device) = host.caps.ids.unwrap_or_default();
    let version = host.caps.driver.map(crate::amdgen::driver_version).unwrap_or_else(|| "unknown".to_owned());
    let driver = format!("{vendor:04x}:{device:04x} {version}");
    let kept = file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| Kept::parse(&t));
    let before = kept.as_ref().map(|k| k.driver.clone());
    let watch = Watch::new(driver, kept);
    let slow = slow_of(watch.kept.compiles, watch.kept.slow);
    SLOW_HOST.fetch_or(slow, Relaxed);
    tracing::info!(
        driver = %watch.kept.driver,
        before = %before.unwrap_or_default(),
        known = watch.saved.is_some(),
        compiles = watch.kept.compiles,
        slow_compiles = watch.kept.slow,
        "pipelines: the graphics driver, the one of the last start, and its compiles so far"
    );
    *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(watch);
}

/// Whether a pipeline made only for its blob is passed over if it has one.
pub(super) fn passes_over() -> bool {
    !MAKE_ALL.load(Relaxed)
}

fn with<T>(f: impl FnOnce(&mut Watch) -> T) -> Option<T> {
    WATCH.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(f)
}

/// At the start, on one thread: a pipeline whose compile took `kept_ms` here before was created
/// from its blob in `took`. Whether that settled it.
pub(super) fn tried(kept_ms: u32, took: Duration) -> bool {
    with(|watch| {
        let settled = watch.tried(kept_ms, took);
        MAKE_ALL.store(watch.verdict == Verdict::Lost, Relaxed);
        settled
    })
    .unwrap_or(true)
}

/// How many were compiled anew so far, of those tried at the start.
pub(super) fn tried_anew() -> u32 {
    with(|watch| watch.tried[1]).unwrap_or(0)
}

/// None is tried any more, after `took` in all: what they said.
pub(super) fn tried_all(took: Duration) {
    let said = with(|w| {
        w.tried_all();
        MAKE_ALL.store(w.verdict == Verdict::Lost, Relaxed);
        (w.verdict, w.tried, w.kept.remade)
    });
    let Some((verdict, [had, compiled_anew], remade)) = said else { return };
    let ms = took.as_millis() as u64;
    match verdict {
        Verdict::Open => tracing::info!(
            had,
            compiled_anew,
            ms,
            "pipelines: whether the graphics driver still has its compiled shaders is not known, too few pipelines \
             with a compile time of this PC's"
        ),
        Verdict::Fine if remade => tracing::warn!(
            had,
            compiled_anew,
            ms,
            "pipelines: the graphics driver has lost compiled shaders again after a start that made them all; its \
             cache seems too small for them, they are made as they are drawn"
        ),
        Verdict::Fine => {
            tracing::info!(had, compiled_anew, ms, "pipelines: the graphics driver still has its compiled shaders");
        }
        Verdict::Lost => tracing::warn!(
            had,
            compiled_anew,
            ms,
            "pipelines: the graphics driver has lost its compiled shaders (another version, or its cache was cleared \
             or is full), all pipelines are made again"
        ),
    }
}

/// A pipeline whose compile took `kept_ms` here before was made from its blob in `took`, by a
/// worker.
pub(super) fn again(kept_ms: u32, took: Duration) {
    if !MAKE_ALL.load(Relaxed) {
        return;
    }
    let stopped = with(|watch| {
        let stop = watch.again(kept_ms, took);
        if stop {
            MAKE_ALL.store(false, Relaxed);
        }
        stop.then_some(watch.again)
    });
    if let Some((of, before_ms, now_ms)) = stopped.flatten() {
        tracing::warn!(
            of,
            before_ms,
            now_ms,
            "pipelines: the graphics driver has its compiled shaders after all, those with a blob are passed over again"
        );
    }
}

/// How the host made a pipeline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum How {
    /// From its blob.
    Blob,
    /// Without: the blob was refused or damaged.
    Refused,
    /// Without: there was none.
    New,
}

thread_local! {
    /// How the host made the pipelines of this thread since [`here`] was last asked.
    static HERE: std::cell::Cell<Option<How>> = const { std::cell::Cell::new(None) };
}

/// How the host made this thread's pipelines since this was last asked: without a blob if one
/// of them was.
pub(super) fn here() -> Option<How> {
    HERE.take()
}

/// [`here`], left as it is.
pub(super) fn here_so_far() -> Option<How> {
    HERE.get()
}

/// The host made a pipeline, in `took`.
pub(super) fn made(compute: bool, how: How, took: Duration) {
    HERE.set(Some(match HERE.get() {
        None | Some(How::Blob) => how,
        Some(before) => before,
    }));
    // (one from a blob is a compile while the driver has lost them; else a slow one waited for
    // others)
    let compile = took >= COMPILE_FROM && (how != How::Blob || MAKE_ALL.load(Relaxed));
    if compute {
        return;
    }
    if compile {
        COMPILES[0].fetch_add(1, Relaxed);
        COMPILES[1].fetch_add(u64::from(took >= SLOW), Relaxed);
    }
    if took >= SLOW_IN_PLAY && super::make::in_play() && !SLOW_HOST.swap(true, Relaxed) && super::make::leaves_out_where_slow() {
        tracing::info!(
            ms = took.as_millis() as u64,
            "pipelines: this driver takes long to compile one in play, from now on a draw that can be is left out \
             meanwhile (LARP_PIPELINE_WAIT_MS)"
        );
    }
}

/// Whether this driver's compiles are slow: at least one in ten took [`SLOW`], or one in play did.
pub(super) fn slow() -> bool {
    SLOW_HOST.load(Relaxed)
}

/// Whether what was passed over is to be made after all.
pub(super) fn makes_all() -> bool {
    MAKE_ALL.load(Relaxed)
}

/// Nothing is queued and nothing passed over is to be made: the file is written if it would
/// say another thing.
pub(super) fn all_made() {
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(watch) = watch.as_mut() else { return };
    let [compiles, slow] = [&COMPILES[0], &COMPILES[1]].map(|n| n.load(Relaxed));
    COMPILES[0].fetch_sub(compiles, Relaxed);
    COMPILES[1].fetch_sub(slow, Relaxed);
    watch.kept.compiles += compiles;
    watch.kept.slow += slow;
    if MAKE_ALL.swap(false, Relaxed) {
        watch.kept.remade = true;
        watch.verdict = Verdict::Fine;
    }
    SLOW_HOST.fetch_or(slow_of(watch.kept.compiles, watch.kept.slow), Relaxed);
    if watch.saved.as_ref() == Some(&watch.kept) {
        return;
    }
    let Some(file) = file() else { return };
    let written = file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&file, watch.kept.text()));
    if let Err(e) = written {
        tracing::debug!(error = %e, "pipelines: the graphics driver's version is not kept for the next start");
    }
    // (not tried again until it changes)
    watch.saved = Some(watch.kept.clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(driver: &str, remade: bool) -> Kept {
        Kept { driver: driver.into(), remade, compiles: 40, slow: 3 }
    }

    #[test]
    fn the_file_reads_back_and_a_broken_one_is_none() {
        let k = kept("1002:7551 32.0.1.2", true);
        assert_eq!(Kept::parse(&k.text()), Some(k));
        assert_eq!(Kept::parse(""), None);
        assert_eq!(Kept::parse("remade=1\ncompiles=x"), None);
        assert_eq!(Kept::parse("\u{0}\u{0}driver"), None);
        assert_eq!(Kept::parse("driver=a\ncompiles=x\n").map(|k| k.compiles), Some(0));
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn another_driver_is_no_verdict() {
        let same = Watch::new("a".into(), Some(kept("a", false)));
        assert_eq!((same.verdict, same.kept.compiles), (Verdict::Open, 40));
        let mut other = Watch::new("b".into(), Some(kept("a", true)));
        assert_eq!((other.verdict, other.kept.compiles, other.kept.remade), (Verdict::Open, 0, false));
        // It kept the compiled shaders, or it did not.
        assert!([5, 4, 6].map(|took| other.tried(1000, ms(took)))[2]);
        assert_eq!(other.verdict, Verdict::Fine);
        other.tried_all();
        assert_eq!(other.verdict, Verdict::Fine);
        // Nothing to tell it by: all made again, but for a first start and for the same driver.
        let end = |driver: &str, file| {
            let mut watch = Watch::new(driver.into(), file);
            watch.tried(1000, ms(900));
            watch.tried_all();
            watch.verdict
        };
        let of = [end("b", Some(kept("a", true))), end("a", Some(kept("a", false))), end("b", None)];
        assert_eq!(of, [Verdict::Lost, Verdict::Open, Verdict::Open]);
    }

    /// A start with the driver's cache there, its first creations slow: 47 of 140 over 50 ms, with
    /// nine workers at them for 0.75 s, so at most 144 ms each.
    #[test]
    fn a_warm_start_is_not_taken_for_a_loss() {
        let mut watch = Watch::new("a".into(), None);
        // One waits for the driver to open its cache; even as slow as the workers' it is none.
        let took = [400, 3, 53, 5].map(|took| watch.tried(1000, ms(took)));
        assert_eq!((took, watch.verdict, watch.tried), ([false, false, false, true], Verdict::Fine, [3, 1]));
        assert!(!watch.kept.remade && !watch.again(1000, ms(1)));
        // All of them like those 47.
        let mut watch = Watch::new("a".into(), None);
        assert!([9 * 750 / 47; 3].map(|took| watch.tried(1000, ms(took)))[2]);
        assert_eq!(watch.verdict, Verdict::Fine);
        // Were it taken for one all the same, the first made again end it.
        let mut watch = Watch::new("a".into(), None);
        watch.verdict = Verdict::Lost;
        let ended: Vec<bool> = (0..AGAIN).map(|i| watch.again(300 + i * 100, ms(if i % 3 == 0 { 120 } else { 2 }))).collect();
        assert_eq!(ended.iter().position(|&e| e), Some(AGAIN as usize - 1));
        assert_eq!((watch.verdict, watch.kept.remade), (Verdict::Fine, false));
    }

    /// With the driver's cache emptied no larger part of the creations need be slow than in the warm
    /// start above: only one with a known compile time tells them apart. It takes about that again,
    /// more or less by how many are made beside it.
    #[test]
    fn a_loss_is_known_by_the_first_three_and_stays_one() {
        let mut watch = Watch::new("a".into(), Some(kept("a", false)));
        let took = [(1000, 700), (1040, 420), (930, 1500)].map(|(kept, took)| watch.tried(kept, ms(took)));
        assert_eq!((took, watch.verdict), ([false, false, true], Verdict::Lost));
        // (some share a program with one made just before, and are quick)
        assert!(!(0..100u32).any(|i| watch.again(500, ms(if i % 2 == 0 { 5 } else { 450 }))));
        assert_eq!(watch.verdict, Verdict::Lost);
        // Lost again after a start that made them all: not made again every time.
        let mut watch = Watch::new("a".into(), Some(kept("a", true)));
        assert!([900, 900, 900].map(|took| watch.tried(1000, ms(took)))[2]);
        assert_eq!((watch.verdict, watch.kept.remade), (Verdict::Fine, true));
        // And found whole at a later one: the next loss counts.
        let mut watch = Watch::new("a".into(), Some(kept("a", true)));
        assert!([9, 9, 9].map(|took| watch.tried(1000, ms(took)))[2]);
        assert_eq!((watch.verdict, watch.kept.remade), (Verdict::Fine, false));
    }

    #[test]
    fn too_few_tried_say_nothing() {
        let mut watch = Watch::new("a".into(), Some(kept("a", true)));
        assert!(![900, 3, 900, 3].iter().any(|&took| watch.tried(1000, ms(took))));
        assert_eq!((watch.verdict, watch.kept.remade), (Verdict::Open, true));
    }

    #[test]
    fn slow_drivers_are_told_by_their_compiles() {
        assert!(!slow_of(31, 31));
        assert!(slow_of(32, 4));
        assert!(!slow_of(1000, 99));
    }
}
