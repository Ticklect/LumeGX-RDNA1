//! Which frames came late, and what the layer was at in them (`LARP_STUTTER`).
//!
//! The frame-rate line's averages hide a late frame, and its "over 50 ms" count takes every frame
//! of a slow scene. Here a frame is late against those around it: longer than one and a half times
//! the median of the [`SIDE`] before it and the [`SIDE`] after it, and by [`AT_LEAST_US`] or more
//! ([`late`]). Held against the frames before it alone, every frame of a scene heavier than the one
//! before was late until the median had followed: the first frames after a load, against the loading
//! screen's 16.7 ms, and those after a cut. A frame is therefore judged, and its row written,
//! [`SIDE`] frames after it.
//!
//! Beside each frame stands what the layer's counters gained between its present and the one before
//! ([`Work`]). They are times summed over threads that run beside each other, so they can pass the
//! frame's own and do not add up to it: a work that is high in the late frames and low in the rest
//! is a suspect, not a proof. A late frame with none of them raised was held by the title itself,
//! by the driver inside a call, or by the system.
//!
//! `1`: a line in the log every [`REPORT_FRAMES`] frames. A path: that line, and a row a frame in
//! that file (tab separated).

use std::collections::VecDeque;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// What is counted, in the order of [`NAMES`].
#[derive(Clone, Copy)]
pub(crate) enum Work {
    /// A draw or dispatch waited for its pipeline.
    Pipelines,
    /// A submission waited for a written-down list another thread records (`crate::thin`).
    Lists,
    /// The layer waited for the card.
    Card,
    /// Submissions prepared.
    Submissions,
    /// Title memory copied for the card.
    Copies,
    /// Streamed textures' levels sent.
    Textures,
    /// The title's wait for a frame event (its pacing).
    Pacing,
    /// Of [`Work::Textures`], host textures made at the send.
    Making,
    /// Of [`Work::Textures`], the levels' copies written down, with [`Work::Making`] in it.
    Recording,
    /// Of [`Work::Textures`], the textures made their handles' and the slots showing them made again.
    Showing,
    /// Of [`Work::Making`], textures of handles that had an older one to show meanwhile: what could
    /// have waited for a later submission.
    Behind,
    /// Of the submissions and not in [`Work::Textures`]: the texture events' own drain, the slots
    /// whose hold ended, and those of released textures.
    Events,
    /// Streamed levels detiled into upload memory, on the threads that read them.
    Detiling,
    /// The title's render phases, on the threads that record them (`crate::phases`).
    Phases,
    /// Of [`Work::Phases`], the time the thread did not run: it waited for a processor, or for
    /// something inside the phase. Only phases that lost [`HELD_AT_LEAST_US`] or more; the times
    /// say how many did.
    Held,
    /// Of [`Work::Events`], the texture events' uploads: read where no thread had, and copied.
    Drain,
    /// Of [`Work::Events`], the slots the events queued made; the times are slots, as for the next two.
    Slots,
    /// Of [`Work::Events`], the slots made whose hold ended.
    Unheld,
    /// Of [`Work::Events`], released textures' slots made null and the textures let go.
    Released,
}

/// What a phase must have lost to count under [`Work::Held`]: below it are the short waits of
/// every frame.
pub(crate) const HELD_AT_LEAST_US: u64 = 2_000;

const WORKS: usize = 19;
const NAMES: [&str; WORKS] = [
    "pipelines", "lists", "card", "submissions", "copies", "textures", "pacing", "making", "recording", "showing", "behind",
    "events", "detiling", "phases", "held", "drain", "slots", "unheld", "released",
];

/// Microseconds, then times, by [`Work`], since the run began.
static US: [AtomicU64; WORKS] = [const { AtomicU64::new(0) }; WORKS];
static TIMES: [AtomicU64; WORKS] = [const { AtomicU64::new(0) }; WORKS];

/// The frames a frame is held against, on each side of it.
const SIDE: usize = 15;
/// What a late frame is longer than the median by, at least.
const AT_LEAST_US: u32 = 8_000;
const REPORT_FRAMES: usize = 600;
/// A longer time between presents is a load or a menu, no stutter.
const BREAK_US: u32 = 5_000_000;

fn asked() -> Option<&'static str> {
    static ASKED: OnceLock<Option<String>> = OnceLock::new();
    ASKED
        .get_or_init(|| std::env::var("LARP_STUTTER").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty() && v != "0"))
        .as_deref()
}

/// Whether anything is counted.
pub(crate) fn on() -> bool {
    asked().is_some()
}

/// Counts `us` microseconds of `work`.
pub(crate) fn add(work: Work, us: u64) {
    if asked().is_some() {
        add_times(work, us, 1);
    }
}

fn add_times(work: Work, us: u64, times: u64) {
    US[work as usize].fetch_add(us, Relaxed);
    TIMES[work as usize].fetch_add(times, Relaxed);
}

/// Counts the time from here to the drop.
pub(crate) struct Timed(Work, Option<Instant>, u64);

pub(crate) fn time(work: Work) -> Timed {
    Timed(work, asked().map(|_| Instant::now()), 1)
}

impl Timed {
    /// It is `times` of the work, not one.
    pub(crate) fn times(&mut self, times: usize) {
        self.2 = times as u64;
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some(began) = self.1 {
            add_times(self.0, began.elapsed().as_micros() as u64, self.2);
        }
    }
}

/// Whether a frame of `us` is late against the median of those before it.
fn late(us: u32, median: u32) -> bool {
    us > median + median / 2 && us - median >= AT_LEAST_US
}

/// A frame waiting for those after it.
struct Frame {
    /// When it was presented, since the run began.
    at: f64,
    us: u32,
    draws: u64,
    work: [u64; WORKS],
    counts: [u64; WORKS],
}

/// The median of the times around `frames[at]`, itself left out: up to [`SIDE`] on each side.
fn around(frames: &VecDeque<Frame>, at: usize) -> Option<u32> {
    let mut times: Vec<u32> = (at.saturating_sub(SIDE)..(at + SIDE + 1).min(frames.len())).filter(|&i| i != at).map(|i| frames[i].us).collect();
    let middle = times.len() / 2;
    (!times.is_empty()).then(|| *times.select_nth_unstable(middle).1)
}

/// The frames of one window of presents, kept by the thread that presents.
pub(crate) struct Frames {
    /// The last frames, oldest first: those judged that a later one is held against ([`SIDE`] at
    /// most), then those not judged yet.
    kept: VecDeque<Frame>,
    judged: usize,
    last: [u64; WORKS],
    last_times: [u64; WORKS],
    drawn: u64,
    /// Since the last line: frames, late ones, the time late ones took past the median, the longest,
    /// and the works' microseconds in the late frames and in the others.
    frames: usize,
    lates: usize,
    over_us: u64,
    longest: u32,
    in_late: [u64; WORKS],
    in_rest: [u64; WORKS],
    began: Instant,
    rows: String,
    file: Option<std::fs::File>,
}

impl Frames {
    pub(crate) fn new() -> Frames {
        let file = asked().filter(|v| *v != "1").and_then(|path| match std::fs::File::create(path) {
            Ok(file) => Some(file),
            Err(e) => {
                tracing::warn!(path, error = %e, "stutter: the file was not made, only the log's line is written");
                None
            }
        });
        let mut rows = String::new();
        if file.is_some() {
            rows.push_str("s\tms\tmedian_ms\tlate\tdraws");
            for name in NAMES {
                rows.push_str(&format!("\t{name}_ms\t{name}_n"));
            }
            rows.push('\n');
        }
        Frames {
            kept: VecDeque::with_capacity(2 * SIDE + 1),
            judged: 0,
            last: [0; WORKS],
            last_times: [0; WORKS],
            drawn: 0,
            frames: 0,
            lates: 0,
            over_us: 0,
            longest: 0,
            in_late: [0; WORKS],
            in_rest: [0; WORKS],
            began: Instant::now(),
            rows,
            file,
        }
    }

    /// A frame was presented `us` after the one before.
    pub(crate) fn frame(&mut self, us: u32) {
        if asked().is_none() {
            return;
        }
        let now: [u64; WORKS] = std::array::from_fn(|i| US[i].load(Relaxed));
        let times: [u64; WORKS] = std::array::from_fn(|i| TIMES[i].load(Relaxed));
        let work: [u64; WORKS] = std::array::from_fn(|i| now[i] - self.last[i]);
        let counts: [u64; WORKS] = std::array::from_fn(|i| times[i] - self.last_times[i]);
        (self.last, self.last_times) = (now, times);
        let drawn = crate::draw::drawn();
        let draws = drawn.saturating_sub(self.drawn);
        self.drawn = drawn;
        if us >= BREAK_US {
            // What is after a load says nothing of the frames before it.
            self.judge(0);
            self.kept.clear();
            self.judged = 0;
            return;
        }
        self.kept.push_back(Frame { at: self.began.elapsed().as_secs_f64(), us, draws, work, counts });
        self.judge(SIDE);
    }

    /// Judges the frames that have `after` or more behind them.
    fn judge(&mut self, after: usize) {
        while self.judged + after < self.kept.len() {
            let median = around(&self.kept, self.judged);
            self.judge_one(self.judged, median);
            self.judged += 1;
            if self.judged > SIDE {
                self.kept.pop_front();
                self.judged -= 1;
            }
            if self.frames >= REPORT_FRAMES {
                self.report(median.unwrap_or(0));
            }
        }
    }

    fn judge_one(&mut self, at: usize, median: Option<u32>) {
        let Some(f) = self.kept.get(at) else { return };
        let is_late = median.is_some_and(|m| late(f.us, m));
        if let Some(median) = median {
            self.frames += 1;
            self.longest = self.longest.max(f.us);
            let into = if is_late {
                self.lates += 1;
                self.over_us += u64::from(f.us - median);
                &mut self.in_late
            } else {
                &mut self.in_rest
            };
            for (sum, w) in into.iter_mut().zip(f.work) {
                *sum += w;
            }
        }
        if self.file.is_some() {
            use std::fmt::Write as _;
            let ms = |us: u64| us as f64 / 1e3;
            let _ = write!(
                self.rows,
                "{:.3}\t{:.2}\t{:.2}\t{}\t{}",
                f.at,
                ms(f.us.into()),
                ms(median.unwrap_or(0).into()),
                u8::from(is_late),
                f.draws
            );
            for (w, n) in f.work.iter().zip(f.counts) {
                let _ = write!(self.rows, "\t{:.2}\t{n}", ms(*w));
            }
            self.rows.push('\n');
            // The run's end drops nothing: what is not written by then is lost.
            if self.rows.len() >= 16 << 10 {
                self.flush();
            }
        }
    }

    fn report(&mut self, median: u32) {
        let rest = (self.frames - self.lates).max(1) as f64;
        let lates = self.lates.max(1) as f64;
        let mut works: Vec<(f64, String)> = (0..WORKS)
            .map(|i| {
                let (a, b) = (self.in_late[i] as f64 / 1e3 / lates, self.in_rest[i] as f64 / 1e3 / rest);
                (a - b, format!("{} {a:.1} against {b:.1}", NAMES[i]))
            })
            .collect();
        works.sort_by(|x, y| y.0.total_cmp(&x.0));
        let works: Vec<String> = works.into_iter().map(|w| w.1).collect();
        tracing::info!(
            "stutter: {} of {} frames late (over 1.5 times the median of the {SIDE} on each side, {:.1} ms now, and by 8 ms or more), {:.1} ms past \
             it each, longest {:.1} ms; ms a late frame against the others: {}",
            self.lates,
            self.frames,
            f64::from(median) / 1e3,
            self.over_us as f64 / 1e3 / lates,
            f64::from(self.longest) / 1e3,
            works.join(", ")
        );
        (self.frames, self.lates, self.over_us, self.longest) = (0, 0, 0, 0);
        (self.in_late, self.in_rest) = ([0; WORKS], [0; WORKS]);
        self.flush();
    }

    fn flush(&mut self) {
        if let Some(file) = &mut self.file {
            let _ = file.write_all(self.rows.as_bytes());
        }
        self.rows.clear();
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.judge(0);
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_late_against_its_neighbours_only() {
        assert!(!late(50_000, 50_000), "a slow scene is no stutter");
        assert!(!late(20_000, 14_000), "under one and a half times");
        assert!(!late(12_000, 6_000), "twice the median, but by 6 ms");
        assert!(late(52_000, 34_000));
        assert!(late(17_000, 8_000));
    }

    fn frames(times: impl IntoIterator<Item = u32>) -> VecDeque<Frame> {
        times.into_iter().map(|us| Frame { at: 0.0, us, draws: 0, work: [0; WORKS], counts: [0; WORKS] }).collect()
    }

    fn lates(kept: &VecDeque<Frame>) -> Vec<usize> {
        (0..kept.len()).filter(|&i| around(kept, i).is_some_and(|m| late(kept[i].us, m))).collect()
    }

    /// From a loading screen to play, and over a cut to a heavier scene: no frame is late for the
    /// scene it is in.
    #[test]
    fn a_heavier_scene_is_not_late_and_a_hitch_in_it_is() {
        let scenes = |hitch: Option<usize>| {
            let mut all: Vec<u32> = [16_700; 200].into_iter().chain([42_000; 200]).chain([58_000; 60]).collect();
            if let Some(at) = hitch {
                all[at] += 40_000;
            }
            frames(all)
        };
        assert_eq!(lates(&scenes(None)), Vec::<usize>::new());
        assert_eq!(lates(&scenes(Some(205))), vec![205], "soon after the load");
        assert_eq!(lates(&scenes(Some(330))), vec![330]);
        assert_eq!(lates(&frames([42_000])), Vec::<usize>::new(), "nothing to hold it against");
    }

    /// Every frame is judged once, in order, [`SIDE`] frames later; the last ones at the end.
    #[test]
    fn frames_are_judged_once_each_as_those_after_them_come() {
        let mut f = Frames::new();
        for n in 1..=100usize {
            f.kept.push_back(Frame { at: 0.0, us: if n == 50 { 90_000 } else { 30_000 }, draws: 0, work: [1; WORKS], counts: [0; WORKS] });
            f.judge(SIDE);
            assert_eq!(f.frames, n.saturating_sub(SIDE));
            assert!(f.kept.len() <= 2 * SIDE + 1);
        }
        assert_eq!((f.lates, f.in_late[0], f.over_us), (1, 1, 60_000));
        f.judge(0);
        assert_eq!((f.frames, f.lates, f.in_rest[0]), (100, 1, 99));
    }
}
