//! Settings files set aside: each kept beside itself as `<name>.oldN.ini`, for `larp settings`
//! and for the launcher's reset.

use std::path::{Path, PathBuf};

/// A name beside `path` that is not taken yet, for its old text.
pub fn free_name(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    (1..)
        .map(|n| path.with_file_name(format!("{stem}.old{n}.ini")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.with_extension("ini.old"))
}

/// The files of `paths` that are there renamed to free names beside them, all of them or none:
/// where one cannot be (another program holds it), the ones before it get their names back.
/// The new names, or which file could not be renamed and why.
pub fn set_aside(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut done: Vec<(&Path, PathBuf)> = Vec::new();
    for path in paths {
        let to = free_name(path);
        match std::fs::rename(path, &to) {
            Ok(()) => done.push((path, to)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                for (was, now) in done {
                    let _ = std::fs::rename(now, was);
                }
                return Err(format!("{}: {e}", path.display()));
            }
        }
    }
    Ok(done.into_iter().map(|(_, to)| to).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_are_set_aside_or_none() {
        let dir = std::env::temp_dir().join(format!("larp-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        let (a, b, none) = (dir.join("a.ini"), dir.join("b.ini"), dir.join("none.ini"));
        std::fs::write(&a, "a").expect("written");
        std::fs::write(&b, "b").expect("written");
        std::fs::write(dir.join("a.old1.ini"), "older").expect("written");
        let paths = [a.clone(), none, b.clone()];
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Read by another program that lets nobody rename it.
            let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&b).expect("open");
            let e = set_aside(&paths).expect_err("held");
            assert!(e.contains("b.ini"), "{e}");
            assert!(a.is_file() && b.is_file() && !dir.join("a.old2.ini").exists());
            drop(held);
        }
        assert_eq!(set_aside(&paths).expect("done"), [dir.join("a.old2.ini"), dir.join("b.old1.ini")]);
        assert!(!a.exists() && !b.exists());
        assert_eq!(std::fs::read_to_string(dir.join("a.old1.ini")).expect("kept"), "older");
        assert_eq!(std::fs::read_to_string(dir.join("a.old2.ini")).expect("kept"), "a");
        let _ = std::fs::remove_dir_all(dir);
    }
}
