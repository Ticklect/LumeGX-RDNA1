//! Where MFG Unlocker's `winmm.dll` is looked for: by the game's start, which
//! loads it, and by the launcher, which says when it is asked for and absent.

use std::path::{Path, PathBuf};

/// The files looked for, in order; `bin` is `larp.exe`'s folder.
pub fn places(bin: &Path) -> Vec<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    [Some(bin.to_path_buf()), bin.parent().map(Path::to_path_buf)]
        .into_iter()
        .chain([local.as_ref().map(|l| l.join("larp")), local.as_ref().map(|l| l.join("darner"))])
        .flatten()
        .map(|d| d.join("mfg").join("winmm.dll"))
        .collect()
}

/// The first of [`places`] that is there.
pub fn find(bin: &Path) -> Option<PathBuf> {
    places(bin).into_iter().find(|p| p.is_file())
}
