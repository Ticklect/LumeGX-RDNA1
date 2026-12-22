//! The game in the player's Steam library: a shortcut of its own ("non-Steam game") with
//! pictures, written into Steam's `shortcuts.vdf` as Steam itself writes it. Every other
//! shortcut is kept byte for byte, the file is backed up before each change, and nothing is
//! written while Steam runs (it writes the file anew from memory when it closes).
//!
//! After Cinder Deck (Doug-metria/cinder-deck, Apache-2.0: `lib/vdf.mjs`, `lib/steam-write.mjs`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::paths;
use crate::steam_art::{self, Picture};

/// The shortcut's name.
pub const NAME: &str = "Grand Theft Auto VI";
/// What the shortcut gives the launcher: start the game, no window.
pub const PLAY: &str = "--play";

// ---- Steam's binary key-values ----

/// A node of a binary key-values file. What is not a list or a text is kept as its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    List(Vec<(Vec<u8>, Node)>),
    Text(Vec<u8>),
    /// Its type and its bytes (whole numbers of 4 and 8 bytes, colours, pointers).
    Raw(u8, Vec<u8>),
}

type List = Vec<(Vec<u8>, Node)>;

const LIST: u8 = 0;
const TEXT: u8 = 1;
const NUMBER: u8 = 2;
const END: u8 = 8;

/// The nodes of a file.
pub fn parse(bytes: &[u8]) -> Result<List> {
    struct Reader<'a> {
        bytes: &'a [u8],
        at: usize,
    }
    impl Reader<'_> {
        fn take(&mut self, n: usize) -> Result<Vec<u8>> {
            let part = self.bytes.get(self.at..self.at + n).context("the file ends early")?;
            self.at += n;
            Ok(part.to_vec())
        }
        fn text(&mut self) -> Result<Vec<u8>> {
            let len = self.bytes[self.at.min(self.bytes.len())..].iter().position(|&b| b == 0).context("a text without its end")?;
            let text = self.take(len)?;
            self.at += 1;
            Ok(text)
        }
        fn list(&mut self, depth: u32) -> Result<List> {
            ensure!(depth < 32, "nested too deeply");
            let mut nodes = Vec::new();
            loop {
                let kind = self.take(1)?[0];
                if kind == END {
                    return Ok(nodes);
                }
                let key = self.text()?;
                let node = match kind {
                    LIST => Node::List(self.list(depth + 1)?),
                    TEXT => Node::Text(self.text()?),
                    2..=4 | 6 => Node::Raw(kind, self.take(4)?),
                    7 | 10 => Node::Raw(kind, self.take(8)?),
                    other => bail!("a value of type {other}, which is not known"),
                };
                nodes.push((key, node));
            }
        }
    }
    let mut reader = Reader { bytes, at: 0 };
    let nodes = reader.list(0)?;
    ensure!(reader.at == bytes.len(), "more after the end");
    Ok(nodes)
}

pub fn encode(nodes: &List) -> Vec<u8> {
    fn put(nodes: &List, out: &mut Vec<u8>) {
        for (key, node) in nodes {
            out.push(match node {
                Node::List(_) => LIST,
                Node::Text(_) => TEXT,
                Node::Raw(kind, _) => *kind,
            });
            out.extend(key);
            out.push(0);
            match node {
                Node::List(l) => put(l, out),
                Node::Text(t) => {
                    out.extend(t);
                    out.push(0);
                }
                Node::Raw(_, bytes) => out.extend(bytes),
            }
        }
        out.push(END);
    }
    let mut out = Vec::new();
    put(nodes, &mut out);
    out
}

fn get<'a>(list: &'a List, key: &str) -> Option<&'a Node> {
    list.iter().find(|(k, _)| k.eq_ignore_ascii_case(key.as_bytes())).map(|(_, n)| n)
}

fn set(list: &mut List, key: &str, node: Node) {
    match list.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key.as_bytes())) {
        Some(slot) => slot.1 = node,
        None => list.push((key.as_bytes().to_vec(), node)),
    }
}

fn text_of(list: &List, key: &str) -> String {
    match get(list, key) {
        Some(Node::Text(t)) => String::from_utf8_lossy(t).into_owned(),
        _ => String::new(),
    }
}

fn number_of(list: &List, key: &str) -> Option<u32> {
    match get(list, key) {
        Some(Node::Raw(NUMBER, b)) => Some(u32::from_le_bytes(b.as_slice().try_into().ok()?)),
        _ => None,
    }
}

fn number(n: u32) -> Node {
    Node::Raw(NUMBER, n.to_le_bytes().to_vec())
}

/// The id Steam gives a shortcut of this program and name (CRC-32, the top bit set).
pub fn shortcut_id(quoted_exe: &str, name: &str) -> u32 {
    let mut crc = u32::MAX;
    for b in quoted_exe.bytes().chain(name.bytes()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc | 0x8000_0000
}

fn unquoted(path: &str) -> String {
    path.trim().trim_matches('"').replace('/', "\\").to_lowercase()
}

/// Whether the shortcut `s` is this launcher's: its program (wherever the folder is now, by the
/// program's name) started with [`PLAY`].
fn is_ours(s: &List, exe: &Path) -> bool {
    let theirs = unquoted(&text_of(s, "exe"));
    let name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    text_of(s, "LaunchOptions").split_whitespace().any(|w| w == PLAY)
        && (theirs == unquoted(&exe.display().to_string()) || Path::new(&theirs).file_name().is_some_and(|n| n.to_string_lossy() == name))
}

/// The shortcuts of a file's nodes.
fn shortcuts(root: &mut List) -> Result<&mut List> {
    if get(root, "shortcuts").is_none() {
        ensure!(root.is_empty(), "not a list of shortcuts");
        root.push((b"shortcuts".to_vec(), Node::List(Vec::new())));
    }
    match root.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(b"shortcuts")) {
        Some((_, Node::List(l))) => Ok(l),
        _ => bail!("not a list of shortcuts"),
    }
}

/// Puts the game's shortcut into `root`, or brings the one there up to date (the folder moved);
/// its id. What the player set on it in Steam (the overlay, hiding it, its tags) stays.
pub fn put_shortcut(root: &mut List, exe: &Path) -> Result<u32> {
    let folder = exe.parent().context("the launcher has no folder")?;
    let quoted = format!("\"{}\"", exe.display());
    let list = shortcuts(root)?;
    let taken: Vec<u32> = list.iter().filter_map(|(_, n)| if let Node::List(s) = n { number_of(s, "appid") } else { None }).collect();
    let at = list.iter().position(|(_, n)| matches!(n, Node::List(s) if is_ours(s, exe)));
    let at = match at {
        Some(at) => at,
        None => {
            // One more than the highest number there: Steam's own order.
            let next = list.iter().filter_map(|(k, _)| std::str::from_utf8(k).ok()?.parse::<u32>().ok()).max().map_or(0, |n| n + 1);
            list.push((next.to_string().into_bytes(), Node::List(Vec::new())));
            list.len() - 1
        }
    };
    let Node::List(s) = &mut list[at].1 else { bail!("not a shortcut") };
    let id = match number_of(s, "appid") {
        Some(id) => id,
        None => {
            let mut id = shortcut_id(&quoted, NAME);
            while taken.contains(&id) {
                id = id.wrapping_add(1) | 0x8000_0000;
            }
            id
        }
    };
    let text = |t: &str| Node::Text(t.as_bytes().to_vec());
    set(s, "appid", number(id));
    if get(s, "AppName").is_none() {
        set(s, "AppName", text(NAME));
    }
    set(s, "Exe", text(&quoted));
    set(s, "StartDir", text(&format!("\"{}\"", folder.display())));
    // The launcher's own icon until the game's is there; one the player chose stays.
    if matches!(get(s, "icon"), None | Some(Node::Text(_)) if { let i = unquoted(&text_of(s, "icon")); i.is_empty() || i.ends_with(".exe") }) {
        set(s, "icon", text(&exe.display().to_string()));
    }
    for key in ["ShortcutPath"] {
        if get(s, key).is_none() {
            set(s, key, text(""));
        }
    }
    // What the player added beside it stays.
    if !text_of(s, "LaunchOptions").split_whitespace().any(|w| w == PLAY) {
        set(s, "LaunchOptions", text(PLAY));
    }
    // The overlay is off to begin with: it puts a DLL of Steam's into the game, between it and
    // the card, which this layer has not been tried with. The player can turn it on in Steam
    // (the shortcut's properties), and that stays.
    for (key, value) in [("IsHidden", 0), ("AllowDesktopConfig", 1), ("AllowOverlay", 0), ("OpenVR", 0), ("Devkit", 0)] {
        if get(s, key).is_none() {
            set(s, key, number(value));
        }
    }
    if get(s, "DevkitGameID").is_none() {
        set(s, "DevkitGameID", text(""));
    }
    for key in ["DevkitOverrideAppID", "LastPlayTime"] {
        if get(s, key).is_none() {
            set(s, key, number(0));
        }
    }
    if get(s, "FlatpakAppID").is_none() {
        set(s, "FlatpakAppID", text(""));
    }
    if get(s, "tags").is_none() {
        set(s, "tags", Node::List(Vec::new()));
    }
    Ok(id)
}

/// Takes the game's shortcut out of `root`; its id, if there was one.
pub fn take_shortcut(root: &mut List, exe: &Path) -> Result<Option<u32>> {
    let list = shortcuts(root)?;
    let Some(at) = list.iter().position(|(_, n)| matches!(n, Node::List(s) if is_ours(s, exe))) else { return Ok(None) };
    let (_, node) = list.remove(at);
    for (i, (key, _)) in list.iter_mut().enumerate() {
        *key = i.to_string().into_bytes();
    }
    Ok(if let Node::List(s) = node { number_of(&s, "appid") } else { None })
}

// ---- Steam on this PC ----

/// Steam's folder, and the folder of the account to write for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Steam {
    pub dir: PathBuf,
    /// `userdata\<account>`.
    pub account: PathBuf,
}

/// A value of Steam's registry key (the player's own).
fn registry(sub: &str, name: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    let (sub, name) = (paths::wide(sub), paths::wide(name));
    let mut bytes = vec![0u8; 2048];
    let mut len = bytes.len() as u32;
    // SAFETY: terminated names and a buffer of the size told.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, sub.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD | RRF_RT_REG_SZ, std::ptr::null_mut(), bytes.as_mut_ptr().cast(), &mut len)
    };
    (r == 0).then(|| {
        bytes.truncate(len as usize);
        bytes
    })
}

fn registry_number(sub: &str, name: &str) -> u32 {
    registry(sub, name).and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))).unwrap_or(0)
}

/// The account of `config\loginusers.vdf` that logged in last, as the number of its
/// `userdata` folder.
fn last_account(loginusers: &str) -> Option<u32> {
    // Text key-values: `"7656...."` opens an account, `"MostRecent" "1"` marks the last one.
    let mut current = None;
    for line in loginusers.lines() {
        let words: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
        match words[..] {
            [id] => current = id.parse::<u64>().ok().filter(|n| *n > 0x0110_0001_0000_0000).or(current),
            [key, "1"] if key.eq_ignore_ascii_case("MostRecent") => return current.map(|id| id as u32),
            _ => {}
        }
    }
    None
}

impl Steam {
    /// Steam as it is installed here, with the account that is logged in (else the one that
    /// was last); none where there is no Steam or nobody has logged in.
    pub fn find() -> Option<Steam> {
        let bytes = registry("Software\\Valve\\Steam", "SteamPath")?;
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        let dir = PathBuf::from(String::from_utf16_lossy(&units).replace('/', "\\"));
        Steam::at(&dir, registry_number("Software\\Valve\\Steam\\ActiveProcess", "ActiveUser"))
    }

    pub fn at(dir: &Path, active: u32) -> Option<Steam> {
        if !dir.join("steam.exe").is_file() {
            return None;
        }
        let data = dir.join("userdata");
        let folder = |id: u32| Some(data.join(id.to_string())).filter(|_| id != 0).filter(|p| p.is_dir());
        let last = || std::fs::read_to_string(dir.join("config").join("loginusers.vdf")).ok().and_then(|t| last_account(&t));
        let only = || {
            let mut all: Vec<u32> = std::fs::read_dir(&data).ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|&n| n != 0).collect();
            all.dedup();
            // Two accounts and no word of which is in use: not guessed.
            (all.len() == 1).then(|| all[0])
        };
        let account = folder(active).or_else(|| last().and_then(folder)).or_else(|| only().and_then(folder))?;
        Some(Steam { dir: dir.to_path_buf(), account })
    }

    fn exe(&self) -> PathBuf {
        self.dir.join("steam.exe")
    }

    fn shortcuts_file(&self) -> PathBuf {
        self.account.join("config").join("shortcuts.vdf")
    }

    fn read(&self) -> Result<List> {
        match std::fs::read(self.shortcuts_file()) {
            Ok(bytes) if bytes.is_empty() => Ok(Vec::new()),
            Ok(bytes) => parse(&bytes).context("Steam's shortcuts.vdf could not be read, so it was not touched"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e).context("shortcuts.vdf"),
        }
    }

    /// The id of the game's shortcut in this library.
    pub fn shortcut(&self, exe: &Path) -> Option<u32> {
        let mut root = self.read().ok()?;
        shortcuts(&mut root).ok()?.iter().find_map(|(_, n)| match n {
            Node::List(s) if is_ours(s, exe) => number_of(s, "appid"),
            _ => None,
        })
    }

    /// Writes `root`, the file as it was kept in `backups` first.
    fn write(&self, root: &List, backups: &Path) -> Result<()> {
        ensure!(!running(), "Steam is open");
        let file = self.shortcuts_file();
        if file.is_file() {
            std::fs::create_dir_all(backups)?;
            std::fs::copy(&file, backups.join(format!("shortcuts-{}.vdf", paths::stamp_now()))).context("the backup of shortcuts.vdf")?;
        }
        std::fs::create_dir_all(file.parent().context("shortcuts.vdf")?)?;
        let bytes = encode(root);
        paths::write_whole(&file, &bytes)?;
        ensure!(std::fs::read(&file)? == bytes, "shortcuts.vdf is not as it was written");
        Ok(())
    }

    /// The library's shortcuts with the game's put there or brought up to date; its id.
    fn with_game(&self, exe: &Path, pictures: &[Picture]) -> Result<(List, u32)> {
        let mut root = self.read()?;
        let id = put_shortcut(&mut root, exe)?;
        // The small picture of the lists is named in the shortcut itself.
        if pictures.iter().any(|(name, _)| *name == steam_art::ICON) {
            let icon = self.grid().join(format!("{id}{}", steam_art::ICON));
            for (_, node) in shortcuts(&mut root)?.iter_mut() {
                if let Node::List(s) = node
                    && number_of(s, "appid") == Some(id)
                    && unquoted(&text_of(s, "icon")).ends_with(".exe")
                {
                    set(s, "icon", Node::Text(icon.display().to_string().into_bytes()));
                }
            }
        }
        Ok((root, id))
    }

    /// Whether [`Steam::add`] would change anything: Steam need not close for nothing.
    pub fn would_change(&self, exe: &Path, pictures: &[Picture]) -> Result<bool> {
        let (root, id) = self.with_game(exe, pictures)?;
        if encode(&root) != encode(&self.read()?) {
            return Ok(true);
        }
        let ours = Ours::load(&self.grid());
        let there = self.pictures_of(id);
        Ok(pictures.iter().any(|(name, bytes)| {
            let file = self.grid().join(format!("{id}{name}"));
            let theirs = there.iter().any(|f| same_place(f, &file, name) && !ours.has(f));
            !theirs && std::fs::read(&file).ok().as_deref() != Some(bytes.as_slice())
        }))
    }

    /// Adds the game (or brings its shortcut up to date) with `pictures`; its id.
    pub fn add(&self, exe: &Path, backups: &Path, pictures: &[Picture]) -> Result<u32> {
        let (root, id) = self.with_game(exe, pictures)?;
        self.write(&root, backups)?;
        // A missing picture is no reason to call the shortcut failed.
        let _ = self.put_pictures(id, pictures);
        Ok(id)
    }

    /// Takes the game out, with the pictures put there with it.
    pub fn remove(&self, exe: &Path, backups: &Path) -> Result<()> {
        let mut root = self.read()?;
        let Some(id) = take_shortcut(&mut root, exe)? else { return Ok(()) };
        self.write(&root, backups)?;
        let ours = Ours::load(&self.grid());
        for file in self.pictures_of(id) {
            // Only what is still ours: a picture the player chose since stays.
            if ours.has(&file) {
                let _ = std::fs::remove_file(file);
            }
        }
        Ok(())
    }

    /// Whether the shortcut has the game's own pictures (the logo is only among those).
    pub fn pictured(&self, id: u32) -> bool {
        self.grid().join(format!("{id}{}", steam_art::LOGO)).is_file()
    }

    fn grid(&self) -> PathBuf {
        self.account.join("config").join("grid")
    }

    /// Every picture the shortcut `id` has, whoever put it there.
    fn pictures_of(&self, id: u32) -> Vec<PathBuf> {
        let id = id.to_string();
        let files = std::fs::read_dir(self.grid()).into_iter().flatten().flatten().map(|e| e.path());
        files.filter(|f| f.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(&id)).is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))).collect()
    }

    /// Puts `pictures` in the library for the shortcut `id`: in place of the ones put there
    /// before, and nowhere the player has one of their own.
    fn put_pictures(&self, id: u32, pictures: &[Picture]) -> Result<()> {
        std::fs::create_dir_all(self.grid())?;
        let mut ours = Ours::load(&self.grid());
        let there = self.pictures_of(id);
        for (name, bytes) in pictures {
            let file = self.grid().join(format!("{id}{name}"));
            let (mut old, mut theirs) = (Vec::new(), false);
            for f in there.iter().filter(|f| same_place(f, &file, name)) {
                if ours.has(f) { old.push(f) } else { theirs = true }
            }
            if theirs {
                continue;
            }
            for f in old {
                let _ = std::fs::remove_file(f);
            }
            paths::write_whole(&file, bytes)?;
            ours.add(&file)?;
        }
        ours.save(&self.grid())
    }

    /// Starts Steam; `page`: open to the launcher, for the achievements on the game's page
    /// (`crate::steam_page`).
    pub fn start(&self, page: bool) -> Result<()> {
        let mut cmd = std::process::Command::new(self.exe());
        cmd.current_dir(&self.dir);
        if page {
            cmd.args(["-cef-enable-debugging", "-devtools-port"]).arg(crate::steam_page::PORT.to_string());
        }
        cmd.spawn().context("Steam did not start")?;
        Ok(())
    }

    /// Asks Steam to close, as its own menu does, and waits until it has.
    pub fn close(&self) -> Result<()> {
        if !running() {
            return Ok(());
        }
        std::process::Command::new(self.exe()).arg("-shutdown").current_dir(&self.dir).spawn().context("Steam did not take the request to close")?;
        let until = Instant::now() + Duration::from_secs(60);
        while running() {
            if Instant::now() >= until {
                // It was asked to and may still close (a slow cloud save): opened again then.
                let _ = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(REOPEN).spawn());
                bail!("Steam did not close within a minute");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        // It writes its files as it ends.
        std::thread::sleep(Duration::from_millis(500));
        Ok(())
    }
}

/// Whether `f` is the picture `file` (its ending `name`) is: the same one under another ending is
/// the same place in Steam. The logo's place (a file of its own) is told apart by its ending only.
fn same_place(f: &Path, file: &Path, name: &str) -> bool {
    f.file_stem() == file.file_stem() && (f.extension() == Some("json".as_ref())) == (name == steam_art::PLACE)
}

/// Whether Steam runs a game now (it names the one it does in its registry key).
pub fn game_running() -> bool {
    registry_number("Software\\Valve\\Steam", "RunningAppID") != 0
}

/// `--steam-reopen` (no window): Steam, asked to close and slow at it, is opened again once it
/// has closed. After ten minutes it is taken to stay open.
pub const REOPEN: &str = "--steam-reopen";

pub fn reopen() -> i32 {
    let until = Instant::now() + Duration::from_secs(600);
    while running() {
        if Instant::now() >= until {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(2));
    // Opened by the player meanwhile: nothing to do.
    if running() {
        return 0;
    }
    i32::from(Steam::find().is_none_or(|s| s.start(false).is_err()))
}

/// Whether Steam runs (the process its registry key names is there, and is Steam's).
pub fn running() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let pid = registry_number("Software\\Valve\\Steam\\ActiveProcess", "pid");
    if pid == 0 {
        return false;
    }
    // SAFETY: a process opened for a query only, closed after.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut name = [0u16; 1024];
        let mut len = name.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, name.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        ok && String::from_utf16_lossy(&name[..len as usize]).to_lowercase().ends_with("\\steam.exe")
    }
}

/// What a launcher has put in Steam's folder of pictures, by its SHA-256: a file with another
/// content is the player's. Kept in that folder, so that another install of the launcher knows it
/// too (Steam passes over a file it does not know).
#[derive(Default)]
struct Ours(Vec<String>);

impl Ours {
    const FILE: &str = "lumegx-pictures.txt";

    fn load(grid: &Path) -> Ours {
        Ours(std::fs::read_to_string(grid.join(Self::FILE)).unwrap_or_default().lines().map(str::to_owned).collect())
    }

    fn has(&self, file: &Path) -> bool {
        larp_net::sha256_file(file).is_ok_and(|sum| self.0.contains(&sum))
    }

    fn add(&mut self, file: &Path) -> Result<()> {
        let sum = larp_net::sha256_file(file)?;
        if !self.0.contains(&sum) {
            self.0.push(sum);
        }
        Ok(())
    }

    fn save(&self, grid: &Path) -> Result<()> {
        Ok(paths::write_whole(&grid.join(Self::FILE), self.0.join("\r\n"))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumegx-steam-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Another program's shortcut, with a field and a type this launcher does not write.
    fn other() -> List {
        let mut s: List = Vec::new();
        set(&mut s, "appid", number(0x9000_0001));
        set(&mut s, "AppName", Node::Text("Émulateur".into()));
        set(&mut s, "Exe", Node::Text(b"\"C:\\x\\emu.exe\"".to_vec()));
        set(&mut s, "LaunchOptions", Node::Text(b"--play".to_vec()));
        set(&mut s, "future", Node::Raw(7, vec![1, 2, 3, 4, 5, 6, 7, 8]));
        set(&mut s, "tags", Node::List(vec![(b"0".to_vec(), Node::Text(b"a".to_vec()))]));
        vec![(b"shortcuts".to_vec(), Node::List(vec![(b"0".to_vec(), Node::List(s))]))]
    }

    fn ours(root: &mut List) -> List {
        let exe = Path::new("D:\\LumeGX\\LumeGX Launcher.exe");
        shortcuts(root).unwrap().iter().find_map(|(_, n)| if let Node::List(s) = n { is_ours(s, exe).then(|| s.clone()) } else { None }).unwrap()
    }

    #[test]
    fn a_file_reads_back_byte_for_byte_and_a_broken_one_is_refused() {
        let bytes = encode(&other());
        assert_eq!(encode(&parse(&bytes).unwrap()), bytes);
        assert!(parse(&bytes[..bytes.len() - 3]).is_err(), "cut short");
        assert!(parse(&[&bytes[..], b"x"].concat()).is_err(), "more after its end");
        assert!(parse(b"\x05key\0\x08").is_err(), "a type not known");
        assert!(parse(b"").is_err());
    }

    #[test]
    fn the_games_shortcut_is_put_beside_the_others_once() {
        let exe = Path::new("D:\\LumeGX\\LumeGX Launcher.exe");
        let mut root = other();
        let before = shortcuts(&mut root).unwrap()[0].clone();
        let id = put_shortcut(&mut root, exe).unwrap();
        assert!(id & 0x8000_0000 != 0);
        assert_eq!(put_shortcut(&mut root, exe).unwrap(), id, "a second time changes nothing");
        assert_eq!(shortcuts(&mut root).unwrap().len(), 2);
        assert_eq!(shortcuts(&mut root).unwrap()[0], before, "the other one is as it was");
        let s = ours(&mut root);
        assert_eq!(text_of(&s, "exe"), "\"D:\\LumeGX\\LumeGX Launcher.exe\"");
        assert_eq!(text_of(&s, "StartDir"), "\"D:\\LumeGX\"");
        assert_eq!(text_of(&s, "AppName"), NAME);
        assert_eq!(number_of(&s, "AllowOverlay"), Some(0));
        assert_eq!(text_of(&s, "icon"), "D:\\LumeGX\\LumeGX Launcher.exe");
    }

    #[test]
    fn a_moved_folder_keeps_its_shortcut_and_what_the_player_set() {
        let mut root = Vec::new();
        let id = put_shortcut(&mut root, Path::new("C:\\old\\LumeGX Launcher.exe")).unwrap();
        if let Node::List(s) = &mut shortcuts(&mut root).unwrap()[0].1 {
            set(s, "AllowOverlay", number(1));
            set(s, "AppName", Node::Text(b"GTA".to_vec()));
            set(s, "icon", Node::Text(b"C:\\mine.ico".to_vec()));
            set(s, "LaunchOptions", Node::Text(b"--play --lang en".to_vec()));
        }
        assert_eq!(put_shortcut(&mut root, Path::new("D:\\LumeGX\\LumeGX Launcher.exe")).unwrap(), id, "its hours and pictures go by the id");
        let s = ours(&mut root);
        assert_eq!((number_of(&s, "AllowOverlay"), text_of(&s, "AppName").as_str()), (Some(1), "GTA"));
        assert!(text_of(&s, "exe").contains("D:\\LumeGX"));
        assert_eq!(text_of(&s, "icon"), "C:\\mine.ico");
        assert_eq!(text_of(&s, "LaunchOptions"), "--play --lang en");
    }

    #[test]
    fn taking_it_out_leaves_the_others() {
        let exe = Path::new("D:\\LumeGX\\LumeGX Launcher.exe");
        let mut root = other();
        let was = encode(&root);
        let id = put_shortcut(&mut root, exe).unwrap();
        assert_eq!(take_shortcut(&mut root, exe).unwrap(), Some(id));
        assert_eq!(encode(&root), was);
        assert_eq!(take_shortcut(&mut root, exe).unwrap(), None);
    }

    #[test]
    fn the_id_is_the_one_steam_works_out() {
        // CRC-32 of "123456789" is CBF43926: its top bit is set already.
        assert_eq!(shortcut_id("1234", "56789"), 0xCBF4_3926);
    }

    #[test]
    fn the_account_is_the_one_logged_in_else_the_last_else_the_only_one() {
        let d = scratch("account");
        assert_eq!(Steam::at(&d, 0), None, "no steam.exe");
        std::fs::write(d.join("steam.exe"), b"").unwrap();
        assert_eq!(Steam::at(&d, 0), None, "nobody logged in");
        for id in ["0", "11", "22"] {
            std::fs::create_dir_all(d.join("userdata").join(id)).unwrap();
        }
        assert_eq!(Steam::at(&d, 0), None, "two accounts and no word of which");
        let named = |s: Option<Steam>| s.unwrap().account.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(named(Steam::at(&d, 22)), "22");
        std::fs::create_dir_all(d.join("config")).unwrap();
        let id = |n: u64| 0x0110_0001_0000_0000 + n;
        std::fs::write(d.join("config").join("loginusers.vdf"), format!("\"users\"\n{{\n\t\"{}\"\n\t{{\n\t\t\"AccountName\"\t\t\"a\"\n\t\t\"MostRecent\"\t\t\"0\"\n\t}}\n\t\"{}\"\n\t{{\n\t\t\"MostRecent\"\t\t\"1\"\n\t}}\n}}\n", id(22), id(11))).unwrap();
        assert_eq!(named(Steam::at(&d, 0)), "11");
        assert_eq!(named(Steam::at(&d, 99)), "11", "an account with no folder yet");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn steam_is_closed_only_for_a_change() {
        let d = scratch("change");
        let steam = Steam { dir: d.clone(), account: d.join("userdata").join("1") };
        let exe = Path::new("D:\\LumeGX\\LumeGX Launcher.exe");
        let pictures: Vec<Picture> = vec![(steam_art::COVER, b"a".to_vec()), (steam_art::HERO, b"b".to_vec())];
        assert!(steam.would_change(exe, &[]).unwrap(), "not there yet");
        // As `add` leaves it, which asks for Steam to be closed.
        let (root, id) = steam.with_game(exe, &pictures).unwrap();
        std::fs::create_dir_all(steam.grid()).unwrap();
        std::fs::write(steam.shortcuts_file(), encode(&root)).unwrap();
        assert!(!steam.would_change(exe, &[]).unwrap(), "no pictures were got");
        assert!(steam.would_change(exe, &pictures).unwrap());
        steam.put_pictures(id, &pictures).unwrap();
        assert!(!steam.would_change(exe, &pictures).unwrap());
        std::fs::write(steam.grid().join(format!("{id}{}", steam_art::COVER)), b"chosen").unwrap();
        assert!(!steam.would_change(exe, &pictures).unwrap(), "the player's own stays");
        assert!(steam.would_change(Path::new("E:\\LumeGX\\LumeGX Launcher.exe"), &[]).unwrap(), "the folder moved");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn pictures_take_the_place_of_ours_and_never_of_the_players() {
        let d = scratch("pictures");
        let steam = Steam { dir: d.clone(), account: d.join("userdata").join("1") };
        std::fs::create_dir_all(steam.grid()).unwrap();
        let there = |name: &str| std::fs::read(steam.grid().join(name)).ok();
        std::fs::write(steam.grid().join("7_hero.png"), b"mine").unwrap();
        std::fs::write(steam.grid().join("77p.jpg"), b"another game's").unwrap();
        let first: Vec<Picture> = vec![(steam_art::COVER, b"a".to_vec()), (steam_art::HERO, b"b".to_vec()), (steam_art::WIDE, b"c".to_vec())];
        steam.put_pictures(7, &first).unwrap();
        assert_eq!((there("7p.jpg"), there("7.jpg"), there("7_hero.jpg")), (Some(b"a".to_vec()), Some(b"c".to_vec()), None), "the player's own background is there");
        // The store's pictures later: ours give way, a cover the player has chosen since does not.
        std::fs::write(steam.grid().join("7p.jpg"), b"chosen").unwrap();
        let later: Vec<Picture> = vec![(steam_art::COVER, b"A".to_vec()), (steam_art::WIDE, b"C".to_vec()), (steam_art::PLACE, b"{}".to_vec())];
        steam.put_pictures(7, &later).unwrap();
        assert_eq!((there("7p.jpg"), there("7.jpg"), there("7.json")), (Some(b"chosen".to_vec()), Some(b"C".to_vec()), Some(b"{}".to_vec())));
        // Taken out: only what is ours goes.
        let ours = Ours::load(&steam.grid());
        let mut left: Vec<String> = steam.pictures_of(7).into_iter().filter(|f| !ours.has(f)).map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["7_hero.png", "7p.jpg"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The player's own file, read only: `LUMEGX_SHORTCUTS=<a copy> cargo test ... -- --ignored`.
    #[test]
    #[ignore = "needs a shortcuts.vdf"]
    fn a_real_file_reads_back_byte_for_byte() {
        let bytes = std::fs::read(std::env::var_os("LUMEGX_SHORTCUTS").expect("LUMEGX_SHORTCUTS")).unwrap();
        let mut root = parse(&bytes).unwrap();
        assert_eq!(encode(&root), bytes);
        // The game may be in that library already.
        take_shortcut(&mut root, Path::new("D:\\LumeGX\\LumeGX Launcher.exe")).unwrap();
        let n = shortcuts(&mut root).unwrap().len();
        put_shortcut(&mut root, Path::new("D:\\LumeGX\\LumeGX Launcher.exe")).unwrap();
        take_shortcut(&mut root, Path::new("D:\\LumeGX\\LumeGX Launcher.exe")).unwrap();
        assert_eq!(shortcuts(&mut root).unwrap().len(), n);
        println!("{n} shortcuts, {} bytes", bytes.len());
    }
}
