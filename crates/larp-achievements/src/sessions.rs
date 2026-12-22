//! When the title was played: a start and an end for each run, in `sessions.json` beside the
//! achievements. Steam counts the hours of a shortcut started from it, and nothing of the days;
//! this counts every run, however it was started.

use std::path::Path;

use serde_json::{Value, json};

use crate::progress::write_whole;

/// The file's name, in the title's data folder.
pub const FILE: &str = "sessions.json";
/// Runs shorter than this are not kept: one that ended at its start was not a time of play.
const SHORT: u64 = 60;
/// The runs kept one by one; the time of older ones is kept as a sum.
const KEPT: usize = 400;

/// The seconds between two notes of a run (one a minute) past which the PC slept, or its clock
/// was set: nobody played meanwhile.
const GAP: u64 = 300;

/// The runs, the oldest first, in Unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sessions {
    /// The seconds of runs no longer kept one by one.
    pub before: u64,
    pub list: Vec<(u64, u64)>,
}

impl Sessions {
    /// The file's runs; none where there is no file or it cannot be read as one.
    pub fn load(file: &Path) -> Sessions {
        std::fs::read(file).ok().and_then(|bytes| Sessions::parse(&bytes)).unwrap_or_default()
    }

    /// [`Sessions::load`] for a run that will write the file (see [`crate::Progress::open`]).
    pub fn open(file: &Path) -> std::io::Result<(Sessions, Option<std::path::PathBuf>)> {
        crate::progress::open(file, Sessions::parse)
    }

    pub fn parse(bytes: &[u8]) -> Option<Sessions> {
        let json: Value = serde_json::from_slice(bytes).ok()?;
        let list = json.get("sessions")?.as_array()?;
        let list = list.iter().filter_map(|s| Some((s.get(0)?.as_u64()?, s.get(1)?.as_u64()?))).filter(|(from, to)| to >= from).collect();
        Some(Sessions { before: json.get("before").and_then(Value::as_u64).unwrap_or(0), list })
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let list: Vec<Value> = self.list.iter().map(|&(from, to)| json!([from, to])).collect();
        write_whole(file, format!("{}\n", json!({ "before": self.before, "sessions": list })).as_bytes())
    }

    /// Opens a run at `now`. The one before is dropped if it was too short.
    pub fn begin(&mut self, now: u64) {
        self.list.retain(|(from, to)| to - from >= SHORT);
        while self.list.len() >= KEPT {
            let (from, to) = self.list.remove(0);
            self.before += to - from;
        }
        self.list.push((now, now));
    }

    /// The open run goes on until `now` (never back: the clock may be set). After a long gap
    /// another one starts at `now`.
    pub fn going_on(&mut self, now: u64) {
        if self.list.last().is_some_and(|&(_, to)| now.saturating_sub(to) > GAP) {
            self.begin(now);
        } else if let Some((from, to)) = self.list.last_mut() {
            *to = now.max(*to).max(*from);
        }
    }

    /// The minutes played in all, to the nearest one.
    pub fn minutes(&self) -> u64 {
        (self.before + self.list.iter().map(|(from, to)| to - from).sum::<u64>() + 30) / 60
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The open run noted every minute until `until`.
    fn play(s: &mut Sessions, until: u64) {
        let mut at = s.list.last().unwrap().1;
        while at < until {
            at = (at + 60).min(until);
            s.going_on(at);
        }
    }

    #[test]
    fn a_night_asleep_is_not_played() {
        let mut s = Sessions::default();
        s.begin(1000);
        play(&mut s, 4600);
        s.going_on(4600 + 8 * 3600);
        play(&mut s, 4600 + 8 * 3600 + 1800);
        assert_eq!((s.list.len(), s.minutes()), (2, 90));
    }

    #[test]
    fn a_run_goes_on_and_a_short_one_is_dropped_at_the_next() {
        let mut s = Sessions::default();
        s.begin(1000);
        s.going_on(1030);
        assert_eq!(s.list, [(1000, 1030)]);
        s.begin(2000);
        assert_eq!(s.list, [(2000, 2000)], "30 seconds are no time of play");
        play(&mut s, 2600);
        s.going_on(100);
        assert_eq!(s.list, [(2000, 2600)], "a clock set back takes nothing away");
        s.begin(9000);
        play(&mut s, 9000 + 3600);
        assert_eq!((s.list.len(), s.minutes()), (2, 70));
        assert_eq!(Sessions { before: 0, list: vec![(0, 282)] }.minutes(), 5);
    }

    #[test]
    fn old_runs_keep_their_time() {
        let mut s = Sessions::default();
        for n in 0..KEPT as u64 + 50 {
            s.begin(n * 10_000);
            play(&mut s, n * 10_000 + 600);
        }
        assert_eq!(s.list.len(), KEPT);
        assert_eq!(s.minutes(), (KEPT as u64 + 50) * 10);
    }

    #[test]
    fn the_file_reads_back_and_a_broken_one_is_none() {
        let file = std::env::temp_dir().join(format!("larp-sessions-{}.json", std::process::id()));
        let s = Sessions { before: 5, list: vec![(1, 100), (200, 900)] };
        s.save(&file).unwrap();
        assert_eq!(Sessions::load(&file), s);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(Sessions::load(&file), Sessions::default());
        assert!(Sessions::parse(b"[]").is_none() && Sessions::parse(b"{").is_none());
        assert_eq!(Sessions::parse(br#"{"sessions":[[5,1],["a",2],[1,2]]}"#).unwrap().list, [(1, 2)]);
    }
}
