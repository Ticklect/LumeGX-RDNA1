//! The title's achievements, kept and shown here.
//!
//! The title unlocks one by an update request to Xbox Live, whose body its services library
//! hands to `XUserGetTokenAndSignatureAsync` to be signed (`modules::xuser`). There is no
//! service here and the call fails as it always did; what the body says is kept
//! ([`larp_achievements`]) in `achievements.json` beside the saves, and shown over the game.
//! The title sends every achievement a save has each time the save is loaded, so what was
//! earned before this was kept is found again at the next load.
//!
//! All of it happens on one thread of its own, asleep but for an update and, once a minute, to
//! write down how long this run has lasted ([`Sessions`]): the title's threads only copy the few
//! numbers of a request into its queue.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use larp_achievements::progress::{Change, write_definitions};
use larp_achievements::{Progress, Sessions, Update, is_achievements, updates};

use crate::settings::popup::{self, Shown};

/// How long a popup stays.
const STAYS: Duration = Duration::from_secs(6);
/// The same for a gold or platinum one.
const SPECIAL_STAYS: Duration = Duration::from_secs(8);
/// The first achievements ever kept most likely come from a save played before: the title
/// sends them one every two or three seconds. They are held until none came for this long, to
/// be shown as one popup.
const SETTLES: Duration = Duration::from_secs(5);
/// How often the time of this run is written down: a run that is cut off loses no more.
const NOTED: Duration = Duration::from_secs(60);
/// More than this many waiting are shown as one popup with their count.
const APART: usize = 2;
/// A popup the game had no picture to show on (it was loading) is tried again after this long.
const AGAIN: Duration = Duration::from_secs(1);

static QUEUE: OnceLock<Sender<Update>> = OnceLock::new();

/// Starts keeping the title's achievements in `folder` (its data folder).
///
/// `LARP_ACHIEVEMENT_POPUP=0` shows none (they are kept all the same) and
/// `LARP_ACHIEVEMENT_SOUND=0` shows them without a sound; `LARP_ACHIEVEMENT_PLACE` and
/// `LARP_ACHIEVEMENT_SIZE` say where and how big ([`popup::Style`]);
/// `LARP_ACHIEVEMENT_TEST=1,14` shows these at the start, and keeps nothing of them.
pub fn start(folder: &Path) {
    let folder = folder.to_path_buf();
    let on = |name| std::env::var_os(name).is_none_or(|v| v.to_string_lossy().trim() != "0");
    let (popups, sound) = (on("LARP_ACHIEVEMENT_POPUP"), on("LARP_ACHIEVEMENT_SOUND"));
    let named = |name| std::env::var(name).map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
    popup::set_style(popup::Style::of(&named("LARP_ACHIEVEMENT_PLACE"), &named("LARP_ACHIEVEMENT_SIZE")));
    let samples: Vec<u32> = std::env::var("LARP_ACHIEVEMENT_TEST")
        .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_default();
    let (send, receive) = channel();
    if QUEUE.set(send).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("achievements".into()).spawn(move || {
        larp_core::stack::commit();
        if let Err(e) = write_definitions(&folder) {
            tracing::warn!(error = %e, "achievements: the definitions were not written");
        }
        keep(&receive, &folder, popups, sound, samples);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "achievements: no thread, none is kept");
    }
}

/// A request of the title's to `url` with the `size` bytes at `body`: kept if it updates
/// achievements.
pub(crate) fn asked(url: &str, body: *const std::ffi::c_void, size: usize) {
    if !is_achievements(url) || body.is_null() || size == 0 {
        return;
    }
    // SAFETY: the title passes `size` readable bytes, for the length of the call.
    let body = unsafe { std::slice::from_raw_parts(body.cast::<u8>(), size) };
    let found = updates(body);
    if found.is_empty() {
        // Said with its text: a form not known would lose achievements without a word.
        tracing::warn!(body = %String::from_utf8_lossy(&body[..size.min(400)]), "achievements: an update that was not understood");
    }
    if let Some(queue) = QUEUE.get() {
        for update in found {
            let _ = queue.send(update);
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn stays(shown: Shown) -> Duration {
    if shown.special() { SPECIAL_STAYS } else { STAYS }
}

/// What is waiting to be shown, and when the next look at it is due.
struct Popups {
    on: bool,
    waiting: VecDeque<u32>,
    /// Until when the popup shown stays.
    shown: Option<Instant>,
    /// Nothing was kept before this run: the first ones are gathered ([`SETTLES`]).
    first: bool,
    /// Until when they are.
    settles: Option<Instant>,
    /// One that could not be shown yet.
    again: Option<Shown>,
}

impl Popups {
    fn earned(&mut self, id: u32, now: Instant) {
        if !self.on {
            return;
        }
        self.waiting.push_back(id);
        if self.first {
            self.settles = Some(now + SETTLES);
        }
    }

    /// When something is to be done next.
    fn due(&self) -> Option<Instant> {
        self.shown.or(self.settles)
    }

    /// The popup to show at `now`, if one is due: the next one waiting, or their count where
    /// they are too many to be shown one by one.
    fn next(&mut self, now: Instant) -> Option<Shown> {
        if self.shown.is_some_and(|until| now < until) || self.settles.is_some_and(|until| now < until) {
            return None;
        }
        self.shown = None;
        self.settles = None;
        if let Some(shown) = self.again.take() {
            self.shown = Some(now + stays(shown));
            return Some(shown);
        }
        let next = self.waiting.pop_front()?;
        // The first popup ends the gathering.
        let from_save = std::mem::take(&mut self.first);
        let count = 1 + self.waiting.len();
        let shown = if count > APART || (from_save && count > 1) {
            self.waiting.clear();
            Shown::Many { count, from_save }
        } else {
            Shown::One(next)
        };
        self.shown = Some(now + stays(shown));
        Some(shown)
    }

    /// `shown` was not: it is the next one, a little later.
    fn not_shown(&mut self, shown: Shown, now: Instant) {
        self.again = Some(shown);
        self.shown = None;
        self.settles = Some(now + AGAIN);
    }
}

/// The time of this run, written down every [`NOTED`].
struct Clock {
    /// None: the file there could not be read, and is left alone.
    file: Option<PathBuf>,
    sessions: Sessions,
    next: Instant,
}

impl Clock {
    fn start(file: PathBuf) -> Clock {
        let (mut sessions, file) = opened(Sessions::open(&file), file);
        sessions.begin(now());
        Clock { file, sessions, next: Instant::now() + NOTED }
    }

    fn look(&mut self) {
        if Instant::now() < self.next {
            return;
        }
        self.next = Instant::now() + NOTED;
        self.sessions.going_on(now());
        if let Some(file) = &self.file
            && let Err(e) = self.sessions.save(file)
        {
            tracing::debug!(error = %e, "sessions: not written");
        }
    }
}

/// What a file's opening gave, and the file if it may be written.
fn opened<T: Default>(read: std::io::Result<(T, Option<PathBuf>)>, file: PathBuf) -> (T, Option<PathBuf>) {
    match read {
        Ok((read, aside)) => {
            if let Some(aside) = aside {
                tracing::warn!(file = %file.display(), aside = %aside.display(), "achievements: a file that could not be read was put aside");
            }
            (read, Some(file))
        }
        Err(e) => {
            tracing::warn!(error = %e, file = %file.display(), "achievements: the file could not be opened, so this run does not write it");
            (T::default(), None)
        }
    }
}

fn keep(updates: &Receiver<Update>, folder: &Path, on: bool, sound: bool, samples: Vec<u32>) {
    let file = folder.join(larp_achievements::FILE);
    let mut clock = Clock::start(folder.join(larp_achievements::sessions::FILE));
    let (mut progress, writes) = opened(Progress::open(&file), file.clone());
    let (earned, points) = progress.earned();
    tracing::info!(earned, points, file = %file.display(), "achievements: kept on this PC");
    let first = progress.entries.values().all(|e| !e.earned);
    let mut popups = Popups { on, waiting: VecDeque::new(), shown: None, first: first && samples.is_empty(), settles: None, again: None };
    for id in samples {
        popups.earned(id, Instant::now());
    }
    let mut unsaved = false;
    loop {
        clock.look();
        let update = if popups.shown.is_none() && popups.settles.is_none() && !popups.waiting.is_empty() {
            None
        } else {
            let until = popups.due().map_or(clock.next, |due| due.min(clock.next));
            match updates.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(update) => Some(update),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        if let Some(update) = update {
            let change = progress.take(update, now());
            tracing::debug!(id = update.id, percent = update.percent, ?change, "achievements: update");
            if change != Change::None {
                unsaved = true;
            }
            if change == Change::Earned {
                let name = larp_achievements::by_id(update.id).map_or("not in the list", |a| a.name);
                tracing::info!(id = update.id, name, "achievements: unlocked");
                popups.earned(update.id, Instant::now());
            }
            if unsaved && writes.is_some() {
                // One that could not be written is tried again with the next.
                match progress.save(&file) {
                    Ok(()) => unsaved = false,
                    Err(e) => tracing::warn!(error = %e, file = %file.display(), "achievements: not written"),
                }
            }
        }
        let was = popups.shown;
        match popups.next(Instant::now()) {
            Some(shown) => {
                if !popup::show(shown, sound) {
                    popups.not_shown(shown, Instant::now());
                }
            }
            None if was.is_some() && popups.shown.is_none() => popup::hide(),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn popups(first: bool) -> Popups {
        Popups { on: true, waiting: VecDeque::new(), shown: None, first, settles: None, again: None }
    }

    #[test]
    fn one_unlocked_is_shown_at_once_and_the_next_after_it() {
        let (mut p, t) = (popups(false), Instant::now());
        p.earned(4, t);
        assert_eq!(p.next(t), Some(Shown::One(4)));
        p.earned(5, t + Duration::from_secs(1));
        assert_eq!(p.next(t + Duration::from_secs(1)), None, "the first one still shows");
        assert_eq!(p.next(t + STAYS), Some(Shown::One(5)));
        assert_eq!(p.next(t + STAYS + STAYS), None);
        assert!(p.shown.is_none() && p.due().is_none(), "asleep until the next");
    }

    #[test]
    fn the_first_ones_ever_are_gathered_into_one() {
        let (mut p, t) = (popups(true), Instant::now());
        assert_eq!(p.next(t), None, "an update that unlocks nothing does not end the gathering");
        for n in 0..9 {
            let at = t + Duration::from_secs(3 * n);
            p.earned(n as u32 + 1, at);
            assert_eq!(p.next(at), None);
        }
        let end = t + Duration::from_secs(24) + SETTLES;
        assert_eq!(p.next(end), Some(Shown::Many { count: 9, from_save: true }));
        // From then on each is shown as it comes.
        p.earned(20, end + STAYS);
        assert_eq!(p.next(end + STAYS), Some(Shown::One(20)));
    }

    #[test]
    fn a_first_one_alone_is_shown_by_its_name() {
        let (mut p, t) = (popups(true), Instant::now());
        p.earned(1, t);
        assert_eq!(p.next(t), None);
        assert_eq!(p.next(t + SETTLES), Some(Shown::One(1)));
        p.earned(2, t + SETTLES + STAYS);
        assert_eq!(p.next(t + SETTLES + STAYS), Some(Shown::One(2)), "gathering is over");
    }

    #[test]
    fn many_waiting_are_shown_as_their_count() {
        let (mut p, t) = (popups(false), Instant::now());
        p.earned(1, t);
        p.next(t);
        for id in 2..6 {
            p.earned(id, t);
        }
        assert_eq!(p.next(t + STAYS), Some(Shown::Many { count: 4, from_save: false }));
    }

    #[test]
    fn one_that_could_not_be_shown_comes_again_before_the_others() {
        let (mut p, t) = (popups(false), Instant::now());
        p.earned(4, t);
        p.earned(5, t);
        assert_eq!(p.next(t), Some(Shown::One(4)));
        p.not_shown(Shown::One(4), t);
        assert_eq!((p.next(t), p.due()), (None, Some(t + AGAIN)));
        assert_eq!(p.next(t + AGAIN), Some(Shown::One(4)));
        assert_eq!(p.next(t + AGAIN + STAYS), Some(Shown::One(5)));
    }

    #[test]
    fn a_gold_one_stays_longer() {
        let (mut p, t) = (popups(false), Instant::now());
        p.earned(13, t);
        p.earned(1, t);
        assert_eq!(p.next(t), Some(Shown::One(13)));
        assert_eq!(p.next(t + STAYS), None);
        assert_eq!(p.next(t + SPECIAL_STAYS), Some(Shown::One(1)));
    }

    #[test]
    fn popups_turned_off_show_none() {
        let mut p = popups(false);
        p.on = false;
        p.earned(1, Instant::now());
        assert_eq!(p.next(Instant::now()), None);
    }

    /// What the title's library writes, taken through the queue to the file.
    #[test]
    fn an_update_reaches_the_file() {
        let folder = std::env::temp_dir().join(format!("larp-achievements-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file = folder.join(larp_achievements::FILE);
        let (send, receive) = channel();
        let to = folder.clone();
        let thread = std::thread::spawn(move || keep(&receive, &to, false, false, Vec::new()));
        for update in updates(br#"{"achievements":[{"id":"2","percentComplete":"100"},{"id":"14","percentComplete":"12"}]}"#) {
            send.send(update).unwrap();
        }
        drop(send);
        thread.join().unwrap();
        let kept = Progress::load(&file);
        assert!(kept.entries[&2].earned && kept.entries[&2].time > 1_700_000_000);
        assert_eq!(kept.entries[&14].percent, 12);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
