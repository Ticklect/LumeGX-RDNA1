//! The pure timing logic of frame generation's pacer: which picture is
//! shown when, which overdue picture is let go instead of bunched, and
//! the interval buckets the pacing log reports.
//!
//! This lives in `larp-core`, not beside the D3D12 code that shows the
//! pictures (`larp-gpu`'s `dlssfg`), so it can be unit-tested on any
//! host: `larp-gpu` only builds for Windows, and these decisions are
//! exactly the ones a test can pin down. Nothing here touches a device,
//! a swap chain or a thread; the caller supplies the instants.
//!
//! The policy, in one place: each title frame's schedule re-anchors at
//! its first picture's present return, the rest follow a step apart
//! ([`waiting_after`], [`waiting_from`]), a generated picture more than
//! half a step overdue is dropped rather than shown in a bunch
//! ([`generated_missed`]), and the title's own picture is kept even if that
//! bunches presents, unless the user explicitly opts into dropping for spacing
//! ([`show_title_in_catch_up`], [`first_picture`]). The pictures themselves
//! are never altered; only their times are.

use std::time::{Duration, Instant};

/// The most frames generated to one of the title's (a 4x rate).
pub const MOST_GENERATED: u32 = 3;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime.
    Fsr,
    /// The layer's own, from the title's motion vectors (MVFG).
    Mvfg,
}

/// How many generators there are: the length of every per-generator
/// array. Sized from [`Generator::ALL`] so adding a generator cannot
/// leave an array short — the failure log's once-only flags were once
/// `[AtomicBool; 2]` indexed by MVFG's index 2, a panic on the first
/// MVFG generation failure instead of a log line.
pub const GENERATOR_COUNT: usize = Generator::ALL.len();

impl Generator {
    pub const ALL: [Generator; 3] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
        }
    }
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shown {
    Generated(usize),
    Kept,
}

/// A picture waiting for its deadline, and the step of the schedule that
/// put it there (the miss policy is in units of that step, which the
/// next title frame may already have changed).
#[derive(Clone, Copy, Debug)]
pub struct Waiting {
    pub at: Instant,
    pub shown: Shown,
    pub step: Duration,
}

/// The step between pictures of one title frame: its interval spread
/// over the generated pictures and the title's own.
pub fn step_for(interval: Duration, each: u32) -> Duration {
    interval / (each + 1)
}

/// The interval estimate after a title frame `observed` after the one
/// before: half the last step and half the one before, the observed
/// step clamped to 4–100 ms so one long frame (a menu, a load) does
/// not double the next frame's steps and one short one does not halve
/// them.
pub fn smoothed_interval(previous: Duration, observed: Duration) -> Duration {
    let step = observed.clamp(Duration::from_millis(4), Duration::from_millis(100));
    (previous + step) / 2
}

/// A generated picture this far past its deadline is let go instead of
/// shown: showing it would leave less than half a step before the next
/// picture's deadline, which is the bunching the schedule exists to
/// avoid. Half a step late exactly is still shown.
pub fn generated_missed(at: Instant, now: Instant, step: Duration) -> bool {
    now > at + step / 2
}

/// Whether the title's own picture, still waiting when the next title
/// frame arrives, is shown in catch-up: only where it is due (within
/// half a step) and can be spaced at least half a step from the picture
/// shown before it. Where it is shown, the next frame's first picture
/// waits a full step after it ([`first_picture`]), so catch-up never
/// adds a bunched member; where it is not, it is let go and counted
/// and the next frame's pictures go at once. An early title frame
/// therefore drops a not-yet-due kept picture rather than pushing the
/// whole schedule a step behind the title.
pub fn kept_worth_showing(
    at: Instant,
    now: Instant,
    last_shown: Option<Instant>,
    step: Duration,
) -> bool {
    now + step / 2 >= at && last_shown.is_none_or(|last| now >= last + step / 2)
}

/// Leave the timing-based rejection of a genuine title frame opt-in. A matched
/// title frame is not interchangeable with an interpolated picture.
pub fn show_title_in_catch_up(drop_opt_in: bool, at: Instant, now: Instant,
    last: Option<Instant>, step: Duration) -> bool {
    !drop_opt_in || kept_worth_showing(at, now, last, step)
}

/// Where a kept picture shown on its own (a generation that failed) is
/// queued instead of shown at once: a step after the last picture
/// shown, where showing it now would bunch against that picture (it is
/// less than half a step old). `None` where it goes at once.
pub fn kept_spaced_at(
    now: Instant,
    last_shown: Option<Instant>,
    step: Duration,
) -> Option<Instant> {
    match last_shown {
        Some(last) if now < last + step / 2 => Some(last + step),
        _ => None,
    }
}

/// When a title frame's first generated picture goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FirstPicture {
    /// At once; the schedule anchors at its present return.
    Now,
    /// At this deadline, with the rest a step apart after it: the kept
    /// picture was just shown in catch-up, or the last picture shown is
    /// less than half a step old, so showing at once would bunch.
    At(Instant),
}

pub fn first_picture(
    now: Instant,
    last_shown: Option<Instant>,
    kept_shown_at: Option<Instant>,
    step: Duration,
) -> FirstPicture {
    if let Some(kept) = kept_shown_at {
        return FirstPicture::At(kept + step);
    }
    match last_shown {
        Some(last) if now < last + step / 2 => FirstPicture::At(last + step),
        _ => FirstPicture::Now,
    }
}

/// The pictures after a first one shown at `anchor` (its present
/// return): generated `1..each` and the title's own, a step apart. At
/// most [`MOST_GENERATED`] wait, so the queue is one title frame deep.
pub fn waiting_after(anchor: Instant, step: Duration, each: u32) -> Vec<Waiting> {
    let mut waiting: Vec<Waiting> = (1..each)
        .map(|k| Waiting {
            at: anchor + step * k,
            shown: Shown::Generated(k as usize),
            step,
        })
        .collect();
    waiting.push(Waiting {
        at: anchor + step * each,
        shown: Shown::Kept,
        step,
    });
    waiting
}

/// All of a title frame's pictures waiting, the first at `first` and
/// the rest a step apart after it ([`FirstPicture::At`]).
pub fn waiting_from(first: Instant, step: Duration, each: u32) -> Vec<Waiting> {
    let mut waiting: Vec<Waiting> = (0..each)
        .map(|k| Waiting {
            at: first + step * k,
            shown: Shown::Generated(k as usize),
            step,
        })
        .collect();
    waiting.push(Waiting {
        at: first + step * each,
        shown: Shown::Kept,
        step,
    });
    waiting
}

/// The interval between two shown pictures, in microseconds, for the
/// pacing log; `None` for a pause (a menu, a loading screen: 250 ms
/// or more), which is not a step between pictures.
pub fn interval_us(last: Instant, now: Instant) -> Option<u32> {
    let us = now
        .duration_since(last)
        .as_micros()
        .min(u128::from(u32::MAX)) as u32;
    (us < 250_000).then_some(us)
}

/// How many of `times` (microseconds) are under `ms` milliseconds:
/// the pacing log's bunched share is `count_under(times, 8)`, strict,
/// so exactly 8 ms is not under 8 ms.
pub fn count_under(times: &[u32], ms: u32) -> usize {
    times.iter().filter(|&&t| t < ms * 1000).count()
}

/// How many of `times` (microseconds) are over `ms` milliseconds:
/// the pacing log's gap share is `count_over(times, 25)`, strict, so
/// exactly 25 ms is not over 25 ms.
pub fn count_over(times: &[u32], ms: u32) -> usize {
    times.iter().filter(|&&t| t > ms * 1000).count()
}

/// `count` as a percentage of `total`, for the pacing log's shares.
pub fn share_percent(count: usize, total: usize) -> f64 {
    100.0 * count as f64 / total as f64
}

/// The interval at `share` (0.0 shortest, 0.5 median, 0.95, 1.0
/// longest) of `times` (microseconds, sorted, not empty), in
/// milliseconds: nearest-rank, the one definition in
/// [`crate::frametime`] (rank `ceil(share * len)`, 1-based), so the
/// shown-pacing line cannot mean something different by "median" or
/// "95th percentile" from the title-present and overlay figures.
/// `share` 0.0 is the shortest interval itself, not a percentile.
pub fn percentile_ms(times: &[u32], share: f64) -> f64 {
    if share <= 0.0 {
        return f64::from(times[0]) / 1e3;
    }
    let permille = (share * 1000.0).round().clamp(1.0, 1000.0) as u32;
    f64::from(crate::frametime::percentile_sorted(times, permille).unwrap_or(0)) / 1e3
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    fn schedule(waiting: &[Waiting], anchor: Instant) -> Vec<(Duration, Shown)> {
        waiting
            .iter()
            .map(|w| (w.at.duration_since(anchor), w.shown))
            .collect()
    }

    #[test]
    fn schedule_anchors_at_first_present_return() {
        let anchor = Instant::now();
        // 3x: generated 1, then the title's own, a step apart from the
        // anchor — not from when generation started.
        assert_eq!(
            schedule(&waiting_after(anchor, ms(20), 2), anchor),
            vec![(ms(20), Shown::Generated(1)), (ms(40), Shown::Kept)]
        );
        // 2x: only the title's own waits, one step after the anchor.
        assert_eq!(
            schedule(&waiting_after(anchor, ms(20), 1), anchor),
            vec![(ms(20), Shown::Kept)]
        );
        // 4x: three generated wait, the queue is one title frame deep.
        assert_eq!(
            schedule(&waiting_after(anchor, ms(15), 3), anchor),
            vec![
                (ms(15), Shown::Generated(1)),
                (ms(30), Shown::Generated(2)),
                (ms(45), Shown::Kept),
            ]
        );
        // The waiting-from form carries generated 0 as well, first at
        // its deadline, so the whole frame is a step apart.
        assert_eq!(
            schedule(&waiting_from(anchor, ms(15), 3), anchor),
            vec![
                (ms(0), Shown::Generated(0)),
                (ms(15), Shown::Generated(1)),
                (ms(30), Shown::Generated(2)),
                (ms(45), Shown::Kept),
            ]
        );
        assert_eq!(
            schedule(&waiting_from(anchor, ms(20), 1), anchor),
            vec![(ms(0), Shown::Generated(0)), (ms(20), Shown::Kept)]
        );
    }

    #[test]
    fn waiting_carries_its_step_and_never_exceeds_one_title_frame() {
        let anchor = Instant::now();
        for each in 1..=MOST_GENERATED {
            for waiting in [
                waiting_after(anchor, ms(11), each),
                waiting_from(anchor, ms(11), each),
            ] {
                assert!(waiting.len() <= MOST_GENERATED as usize + 1);
                assert!(waiting.iter().all(|w| w.step == ms(11)));
                assert_eq!(waiting.last().map(|w| w.shown), Some(Shown::Kept));
                // Deadlines strictly increase: no two pictures share
                // one, which would be a bunch by construction.
                assert!(waiting.windows(2).all(|pair| pair[0].at < pair[1].at));
                // Generated indices name pictures that exist.
                assert!(waiting.iter().all(|w| match w.shown {
                    Shown::Generated(i) => i < MOST_GENERATED as usize,
                    Shown::Kept => true,
                }));
            }
        }
    }

    #[test]
    fn step_spreads_the_interval_over_every_picture() {
        // 30 Hz title at 3x: a step of about 11 ms (the A/B case).
        assert_eq!(step_for(us(33_333), 2), us(11_111));
        assert_eq!(step_for(ms(40), 1), ms(20));
        assert_eq!(step_for(ms(60), 3), ms(15));
        // Truncation, not rounding: the last deadline lands a hair
        // before the next title frame is due, never after it.
        assert_eq!(step_for(us(10_000), 2), Duration::from_nanos(3_333_333));
        assert!(step_for(us(10_000), 2) * 3 < us(10_000));
    }

    #[test]
    fn interval_estimate_is_clamped_then_halved_towards_the_last() {
        assert_eq!(smoothed_interval(ms(40), ms(60)), ms(50));
        assert_eq!(smoothed_interval(ms(40), ms(40)), ms(40));
        // A load/menu pause counts as 100 ms, a hitch-short frame as
        // 4 ms: neither doubles nor halves the next steps outright.
        assert_eq!(smoothed_interval(ms(40), ms(500)), ms(70));
        assert_eq!(smoothed_interval(ms(40), ms(100)), ms(70));
        assert_eq!(smoothed_interval(ms(40), ms(1)), ms(22));
        assert_eq!(smoothed_interval(ms(40), ms(4)), ms(22));
        // Repeated steady frames converge on the observed interval.
        let mut interval = us(33_333);
        for _ in 0..20 {
            interval = smoothed_interval(interval, ms(50));
        }
        assert!(interval.abs_diff(ms(50)) < us(100));
    }

    #[test]
    fn overdue_generated_is_dropped_not_bunched() {
        let at = Instant::now();
        assert!(!generated_missed(at, at - ms(5), ms(20)));
        assert!(!generated_missed(at, at, ms(20)));
        // Half a step late exactly is still shown; a microsecond past
        // it, the next deadline is under half a step away: dropped.
        assert!(!generated_missed(at, at + ms(10), ms(20)));
        assert!(generated_missed(at, at + ms(10) + us(1), ms(20)));
        assert!(generated_missed(at, at + ms(60), ms(20)));
        // Odd steps halve exactly in nanoseconds, no rounding slack.
        assert!(!generated_missed(at, at + us(7_500), ms(15)));
        assert!(generated_missed(at, at + us(7_501), ms(15)));
    }

    #[test]
    fn normal_catch_up_never_drops_a_real_frame_for_spacing() {
        let t = Instant::now();
        for offset in [0, 1, 9, 10, 15, 21, 30] {
            let now = t + ms(offset);
            assert!(show_title_in_catch_up(false, t+ms(20), now, Some(t), ms(20)));
            assert_eq!(show_title_in_catch_up(true, t+ms(20), now, Some(t), ms(20)),
                kept_worth_showing(t+ms(20), now, Some(t), ms(20)));
        }
    }

    #[test]
    fn kept_shown_in_catch_up_only_where_it_can_be_spaced() {
        let at = Instant::now() + ms(40);
        // Due, and the picture before is a step old: shown.
        assert!(kept_worth_showing(at, at, Some(at - ms(20)), ms(20)));
        // Overdue but spaced: shown, counted late by the caller.
        assert!(kept_worth_showing(
            at,
            at + ms(30),
            Some(at - ms(20)),
            ms(20)
        ));
        // Due within half a step exactly: shown. A microsecond
        // earlier (early title frame): let go, schedule stays put.
        assert!(kept_worth_showing(
            at,
            at - ms(10),
            Some(at - ms(40)),
            ms(20)
        ));
        assert!(!kept_worth_showing(
            at,
            at - ms(10) - us(1),
            Some(at - ms(40)),
            ms(20)
        ));
        // Due but the picture before was just shown: would bunch.
        assert!(!kept_worth_showing(at, at, Some(at - ms(5)), ms(20)));
        // Exactly half a step after the picture before: spaced enough.
        assert!(kept_worth_showing(at, at, Some(at - ms(10)), ms(20)));
        assert!(!kept_worth_showing(
            at,
            at,
            Some(at - ms(10) + us(1)),
            ms(20)
        ));
        // Nothing shown before: due is enough.
        assert!(kept_worth_showing(at, at, None, ms(20)));
        assert!(!kept_worth_showing(at, at - ms(11), None, ms(20)));
    }

    #[test]
    fn first_picture_never_bunches_against_the_last() {
        let now = Instant::now();
        // Spaced from the last picture: at once, anchoring there.
        assert_eq!(
            first_picture(now, Some(now - ms(20)), None, ms(20)),
            FirstPicture::Now
        );
        assert_eq!(first_picture(now, None, None, ms(20)), FirstPicture::Now);
        // Exactly half a step old is spaced enough; a microsecond
        // younger and the first picture waits a step from it.
        assert_eq!(
            first_picture(now, Some(now - ms(10)), None, ms(20)),
            FirstPicture::Now
        );
        assert_eq!(
            first_picture(now, Some(now - ms(10) + us(1)), None, ms(20)),
            FirstPicture::At(now + ms(10) + us(1))
        );
        // Kept just shown in catch-up: a full step after it, never a
        // fourth bunch member beside it — and this wins over the
        // last-shown rule whatever that says.
        assert_eq!(
            first_picture(now, Some(now), Some(now), ms(20)),
            FirstPicture::At(now + ms(20))
        );
        assert_eq!(
            first_picture(now, None, Some(now - ms(5)), ms(20)),
            FirstPicture::At(now + ms(15))
        );
        // Last picture very recent (pacer just showed it): wait a step
        // from it.
        assert_eq!(
            first_picture(now, Some(now - ms(5)), None, ms(20)),
            FirstPicture::At(now + ms(15))
        );
    }

    #[test]
    fn kept_on_its_own_is_spaced_from_a_very_recent_picture() {
        let now = Instant::now();
        assert_eq!(kept_spaced_at(now, None, ms(20)), None);
        assert_eq!(kept_spaced_at(now, Some(now - ms(20)), ms(20)), None);
        // Half a step old exactly: shown at once.
        assert_eq!(kept_spaced_at(now, Some(now - ms(10)), ms(20)), None);
        assert_eq!(
            kept_spaced_at(now, Some(now - ms(10) + us(1)), ms(20)),
            Some(now + ms(10) + us(1))
        );
        assert_eq!(kept_spaced_at(now, Some(now), ms(20)), Some(now + ms(20)));
    }

    #[test]
    fn interval_buckets_are_strict_at_their_edges() {
        // Exactly 8 ms is not bunched, exactly 25 ms is not a gap:
        // the shares in the log are of intervals strictly past them.
        let times = [
            0, 7_999, 8_000, 8_001, 16_000, 24_999, 25_000, 25_001, 51_000,
        ];
        assert_eq!(count_under(&times, 8), 2);
        assert_eq!(count_over(&times, 25), 2);
        assert_eq!(count_under(&[], 8), 0);
        assert_eq!(count_over(&[], 25), 0);
        assert!((share_percent(2, 9) - 22.222).abs() < 0.001);
        assert_eq!(share_percent(0, 9), 0.0);
        assert_eq!(share_percent(9, 9), 100.0);
    }

    #[test]
    fn pauses_are_not_intervals() {
        let last = Instant::now();
        assert_eq!(interval_us(last, last), Some(0));
        assert_eq!(interval_us(last, last + us(16_667)), Some(16_667));
        assert_eq!(interval_us(last, last + us(249_999)), Some(249_999));
        // 250 ms and over is a menu/load pause, left out of the log's
        // distribution entirely.
        assert_eq!(interval_us(last, last + us(250_000)), None);
        assert_eq!(interval_us(last, last + Duration::from_secs(5)), None);
    }

    #[test]
    fn percentiles_are_nearest_rank() {
        let times: Vec<u32> = (1..=20).map(|n| n * 1000).collect();
        assert_eq!(percentile_ms(&times, 0.0), 1.0);
        // Nearest-rank: rank ceil(0.5 * 20) = 10, so the median of an
        // even count is the lower of the middle pair. (The old
        // round((len - 1) * share) index reported 11.0 here and 25.0
        // below; changed deliberately so every fps figure in the layer
        // shares frametime's definition.)
        assert_eq!(percentile_ms(&times, 0.5), 10.0);
        // Rank ceil(0.95 * 20) = 19: p95 is the second-longest of 20,
        // as before.
        assert_eq!(percentile_ms(&times, 0.95), 19.0);
        assert_eq!(percentile_ms(&times, 1.0), 20.0);
        assert_eq!(percentile_ms(&[8_000, 25_000], 0.5), 8.0);
        assert_eq!(percentile_ms(&[16_667], 0.95), 16.667);
    }

    #[test]
    fn said_covers_every_generator() {
        // The failure log is indexed by generator; MVFG is index 2 and
        // must not panic (it did when the array had two entries). Every
        // per-generator array is sized by GENERATOR_COUNT, so this
        // exercises the exact indexing the log does.
        assert_eq!(Generator::Dlss.index(), 0);
        assert_eq!(Generator::Fsr.index(), 1);
        assert_eq!(Generator::Mvfg.index(), 2);
        assert_eq!(GENERATOR_COUNT, 3);
        assert_eq!(Generator::ALL.len(), GENERATOR_COUNT);
        // Indices are unique and contiguous from zero, so no two
        // generators share a slot and none falls off the end.
        let mut indices: Vec<usize> = Generator::ALL.iter().map(|g| g.index()).collect();
        indices.sort_unstable();
        assert_eq!(indices, (0..GENERATOR_COUNT).collect::<Vec<_>>());
        let said: [AtomicBool; GENERATOR_COUNT] = std::array::from_fn(|_| AtomicBool::new(false));
        for generator in Generator::ALL {
            assert!(!said[generator.index()].swap(true, Relaxed));
            assert!(said[generator.index()].swap(true, Relaxed));
        }
        assert_eq!(Generator::ALL.map(|g| g.name()), ["DLSS", "FSR", "MVFG"]);
    }
}
