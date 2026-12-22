//! The progress file: which achievements are earned, when, and how far the others are.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::list::LIST;
use crate::request::Update;

/// The progress file's name, in the title's data folder.
pub const FILE: &str = "achievements.json";
/// The definitions' (names, descriptions), beside it.
pub const DEFINITIONS: &str = "achievement_definitions.json";

/// One achievement's state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Entry {
    pub earned: bool,
    /// Unix seconds; 0 while it is not earned.
    pub time: u64,
    /// Percent.
    pub percent: u8,
}

/// The states known, by the title's number for each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub entries: BTreeMap<u32, Entry>,
}

impl Progress {
    /// The file's states; none where there is no file or it cannot be read as one.
    pub fn load(file: &Path) -> Progress {
        std::fs::read(file).ok().and_then(|bytes| Progress::parse(&bytes)).unwrap_or_default()
    }

    /// [`Progress::load`] for a run that will write the file: one that cannot be read as states is
    /// put aside first (where to is told), not written over. An error: leave the file alone.
    pub fn open(file: &Path) -> std::io::Result<(Progress, Option<PathBuf>)> {
        open(file, Progress::parse)
    }

    /// A file's text as states; `None` if it is no JSON object.
    pub fn parse(bytes: &[u8]) -> Option<Progress> {
        let json: Value = serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).ok()?;
        let entries = json
            .as_object()?
            .iter()
            .filter_map(|(id, v)| {
                let id = id.parse().ok()?;
                let earned = v.get("earned").is_some_and(|e| e.as_bool().unwrap_or_else(|| e.as_u64() == Some(1)));
                let time = v.get("earned_time").and_then(Value::as_u64).unwrap_or(0);
                let percent = if earned { 100 } else { v.get("progress").and_then(Value::as_u64).unwrap_or(0).min(100) as u8 };
                Some((id, Entry { earned, time, percent }))
            })
            .collect();
        Some(Progress { entries })
    }

    pub fn text(&self) -> String {
        let map: Map<String, Value> = self
            .entries
            .iter()
            .map(|(id, e)| {
                let mut v = json!({ "earned": e.earned, "earned_time": e.time });
                if !e.earned {
                    v["progress"] = json!(e.percent);
                    v["max_progress"] = json!(100);
                }
                (id.to_string(), v)
            })
            .collect();
        serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_default() + "\n"
    }

    /// Takes `update`, at `now` (Unix seconds). What it changed: nothing for one known already
    /// (the title sends the earned ones again at every load), and an earned one stays earned.
    pub fn take(&mut self, update: Update, now: u64) -> Change {
        let e = self.entries.entry(update.id).or_default();
        if e.earned {
            Change::None
        } else if update.percent >= 100 {
            *e = Entry { earned: true, time: now, percent: 100 };
            Change::Earned
        } else if update.percent > e.percent {
            e.percent = update.percent;
            Change::Further
        } else {
            Change::None
        }
    }

    /// Writes the file whole or not at all (a file beside it, then put in its place).
    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        write_whole(file, self.text().as_bytes())
    }

    /// How many of the list's are earned, and their points.
    pub fn earned(&self) -> (usize, u32) {
        LIST.iter()
            .filter(|a| self.entries.get(&a.id).is_some_and(|e| e.earned))
            .fold((0, 0), |(n, points), a| (n + 1, points + u32::from(a.points)))
    }
}

/// What an update did to the states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    None,
    /// Not earned yet, but further than before.
    Further,
    Earned,
}

/// Writes the definitions beside the progress file in `folder`, where they are not there as
/// they should be: names and descriptions in the languages the list has, by Steam's names for
/// them.
pub fn write_definitions(folder: &Path) -> std::io::Result<()> {
    let rows: Vec<Value> = LIST
        .iter()
        .map(|a| {
            json!({
                "name": a.id.to_string(),
                "displayName": { "english": a.name, "brazilian": a.name_pt },
                "description": { "english": a.about.en, "brazilian": a.about.pt, "spanish": a.about.es },
                "hidden": u8::from(a.secret),
            })
        })
        .collect();
    let text = serde_json::to_string_pretty(&rows).unwrap_or_default() + "\n";
    let file = folder.join(DEFINITIONS);
    if std::fs::read_to_string(&file).is_ok_and(|now| now == text) {
        return Ok(());
    }
    write_whole(&file, text.as_bytes())
}

/// The file as `parse` reads it, and where it was put aside if that could not read it. Nothing
/// where there is no file or it is blank.
pub(crate) fn open<T: Default>(file: &Path, parse: fn(&[u8]) -> Option<T>) -> std::io::Result<(T, Option<PathBuf>)> {
    let bytes = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((T::default(), None)),
        Err(e) => return Err(e),
    };
    if let Some(read) = parse(&bytes) {
        return Ok((read, None));
    }
    if bytes.iter().all(|b| *b == 0 || b.is_ascii_whitespace()) {
        return Ok((T::default(), None));
    }
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let aside = (1..)
        .map(|n| file.with_file_name(if n == 1 { format!("{name}.unreadable") } else { format!("{name}.unreadable{n}") }))
        .find(|p| !p.exists())
        .unwrap_or_default();
    std::fs::rename(file, &aside)?;
    Ok((T::default(), Some(aside)))
}

pub(crate) fn write_whole(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let temp: PathBuf = file.with_file_name(name);
    let written = (|| {
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&temp, file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("larp-achievements-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn an_achievement_is_earned_once_and_keeps_its_time() {
        let mut p = Progress::default();
        assert_eq!(p.take(Update { id: 2, percent: 30 }, 5), Change::Further);
        assert_eq!(p.take(Update { id: 2, percent: 10 }, 6), Change::None, "progress does not go back");
        assert_eq!(p.take(Update { id: 2, percent: 100 }, 7), Change::Earned);
        assert_eq!(p.take(Update { id: 2, percent: 100 }, 99), Change::None, "sent again at the next load");
        assert_eq!(p.take(Update { id: 2, percent: 0 }, 99), Change::None);
        assert_eq!(p.entries[&2], Entry { earned: true, time: 7, percent: 100 });
    }

    #[test]
    fn the_file_reads_back_as_written() {
        let d = folder("roundtrip");
        let mut p = Progress::default();
        p.take(Update { id: 1, percent: 100 }, 1_766_361_600);
        p.take(Update { id: 55, percent: 40 }, 1);
        // A number the list does not know is kept all the same.
        p.take(Update { id: 900, percent: 100 }, 2);
        let file = d.join("a").join(FILE);
        p.save(&file).unwrap();
        assert_eq!(Progress::load(&file), p);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "no file left beside it");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_file_of_a_steam_emulator_is_read_and_a_broken_one_is_none() {
        let p = Progress::parse(br#"{"1":{"earned":1,"earned_time":9},"2":{"earned":false,"progress":25,"max_progress":100},"x":{"earned":true}}"#).unwrap();
        assert_eq!(p.entries.len(), 2);
        assert!(p.entries[&1].earned && p.entries[&2].percent == 25);
        assert!(Progress::parse(b"").is_none() && Progress::parse(b"[1]").is_none());
        assert_eq!(Progress::load(Path::new("Z:\\none\\achievements.json")), Progress::default());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_put_aside_and_not_written_over() {
        let d = folder("aside");
        std::fs::create_dir_all(&d).unwrap();
        let file = d.join(FILE);
        assert_eq!(Progress::open(&file).unwrap(), (Progress::default(), None));
        for (text, kept) in [("{\"1\": {\"earned\": tr", "achievements.json.unreadable"), ("other", "achievements.json.unreadable2")] {
            std::fs::write(&file, text).unwrap();
            let (p, aside) = Progress::open(&file).unwrap();
            assert_eq!((p, aside.as_deref()), (Progress::default(), Some(d.join(kept).as_path())));
            assert_eq!(std::fs::read_to_string(d.join(kept)).unwrap(), text);
            assert!(!file.exists());
        }
        std::fs::write(&file, [0; 8]).unwrap();
        assert_eq!(Progress::open(&file).unwrap(), (Progress::default(), None), "nothing in it to keep");
        std::fs::write(&file, r#"{"1":{"earned":true,"earned_time":5}}"#).unwrap();
        let (p, aside) = Progress::open(&file).unwrap();
        assert!(p.entries[&1].earned && aside.is_none() && file.is_file());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_definitions_name_every_achievement() {
        let d = folder("definitions");
        write_definitions(&d).unwrap();
        let rows: Value = serde_json::from_slice(&std::fs::read(d.join(DEFINITIONS)).unwrap()).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), LIST.len());
        std::fs::remove_dir_all(d).unwrap();
    }
}
