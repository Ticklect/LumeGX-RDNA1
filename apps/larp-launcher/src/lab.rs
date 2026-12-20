//! The Lab, retired. It installed and ran one fixed build of SonicRaT's engine (2d0f590), for
//! LumeGX 1.0.7 and 1.0.8 only, from a zip on the release of a developer who has left the project.
//! Nothing installs or starts it now. What stays is a way home for those who played it: their
//! progress in `Vista-Lab\SonicRaT-2d0f590` copied into the official saves ([`progress`]), with a
//! backup kept, and those backups restored.
use crate::paths::Root;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// The revision of SonicRaT's engine the Lab installed (also how the feed knows its fork).
pub const REV: &str = "2d0f5907cdf52a08c047a23086387227fb162093";

/// The Lab's copy of the game: its engine, and the saves played with it.
pub fn home(root: &Root) -> PathBuf {
    root.dir.join("Vista-Lab").join("SonicRaT-2d0f590")
}

/// Whether there is anything of the Lab left here to bring home: its copy, or backups made by
/// a transfer.
pub fn left(root: &Root) -> bool {
    home(root).join("revision").is_file() || progress::backups(root).is_dir()
}

fn plain(p: &Path) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(p)?;
    ensure!(m.file_attributes() & 0x400 == 0, "Link: {}", p.display());
    Ok(m)
}
fn copy_file(from: &Path, to: &Path) -> Result<()> {
    ensure!(plain(from)?.is_file(), "Not a file");
    fs::create_dir_all(to.parent().context("Path")?)?;
    let mut dst = fs::File::create_new(to)?;
    std::io::copy(&mut fs::File::open(from)?, &mut dst)?;
    Ok(())
}

#[path = "progress.rs"]
pub mod progress;
