//! The small notice in play that pipelines the scene needs are being made
//! (`LARP_SHADER_NOTICE`, the `F10` menu's `shader_notice`): the picture stands, or objects are
//! missing from it, and nothing else says why. The count across the top of the picture is of the
//! holds before play alone (`super::make`, `progress`).
//!
//! A pipeline is needed from the first draw or dispatch in play that finds it not made until it is
//! ([`Need`]), whether a thread waits for it or its draws are left out. The time in which any was
//! is what decides ([`Rule`]), looked at four times a second by the thread of the pipelines'
//! progress: the notice comes once that is [`LASTED`] of the last [`WINDOW`], so one long wait
//! brings it up as many short ones in a row do, and the few milliseconds of a pipeline made again
//! from its file do not. A draw whose pipeline is made does nothing for it.
//!
//! While every thread of the title waits it presents nothing, so the notice of such a wait shows
//! with the first picture after it, and stays from there ([`STAYS`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::overlay::{Band, Panel, Row, Span, Tone};

/// When the notice shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Choice {
    Off = 0,
    /// While the picture or the frame waits for a pipeline.
    #[default]
    Needed = 1,
    /// Also while pipelines are made in the background.
    Always = 2,
}

static CHOICE: AtomicU8 = AtomicU8::new(Choice::Needed as u8);

/// Shows the notice as `choice` says from now on.
pub fn set(choice: Choice) {
    CHOICE.store(choice as u8, Ordering::Relaxed);
}

fn choice() -> Choice {
    match CHOICE.load(Ordering::Relaxed) {
        0 => Choice::Off,
        2 => Choice::Always,
        _ => Choice::Needed,
    }
}

/// How much of the last [`WINDOW`] something was needed before it is said.
const LASTED: u64 = 250;
const WINDOW: u64 = 1_000;
/// How long the notice stays at least, from the first picture that shows it.
const STAYS: u64 = 1_500;
/// From this many seconds on it says for how long.
const LONG: u64 = 5;

/// Pipelines needed now, and the time in which any was.
struct Need {
    /// How many (the low [`Need::COUNT`] bits), and since when any is, in microseconds.
    now: AtomicU64,
    /// Microseconds in which any was, up to when the last none was.
    total: AtomicU64,
    /// Every one ever needed.
    ever: AtomicU64,
}

impl Need {
    const COUNT: u32 = 20;
    const ONE: u64 = 1;
    const MASK: u64 = (1 << Self::COUNT) - 1;

    const fn new() -> Need {
        Need { now: AtomicU64::new(0), total: AtomicU64::new(0), ever: AtomicU64::new(0) }
    }

    fn begin(&self, at: u64) {
        self.ever.fetch_add(1, Ordering::Relaxed);
        let _ = self.now.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |now| {
            Some(if now & Self::MASK == 0 { at << Self::COUNT | Self::ONE } else { now + Self::ONE })
        });
    }

    fn end(&self, at: u64) {
        let before = self.now.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |now| (now & Self::MASK != 0).then(|| now - Self::ONE));
        if let Ok(before) = before
            && before & Self::MASK == Self::ONE
        {
            self.total.fetch_add(at.saturating_sub(before >> Self::COUNT), Ordering::Relaxed);
        }
    }

    /// How many are needed at `at`, and the microseconds in which any was so far.
    fn read(&self, at: u64) -> (u64, u64) {
        let total = self.total.load(Ordering::Relaxed);
        let now = self.now.load(Ordering::Relaxed);
        let count = now & Self::MASK;
        (count, total + if count == 0 { 0 } else { at.saturating_sub(now >> Self::COUNT) })
    }
}

static NEED: Need = Need::new();
/// Draws left out for a pipeline not made, so far.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Microseconds since the first look at the clock here.
fn clock() -> u64 {
    static FROM: OnceLock<Instant> = OnceLock::new();
    FROM.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// A draw or dispatch in play needs a pipeline that is not made ...
pub(crate) fn needed() {
    NEED.begin(clock());
}

/// ... and it is made now.
pub(crate) fn no_longer_needed() {
    NEED.end(clock());
}

/// A draw was left out: its pipeline is not made.
pub(super) fn draw_left_out() {
    LEFT_OUT.fetch_add(1, Ordering::Relaxed);
}

/// Whether something that comes and goes is shown, by how much of the time it is there: from
/// [`LASTED`] of the last [`WINDOW`] on, for [`STAYS`] at least.
#[derive(Default)]
struct Rule {
    /// Times (ms) and the time it was there up to each (us), oldest first: the last window's.
    seen: VecDeque<(u64, u64)>,
    shown: Option<Showing>,
}

struct Showing {
    /// The presents when it came up, and when a later one was seen.
    presents: u64,
    from: Option<u64>,
    /// About when what it tells of began.
    began: u64,
}

impl Rule {
    /// Whether it shows at `now` (ms), when it was there for `total` us and so many `presents`
    /// were made.
    fn step(&mut self, now: u64, total: u64, presents: u64) -> bool {
        self.seen.push_back((now, total));
        while self.seen.get(1).is_some_and(|&(at, _)| at + WINDOW <= now) {
            self.seen.pop_front();
        }
        let there = total.saturating_sub(self.seen[0].1) / 1000;
        let due = there >= LASTED;
        match &mut self.shown {
            None if due => self.shown = Some(Showing { presents, from: None, began: now.saturating_sub(there) }),
            None => {}
            Some(s) => {
                if s.from.is_none() && s.presents != presents {
                    s.from = Some(now);
                }
                if !due && s.from.is_some_and(|from| from + STAYS <= now) {
                    self.shown = None;
                }
            }
        }
        self.shown.is_some()
    }
}

/// What the notice says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Said {
    Needed {
        count: u64,
        /// For so many seconds, if long.
        seconds: Option<u64>,
        /// Draws are left out meanwhile.
        missing: bool,
        /// Being made beside those.
        behind: u64,
    },
    /// Nothing waits for them.
    Behind(u64),
}

/// The counts at one look.
#[derive(Clone, Copy, Default, Debug)]
struct Look {
    /// Milliseconds.
    now: u64,
    presents: u64,
    /// Needed now, the microseconds in which any was, and every one ever needed.
    needed: u64,
    needed_us: u64,
    ever: u64,
    left_out: u64,
    /// Queued or being made, the needed ones too.
    waiting: u64,
}

/// What decides on the notice and on the meter's count, look by look.
#[derive(Default)]
struct Notice {
    need: Rule,
    making: Rule,
    /// The microseconds in which any pipeline was queued or being made, as far as the looks saw.
    making_us: u64,
    last: Option<Look>,
    left_out_at: Option<u64>,
    /// The counts last said of either kind: they stand while the notice stays on after the last.
    count: u64,
    seconds: Option<u64>,
    behind: u64,
}

impl Notice {
    /// What to show at `look`, and the count for the meter (0: none).
    fn step(&mut self, look: Look, choice: Choice) -> (Option<Said>, u64) {
        let last = self.last.replace(look).unwrap_or(look);
        // (there at two looks in a row: a single one says nothing of the time between)
        if look.waiting != 0 && last.waiting != 0 {
            self.making_us += (look.now - last.now) * 1000;
        }
        if look.left_out != last.left_out {
            self.left_out_at = Some(look.now);
        }
        let need = self.need.step(look.now, look.needed_us, look.presents);
        let making = self.making.step(look.now, self.making_us, look.presents);
        if look.waiting != 0 {
            self.behind = look.waiting;
        }
        let meter = if making || need { self.behind.max(look.needed) } else { 0 };
        let Some(began) = self.need.shown.as_ref().map(|s| s.began) else {
            (self.count, self.seconds) = (0, None);
            let said = (choice == Choice::Always && making).then_some(Said::Behind(self.behind));
            return (said, meter);
        };
        if look.needed != 0 {
            self.count = look.needed;
            self.seconds = Some((look.now - began) / 1000).filter(|&s| s >= LONG);
        } else if self.count == 0 {
            self.count = (look.ever - last.ever).max(1);
        }
        let said = Said::Needed {
            count: self.count,
            seconds: self.seconds,
            missing: self.left_out_at.is_some_and(|at| look.now - at < WINDOW),
            behind: look.waiting.saturating_sub(look.needed),
        };
        ((choice != Choice::Off).then_some(said), meter)
    }
}

/// The count for the compact meter: pipelines being made, once that lasts; else 0.
static METER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn for_the_meter() -> u64 {
    METER.load(Ordering::Relaxed)
}

/// One look, four times a second: `playing`, whether the title is in play and not held, and so
/// many pipelines `waiting`, queued or being made.
pub(super) fn look(playing: bool, waiting: u64) {
    static STATE: Mutex<(Option<Notice>, Option<Said>)> = Mutex::new((None, None));
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (notice, shown) = &mut *state;
    let (said, meter) = if playing {
        let at = clock();
        let (needed, needed_us) = NEED.read(at);
        let look = Look {
            now: at / 1000,
            presents: crate::overlay::perf::presents(),
            needed,
            needed_us,
            ever: NEED.ever.load(Ordering::Relaxed),
            left_out: LEFT_OUT.load(Ordering::Relaxed),
            waiting,
        };
        notice.get_or_insert_default().step(look, choice())
    } else {
        *notice = None;
        (None, 0)
    };
    METER.store(meter, Ordering::Relaxed);
    if said == *shown {
        return;
    }
    match &said {
        Some(said) => crate::overlay::show_notice(panel(said)),
        None => crate::overlay::hide_notice(),
    }
    *shown = said;
}

/// The widest the notice gets, in characters: a third of a 16:9 output with its margins.
const COLUMNS: u16 = 44;

/// `n` with its thousands apart, as the language shown writes it.
fn thousands(n: u64) -> String {
    let apart = match larp_core::i18n::language() {
        "de" | "es" | "pt-BR" | "tr" => '.',
        "fr" | "pl" => ' ',
        _ => ',',
    };
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i != 0 && (digits.len() - i) % 3 == 0 {
            out.push(apart);
        }
        out.push(d);
    }
    out
}

/// The notice: what is made, and under it what is missing meanwhile or how many more are made.
fn panel(said: &Said) -> Panel {
    use larp_core::i18n::{display_width, format, text};
    let (first, second) = match *said {
        Said::Needed { count, seconds, missing, behind } => {
            let count = thousands(count);
            let first = match seconds {
                None => format("overlay.shaders_needed", &[&count]),
                Some(s) => format("overlay.shaders_needed_long", &[&count, &s]),
            };
            let second = if missing {
                Some(text("overlay.shaders_missing").to_owned())
            } else {
                (behind != 0).then(|| format("overlay.shaders_behind", &[&thousands(behind)]))
            };
            (first, second)
        }
        Said::Behind(count) => (format("overlay.shaders_background", &[&thousands(count)]), None),
    };
    let row = |text: String, tone| Row { band: Band::Plain, spans: vec![Span { column: 0, text, tone }] };
    let columns = [Some(&first), second.as_ref()].into_iter().flatten().map(|t| display_width(t) as u16).max().unwrap_or(0);
    let tone = if matches!(said, Said::Behind(_)) { Tone::Dim } else { Tone::Text };
    let rows = std::iter::once(row(first, tone)).chain(second.map(|t| row(t, Tone::Dim))).collect();
    Panel { columns: columns.min(COLUMNS), rows }
}

/// The notice at its fullest, for the overlay's tests.
#[cfg(test)]
pub(crate) fn examples() -> Vec<(&'static str, Panel)> {
    let needed = |count, seconds, missing, behind| Said::Needed { count, seconds, missing, behind };
    [
        ("needed", needed(3, None, false, 0)),
        ("missing", needed(3, None, true, 1240)),
        ("long", needed(128, Some(12), false, 91_240)),
        ("background", Said::Behind(1240)),
    ]
    .map(|(name, said)| (name, panel(&said)))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks four times a second at a play in which the pipelines of `needs` (from, to, in ms) are
    /// needed; a picture is presented at each look but between `frozen`. What was said at each.
    fn played(needs: &[(u64, u64)], frozen: (u64, u64), until: u64, choice: Choice) -> Vec<(u64, Option<Said>, u64)> {
        let need = Need::new();
        let mut events: Vec<(u64, bool)> = needs.iter().flat_map(|&(a, b)| [(a, true), (b, false)]).collect();
        events.sort();
        let mut events = events.into_iter().peekable();
        let (mut notice, mut presents, mut out) = (Notice::default(), 0, Vec::new());
        for now in (0..=until).step_by(250) {
            while let Some((at, begins)) = events.next_if(|e| e.0 <= now) {
                if begins { need.begin(at * 1000) } else { need.end(at * 1000) }
            }
            presents += u64::from(now < frozen.0 || now >= frozen.1);
            let (needed, needed_us) = need.read(now * 1000);
            let ever = need.ever.load(Ordering::Relaxed);
            let (said, meter) = notice.step(Look { now, presents, needed, needed_us, ever, left_out: 0, waiting: needed }, choice);
            out.push((now, said, meter));
        }
        out
    }

    /// The first and the last look it showed at.
    fn shown(looks: &[(u64, Option<Said>, u64)]) -> Option<(u64, u64)> {
        let mut at = looks.iter().filter(|l| l.1.is_some()).map(|l| l.0);
        let first = at.next()?;
        Some((first, at.next_back().unwrap_or(first)))
    }

    const NEVER: (u64, u64) = (u64::MAX, u64::MAX);

    #[test]
    fn one_pipeline_is_told_of_once_it_lasts_and_for_a_second_and_a_half() {
        // From the first one on; it goes about a second after the last.
        assert_eq!(shown(&played(&[(1000, 4000)], NEVER, 9000, Choice::Needed)), Some((1250, 4750)));
        // A wait that ends between two looks is told of all the same, and does not flash.
        let looks = played(&[(1010, 1400)], NEVER, 9000, Choice::Needed);
        let (from, to) = shown(&looks).expect("shown");
        assert!(from <= 1500 && to - from >= STAYS && to - from <= STAYS + 500, "{from} {to}");
        assert!(matches!(looks.iter().find_map(|l| l.1), Some(Said::Needed { count: 1, seconds: None, missing: false, behind: 0 })));
    }

    #[test]
    fn what_is_made_in_a_moment_is_not_told_of() {
        assert_eq!(shown(&played(&[(1000, 1200)], NEVER, 5000, Choice::Needed)), None);
        // Pipelines made again from their files, 5 ms each, one after the other.
        let small: Vec<_> = (0..40).map(|n| (1000 + n * 100, 1005 + n * 100)).collect();
        assert_eq!(shown(&played(&small, NEVER, 9000, Choice::Needed)), None);
        // As many of 60 ms are a stutter.
        let long: Vec<_> = (0..40).map(|n| (1000 + n * 100, 1060 + n * 100)).collect();
        assert!(shown(&played(&long, NEVER, 9000, Choice::Needed)).is_some_and(|(from, to)| from <= 1500 && to >= 5000));
    }

    /// With every thread of the title waiting nothing is presented: it stays from the first
    /// picture after the wait on.
    #[test]
    fn after_a_freeze_it_stays_long_enough_to_be_read() {
        let looks = played(&[(1000, 3000)], (1000, 3000), 9000, Choice::Needed);
        let (_, to) = shown(&looks).expect("shown");
        assert!((3000 + STAYS - 250..=3000 + STAYS).contains(&to), "{to}");
    }

    #[test]
    fn a_long_one_says_for_how_long() {
        let looks = played(&[(1000, 9000), (2000, 7000)], NEVER, 12_000, Choice::Needed);
        let at = |t: u64| looks.iter().find(|l| l.0 == t).unwrap().1;
        assert!(matches!(at(5500), Some(Said::Needed { count: 2, seconds: None, .. })), "{:?}", at(5500));
        assert!(matches!(at(6500), Some(Said::Needed { count: 2, seconds: Some(5), .. })), "{:?}", at(6500));
        // What was said last stands until it goes.
        assert!(matches!(at(9500), Some(Said::Needed { count: 1, seconds: Some(7), .. })), "{:?}", at(9500));
    }

    #[test]
    fn the_choice_says_whether_and_the_background_only_where_asked() {
        assert_eq!(shown(&played(&[(1000, 4000)], NEVER, 6000, Choice::Off)), None);
        let background = |choice| {
            let mut notice = Notice::default();
            (0..8)
                .map(|n| notice.step(Look { now: n * 250, presents: n, waiting: if n < 6 { 1240 } else { 0 }, ..Look::default() }, choice))
                .collect::<Vec<_>>()
        };
        assert!(background(Choice::Needed).iter().all(|s| s.0.is_none()));
        assert_eq!(background(Choice::Always)[1..], [(Some(Said::Behind(1240)), 1240); 7]);
        // The meter's count does not go by the choice.
        assert!(background(Choice::Off)[1..].iter().all(|s| *s == (None, 1240)));
    }

    #[test]
    fn objects_are_missing_only_while_draws_are_left_out() {
        let mut notice = Notice::default();
        let missing: Vec<bool> = (0..16u64)
            .map(|n| {
                let look = Look { now: n * 250, presents: n, needed: 1, needed_us: n * 250_000, ever: 1, left_out: n.min(6), waiting: 11 };
                matches!(notice.step(look, Choice::Needed).0, Some(Said::Needed { missing: true, behind: 10, .. }))
            })
            .collect();
        // (looks 1 to 6 saw more of them; a second after the last it is no longer said)
        assert_eq!(missing, (0..16).map(|n| (1..10).contains(&n)).collect::<Vec<_>>());
    }

    #[test]
    fn needs_that_overlap_count_the_time_once() {
        let need = Need::new();
        need.begin(1_000);
        need.begin(2_000);
        assert_eq!(need.read(3_000), (2, 2_000));
        need.end(4_000);
        need.end(6_000);
        assert_eq!(need.read(9_000), (0, 5_000));
        // One end too many is none.
        need.end(9_500);
        need.begin(10_000);
        assert_eq!(need.read(10_500), (1, 5_500));
    }

    /// Each language's lines at their longest fit the notice.
    #[test]
    fn every_languages_lines_fit() {
        for file in ["de", "en", "es", "fr", "pl", "pt-BR", "tr", "zh-CN", "zh-TW"] {
            let path = format!("{}/../../locales/{file}.json", env!("CARGO_MANIFEST_DIR"));
            let all = std::fs::read_to_string(path).expect("the catalog");
            for key in ["needed", "needed_long", "missing", "behind", "background"] {
                let line = all.lines().find(|l| l.contains(&format!("\"overlay.shaders_{key}\""))).unwrap_or_else(|| panic!("{file}: {key}"));
                let text = line.split('"').nth(3).expect("a text").replace("{0}", "91,240").replace("{1}", "120");
                assert!(larp_core::i18n::display_width(&text) <= usize::from(COLUMNS), "{file}: {text}");
            }
        }
    }
}
