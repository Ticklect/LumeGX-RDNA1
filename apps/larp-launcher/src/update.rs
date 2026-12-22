//! Only canonical numeric releases from the project or the publisher pinned at build time.
use crate::paths::LAUNCHER_EXE;
use crate::paths::{RELEASE_API, RELEASE_DOWNLOAD, RELEASE_LATEST, Root};
use anyhow::{Context, ensure};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const VISTA: &str = "3.1.1";
/// Vista's own update channel: this project's repository (the engine's too) unless a build
/// pins another one (`VISTA_RELEASE_REPO`). What it offers is an executable for every player, so
/// it stays where the engine's updates come from.
pub const PUBLISHER: Option<&str> = match option_env!("VISTA_RELEASE_REPO") {
    Some(repo) => Some(repo),
    None => Some("gabztoo/LumeGX-RDNA1"),
};
/// With a branch named here (`VISTA_RELEASE_BRANCH`), the launcher takes only the publisher's
/// releases made from it (GitHub's `target_commitish`), for a repository that also keeps others.
/// Any branch unless a build names one: each channel already takes only its own file.
pub const PUBLISHER_BRANCH: Option<&str> = match option_env!("VISTA_RELEASE_BRANCH") {
    Some(branch) if !branch.is_empty() => Some(branch),
    _ => None,
};
pub type Progress = std::sync::Arc<std::sync::Mutex<String>>;
type Base = (u32, u32, u32);
type Rank = (Base, Option<u32>);

pub fn version_of(text: &str) -> Option<Base> {
    let mut p = text
        .trim()
        .strip_prefix('v')
        .unwrap_or(text.trim())
        .split('.');
    let result = (
        p.next()?.parse().ok()?,
        p.next()?.parse().ok()?,
        p.next()?.parse().ok()?,
    );
    p.next().is_none().then_some(result)
}
fn parse(s: &str) -> Option<Rank> {
    let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
    let (base, beta) = match s.split_once("-beta.") {
        Some((base, n)) => {
            let b = n.parse::<u32>().ok()?;
            if b == 0 || b.to_string() != n {
                return None;
            }
            (base, Some(b))
        }
        None => (s, None),
    };
    let v = version_of(base)?;
    (format!("{}.{}.{}", v.0, v.1, v.2) == base).then_some((v, beta))
}
fn rank(v: Rank) -> (Base, bool, u32) {
    (v.0, v.1.is_none(), v.1.unwrap_or(0))
}
pub fn newer_stable(installed: &str, stable: Base) -> bool {
    parse(installed).is_some_and(|v| rank((stable, None)) > rank(v))
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Base,
    pub tag: String,
    pub vista: bool,
    pub restore: Option<PathBuf>,
    pub date: String,
    pub body: String,
    pub bytes: u64,
    pub ready: bool,
}
impl Release {
    pub fn version_text(&self) -> String {
        self.tag.trim_start_matches('v').to_owned()
    }
    pub fn name(&self) -> String {
        if self.vista {
            format!("LumeGX-Vista-{}.exe", self.version_text())
        } else {
            format!("LumeGX-{}.zip", self.version_text())
        }
    }
    pub fn zip_url(&self) -> String {
        let base = if self.vista {
            format!(
                "https://github.com/{}/releases/download",
                PUBLISHER.unwrap_or_default()
            )
        } else {
            RELEASE_DOWNLOAD.to_string()
        };
        format!("{base}/{}/{}", self.tag, self.name())
    }
    pub fn beta(&self) -> bool {
        self.tag.contains("-beta.")
    }
    pub fn newer(&self, installed: &str) -> bool {
        parse(installed)
            .zip(parse(&self.tag))
            .is_some_and(|(a, b)| rank(b) > rank(a))
    }
}
pub fn from_tag(tag: &str) -> Option<Release> {
    let (version, _) = parse(tag)?;
    Some(Release {
        version,
        tag: tag.trim().into(),
        vista: false,
        restore: None,
        date: String::new(),
        body: String::new(),
        bytes: 0,
        ready: true,
    })
}
pub fn release_of_tag(tag: &str) -> Option<Release> {
    from_tag(tag).filter(|r| !r.beta())
}
#[derive(Default)]
pub struct Catalog {
    pub history: Vec<Release>,
    pub fallback: bool,
}
impl Catalog {
    pub fn candidate(&self, beta: bool) -> Option<&Release> {
        self.history.iter().find(|r| beta || !r.beta())
    }
}
/// The engine's repository.
const ENGINE: &str = "gabztoo/LumeGX-RDNA1";

/// In the shared repository Vista's tags are 3.x and up, the engine's below.
fn own_channel(r: &Release, vista: bool) -> bool {
    (r.version.0 >= 3) == vista
}

fn decode(json: &str, vista: bool, branch: Option<&str>) -> anyhow::Result<Catalog> {
    let data: Vec<Value> = serde_json::from_str(json)?;
    let mut history = Vec::new();
    for row in data {
        if row["draft"] == true {
            continue;
        }
        if let Some(branch) = branch
            && row["target_commitish"].as_str() != Some(branch)
        {
            continue;
        }
        let Some(mut item) = row["tag_name"].as_str().and_then(from_tag) else {
            continue;
        };
        if item.beta() != (row["prerelease"] == true) {
            continue;
        }
        item.vista = vista;
        item.date = row["published_at"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(10)
            .collect();
        item.body = row["body"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(30000)
            .collect();
        let assets = row["assets"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let name = item.name();
        item.bytes = assets
            .iter()
            .find(|a| a["name"] == name)
            .and_then(|a| a["size"].as_u64())
            .unwrap_or_default();
        let checksum = format!("{name}.sha256");
        item.ready = item.bytes > 0 && assets.iter().any(|a| a["name"] == checksum);
        // One repository for both channels: a Vista release lacks the engine's zip and an
        // engine release lacks Vista's exe; neither is listed in the other channel.
        let other_channel = assets.iter().any(|a| {
            a["name"].as_str().is_some_and(|n| n.starts_with("LumeGX-Vista-") && n.ends_with(".exe"))
        });
        if item.bytes == 0 && (vista || other_channel) {
            continue;
        }
        history.push(item);
    }
    // In the shared repository, whatever files a release has so far (see `own_channel`).
    if branch.is_none() && PUBLISHER == Some(ENGINE) {
        history.retain(|r| own_channel(r, vista));
    }
    history.sort_by_key(|r| std::cmp::Reverse(parse(&r.tag).map(rank)));
    ensure!(!history.is_empty(), "GitHub · no compatible releases");
    Ok(Catalog {
        history,
        fallback: false,
    })
}
pub fn catalog(vista: bool, beta: bool) -> anyhow::Result<Catalog> {
    let repo = if vista {
        PUBLISHER.context("Vista · offline")?
    } else {
        ENGINE
    };
    let result = larp_net::text(&format!(
        "https://api.github.com/repos/{repo}/releases?per_page=30"
    ))
    .and_then(|s| decode(&s, vista, if vista { PUBLISHER_BRANCH } else { None }));
    // The public feed says nothing of a release's branch: with one pinned, there is no fallback.
    if vista && PUBLISHER_BRANCH.is_some() {
        return result;
    }
    result.or_else(|err| public_feed(repo, vista, beta).map_err(|_| err))
}
// Atom provides the release list without the API's request budget. Only
// include stable versions up to the independently confirmed latest redirect.
fn atom(xml: &str, stable: Option<Release>, vista: bool) -> Catalog {
    let mut history = Vec::new();
    for entry in xml.split("<entry>").skip(1) {
        let Some(id) = entry
            .split_once("<id>")
            .and_then(|(_, s)| s.split_once("</id>"))
            .map(|(s, _)| s)
        else {
            continue;
        };
        let Some(mut item) = id.rsplit('/').next().and_then(from_tag) else {
            continue;
        };
        if !item.beta() && !stable.as_ref().is_some_and(|s| item.version <= s.version) {
            continue;
        }
        item.vista = vista;
        item.ready = false;
        item.date = entry
            .split_once("<updated>")
            .map(|(_, s)| s.chars().take(10).collect())
            .unwrap_or_default();
        history.push(item);
    }
    if let Some(mut r) = stable
        && !history.iter().any(|v| v.tag == r.tag)
    {
        r.vista = vista;
        r.ready = false;
        history.push(r)
    }
    history.sort_by_key(|r| std::cmp::Reverse(parse(&r.tag).map(rank)));
    Catalog {
        history,
        fallback: true,
    }
}
fn public_feed(repo: &str, vista: bool, beta: bool) -> anyhow::Result<Catalog> {
    let base = format!("https://github.com/{repo}/releases");
    let stable = larp_net::location(&format!("{base}/latest"))
        .ok()
        .and_then(|url| {
            url.trim_end_matches('/')
                .rsplit('/')
                .next()
                .and_then(release_of_tag)
        });
    let xml = larp_net::text(&format!("{base}.atom"));
    if beta {
        ensure!(xml.is_ok(), "GitHub · beta feed")
    }
    let mut feed = atom(&xml.unwrap_or_default(), stable, vista);
    // The feed has no file lists.
    feed.history.retain(|r| own_channel(r, vista));
    let r = feed
        .history
        .iter_mut()
        .find(|r| beta || !r.beta())
        .context("GitHub · releases")?;
    let url = r.zip_url();
    r.ready = larp_net::text(&format!("{url}.sha256"))
        .ok()
        .and_then(|s| {
            s.trim_start_matches('\u{feff}')
                .split_whitespace()
                .next()
                .map(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .unwrap_or(false);
    Ok(feed)
}

pub fn latest() -> anyhow::Result<Option<Release>> {
    if let Ok(url) = larp_net::location(RELEASE_LATEST)
        && let Some(r) = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .and_then(release_of_tag)
        && own_channel(&r, false)
    {
        return Ok(Some(r));
    }
    // GitHub's latest is a launcher's release, or there was no answer: the engine's own list.
    if let Ok(list) = catalog(false, false) {
        return Ok(list.candidate(false).cloned());
    }
    let data: Value = serde_json::from_str(&larp_net::text(RELEASE_API)?)?;
    Ok(data["tag_name"].as_str().and_then(release_of_tag).filter(|r| own_channel(r, false)))
}
pub fn install(root: &Root, release: &Release, progress: &Progress) -> anyhow::Result<()> {
    crate::recovery::install(root, release, progress)
}

pub fn old_path(exe: &Path) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(".old");
    PathBuf::from(s)
}

/// At the start: what an update left (the previous launcher renamed) and what the PowerShell
/// launcher's folders kept after updates (they only add files), which antivirus programs flag.
pub fn tidy(root: &Root) {
    let me = root.dir.join(LAUNCHER_EXE);
    let _ = std::fs::remove_file(old_path(&me));
    crate::recovery::tidy(root);
    if root.packaged && me.is_file() {
        for leftover in ["launcher.ps1", "install-deps.ps1", "install-deps.cmd"] {
            let _ = std::fs::remove_file(root.dir.join(leftover));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_and_the_engine_update_from_the_same_repository() {
        // Unless the build itself names another.
        if option_env!("VISTA_RELEASE_REPO").is_none() {
            let base = format!("https://github.com/{}/releases/download", PUBLISHER.unwrap());
            assert_eq!(base, RELEASE_DOWNLOAD);
        }
        if option_env!("VISTA_RELEASE_BRANCH").is_none() {
            assert_eq!(PUBLISHER_BRANCH, None);
        }
    }

    #[test]
    fn the_launcher_takes_only_releases_from_its_branch() {
        let json = r#"[
            {"tag_name":"v3.2.0","target_commitish":"community-builds","assets":[{"name":"LumeGX-Vista-3.2.0.exe","size":20},{"name":"LumeGX-Vista-3.2.0.exe.sha256"}]},
            {"tag_name":"v3.1.5","target_commitish":"launcher","assets":[{"name":"LumeGX-Vista-3.1.5.exe","size":20},{"name":"LumeGX-Vista-3.1.5.exe.sha256"}]}
        ]"#;
        let c = decode(json, true, Some("launcher")).unwrap();
        assert_eq!(c.history.len(), 1);
        assert_eq!(c.history[0].tag, "v3.1.5");
        assert!(decode(json, true, Some("nowhere")).is_err());
        assert_eq!(decode(json, true, None).unwrap().history.len(), 2);
    }

    #[test]
    fn a_vista_release_with_only_the_old_lab_zip_is_not_listed() {
        // The Lab is retired: its zip no longer makes a release worth listing, whatever the tag.
        let json=serde_json::json!([{"tag_name":"v3.1.0","assets":[{"name":"Vista-Lab-SonicRaT-2d0f590.zip","size":21244130}]}]).to_string();
        assert!(decode(&json,true,None).is_err());
    }

    #[test]
    fn shared_repository_keeps_each_channel_apart() {
        let json = serde_json::json!([
            {"tag_name":"v3.1.1","assets":[{"name":"LumeGX-Vista-3.1.1.exe","size":20},{"name":"LumeGX-Vista-3.1.1.exe.sha256"}]},
            {"tag_name":"v1.0.9","assets":[{"name":"LumeGX-1.0.9.zip","size":30},{"name":"LumeGX-1.0.9.zip.sha256"}]}
        ])
        .to_string();
        let vista = decode(&json, true, None).unwrap();
        assert_eq!(vista.history.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v3.1.1"]);
        assert!(vista.history[0].ready);
        let engine = decode(&json, false, None).unwrap();
        assert_eq!(engine.history.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v1.0.9"]);
    }

    #[test]
    fn stable_channel_respects_beta_versions() {
        assert!(!newer_stable("1.0.8-beta.1", (1, 0, 7)));
        assert!(newer_stable("1.0.8-beta.1", (1, 0, 8)));
        assert!(newer_stable("1.0.8-beta.1", (1, 1, 0)));
        assert!(!newer_stable("1.0.8", (1, 0, 8)));
        assert!(!newer_stable("bad", (1, 1, 0)));
        assert!(release_of_tag("v1.0.8-beta.1").is_none());
    }


    #[test]
    fn versions_and_tags() {
        assert_eq!(version_of("v1.5.6"), Some((1, 5, 6)));
        assert_eq!(version_of("1.10.0"), Some((1, 10, 0)));
        assert_eq!(version_of("v2026.12.06.1"), None);
        assert!(version_of("v1.5.6").unwrap() > version_of("1.5.5").unwrap());
        let r = release_of_tag("v1.5.6").unwrap();
        assert_eq!(
            r.zip_url(),
            "https://github.com/gabztoo/LumeGX-RDNA1/releases/download/v1.5.6/LumeGX-1.5.6.zip"
        );
    }
}

#[cfg(test)]
mod channel_tests {
    use super::*;

    #[test]
    fn stable_over_beta_and_numeric_beta_order() {
        assert!(from_tag("v1.0.8").unwrap().newer("1.0.8-beta.12"));
        assert!(from_tag("v1.0.8-beta.10").unwrap().newer("1.0.8-beta.2"));
        assert!(!from_tag("v1.0.8-beta.2").unwrap().newer("1.0.8"));
        assert!(!from_tag("v1.0.7").unwrap().newer("1.0.8-beta.1"));
        assert!(from_tag("v1.0.8-beta.2/other").is_none());
    }

    #[test]
    fn channels_filter_drafts_and_require_matching_assets() {
        let data = r#"[{"tag_name":"v1.0.9","draft":true},{"tag_name":"v1.0.7"},{"tag_name":"v1.0.8-beta.1","prerelease":true,"assets":[{"name":"LumeGX-1.0.8-beta.1.zip","size":20},{"name":"LumeGX-1.0.8-beta.1.zip.sha256"}]}]"#;
        let c = decode(data, false, None).unwrap();
        assert_eq!(c.candidate(false).unwrap().tag, "v1.0.7");
        assert!(!c.candidate(false).unwrap().ready);
        let beta = c.candidate(true).unwrap();
        assert!(beta.ready);
        assert_eq!(beta.name(), "LumeGX-1.0.8-beta.1.zip");
        // A launcher's release, a beta too, is not the game's.
        let mixed = data.replacen('[', r#"[{"tag_name":"v3.2.0"},{"tag_name":"v3.2.1-beta.1","prerelease":true},"#, 1);
        let tags = |vista| decode(&mixed, vista, None).map(|c| c.history.into_iter().map(|r| r.tag).collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(tags(false), ["v1.0.8-beta.1", "v1.0.7"]);
        assert!(tags(true).is_empty(), "no executable yet");
    }

    #[test]
    fn launcher_release_uses_a_separate_executable() {
        let c=decode(r#"[{"tag_name":"v3.0.1","assets":[{"name":"LumeGX-Vista-3.0.1.exe","size":20},{"name":"LumeGX-Vista-3.0.1.exe.sha256"}]}]"#,true,None).unwrap();
        let item = c.candidate(false).unwrap();
        assert!(item.ready && item.vista && item.newer("3.0.0"));
    }
}

#[cfg(test)]
mod atom_tests {
    use super::*;

    #[test]
    fn feed_rejects_unconfirmed_stable_and_unsafe_tags() {
        let xml = "<entry><id>repo/v2.0.0</id></entry><entry><id>repo/v1.0.9-beta.2</id><updated>2026-12-13T04:11:12Z</updated></entry><entry><id>repo/v1.0.9-beta.1?x</id></entry>";
        let cat = atom(xml, from_tag("v1.0.8"), false);
        assert_eq!(cat.history.len(), 2);
        assert_eq!(cat.candidate(false).unwrap().tag, "v1.0.8");
        assert_eq!(cat.candidate(true).unwrap().date, "2026-12-13");
    }

    #[test]
    #[ignore = "explicit public feed test"]
    fn github_public_channels() -> anyhow::Result<()> {
        for beta in [true, false] {
            let result = public_feed("gabztoo/LumeGX-RDNA1", false, beta)?;
            let r = result.candidate(beta).unwrap();
            println!("{} · checksum available {}", r.tag, r.ready);
            ensure!(r.ready, "SHA-256 · {}", r.tag);
        }
        Ok(())
    }
}

