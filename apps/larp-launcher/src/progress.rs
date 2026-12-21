//! Manual, offline save transfer. The confirmation binds both snapshots, including
//! every blob digest, so a change while the dialog is open invalidates the plan.
use super::{REV, copy_file, home, plain};
use crate::paths::{self, Root};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const TITLE: &str = "7952987A";
const BAD: &str = "XGameSave";
const SETTINGS: &str = "SettingsProfileSettings";
#[derive(PartialEq, Eq, Debug, Clone)]
struct Slot {
    folder: String,
    generation: u64,
    files: BTreeMap<String, String>,
}
#[derive(PartialEq, Eq, Debug, Clone)]
struct Snapshot {
    provider: PathBuf,
    slots: BTreeMap<String, Slot>,
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    ensure!(plain(dir)?.is_dir(), BAD);
    fs::read_dir(dir)?
        .map(|e| {
            let path = e?.path();
            plain(&path)?;
            Ok(path)
        })
        .collect()
}
fn name(path: &Path) -> Result<&str> {
    path.file_name().and_then(|s| s.to_str()).context(BAD)
}
fn only(dir: &Path) -> Result<PathBuf> {
    let mut list = entries(dir)?;
    ensure!(list.len() == 1, BAD);
    list.pop().context(BAD)
}

fn parse_manifest(file: &Path) -> Result<(String, usize)> {
    ensure!(plain(file)?.len() <= 65536, BAD);
    let bytes = fs::read(file)?;
    let mut rest = bytes.as_slice();
    let mut strings = Vec::new();
    while !rest.is_empty() {
        let (size, tail) = rest.split_first_chunk::<4>().context(BAD)?;
        let n = u32::from_le_bytes(*size) as usize;
        strings.push(std::str::from_utf8(tail.get(..n).context(BAD)?)?);
        rest = &tail[n..];
    }
    ensure!(
        strings.len() >= 3 && strings[2..].iter().all(|n| !n.is_empty()),
        BAD
    );
    Ok((strings[0].to_owned(), strings.len() - 2))
}
fn save_slot(id: &str) -> bool {
    id.strip_prefix("SARC")
        .is_some_and(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
}
fn folder(id: &str) -> String {
    // Same FNV-1a naming as the port for these ASCII containers.
    let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{id}~{hash:016x}")
}
fn snapshot(saves: &Path) -> Result<Snapshot> {
    let user = only(saves)?;
    ensure!(
        name(&user)?.len() == 16 && name(&user)?.bytes().all(|c| c.is_ascii_hexdigit()),
        BAD
    );
    let dir = only(&user)?;
    let guid = name(&dir)?;
    ensure!(
        guid.len() == 36
            && guid
                .bytes()
                .enumerate()
                .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }),
        BAD
    );
    let provider = dir.strip_prefix(saves)?.to_owned();
    let mut slots = BTreeMap::new();
    for path in entries(&dir)? {
        let version = only(&path)?;
        let generation = name(&version)?
            .strip_prefix('v')
            .context(BAD)?
            .parse::<u64>()?;
        ensure!(name(&version)? == format!("v{generation}"), BAD);
        let all = entries(&version)?;
        let (id, blobs) = parse_manifest(&version.join("manifest"))?;
        ensure!(save_slot(&id) || id == "Player" || id == SETTINGS, BAD);
        let folder = folder(&id);
        ensure!(name(&path)? == folder && all.len() == blobs + 1, BAD);
        let mut files = BTreeMap::new();
        for f in (0..blobs).map(|i| i.to_string()).chain(["manifest".into()]) {
            let item = version.join(&f);
            let meta = plain(&item)?;
            ensure!(meta.is_file() && meta.len() > 0, BAD);
            files.insert(f, larp_net::sha256_file(&item)?);
        }
        slots.insert(
            id,
            Slot {
                folder,
                generation,
                files,
            },
        );
    }
    ensure!(slots.keys().any(|id| save_slot(id)), BAD);
    Ok(Snapshot { provider, slots })
}

fn saves(dir: &Path) -> Result<PathBuf> {
    let data = dir.join("data");
    plain(&data)?;
    let title = data.join(TITLE);
    plain(&title)?;
    Ok(title.join("saves"))
}
pub fn backups(root: &Root) -> PathBuf {
    root.dir.join("Vista-Lab").join("Backups")
}

fn last_backup(root: &Root) -> Result<PathBuf> {
    let mut dirs = entries(&backups(root))?;
    dirs.retain(|d| d.is_dir() && d.join("saves").is_dir() && d.join("complete").is_file());
    dirs.into_iter().max().context("Backups")
}

#[derive(PartialEq, Eq, Debug)]
pub struct Plan {
    pub restore: bool,
    source: PathBuf,
    target: PathBuf,
    original: Snapshot,
    incoming: Snapshot,
    merged: Snapshot,
}
impl Plan {
    pub fn changes(&self) -> Vec<&str> {
        self.merged
            .slots
            .iter()
            .filter(|(k, v)| self.original.slots.get(*k) != Some(*v))
            .map(|(k, _)| k.as_str())
            .collect()
    }
    pub fn describe(&self, id: &str) -> String {
        let Some(new) = self.merged.slots.get(id) else {
            return id.into();
        };
        match self.original.slots.get(id) {
            Some(old) => format!("{id}  v{} → v{}", old.generation, new.generation),
            None => format!("+ {id}  v{}", new.generation),
        }
    }
    pub fn newer_official(&self) -> bool {
        self.changes().iter().any(|&id| {
            self.original
                .slots
                .get(id)
                .is_some_and(|s| s.generation >= self.merged.slots[id].generation)
        })
    }
    pub fn unchanged(&self) -> bool {
        self.original == self.merged
    }
    pub fn backup_name(&self) -> Result<&str> {
        name(self.source.parent().context(BAD)?)
    }
}

pub fn prepare(root: &Root, restore: bool) -> Result<Plan> {
    // Any packaged LumeGX: the saves are the game's own, whichever port version made them, and
    // the Lab's game version (1.0.7 or 1.0.8) no longer has to match the one here.
    ensure!(root.packaged && !paths::game_running(), "LumeGX");
    plain(&root.dir)?;
    plain(&root.dir.join("Vista-Lab"))?;
    let target = saves(&root.dir)?;
    let original = snapshot(&target)?;
    let source = if restore {
        last_backup(root)?.join("saves")
    } else {
        let trial = home(root);
        plain(&trial)?;
        let revision = trial.join("revision");
        ensure!(
            plain(&revision)?.len() == REV.len() as u64 && fs::read_to_string(revision)? == REV,
            "SonicRaT"
        );
        saves(&trial)?
    };
    let incoming = snapshot(&source)?;
    ensure!(original.provider == incoming.provider, BAD);
    let mut merged = original.clone();
    if restore {
        merged = incoming.clone();
    } else {
        for (id, slot) in &incoming.slots {
            if id != SETTINGS && original.slots.get(id).is_none_or(|s| s.files != slot.files) {
                merged.slots.insert(id.clone(), slot.clone());
            }
        }
    }
    Ok(Plan {
        restore,
        source,
        target,
        original,
        incoming,
        merged,
    })
}

fn stage(plan: &Plan, ready: &Path) -> Result<()> {
    fs::create_dir(ready)?;
    for (id, slot) in &plan.merged.slots {
        let from = if plan.original.slots.get(id) == Some(slot) {
            &plan.target
        } else {
            &plan.source
        };
        let rel = plan
            .merged
            .provider
            .join(&slot.folder)
            .join(format!("v{}", slot.generation));
        for file in slot.files.keys() {
            let dst = ready.join(&rel).join(file);
            copy_file(&from.join(&rel).join(file), &dst)?;
            fs::File::options().write(true).open(dst)?.sync_all()?;
        }
    }
    ensure!(snapshot(ready)? == plan.merged, "SHA-256");
    Ok(())
}

fn swap(target: &Path, ready: &Path, backup: &Path) -> Result<()> {
    // The old tree becomes the backup by same-volume rename. Never delete it.
    fs::rename(target, backup)?;
    if let Err(e) = fs::rename(ready, target) {
        fs::rename(backup, target)
            .with_context(|| format!("{} → {}", backup.display(), target.display()))?;
        return Err(e.into());
    }
    Ok(())
}
pub fn apply(root: &Root, plan: &Plan) -> Result<PathBuf> {
    ensure!(
        !plan.unchanged() && &prepare(root, plan.restore)? == plan,
        BAD
    );
    let base = backups(root);
    if !base.try_exists()? {
        fs::create_dir(&base)?;
    }
    plain(&base)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(base.join("transfer.lock"))?;
    lock.try_lock()?;
    let serial = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let dir = base.join(format!("{serial}-{}", paths::stamp_now()));
    fs::create_dir(&dir)?;
    let ready = dir.join("incoming");
    let backup = dir.join("saves");
    stage(plan, &ready)?;
    ensure!(
        &prepare(root, plan.restore)? == plan && !paths::game_running(),
        BAD
    );
    fs::File::create_new(dir.join("complete"))?.sync_all()?;
    swap(&plan.target, &ready, &backup)?;
    Ok(dir)
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const PROFILE: &str = "0000000000000001/00000000-0000-0000-0000-000000000001";
    fn slot(base: &Path, id: &str, generation: u64, value: &str) -> Result<()> {
        let dir = base
            .join("data")
            .join(TITLE)
            .join("saves")
            .join(PROFILE)
            .join(folder(id))
            .join(format!("v{generation}"));
        fs::create_dir_all(&dir)?;
        let mut manifest = Vec::new();
        for field in [id, "", "content", "metadata"] {
            manifest.extend_from_slice(&(field.len() as u32).to_le_bytes());
            manifest.extend_from_slice(field.as_bytes());
        }
        fs::write(dir.join("manifest"), manifest)?;
        fs::write(dir.join("0"), value)?;
        fs::write(dir.join("1"), "test")?;
        Ok(())
    }
    pub(crate) fn populate(root: &Root) -> Result<()> {
        let trial = home(root);
        fs::create_dir_all(&trial)?;
        fs::write(trial.join("revision"), REV)?;
        slot(&root.dir, "SARC0015", 8, "official")?;
        slot(&root.dir, "SARC0001", 2, "keep")?;
        slot(&root.dir, SETTINGS, 3, "user settings")?;
        slot(&trial, "SARC0015", 11, "new")?;
        slot(&trial, "SARC0002", 1, "new slot")?;
        slot(&trial, SETTINGS, 4, "other")?;
        Ok(())
    }
    struct Example(Root);
    impl Drop for Example {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.dir);
        }
    }
    fn fixture() -> Result<Example> {
        let dir = std::env::temp_dir().join(format!(
            "vista-save-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&dir)?;
        fs::create_dir_all(dir.join("bin"))?;
        fs::write(dir.join("bin").join("larp.exe"), "fixture")?;
        // A version the Lab never ran on: the transfer brings its saves home all the same.
        fs::write(dir.join("VERSION"), "1.0.9")?;
        let ex = Example(Root::at(&dir));
        populate(&ex.0)?;
        Ok(ex)
    }
    #[test]
    fn backup_transfer_and_restore_round_trip() -> Result<()> {
        let ex = fixture()?;
        let r = &ex.0;
        let p = prepare(r, false)?;
        assert_eq!(p.changes(), ["SARC0002", "SARC0015"]);
        assert_eq!(p.describe("SARC0015"), "SARC0015  v8 → v11");
        assert!(!p.newer_official());
        let backup = apply(r, &p)?;
        assert_eq!(snapshot(&backup.join("saves"))?, p.original);
        assert_eq!(snapshot(&p.target)?, p.merged);
        assert_eq!(snapshot(&p.source)?, p.incoming);
        assert_eq!(p.merged.slots[SETTINGS], p.original.slots[SETTINGS]);
        assert_eq!(p.merged.slots["SARC0001"], p.original.slots["SARC0001"]);
        assert!(prepare(r, false)?.unchanged());
        let undo = prepare(r, true)?;
        let before_undo = apply(r, &undo)?;
        assert_eq!(snapshot(&p.target)?, p.original);
        assert_eq!(snapshot(&before_undo.join("saves"))?, p.merged);
        Ok(())
    }
    #[test]
    fn refuses_changed_save_on_either_side_after_confirmation() -> Result<()> {
        for trial in [true, false] {
            let ex = fixture()?;
            let p = prepare(&ex.0, false)?;
            let dir = if trial { &p.source } else { &p.target };
            fs::write(
                dir.join(PROFILE).join(folder("SARC0015")).join(if trial {
                    "v11/0"
                } else {
                    "v8/0"
                }),
                "changed",
            )?;
            let before = snapshot(&p.target)?;
            assert!(apply(&ex.0, &p).is_err());
            assert_eq!(snapshot(&p.target)?, before);
            assert!(!backups(&ex.0).exists());
        }
        Ok(())
    }
    #[test]
    fn missing_blob_or_invalid_manifest_blocks_transfer() -> Result<()> {
        let ex = fixture()?;
        let p = prepare(&ex.0, false)?;
        let dir = p.source.join(PROFILE).join(folder("SARC0015")).join("v11");
        fs::remove_file(dir.join("1"))?;
        assert!(prepare(&ex.0, false).is_err());
        fs::write(dir.join("1"), "valid")?;
        fs::write(dir.join("manifest"), [0xff; 4])?;
        assert!(prepare(&ex.0, false).is_err());
        assert_eq!(snapshot(&p.target)?, p.original);
        Ok(())
    }
    #[test]
    fn refuses_mismatched_profile() -> Result<()> {
        let ex = fixture()?;
        let p = prepare(&ex.0, false)?;
        fs::rename(
            p.source.join("0000000000000001"),
            p.source.join("0000000000000002"),
        )?;
        assert!(prepare(&ex.0, false).is_err());
        Ok(())
    }
    #[test]
    fn failed_swap_puts_back_live_saves() -> Result<()> {
        let ex = fixture()?;
        let target = saves(&ex.0.dir)?;
        let before = snapshot(&target)?;
        assert!(swap(&target, &ex.0.dir.join("missing"), &ex.0.dir.join("old")).is_err());
        assert_eq!(snapshot(&target)?, before);
        Ok(())
    }
    #[test]
    fn warns_about_divergent_official_slots() -> Result<()> {
        let ex = fixture()?;
        slot(&ex.0.dir, "Player", 4, "official")?;
        slot(&home(&ex.0), "Player", 4, "diverged")?;
        assert!(prepare(&ex.0, false)?.newer_official());
        Ok(())
    }
}
