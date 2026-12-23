//! When frame generation's pictures ([`crate::dlssfg`]) are shown: plain
//! arithmetic, no card.
//!
//! The first generated picture of a frame is presented with a wait on the card
//! for the list that makes it, which is as early as it can be. The others follow
//! it by even steps from when the card has made it: timed from the title's
//! present, the gaps on the screen alternate short and long while the counter
//! shows an even rate. A thread that wakes late shows the newest picture due and
//! lets the ones before it go, and one long frame does not change the steps
//! ([`Cadence`]).
//!
//! Where the pictures have a queue of the card's of their own
//! ([`crate::presentqueue`], off by default), all of it goes by the card ([`Line`], `by_card`):
//! the steps are parts of the time between two frames made, and what bounds them
//! is the next frame made, not the title's next present. With the card behind
//! the processor that present comes before this frame is even made; its frame
//! then stands in line here, and its first picture follows the last of this one,
//! half a step after it at the least.
//!
//! On the title's own queue a picture sent after the title's next present stands
//! behind that whole frame. There the first is waited for at most just under a
//! step ([`most_shift`]), and what still waits at the present is sent before it.
//!
//! Frames that stand in line past the title's present, each timed from when it
//! was made, are from larp-more-better (GPL-3.0-or-later). The steps from the
//! first picture made are from larpcity/larp (GPL-3.0-or-later): the anchor by
//! Oliwier Kulczycki, its bound by Logan, the fit from 4x up by owsware, the
//! overdue pictures by yyc160. The cadence follows AURIX's.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// One of our pictures to show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shown {
    Generated(usize),
    /// The title's own.
    Kept,
}

/// A longer step between the title's presents is a pause (a menu, a load, a
/// hitch): it says nothing of the pace, and what was shown before it is no
/// frame to generate from.
pub(crate) const PAUSE: Duration = Duration::from_millis(250);

const SHORTEST: Duration = Duration::from_millis(4);

/// The time between the title's frames (made on the card, or presented), as the
/// pictures are paced by it.
pub(crate) struct Cadence {
    interval: Duration,
    /// The last step was over twice the interval, and was left out.
    outlier: bool,
}

impl Cadence {
    pub(crate) fn new() -> Cadence {
        Cadence { interval: Duration::from_micros(33_333), outlier: false }
    }

    pub(crate) fn interval(&self) -> Duration {
        self.interval
    }

    /// Takes the step to the frame that is here now. A pause is left out,
    /// and so is one step over twice the interval; a second one behind it is
    /// the new pace. Else half the step and half the interval, but no more than
    /// the step: too long an interval shows the title's own picture late.
    pub(crate) fn observe(&mut self, step: Duration) {
        if step > PAUSE {
            self.outlier = false;
            return;
        }
        let step = step.max(SHORTEST);
        let outlier = step > self.interval * 2;
        if !outlier {
            self.interval = ((self.interval + step) / 2).min(step);
        } else if self.outlier {
            self.interval = step;
        }
        self.outlier = outlier && !self.outlier;
    }
}

/// Whether the steps are timed from the first picture made
/// (`LARP_FG_PACE_MADE`, on unless an off word turns it off), or from the
/// title's present.
pub(crate) fn from_made() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::fgcar::on_unless_off("LARP_FG_PACE_MADE"))
}

/// On the title's own queue: the longest wait for the first picture, and the most
/// the others move: just under a step, so that the title's own picture stays
/// ahead of its next present.
fn most_shift(interval: Duration, each: u32) -> Duration {
    let step = interval / (each.max(1) + 1);
    step - Duration::from_millis(1).min(step / 4)
}

/// The most frames with pictures still to show. The card is less than that
/// behind; the oldest is shown out for one more. (They cost no memory:
/// `Presenting::pictures_for`.)
const MOST_FRAMES: usize = 4;

/// How often the card is asked whether it has made a picture.
const LOOK: Duration = Duration::from_micros(500);

/// A frame seen made this long after the look before it was made some time in
/// between: it says nothing of the pace.
const BLIND: Duration = Duration::from_millis(3);

/// A frame of the title's with pictures to show.
struct Frame<T> {
    /// Our fence's value behind the list that makes them.
    made_at: u64,
    /// The title's present.
    since: Instant,
    /// The generated ones; the title's own is shown after them.
    each: u32,
    /// The title's own picture alone, with none generated to it: what a step
    /// after the last picture is reckoned for, and when it is due, once known.
    alone: Option<(u32, Option<Instant>)>,
    /// How many of them have been shown or let go.
    past: u32,
    /// The first is held for its distance from the picture before.
    held: bool,
    /// When the first was made: the others' steps start here.
    from: Option<Instant>,
    of: T,
}

/// A picture to show now.
#[derive(Debug, PartialEq)]
pub(crate) struct Due<T> {
    pub(crate) shown: Shown,
    /// Our fence's value behind the list that makes it.
    pub(crate) made_at: u64,
    pub(crate) of: T,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Next<T> {
    Show(Due<T>),
    /// Nothing before this time has passed, unless a frame comes.
    In(Duration),
    /// Nothing before a frame comes.
    Idle,
}

/// What the line has to say, until it is taken.
#[derive(Default, Debug)]
pub(crate) struct Told {
    /// Frames whose first picture was made (or waited for as long as it may be),
    /// how long after the title's present in all, and how many were not made by then.
    pub(crate) made: u64,
    pub(crate) made_after: Duration,
    pub(crate) made_later: u64,
    /// The title's own pictures shown before their time, for the next frame.
    pub(crate) late: u64,
    /// The others: how long after their time they were given out, in all and at
    /// most (this thread woke late), and how many.
    pub(crate) own_after: Duration,
    pub(crate) own_after_most: Duration,
    pub(crate) own: u64,
    /// First pictures held for their distance from the one before, though made.
    pub(crate) spaced: u64,
    /// Generated pictures let go: another one was due by then.
    pub(crate) overdue: u64,
    /// Generated pictures let go for the next frame, which was there.
    pub(crate) overtaken: u64,
}

/// The frames whose pictures are still to show, in the order of their presents.
pub(crate) struct Line<T> {
    frames: VecDeque<Frame<T>>,
    cadence: Cadence,
    /// When the frame before was made, if none was left out since and it was seen.
    before: Option<Instant>,
    /// The last look at what the card has made.
    looked: Option<Instant>,
    /// When the last picture was given out to be shown.
    last: Option<Instant>,
    pub(crate) told: Told,
}

impl<T: Clone> Line<T> {
    pub(crate) fn new() -> Line<T> {
        Line { frames: VecDeque::new(), cadence: Cadence::new(), before: None, looked: None, last: None, told: Told::default() }
    }

    /// Whether one frame more needs the oldest shown out first ([`Line::out`]).
    pub(crate) fn full(&self) -> bool {
        self.frames.len() >= MOST_FRAMES
    }

    /// The title's presents are `step` apart, for a line not paced by the card.
    pub(crate) fn presented(&mut self, step: Duration) {
        self.cadence.observe(step);
    }

    /// A frame presented at `since` with `each` pictures generated to it. The
    /// steps start when it is made or, not `from_made`, at the present.
    pub(crate) fn push(&mut self, made_at: u64, since: Instant, each: u32, from_made: bool, of: T) {
        self.frames.push_back(Frame { made_at, since, each, alone: None, past: 0, held: false, from: (!from_made).then_some(since), of });
    }

    /// A frame with its own picture alone (its generation failed, or began anew):
    /// shown at once, or a step after the last picture if that one is less than half
    /// a step old. A step as with `each` pictures generated.
    pub(crate) fn push_alone(&mut self, made_at: u64, since: Instant, each: u32, of: T) {
        self.frames.push_back(Frame { made_at, since, each: 0, alone: Some((each, None)), past: 0, held: false, from: None, of });
    }

    /// The next frame does not follow the last one here: no step is taken between them.
    pub(crate) fn broken(&mut self) {
        self.before = None;
    }

    /// The oldest frame leaves the line: its own picture, to be shown at once.
    /// Its generated ones are let go.
    pub(crate) fn out(&mut self, now: Instant) -> Option<Due<T>> {
        let frame = self.frames.pop_front()?;
        if frame.from.is_none() {
            self.broken();
        }
        self.told.late += 1;
        self.told.overtaken += u64::from(frame.each - frame.past);
        self.last = Some(now);
        Some(Due { shown: Shown::Kept, made_at: frame.made_at, of: frame.of })
    }

    /// Notes the frames the card has made by `now`, and the pace of them.
    fn look(&mut self, now: Instant, made: &impl Fn(u64) -> bool) {
        let looked = self.looked.replace(now);
        for frame in self.frames.iter_mut().filter(|f| f.from.is_none()) {
            if !made(frame.made_at) {
                break;
            }
            frame.from = Some(now);
            self.told.made += 1;
            self.told.made_after += now.saturating_duration_since(frame.since);
            let seen = looked.map_or(frame.since, |at| at.max(frame.since));
            let exact = now.saturating_duration_since(seen) < BLIND;
            if let Some(before) = self.before
                && exact
            {
                self.cadence.observe(now.saturating_duration_since(before));
            }
            self.before = exact.then_some(now);
        }
    }

    /// What to do `now`; `made` says whether our fence has reached a value. A
    /// picture returned is out of the line.
    pub(crate) fn next(&mut self, now: Instant, by_card: bool, made: impl Fn(u64) -> bool) -> Next<T> {
        let next = self.due(now, by_card, made);
        if matches!(next, Next::Show(_)) {
            self.last = Some(now);
        }
        next
    }

    fn due(&mut self, now: Instant, by_card: bool, made: impl Fn(u64) -> bool) -> Next<T> {
        // (Before the look: a next frame seen made shortens it, and what was not due
        // yet would pass for due.)
        let interval = self.cadence.interval();
        if by_card {
            self.look(now, &made);
        }
        // (The card has the next frame, whose first picture follows this frame's last.)
        let over = by_card && self.frames.get(1).is_some_and(|f| f.from.is_some());
        let Some(frame) = self.frames.front_mut() else { return Next::Idle };
        let due = |shown, frame: &Frame<T>| Next::Show(Due { shown, made_at: frame.made_at, of: frame.of.clone() });
        if let Some((each, at)) = &mut frame.alone {
            let step = interval / (*each + 1);
            let at = *at.get_or_insert_with(|| match self.last {
                Some(last) if now < last + step / 2 => last + step,
                _ => now,
            });
            if at > now && !over {
                return Next::In(if by_card { (at - now).min(LOOK) } else { at - now });
            }
            let own = due(Shown::Kept, frame);
            self.frames.pop_front();
            return own;
        }
        if frame.past == 0 {
            // Half a step at least after the last picture: that one was sent late, or
            // this frame came early, and the two would come together. (Most of it passes
            // while the card is still making this one. After AURIX.)
            if by_card
                && !over
                && let Some(last) = self.last
                && let at = last + interval / (frame.each + 1) / 2
                && at > now
            {
                frame.held = true;
                return Next::In((at - now).min(LOOK));
            }
            frame.past = 1;
            self.told.spaced += u64::from(frame.held && frame.from.is_some());
            return due(Shown::Generated(0), frame);
        }
        let from = match frame.from {
            Some(from) => from,
            None if by_card => return Next::In(LOOK),
            None => {
                let most = most_shift(interval, frame.each);
                let took = now.saturating_duration_since(frame.since);
                let there = made(frame.made_at);
                if !there && took < most {
                    return Next::In((most - took).min(LOOK));
                }
                self.told.made += 1;
                self.told.made_after += took.min(most);
                self.told.made_later += u64::from(!there);
                *frame.from.insert(frame.since + took.min(most))
            }
        };
        let step = interval / (frame.each + 1);
        // From three after the first (4x) the time to the title's present is too
        // short for a whole step each: they fit before it.
        let last = frame.since + step * frame.each;
        let fits = !by_card && frame.each >= 3;
        let at = |k: u32| if fits { from.min(last) + last.saturating_duration_since(from) * k / frame.each } else { from + step * k };
        if at(frame.past) > now && !over {
            let left = at(frame.past) - now;
            // (The next frame's list may be done before.)
            return Next::In(if by_card && self.frames.len() > 1 { left.min(LOOK) } else { left });
        }
        while frame.past < frame.each && (over || at(frame.past + 1) <= now) {
            if at(frame.past + 1) <= now {
                self.told.overdue += 1;
            } else {
                self.told.overtaken += 1;
            }
            frame.past += 1;
        }
        if frame.past < frame.each {
            frame.past += 1;
            return due(Shown::Generated(frame.past as usize - 1), frame);
        }
        if at(frame.each) > now {
            self.told.late += 1;
        } else {
            let after = now - at(frame.each);
            self.told.own += 1;
            self.told.own_after += after;
            self.told.own_after_most = self.told.own_after_most.max(after);
        }
        let kept = due(Shown::Kept, frame);
        self.frames.pop_front();
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn steady(step: Duration) -> Cadence {
        let mut c = Cadence::new();
        (0..40).for_each(|_| c.observe(step));
        c
    }

    #[test]
    fn one_long_frame_leaves_the_pace_alone() {
        let mut c = steady(ms(16));
        assert_eq!(c.interval(), ms(16));
        for hitch in [40, 100, 250, 251, 3000] {
            c.observe(ms(hitch));
            assert_eq!(c.interval(), ms(16), "{hitch}");
            c.observe(ms(16));
            assert_eq!(c.interval(), ms(16), "{hitch}");
        }
    }

    #[test]
    fn a_new_pace_is_taken_at_its_second_step() {
        let mut c = steady(ms(16));
        c.observe(ms(60));
        c.observe(ms(62));
        assert_eq!(c.interval(), ms(62));
        c.observe(ms(16));
        assert_eq!(c.interval(), ms(16));
    }

    #[test]
    fn every_other_frame_long_is_a_pace_too() {
        let mut c = steady(ms(16));
        for _ in 0..10 {
            c.observe(ms(28));
            assert!(c.interval() <= ms(28));
            c.observe(ms(16));
            assert_eq!(c.interval(), ms(16));
        }
    }

    #[test]
    fn low_and_high_rates_are_paced_as_they_are() {
        for step in [Duration::from_micros(4_167), Duration::from_micros(8_333), ms(33), ms(66), ms(125), ms(250)] {
            assert!(steady(step).interval().abs_diff(step) < Duration::from_micros(1), "{step:?}");
        }
        assert_eq!(steady(ms(1)).interval(), SHORTEST);
    }

    fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    /// A title and a card, in microseconds.
    #[derive(Clone, Copy, Debug)]
    struct Play {
        interval: u64,
        /// How long after its present a frame is made, in tenths of the interval.
        behind: u64,
        each: u32,
        /// Presents and frames made come up to this much of the interval early
        /// or late, in hundredths.
        jitter: u64,
        /// Of a hundred wakes of the thread, those that wait 3 to 16 ms for a processor.
        stalls: u64,
        by_card: bool,
    }

    /// What came to the screen of it.
    struct Seen {
        /// Between two pictures, in parts of an even step.
        steps: Vec<f64>,
        /// The most that a frame's first picture came after it was made.
        first_after: Duration,
        /// The mean of it.
        first_after_mean: Duration,
        /// The shortest from a frame's last picture to the next one's first, in
        /// parts of an even step.
        nearest: f64,
        /// The same of its own picture, less its steps.
        own_after: Duration,
        most_waiting: usize,
        told: Told,
    }

    /// Plays 200 frames, the thread that shows them waking up to a millisecond
    /// late as Windows does it. The pictures have a queue of their own.
    fn play(p: Play) -> Seen {
        const MAKING: u64 = 7_000;
        const FRAMES: u64 = 200;
        let start = Instant::now();
        let mut random = 12345u64;
        let mut some = |most: u64| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            if most == 0 { 0 } else { (random >> 33) % (most + 1) }
        };
        let sway = p.interval * p.jitter / 100;
        let presents: Vec<u64> = (0..FRAMES).map(|n| (n + 1) * p.interval + some(2 * sway) - sway).collect();
        let mut made: Vec<u64> = Vec::new();
        for (n, &at) in presents.iter().enumerate() {
            // (No sooner than the list that makes it can run.)
            let there = (n as u64 + 1) * p.interval + p.interval * p.behind / 10 + some(2 * sway) - sway;
            made.push(there.max(at + MAKING).max(made.last().map_or(0, |&last| last + MAKING)));
        }
        let mut line: Line<usize> = Line::new();
        let mut n = 0;
        let mut screen: Vec<(u64, usize, Shown)> = Vec::new();
        let mut most_waiting = 0;
        let mut wake = u64::MAX;
        loop {
            // The next thing: the title's present or the thread's wake.
            let present = presents.get(n).copied().unwrap_or(u64::MAX);
            let show = |due: Due<usize>, now: u64, screen: &mut Vec<(u64, usize, Shown)>| {
                let before = screen.last().map_or(0, |&(at, ..)| at);
                screen.push((now.max(made[due.of]).max(before), due.of, due.shown));
            };
            let now = present.min(wake);
            if now == u64::MAX {
                break;
            }
            if present <= wake {
                if !p.by_card {
                    while let Some(due) = line.out(start + us(now)) {
                        show(due, now, &mut screen);
                    }
                    if n > 0 {
                        line.presented(us(presents[n] - presents[n - 1]));
                    }
                }
                assert!(!line.full(), "{p:?}");
                line.push(n as u64 + 1, start + us(now), p.each, true, n);
                most_waiting = most_waiting.max(line.frames.len());
                n += 1;
            }
            wake = loop {
                let reached = made.iter().take(n).filter(|&&at| at <= now).count() as u64;
                match line.next(start + us(now), p.by_card, |value| value <= reached) {
                    Next::Show(due) => show(due, now, &mut screen),
                    Next::In(d) => {
                        let stall = if some(99) < p.stalls { 3_000 + some(13_000) } else { 0 };
                        break now + d.as_micros() as u64 + 1 + some(1_000) + stall;
                    }
                    Next::Idle => break u64::MAX,
                }
            };
        }
        // Every picture in the order of the frames, the title's own of each among them.
        assert!(screen.windows(2).all(|w| w[0].1 <= w[1].1));
        let own: Vec<_> = screen.iter().filter(|s| s.2 == Shown::Kept).collect();
        assert_eq!(own.len() as u64, FRAMES, "{p:?}");
        let even = p.interval as f64 / f64::from(p.each + 1);
        // (Its textures are written again by the frame after the next.)
        for &&(at, of, _) in &own {
            assert!(made.get(of + 2).is_none_or(|&next| at <= next - MAKING), "{p:?}: frame {of}");
        }
        let after = |shown: Shown, steps: f64| {
            let late = screen.iter().filter(|s| s.2 == shown && s.1 > 20).map(|s| s.0 as f64 - made[s.1] as f64 - steps * even);
            us(late.fold(0.0, f64::max) as u64)
        };
        let from = screen.iter().position(|s| s.1 == 20).unwrap();
        Seen {
            steps: screen[from..].windows(2).map(|w| (w[1].0 - w[0].0) as f64 / even).collect(),
            first_after: after(Shown::Generated(0), 0.0),
            first_after_mean: {
                let first = screen.iter().filter(|s| s.2 == Shown::Generated(0));
                us(first.map(|s| s.0 - made[s.1]).sum::<u64>() / FRAMES)
            },
            nearest: screen[from..]
                .windows(2)
                .filter(|w| w[1].2 == Shown::Generated(0))
                .map(|w| (w[1].0 - w[0].0) as f64 / even)
                .fold(f64::MAX, f64::min),
            own_after: after(Shown::Kept, f64::from(p.each)),
            most_waiting,
            told: line.told,
        }
    }

    fn every_play(jitter: u64, by_card: bool) -> impl Iterator<Item = Play> {
        [16_000, 33_000, 52_000].into_iter().flat_map(move |interval| {
            [0, 5, 7, 10, 15].into_iter().flat_map(move |behind| (1..=3).map(move |each| Play { interval, behind, each, jitter, stalls: 0, by_card }))
        })
    }

    #[test]
    fn the_steps_are_even_however_far_the_card_is_behind() {
        for p in every_play(0, true) {
            let s = play(p);
            // The thread wakes up to 1.5 ms late, for the first and for the later one.
            let slack = 3_100.0 / (p.interval as f64 / f64::from(p.each + 1));
            assert!(s.steps.iter().all(|&step| (step - 1.0).abs() <= slack), "{p:?}: {:?}", s.steps);
            assert!(s.first_after < us(1_600), "{p:?}: {:?}", s.first_after);
            assert!(s.own_after < us(3_100), "{p:?}: {:?}", s.own_after);
            assert!(s.most_waiting <= 3 && s.told.overdue + s.told.overtaken <= 2 && s.told.made_later == 0, "{p:?}: {:?}", s.told);
        }
    }

    #[test]
    fn uneven_frames_leave_no_pairs_and_no_growing_wait() {
        for p in every_play(10, true) {
            let s = play(p);
            let even = p.interval as f64 / f64::from(p.each + 1);
            // Two frames come up to a fifth of the interval nearer to each other or further apart.
            let most = 1.0 + (0.4 * p.interval as f64 + 3_100.0) / even;
            assert!(s.steps.iter().all(|&step| step <= most), "{p:?}: {:?}", s.steps);
            let short = s.steps.iter().filter(|&&step| step < 0.3).count();
            assert!(short * 8 <= s.steps.len(), "{p:?}: {short} of {}", s.steps.len());
            // A frame made is held up for the one before it by no more than their distance.
            assert!(s.first_after < us(even as u64 / 2 + 1_600), "{p:?}: {:?}", s.first_after);
            assert!(s.first_after_mean < us(even as u64 / 20 + 200), "{p:?}: {:?}", s.first_after_mean);
            assert!(s.most_waiting <= 3, "{p:?}");
        }
    }

    /// Driving through a city: 39 ms a frame, some come early, and the thread waits for
    /// a processor now and then. The last picture of a frame and the first of the
    /// next came within a millisecond of each other.
    #[test]
    fn a_late_thread_or_an_early_frame_makes_no_pair() {
        for (jitter, stalls) in [(10, 5), (15, 0), (15, 5)] {
            for behind in [5, 10, 15] {
                let p = Play { interval: 39_000, behind, each: 1, jitter, stalls, by_card: true };
                let s = play(p);
                assert!(s.nearest > 0.25, "{p:?}: {}", s.nearest);
                assert!(s.first_after < us(19_500 / 2 + 1_600 + 16_000 * stalls.min(1)), "{p:?}: {:?}", s.first_after);
                assert!(s.first_after_mean < ms(2), "{p:?}: {:?}", s.first_after_mean);
                assert!(s.most_waiting <= 3, "{p:?}");
            }
        }
    }

    /// The next frame made before this one's own picture was due: counted, though that
    /// makes the pace shorter.
    #[test]
    fn a_picture_shown_for_the_next_frame_is_counted_late() {
        let start = Instant::now();
        let mut line = Line::new();
        (0..40).for_each(|_| line.presented(ms(40)));
        line.push(1, start, 1, true, ());
        line.push(2, start, 1, true, ());
        assert!(matches!(line.next(start, true, |v| v <= 1), Next::Show(Due { shown: Shown::Generated(0), .. })));
        let mut now = start;
        while now < start + ms(17) {
            now += ms(1);
            assert_eq!(line.next(now, true, |v| v <= 1), Next::In(LOOK));
        }
        assert!(matches!(line.next(now + ms(1), true, |_| true), Next::Show(Due { shown: Shown::Kept, .. })));
        assert_eq!((line.told.late, line.told.own), (1, 0));
        // The next one's first keeps half a step from it, by the pace now: 18 ms a frame.
        assert_eq!(line.next(now + ms(4), true, |_| true), Next::In(LOOK));
        assert!(matches!(line.next(now + ms(6), true, |_| true), Next::Show(Due { shown: Shown::Generated(0), .. })));
        assert_eq!(line.told.spaced, 1);
    }

    /// The rule of the title's own queue with the pictures on theirs: the pairs
    /// this module is there against, as players' logs had them.
    #[test]
    fn bounded_by_the_titles_present_the_pictures_came_in_pairs() {
        for interval in [16_000, 33_000, 52_000] {
            for behind in [10, 15] {
                let s = play(Play { interval, behind, each: 1, jitter: 0, stalls: 0, by_card: false });
                let pairs = s.steps.iter().filter(|&&step| step < 0.2).count();
                assert!(pairs * 2 >= s.steps.len() - 1, "{interval} {behind}: {pairs} of {}", s.steps.len());
            }
        }
    }

    /// Steps with the title's present as the bound and with the card's, for the report.
    #[test]
    #[ignore = "prints a table"]
    fn steps_before_and_after() {
        for jitter in [0, 10] {
            for (old, new) in every_play(jitter, false).zip(every_play(jitter, true)) {
                let [a, b] = [old, new].map(|p| {
                    let even = p.interval as f64 / f64::from(p.each + 1) / 1e3;
                    let mut steps: Vec<f64> = play(p).steps.iter().map(|s| s * even).collect();
                    steps.sort_by(f64::total_cmp);
                    let at = |share: f64| steps[((steps.len() - 1) as f64 * share) as usize];
                    let near = steps.iter().filter(|&&s| s < 0.3 * even).count() * 100 / steps.len();
                    format!("{:5.1} {:5.1} {:5.1} pairs {near:2} %", at(0.05), at(0.5), at(0.95))
                });
                println!(
                    "jitter {jitter:2} %, {:2} ms, behind {:.1}, {}x: {a} | {b}",
                    new.interval / 1000,
                    new.behind as f64 / 10.0,
                    new.each + 1
                );
            }
        }
    }

    type Shows = Vec<(u64, Shown)>;

    /// A frame presented at 0 and made `made` ms after, on the title's own queue:
    /// each picture with its time, the thread waking on time.
    fn one(interval: u64, each: u32, made: u64, from_made: bool) -> Shows {
        let start = Instant::now();
        let mut line = Line::new();
        (0..40).for_each(|_| line.presented(ms(interval)));
        line.push(1, start, each, from_made, ());
        let (mut now, mut shows) = (Duration::ZERO, Vec::new());
        loop {
            match line.next(start + now, false, |_| now >= ms(made)) {
                Next::Show(due) => shows.push((now.as_millis() as u64, due.shown)),
                Next::In(d) => now += d,
                Next::Idle => return shows,
            }
        }
    }

    #[test]
    fn on_the_titles_queue_the_steps_start_when_the_first_picture_is_made() {
        use Shown::{Generated, Kept};
        assert_eq!(one(32, 1, 6, true), [(0, Generated(0)), (22, Kept)]);
        assert_eq!(one(30, 2, 6, true), [(0, Generated(0)), (16, Generated(1)), (26, Kept)]);
        // 4x: evenly up to the title's own, which stays at 24 ms.
        assert_eq!(one(32, 3, 6, true), [(0, Generated(0)), (12, Generated(1)), (18, Generated(2)), (24, Kept)]);
        assert_eq!(one(32, 1, 6, false), [(0, Generated(0)), (16, Kept)]);
        assert_eq!(one(32, 3, 6, false), [(0, Generated(0)), (8, Generated(1)), (16, Generated(2)), (24, Kept)]);
    }

    #[test]
    fn on_the_titles_queue_its_own_picture_stays_ahead_of_its_next_present() {
        for interval in [4, 8, 16, 33, 66, 250] {
            for each in 1..=5 {
                for made in [0, 3, 20, 400] {
                    let shows = one(interval, each, made, true);
                    let &(at, shown) = shows.last().unwrap();
                    assert_eq!(shown, Shown::Kept);
                    assert!(at < interval, "{interval} {each} {made}: {shows:?}");
                }
            }
        }
    }

    #[test]
    fn overdue_generated_pictures_are_let_go_and_the_titles_own_is_not() {
        let start = Instant::now();
        let line = || {
            let mut line = Line::new();
            (0..40).for_each(|_| line.presented(ms(32)));
            line.push(1, start, 3, false, ());
            assert!(matches!(line.next(start, true, |_| true), Next::Show(Due { shown: Shown::Generated(0), .. })));
            line
        };
        let shown = |line: &mut Line<()>, at| match line.next(start + ms(at), true, |_| true) {
            Next::Show(due) => Some(due.shown),
            _ => None,
        };
        let mut l = line();
        assert_eq!(shown(&mut l, 7), None);
        assert_eq!(shown(&mut l, 9), Some(Shown::Generated(1)));
        assert_eq!(shown(&mut l, 10), None);
        assert_eq!((l.told.overdue, l.frames.len()), (0, 1));
        let mut l = line();
        assert_eq!(shown(&mut l, 17), Some(Shown::Generated(2)));
        assert_eq!(shown(&mut l, 60), Some(Shown::Kept));
        assert_eq!((l.told.overdue, l.told.late), (1, 0));
        let mut l = line();
        assert_eq!(shown(&mut l, 60), Some(Shown::Kept));
        assert_eq!(shown(&mut l, 60), None);
        assert_eq!((l.told.overdue, l.told.overtaken), (2, 0));
        // Shown out: the title's own at once.
        let mut l = line();
        assert_eq!(l.out(start).map(|due| due.shown), Some(Shown::Kept));
        assert_eq!((l.told.overdue, l.told.overtaken, l.told.late, l.frames.len()), (0, 2, 1, 0));
    }

    #[test]
    fn a_picture_alone_keeps_its_distance_from_the_last_one() {
        let start = Instant::now();
        // The last picture was shown at 0; steps of 16 ms.
        let after = |came: u64, next_made: bool| {
            let mut line = Line::new();
            (0..40).for_each(|_| line.presented(ms(32)));
            line.last = Some(start);
            line.push_alone(1, start + ms(came), 1, ());
            if next_made {
                line.push(2, start + ms(came), 1, true, ());
            }
            let mut now = start + ms(came);
            loop {
                match line.next(now, true, |_| true) {
                    Next::Show(due) => {
                        assert_eq!((due.shown, line.told.late), (Shown::Kept, 0));
                        return (now - start).as_millis() as u64;
                    }
                    Next::In(d) => now += d,
                    Next::Idle => unreachable!(),
                }
            }
        };
        assert_eq!(after(1, false), 16);
        assert_eq!(after(7, false), 16);
        assert_eq!(after(9, false), 9);
        assert_eq!(after(40, false), 40);
        // The card has the next frame already: it is not held up.
        assert_eq!(after(1, true), 1);
    }

    /// The card stands still for two frames and then has both: no pace is taken from it.
    #[test]
    fn frames_seen_made_at_once_do_not_change_the_pace() {
        let start = Instant::now();
        let mut line = Line::new();
        (0..40).for_each(|_| line.presented(ms(33)));
        line.before = Some(start);
        line.push(1, start + ms(33), 1, true, ());
        assert!(matches!(line.next(start + ms(33), true, |_| false), Next::Show(_)));
        line.push(2, start + ms(66), 1, true, ());
        assert_eq!(line.next(start + ms(90), true, |_| false), Next::In(LOOK));
        assert!(matches!(line.next(start + ms(100), true, |_| true), Next::Show(Due { shown: Shown::Kept, made_at: 1, .. })));
        assert!(matches!(line.next(start + ms(109), true, |_| true), Next::Show(Due { shown: Shown::Generated(0), made_at: 2, .. })));
        assert_eq!(line.cadence.interval(), ms(33));
    }
}
