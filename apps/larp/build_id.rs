//! What `larp.exe` and the launcher say they are built from: used by the build
//! scripts of both.

use std::path::Path;
use std::process::Command;

/// `LUMEGX_BUILD`: the version (`VERSION`) and the commit this is built from,
/// for the log, the crash records and the launcher, which tells by it whether
/// `larp.exe` and itself are of one release. "commit unknown" where there is no git
/// or no checkout. Changes not committed do not show.
pub fn set() {
    println!("cargo:rerun-if-changed=../larp/build_id.rs");
    println!("cargo:rerun-if-changed=../../VERSION");
    let version = std::fs::read_to_string("../../VERSION").unwrap_or_default();
    let version = version.lines().next().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("unknown");
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()).filter(|t| !t.is_empty())
    };
    let commit = git(&["rev-parse", "--short=12", "HEAD"]);
    // Written at every commit, checkout and reset (`HEAD` itself only names the branch).
    if commit.is_some()
        && let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|p| Path::new(p).is_file())
    {
        println!("cargo:rerun-if-changed={log}");
    }
    let commit = commit.as_deref().unwrap_or("unknown");
    println!("cargo:rustc-env=LUMEGX_BUILD=LumeGX {version} (commit {commit})");
}
