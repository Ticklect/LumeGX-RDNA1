//! Same-volume updates. Only release-owned paths enter a transaction.
//! Neither saves, user INIs, mods nor downloaded dependencies are copied.
use crate::{
    paths::{self, Root},
    update::{self, Progress, Release},
};
use anyhow::{Context, bail, ensure};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
type Result<T> = anyhow::Result<T>;
const SHADERS: &str = "bin/shader-replace";
const FILES: &[&str] = &[
    "LEIA-ME.txt",
    "LICENSE",
    "LumeGX Launcher.exe",
    "controls.example.ini",
    "vcruntime140.dll",
    "bin/msvcp140.dll",
    "bin/vcruntime140.dll",
    "bin/vcruntime140_1.dll",
    SHADERS,
    "bin/larp.exe",
    "VERSION",
];
const STORE: &str = "Vista-backups";
fn plain(p: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(p)?.file_attributes() & 0x400 == 0,
        "Link: {}",
        p.display()
    );
    Ok(())
}
fn copy(src: &Path, to: &Path) -> Result<()> {
    plain(src)?;
    if src.is_dir() {
        fs::create_dir_all(to)?;
        for f in fs::read_dir(src)? {
            let f = f?;
            copy(&f.path(), &to.join(f.file_name()))?
        }
    } else {
        if let Some(dir) = to.parent() {
            fs::create_dir_all(dir)?
        }
        fs::copy(src, to)?;
        ensure!(
            larp_net::sha256_file(src)? == larp_net::sha256_file(to)?,
            "SHA-256 · {}",
            src.display()
        );
    }
    Ok(())
}
fn inventory(dir: &Path) -> Result<Vec<(String, String)>> {
    fn collect(base: &Path, p: &Path, items: &mut Vec<(String, String)>) -> Result<()> {
        plain(p)?;
        if p.is_dir() {
            for child in fs::read_dir(p)? {
                collect(base, &child?.path(), items)?
            }
        } else {
            let rel = p
                .strip_prefix(base)?
                .to_str()
                .context("Backup path")?
                .to_owned();
            items.push((rel, larp_net::sha256_file(p)?));
        }
        Ok(())
    }
    let mut items = Vec::new();
    collect(dir, dir, &mut items)?;
    items.sort();
    Ok(items)
}
fn seal(dir: &Path) -> Result<()> {
    let path = dir.with_file_name("SHA256.json");
    fs::write(path, serde_json::to_vec(&inventory(dir)?)?)?;
    Ok(())
}
fn verify_snapshot(dir: &Path) -> Result<()> {
    let path = dir.with_file_name("SHA256.json");
    let original: Vec<(String, String)> = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(original == inventory(dir)?, "Backup · SHA-256");
    Ok(())
}

fn validate(src: &Path, version: &str) -> Result<()> {
    plain(src)?;
    plain(&src.join("bin"))?;
    ensure!(
        fs::read_to_string(src.join("VERSION"))?.trim() == version
            && update::from_tag(version).is_some(),
        "VERSION"
    );
    ensure!(src.join("bin/larp.exe").metadata()?.len() > 0, "larp.exe");
    ensure!(
        src.join(SHADERS).is_dir() && fs::read_dir(src.join(SHADERS))?.next().is_some(),
        "shader-replace"
    );
    Ok(())
}
fn stamp() -> Result<String> {
    Ok(format!(
        "{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos(),
        std::process::id()
    ))
}
fn storage(root: &Path) -> Result<PathBuf> {
    let s = root.join(STORE);
    fs::create_dir_all(&s)?;
    plain(&s)?;
    Ok(s)
}
pub fn previous(root: &Root, vista: bool) -> Option<Release> {
    let store = root.dir.join(STORE);
    plain(&store).ok()?;
    let mut backups: Vec<_> = fs::read_dir(store)
        .ok()?
        .flatten()
        .map(|f| f.path())
        .collect();
    backups.sort();
    backups.into_iter().rev().find_map(|dir| {
        plain(&dir).ok()?;
        let kind = if vista { "vista" } else { "port" };
        let current = if vista { update::VISTA } else { &root.version };
        if fs::read_to_string(dir.join(kind)).ok()?.trim() != current {
            return None;
        }
        let path = dir.join("files");
        let ver = fs::read_to_string(path.join("VERSION")).ok()?;
        if !dir.join("SHA256.json").is_file() {
            return None;
        }
        let mut rel = update::from_tag(ver.trim())?;
        if vista {
            if !path.join("Vista.exe").is_file() {
                return None;
            }
        } else {
            validate(&path, ver.trim()).ok()?
        }
        rel.vista = vista;
        rel.restore = Some(path);
        Some(rel)
    })
}
fn port(
    root: &Root,
    src: &Path,
    version: &str,
    work: &Path,
    interrupt: Option<usize>,
) -> Result<()> {
    validate(src, version)?;
    validate(&root.dir, &root.version)?;
    let new = work.join("new");
    let old = work.join("old");
    let snapshot = storage(&root.dir)?.join(stamp()?);
    let backup = snapshot.join("files");
    for &f in FILES {
        let from = src.join(f);
        if from.try_exists()? {
            ensure!(from.is_dir() == (f == SHADERS), "{}", f);
            copy(&from, &new.join(f))?
        }
        let dest = root.dir.join(f);
        if dest.try_exists()? {
            ensure!(dest.is_dir() == (f == SHADERS), "{}", f);
            copy(&dest, &backup.join(f))?
        }
    }
    validate(&backup, &root.version)?;
    seal(&backup)?;
    validate(&new, version)?;
    fs::create_dir_all(old.join("bin"))?;
    fs::write(snapshot.join("port"), version)?;
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    let apply = (|| -> Result<()> {
        for (i, &f) in FILES.iter().enumerate() {
            if interrupt == Some(i) {
                bail!("interrupted")
            }
            let dest = root.dir.join(f);
            let next = new.join(f);
            if dest.try_exists()? {
                let prev = old.join(f);
                fs::rename(&dest, &prev).with_context(|| f)?;
                moves.push((prev, dest.clone()));
            }
            if next.try_exists()? {
                fs::rename(&next, &dest).with_context(|| f)?;
                moves.push((dest, next));
            }
        }
        validate(&root.dir, version)
    })();
    if let Err(error) = apply {
        let mut failed = false;
        for (src, dst) in moves.iter().rev() {
            if fs::rename(src, dst).is_err() {
                failed = true
            }
        }
        if failed {
            bail!("{error:#} · Recovery: {}", backup.display())
        }
        let _ = fs::remove_file(snapshot.join("port"));
        return Err(error);
    }
    Ok(())
}
fn vista(root: &Root, src: &Path, version: &str, work: &Path, me: &Path) -> Result<()> {
    ensure!(
        me.parent() == Some(root.dir.as_path())
            && me.file_name().is_some_and(|s| !s
                .to_string_lossy()
                .eq_ignore_ascii_case(paths::LAUNCHER_EXE)),
        "Vista.exe"
    );
    ensure!(src.is_file() && src.metadata()?.len() > 0, "Vista.exe");
    let next = work.join("next.exe");
    copy(src, &next)?;
    let snapshot = storage(&root.dir)?.join(stamp()?);
    let backup = snapshot.join("files");
    fs::create_dir_all(&backup)?;
    copy(me, &backup.join("Vista.exe"))?;
    fs::write(backup.join("VERSION"), update::VISTA)?;
    seal(&backup)?;
    fs::write(snapshot.join("vista"), version)?;
    let old = work.join("previous.exe");
    fs::rename(me, &old)?;
    if let Err(err) = fs::rename(next, me) {
        fs::rename(old, me)?;
        return Err(err.into());
    }
    Ok(())
}
fn verify(file: &Path, sum: &str) -> Result<()> {
    let want = sum
        .trim_start_matches('\u{feff}')
        .split_whitespace()
        .next()
        .unwrap_or_default();
    ensure!(
        want.len() == 64 && larp_net::sha256_file(file)?.eq_ignore_ascii_case(want),
        "SHA-256"
    );
    Ok(())
}
pub fn install(root: &Root, r: &Release, progress: &Progress) -> Result<()> {
    ensure!(!paths::game_running(), "Close the game first");
    ensure!(root.packaged && r.ready, "LumeGX");
    let store = storage(&root.dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.join("update.lock"))?;
    lock.try_lock().context("Update in progress")?;
    let work = store.join(format!("tmp-{}", stamp()?));
    fs::create_dir(&work)?;
    let say = |s: String| {
        if let Ok(mut p) = progress.lock() {
            *p = s
        }
    };
    let result = (|| -> Result<()> {
        let src = if let Some(path) = &r.restore {
            ensure!(
                previous(root, r.vista).as_ref() == Some(r),
                "Backup changed"
            );
            verify_snapshot(path)?;
            if r.vista {
                path.join("Vista.exe")
            } else {
                path.clone()
            }
        } else {
            ensure!(!r.vista || update::PUBLISHER.is_some(), "Vista");
            ensure!(
                r.newer(if r.vista {
                    update::VISTA
                } else {
                    &root.version
                }),
                "VERSION"
            );
            let file = work.join("package");
            larp_net::download(&r.zip_url(), &file, |n, total| {
                say(format!(
                    "{} / {} MB",
                    n >> 20,
                    total.unwrap_or(r.bytes) >> 20
                ))
            })?;
            say("SHA-256".into());
            verify(&file, &larp_net::text(&format!("{}.sha256", r.zip_url()))?)?;
            if r.vista {
                file
            } else {
                let x = work.join("package-files");
                larp_net::unzip(&file, &x, &[])?;
                validate(&x, &r.version_text())?;
                for dir in [&x, &x.join("bin")] {
                    for entry in fs::read_dir(dir)? {
                        let p = entry?.path();
                        let rel = p.strip_prefix(&x)?.to_string_lossy().replace('\\', "/");
                        ensure!(
                            rel == "bin" || FILES.contains(&rel.as_str()),
                            "Unsupported package: {}",
                            rel
                        );
                    }
                }
                x
            }
        };
        say("Backup".into());
        ensure!(!paths::game_running(), "Close the game first");
        if r.vista {
            vista(
                root,
                &src,
                &r.version_text(),
                &work,
                &std::env::current_exe()?,
            )
        } else {
            port(root, &src, &r.version_text(), &work, None)
        }
    })();
    if result.is_ok() || !work.join("old").exists() && !work.join("previous.exe").exists() {
        let _ = fs::remove_dir_all(&work);
    }
    result
}

/// At the start: the work folders (`tmp-*`) that earlier updates left in the backups' folder.
/// An update ends by removing its own, but the launcher it replaced was still running then, and
/// its file cannot be removed while it runs; the removal stops there and leaves the rest, the
/// downloaded package and its unpacked copy included (some 80 MB). The backups themselves are
/// kept. Nothing is removed while an update holds the lock, nor when the folder's own files are
/// not whole (a failed update's work folder may still hold them).
pub fn tidy(root: &Root) {
    let store = root.dir.join(STORE);
    if !root.packaged || plain(&store).is_err() || validate(&root.dir, &root.version).is_err() {
        return;
    }
    let Ok(lock) = fs::OpenOptions::new().create(true).truncate(false).write(true).open(store.join("update.lock")) else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(&store) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if e.file_name().to_string_lossy().starts_with("tmp-") && plain(&path).is_ok() && path.is_dir() {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new() -> Result<Self> {
            let path = std::env::temp_dir().join(format!("vista-test-{}", stamp()?));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
        fn package(&self, name: &str, v: &str) -> Result<PathBuf> {
            let dir = self.0.join(name);
            fs::create_dir_all(dir.join(SHADERS))?;
            fs::write(dir.join("VERSION"), v)?;
            fs::write(dir.join("bin/larp.exe"), v)?;
            fs::write(dir.join(SHADERS).join(v), v)?;
            Ok(dir)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn changing_port_then_restoring_preserves_user_files() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("installed", "1.0.7")?;
        let next = t.package("update", "1.0.8-beta.1")?;
        fs::write(next.join("controls.example.ini"), "new")?;
        fs::write(next.join("launcher.ini"), "should not be copied")?;
        for f in [
            "launcher.ini",
            "controls.ini",
            "data/save",
            "mods/menu",
            "bin/fsr/test",
            "Vista.exe",
        ] {
            let p = dir.join(f);
            fs::create_dir_all(p.parent().unwrap())?;
            fs::write(p, "local")?;
        }
        port(
            &Root::at(&dir),
            &next,
            "1.0.8-beta.1",
            &t.0.join("step1"),
            None,
        )?;
        let root = Root::at(&dir);
        assert_eq!(root.version, "1.0.8-beta.1");
        assert!(!dir.join(SHADERS).join("1.0.7").exists());
        let old = previous(&root, false).unwrap();
        let backup = old.restore.unwrap();
        verify_snapshot(&backup)?;
        assert!(!backup.join("data").exists());
        assert!(!backup.join("launcher.ini").exists());
        port(&root, &backup, "1.0.7", &t.0.join("step2"), None)?;
        assert_eq!(fs::read_to_string(dir.join("bin/larp.exe"))?, "1.0.7");
        assert!(dir.join(SHADERS).join("1.0.7").is_file());
        assert!(!dir.join("controls.example.ini").exists());
        for f in [
            "launcher.ini",
            "controls.ini",
            "data/save",
            "mods/menu",
            "bin/fsr/test",
            "Vista.exe",
        ] {
            assert_eq!(fs::read_to_string(dir.join(f))?, "local")
        }
        Ok(())
    }
    #[test]
    fn failed_commit_restores_original_files() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("current", "1.0.7")?;
        let src = t.package("new", "1.0.8")?;
        let root = Root::at(&dir);
        assert!(
            port(
                &root,
                &src,
                "1.0.8",
                &t.0.join("step"),
                Some(FILES.len() - 1)
            )
            .is_err()
        );
        validate(&dir, "1.0.7")?;
        assert_eq!(fs::read_to_string(dir.join("bin/larp.exe"))?, "1.0.7");
        assert!(dir.join(SHADERS).join("1.0.7").is_file());
        Ok(())
    }
    #[test]
    fn inconsistent_package_cannot_replace_files() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("current", "1.0.7")?;
        let src = t.package("wrong", "1.0.9")?;
        assert!(port(&Root::at(&dir), &src, "1.0.8", &t.0.join("step"), None).is_err());
        validate(&dir, "1.0.7")
    }
    #[test]
    fn work_folders_left_by_updates_go_and_backups_stay() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("game", "1.0.8")?;
        let store = dir.join(STORE);
        let left = |name: &str| -> Result<PathBuf> {
            let p = store.join(name);
            fs::create_dir_all(p.join("old"))?;
            fs::write(p.join("old").join("LumeGX Launcher.exe"), "old launcher")?;
            fs::write(p.join("package"), "zip")?;
            Ok(p)
        };
        let work = left("tmp-1-2")?;
        let backup = store.join("1-2").join("files");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("VERSION"), "1.0.7")?;
        // While an update holds the lock: kept.
        let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(store.join("update.lock"))?;
        lock.try_lock()?;
        tidy(&Root::at(&dir));
        assert!(work.exists());
        drop(lock);
        tidy(&Root::at(&dir));
        assert!(!work.exists());
        assert!(backup.join("VERSION").is_file());
        // The folder not whole (no larp.exe): a failed update's work folder is kept.
        let work = left("tmp-3-4")?;
        fs::remove_file(dir.join("bin/larp.exe"))?;
        fs::write(dir.join("bin/x"), "")?;
        let mut root = Root::at(&dir);
        root.packaged = true;
        tidy(&root);
        assert!(work.exists());
        Ok(())
    }
    #[test]
    fn damaged_backup_is_rejected() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("backup", "1.0.7")?;
        seal(&dir)?;
        fs::write(dir.join("bin/larp.exe"), "broken")?;
        assert!(verify_snapshot(&dir).is_err());
        Ok(())
    }

    #[test]
    fn bad_checksum_stops_install() -> Result<()> {
        let t = Sandbox::new()?;
        let file = t.0.join("test");
        fs::write(&file, "test")?;
        let sha = larp_net::sha256_file(&file)?;
        verify(&file, &format!("{sha}  test"))?;
        fs::write(&file, "changed")?;
        assert!(verify(&file, &sha).is_err());
        Ok(())
    }
    #[test]
    fn independent_vista_swap_preserves_engine() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("current", "1.0.7")?;
        let me = dir.join("Vista.exe");
        fs::write(&me, "old")?;
        let src = t.0.join("download");
        fs::write(&src, "new")?;
        vista(&Root::at(&dir), &src, "3.0.1", &t.0.join("swap"), &me)?;
        assert_eq!(fs::read_to_string(me)?, "new");
        validate(&dir, "1.0.7")?;
        Ok(())
    }
    #[test]
    #[ignore = "explicit network test with isolated test data"]
    fn github_beta_update_and_restore() -> Result<()> {
        let t = Sandbox::new()?;
        let dir = t.package("current", "1.0.7")?;
        let cat = update::catalog(false, true)?;
        let rel = cat
            .history
            .iter()
            .find(|r| r.tag == "v1.0.8-beta.2")
            .context("beta")?;
        let status = Progress::default();
        install(&Root::at(&dir), rel, &status)?;
        validate(&dir, "1.0.8-beta.2")?;
        let root = Root::at(&dir);
        let back = previous(&root, false).context("backup")?;
        install(&root, &back, &status)?;
        validate(&dir, "1.0.7")?;
        assert_eq!(fs::read_to_string(dir.join("bin/larp.exe"))?, "1.0.7");
        Ok(())
    }
}

