//! XGameSave: the user's game saves, kept on the host under the title's
//! data directory, next to persistent local storage (`runtime::Title::
//! saves`), never in the cache. A provider is a folder per user and
//! service configuration, a container a folder in it.
//!
//! An update is all or nothing, as documented: each one writes a complete
//! new version of the container (`v<N>.new/`, unchanged blobs hard-linked
//! from the previous version), flushed to disk, and one directory rename
//! commits it (`v<N>`); the highest committed version is the container.
//! A crash leaves the old version or the new one, never a mix; leftovers
//! are removed once the newest version has been read. The whole version
//! before it is kept and stands in for a newest one damaged later (builds
//! before this one remove it on sight, and read the newest all the same). Deleting a container renames it away first.
//!
//! Names are exact: a version's `manifest` holds the container's name, its
//! display name and the blob names (blob `i` is the file `i`), so case,
//! characters the host forbids, reserved device names and length never
//! reach a file name. A container's folder is its name made safe (and
//! shortened) plus a hash of the exact name, so names differing only in
//! case get different folders. Offline there is no cloud copy, so nothing
//! ever needs a sync.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CString, c_char, c_void};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};
use super::{storage, xuser};
use crate::runtime;

pub const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
/// As the title (2026) asks for it; every slot it calls takes
/// the public API's arguments in the same order as under the provider's
/// own id (older titles).
pub const IID_2026: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);

pub static OBJECT: Object = Object::new("game save", &VTABLE);
pub const INTERFACES: &[Interface] =
    &[(PROVIDER, PROVIDER, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

// The public API's error codes.
pub const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
pub const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
pub const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
pub const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
pub const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
pub const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
pub const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

/// Per user and title, as documented.
const QUOTA: u64 = 256 << 20;
/// What one update may write in all, as documented.
const MAX_UPDATE: usize = 16 << 20;
const MANIFEST: &str = "manifest";
/// Readable part of a container's folder name, at most.
const READABLE: usize = 100;

/// Every save operation, so none sees another's half-made version.
static SAVES: Mutex<()> = Mutex::new(());

fn saves_lock() -> std::sync::MutexGuard<'static, ()> {
    SAVES.lock().unwrap_or_else(|e| e.into_inner())
}

/// `name` as a file name: letters, digits, `-` and `_` stay, every other
/// byte becomes `%XX`. The result never contains a dot.
fn file_name(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The name behind a file name from [`file_name`]; `None` for other files.
fn decode(file: &str) -> Option<String> {
    if file.contains('.') {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = file.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// The container's folder: its name made safe, cut short, then `~` and a
/// hash of the exact name (64-bit FNV-1a, stable across builds).
fn container_dir(root: &Path, name: &str) -> PathBuf {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = file_name(name);
    readable.truncate(READABLE); // ASCII only
    root.join(format!("{readable}~{hash:016x}"))
}

/// Documented: the path part (up to the last `/`) letters, digits, `_` and
/// `/`; the file part letters, digits, `_`, `.` and `-`, not empty, not
/// ending in `.`, no `..`; 256 characters at most.
fn valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A committed version of a container.
struct Version {
    dir: PathBuf,
    number: u64,
    name: String,
    display: String,
    /// Blob names; blob `i` is the file `i`.
    blobs: Vec<String>,
}

impl Version {
    fn blob(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn sizes(&self) -> Vec<(String, u64)> {
        let size = |i| std::fs::metadata(self.blob(i)).map_or(0, |m| m.len());
        let blobs = self.blobs.iter().enumerate();
        blobs.map(|(i, n)| (n.clone(), size(i))).collect()
    }
}

/// The manifest: length-prefixed strings (u32 LE): container name, display
/// name, then each blob name.
fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, display].into_iter().chain(blobs.iter().copied()) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

/// How long a version's manifest is waited for while another program holds it. Short: the
/// title lists its saves on threads of its own.
const MANIFEST_HELD_FOR: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether `e` says that a version itself is no good (files missing, cut short or unreadable
/// on the disk), not that it cannot be read just now.
fn damaged(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{InvalidData, NotFound, UnexpectedEof};
    // (Windows: bad checksum, device I/O error, file unreadable.)
    matches!(e.kind(), InvalidData | NotFound | UnexpectedEof) || matches!(e.raw_os_error(), Some(23 | 1117 | 1392))
}

/// Reads version `number` of the container in `dir`: a whole manifest that belongs to this
/// folder, waited for up to `held` if another program has it, and every blob it names there.
fn open_version(dir: &Path, number: u64, held: std::time::Duration) -> std::io::Result<Version> {
    let bad = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("v{number}: {what}"));
    let version = dir.join(format!("v{number}"));
    let bytes = patiently(held, || std::fs::read(version.join(MANIFEST)))?;
    let mut names = parse_manifest(&bytes).ok_or_else(|| bad("bad manifest"))?;
    let blobs = names.split_off(2);
    let [name, display] = <[String; 2]>::try_from(names).map_err(|_| bad("bad manifest"))?;
    // (A manifest of zeros, as a power cut can leave, reads as empty names.)
    if container_dir(Path::new(""), &name).file_name() != dir.file_name() {
        return Err(bad("the manifest is not this container's"));
    }
    let version = Version { dir: version, number, name, display, blobs };
    for i in 0..version.blobs.len() {
        std::fs::metadata(version.blob(i))?;
    }
    Ok(version)
}

/// Warns about the container in `dir`, once.
fn warn_once(dir: &Path, warn: impl FnOnce()) {
    static WARNED: Mutex<std::collections::BTreeSet<PathBuf>> = Mutex::new(std::collections::BTreeSet::new());
    if WARNED.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_owned()) {
        warn();
    }
}

/// The container's newest committed version that is whole, if it has any version, and the
/// highest number any has.
///
/// Older versions go only once the newest one has been read, all but the one before it
/// ([`remove_older`]). If that is [`damaged`], the one before it is the container and
/// nothing is removed; if it only cannot be read now, that is the error.
fn newest(dir: &Path) -> std::io::Result<Option<(Version, u64)>> {
    let mut committed = Vec::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if file.ends_with(".new") {
            // (Never committed. Tried again at the next look, and by `commit`.)
            let _ = std::fs::remove_dir_all(entry.path());
        } else if let Some(n) = file.strip_prefix('v').and_then(|n| n.parse::<u64>().ok()) {
            committed.push(n);
        }
    }
    committed.sort_unstable_by(|a, b| b.cmp(a));
    let Some(&top) = committed.first() else {
        return Ok(None);
    };
    let mut first = None;
    for &number in &committed {
        match open_version(dir, number, MANIFEST_HELD_FOR) {
            Ok(version) => {
                if let Some(e) = &first {
                    warn_once(dir, || {
                        tracing::warn!(dir = %dir.display(), %e, used = number, "game save: the newest version is damaged; the one before it is used");
                    });
                } else {
                    remove_older(dir, &committed[1..]);
                }
                return Ok(Some((version, top)));
            }
            Err(e) if damaged(&e) => first = first.or(Some(e)),
            Err(e) => return Err(e),
        }
    }
    let e = first.map_or_else(String::new, |e| e.to_string());
    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("no version is whole ({e})")))
}

/// Of the versions `older` than a whole newest one (newest first), keeps the first that is whole
/// and removes the others. One that cannot be read just now may be whole: it stays, and all
/// before it.
///
/// What it costs is the blobs the last update replaced or deleted; those it left alone are the
/// same files in both versions.
fn remove_older(dir: &Path, older: &[u64]) {
    // (A single one stays unread, so that a look at a container costs no more than before.)
    if older.len() < 2 {
        return;
    }
    let mut kept = false;
    for &number in older {
        if !kept {
            match open_version(dir, number, std::time::Duration::ZERO) {
                Ok(_) => {
                    kept = true;
                    continue;
                }
                Err(e) if damaged(&e) => {}
                Err(_) => return,
            }
        }
        let _ = std::fs::remove_dir_all(dir.join(format!("v{number}")));
    }
}

/// [`newest`] without the number.
fn current(dir: &Path) -> std::io::Result<Option<Version>> {
    Ok(newest(dir)?.map(|(version, _)| version))
}

/// Moves a container without a whole version out of the way, so that its slot can be saved
/// again; its files stay, in a folder nothing else touches.
fn set_aside(dir: &Path) -> std::io::Result<()> {
    let free = (1..).map(|n| dir.with_extension(format!("{n}.damaged"))).find(|p| !p.exists());
    let aside = free.unwrap_or_else(|| dir.with_extension("damaged"));
    patiently(HELD_FOR, || std::fs::rename(dir, &aside))?;
    tracing::warn!(to = %aside.display(), "game save: a damaged save was put aside for a new one");
    Ok(())
}

/// The version of container `name` in `dir`; none for a missing container
/// or another name that hashes alike.
fn current_named(dir: &Path, name: &str) -> std::io::Result<Option<Version>> {
    match current(dir) {
        Ok(v) => Ok(v.filter(|v| v.name == name)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A blob of a new version: new data, or the previous version's file.
enum Source<'a> {
    Data(&'a [u8]),
    Kept(PathBuf),
}

/// How long a step of a save is tried again while another program holds the file.
const HELD_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `e` says another program has the file open (a virus scanner, a
/// sync client): denied, a sharing violation or a locked range.
fn held_elsewhere(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// `step`, tried again for up to `limit` while another program holds what it
/// touches ([`held_elsewhere`]): such holds last milliseconds, and the save
/// failed on the first.
fn patiently<T>(limit: std::time::Duration, mut step: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let start = std::time::Instant::now();
    loop {
        match step() {
            Err(e) if held_elsewhere(&e) && start.elapsed() < limit => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

/// Held (for reading) while a version is written, and for good once the process
/// ends ([`settle`]).
static WRITING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Before the process ends: waits up to `most` for the saves being written, and lets no
/// other begin. False where one is still not done; the version before it then stays.
pub(crate) fn settle(most: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    while UNWRITTEN.load(Ordering::Acquire) > 0 {
        if start.elapsed() >= most {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    settled(&WRITING, most.saturating_sub(start.elapsed())).map(std::mem::forget).is_some()
}

/// Changes to the saves that were asked for and are not on the disk yet ([`on_our_thread`]).
static UNWRITTEN: AtomicUsize = AtomicUsize::new(0);

/// One of [`UNWRITTEN`], from the title's call until its work is over or refused.
struct Unwritten;

impl Unwritten {
    fn new() -> Unwritten {
        UNWRITTEN.fetch_add(1, Ordering::AcqRel);
        Unwritten
    }
}

impl Drop for Unwritten {
    fn drop(&mut self) {
        UNWRITTEN.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runs the disk work of an asynchronous call on a thread of ours, one after the other in the
/// order the title asked for them.
///
/// The title calls these with the lock of its save state held, and its update thread takes that
/// lock in every frame that asks how a save is getting on. As long as we wrote inside the call,
/// the title stood still until the disk had the save: seconds on a busy hard disk or behind a
/// virus scanner, and past 30 s its own watchdog ended it.
fn on_our_thread(job: xasync::Job) {
    static WORK: LazyLock<Mutex<Option<std::sync::mpsc::Sender<xasync::Job>>>> = LazyLock::new(|| {
        let (send, receive) = std::sync::mpsc::channel::<xasync::Job>();
        let spawned = std::thread::Builder::new().name("larp-saves".into()).spawn(move || {
            larp_core::stack::commit();
            larp_gpu::threadpol::name("game saves: disk work");
            // (A completion can run the title's callback on this thread.)
            super::placement::title_thread();
            for job in receive {
                job();
            }
        });
        Mutex::new(spawned.is_ok().then_some(send))
    });
    let work = WORK.lock().unwrap_or_else(|e| e.into_inner());
    let left = match work.as_ref() {
        Some(send) => send.send(job).err().map(|e| e.0),
        None => Some(job),
    };
    drop(work);
    if let Some(job) = left {
        job();
    }
}

/// A save that takes this long is said.
const SLOW: std::time::Duration = std::time::Duration::from_secs(1);

/// `LARP_TEST_SAVE_S=<seconds>` (tests): every save takes this much longer to write.
fn test_delay() {
    if let Some(s) = std::env::var("LARP_TEST_SAVE_S").ok().and_then(|s| s.trim().parse::<u64>().ok()) {
        tracing::warn!(seconds = s, "game save: held up for a test (LARP_TEST_SAVE_S)");
        std::thread::sleep(std::time::Duration::from_secs(s));
    }
}

fn settled(writing: &std::sync::RwLock<()>, most: std::time::Duration) -> Option<std::sync::RwLockWriteGuard<'_, ()>> {
    let start = std::time::Instant::now();
    loop {
        match writing.try_write() {
            Ok(held) => return Some(held),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if start.elapsed() >= most => return None,
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

/// Writes version `number` of the container in `dir` and commits it.
fn commit(
    dir: &Path,
    number: u64,
    name: &str,
    display: &str,
    blobs: &[(&str, Source<'_>)],
) -> std::io::Result<()> {
    let _writing = WRITING.read().unwrap_or_else(|e| e.into_inner());
    let staged = dir.join(format!("v{number}.new"));
    if staged.exists() {
        patiently(HELD_FOR, || std::fs::remove_dir_all(&staged))?;
    }
    patiently(HELD_FOR, || std::fs::create_dir_all(&staged))?;
    let write = |path: PathBuf, data: &[u8]| -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        file.write_all(data)?;
        file.sync_all()
    };
    for (i, (_, source)) in blobs.iter().enumerate() {
        let path = staged.join(i.to_string());
        match source {
            Source::Data(data) => write(path, data)?,
            // Files are never changed in place, so sharing one is safe.
            Source::Kept(from) => patiently(HELD_FOR, || {
                std::fs::hard_link(from, &path).or_else(|_| std::fs::copy(from, &path).map(drop))
            })?,
        }
    }
    let names: Vec<&str> = blobs.iter().map(|(n, _)| *n).collect();
    write(staged.join(MANIFEST), &manifest(name, display, &names))?;
    // (Refused while a scanner reads one of the files just written.)
    let version = dir.join(format!("v{number}"));
    patiently(HELD_FOR, || std::fs::rename(&staged, &version))
}

/// The containers under a provider's root, by exact name; containers in
/// the old one-file-per-blob layout are converted first.
fn containers(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let file = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() {
            continue;
        }
        if file.ends_with(".gone") {
            let _ = std::fs::remove_dir_all(&path);
        } else if file.ends_with(".damaged") {
            // Kept for the player ([`set_aside`]).
        } else if file.contains('~') {
            match current(&path) {
                Ok(Some(v)) => out.push((v.name, path)),
                Ok(None) => {}
                Err(e) => warn_once(&path, || {
                    tracing::warn!(dir = %path.display(), %e, "game save: cannot be read and is not listed");
                }),
            }
        } else if let Some(name) = decode(&file)
            && let Some(dir) = migrate(root, &name, &path)
        {
            out.push((name, dir));
        }
    }
    out.sort();
    out.dedup(); // (one just converted can be listed under both folders)
    out
}

/// Moves a container of the old layout (blob files named by encoded name,
/// a `.display` file) into a committed version, then removes it. One with a
/// blob that cannot be read stays as it is.
fn migrate(root: &Path, name: &str, old: &Path) -> Option<PathBuf> {
    let dir = container_dir(root, name);
    let done = current_named(&dir, name).ok()?.is_some(); // a crash after the commit
    if !done {
        let display = std::fs::read_to_string(old.join(".display")).unwrap_or_default();
        let mut blobs: Vec<(String, Vec<u8>)> = std::fs::read_dir(old)
            .ok()?
            .flatten()
            .filter_map(|e| Some((decode(e.file_name().to_str()?)?, e.path())))
            .map(|(blob, path)| Ok((blob, patiently(MANIFEST_HELD_FOR, || std::fs::read(&path))?)))
            .collect::<std::io::Result<_>>()
            .inspect_err(|e| tracing::warn!(dir = %old.display(), %e, "game save: an old save cannot be converted now"))
            .ok()?;
        blobs.sort();
        let sources: Vec<_> = blobs
            .iter()
            .map(|(n, d)| (n.as_str(), Source::Data(d)))
            .collect();
        commit(&dir, 1, name, &display, &sources).ok()?;
        current_named(&dir, name).ok()??;
    }
    let _ = std::fs::remove_dir_all(old); // (else at the next look)
    tracing::debug!(container = name, "game save: moved to the versioned layout");
    Some(dir)
}

fn used_bytes(root: &Path) -> u64 {
    containers(root)
        .iter()
        .filter_map(|(name, dir)| current_named(dir, name).ok().flatten())
        .map(|v| v.sizes().iter().map(|(_, size)| size).sum::<u64>())
        .sum()
}

struct Provider {
    root: PathBuf,
}
#[derive(Clone)]
struct Container {
    name: String,
    dir: PathBuf,
}
#[derive(Clone)]
struct Update {
    name: String,
    dir: PathBuf,
    display: Option<String>,
    /// Blob writes (`Some`) and deletions (`None`), in order.
    changes: Vec<(String, Option<Vec<u8>>)>,
}

/// A handle we gave out.
fn get<'a, T>(handle: *const T) -> Option<&'a T> {
    // SAFETY: handles are boxes we created and the title has not closed.
    unsafe { handle.as_ref() }
}
fn give<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}
fn take<T>(handle: *mut T) {
    if !handle.is_null() {
        // SAFETY: as in `get`; closing ends the handle.
        drop(unsafe { Box::from_raw(handle) });
    }
}

impl Provider {
    /// The provider for the only user and `config` (the service
    /// configuration id), under `saves`. An empty id names no
    /// configuration, like none: as a folder name it would be the user's
    /// folder itself, where the other configurations' folders are.
    fn open(saves: &Path, config: Option<&str>) -> Result<Provider, HRESULT> {
        let config = config.filter(|c| !c.is_empty()).unwrap_or("default");
        let root = saves
            .join(format!("{:016X}", xuser::XUID))
            .join(file_name(config));
        std::fs::create_dir_all(&root).map_err(|_| NO_ACCESS)?;
        let _saves = saves_lock();
        containers(&root); // converts old containers now
        Ok(Provider { root })
    }

    fn remaining(&self) -> u64 {
        let _saves = saves_lock();
        remaining(&self.root)
    }

    fn container(&self, name: &str) -> Container {
        Container {
            name: name.to_owned(),
            dir: container_dir(&self.root, name),
        }
    }
}

/// Quota left under a provider's root, or less if the host disk is fuller.
fn remaining(root: &Path) -> u64 {
    QUOTA
        .saturating_sub(used_bytes(root))
        .min(storage::disk_free(root))
}

/// Why an update writing `written` bytes, `replaced` of them over blobs it
/// replaces, does not fit: past the per-user quota (`used` bytes kept), or
/// past the host disk's `free` bytes, which is not the user's quota (the
/// new version is written before the old one goes, so nothing it replaces
/// counts there).
fn no_room(written: u64, replaced: u64, used: u64, free: u64) -> Option<HRESULT> {
    if written > QUOTA.saturating_sub(used) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if written > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

fn io_error(dir: &Path, e: &std::io::Error) -> HRESULT {
    tracing::warn!(dir = %dir.display(), %e, "game save: failed");
    if e.kind() == std::io::ErrorKind::StorageFull {
        OUT_OF_LOCAL_STORAGE
    } else {
        NO_ACCESS
    }
}

impl Update {
    /// Applies the update as one new version of the container.
    fn submit(&self) -> HRESULT {
        let _saves = saves_lock();
        let (current, top) = match newest(&self.dir) {
            Ok(v) => v.map_or((None, 0), |(version, top)| (Some(version), top)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, 0),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => match set_aside(&self.dir) {
                Ok(()) => (None, 0),
                Err(e) => return io_error(&self.dir, &e),
            },
            Err(e) => return io_error(&self.dir, &e),
        };
        if current.as_ref().is_some_and(|v| v.name != self.name) {
            // Another container's name hashes alike: never mix the two.
            return NO_ACCESS;
        }
        // The blobs after the update: name → new data or the kept file.
        let mut blobs: Vec<(&str, Source<'_>)> = current
            .iter()
            .flat_map(|v| {
                let kept = v.blobs.iter().enumerate();
                kept.map(|(i, n)| (n.as_str(), Source::Kept(v.blob(i))))
            })
            .collect();
        for (name, data) in &self.changes {
            blobs.retain(|(n, _)| n != name);
            if let Some(data) = data {
                blobs.push((name, Source::Data(data)));
            }
        }
        blobs.sort_by(|a, b| a.0.cmp(b.0));
        let written: usize = blobs
            .iter()
            .map(|(_, s)| match s {
                Source::Data(d) => d.len(),
                Source::Kept(_) => 0,
            })
            .sum();
        if written > MAX_UPDATE {
            return UPDATE_TOO_BIG;
        }
        let replaced: u64 = current.as_ref().map_or(0, |v| {
            let sizes = v.sizes();
            let changed = sizes.iter().filter(|(n, _)| self.changes.iter().any(|(c, _)| c == n));
            changed.map(|(_, size)| size).sum()
        });
        let root = self.dir.parent().unwrap_or(&self.dir);
        let free = storage::disk_free(root);
        if let Some(hr) = no_room(written as u64, replaced, used_bytes(root), free) {
            return hr;
        }
        let display = self.display.as_deref();
        let display = display.or(current.as_ref().map(|v| v.display.as_str()));
        let number = top + 1;
        if let Err(e) = commit(&self.dir, number, &self.name, display.unwrap_or(""), &blobs) {
            return io_error(&self.dir, &e);
        }
        // Reads the new version back, and removes those before the last only then; a crash here or a
        // file held by another program leaves them for later.
        match newest(&self.dir) {
            Ok(Some((version, _))) if version.number == number => S_OK,
            Err(e) if !damaged(&e) => S_OK, // committed, only held just now
            Ok(_) => io_error(&self.dir, &std::io::Error::other("the version just written is damaged")),
            Err(e) => io_error(&self.dir, &e),
        }
    }
}

/// Deletes a container: renamed away (one step), then removed.
fn delete(root: &Path, name: &str) -> HRESULT {
    let _saves = saves_lock();
    let dir = container_dir(root, name);
    match current_named(&dir, name) {
        Ok(Some(_)) => {}
        Ok(None) => return S_OK,
        Err(e) => return io_error(&dir, &e),
    }
    let gone = dir.with_extension("gone");
    let _ = std::fs::remove_dir_all(&gone);
    if let Err(e) = patiently(HELD_FOR, || std::fs::rename(&dir, &gone)) {
        return io_error(&dir, &e);
    }
    let _ = std::fs::remove_dir_all(&gone);
    S_OK
}

/// Reads the named blobs (all of them for `None`) of a container.
fn read(c: &Container, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _saves = saves_lock();
    let version = current_named(&c.dir, &c.name)
        .map_err(|e| io_error(&c.dir, &e))?
        .ok_or(BLOB_NOT_FOUND)?;
    let names = names.unwrap_or_else(|| version.blobs.clone());
    names
        .into_iter()
        .map(|name| {
            let i = version.blobs.iter().position(|b| *b == name).ok_or(BLOB_NOT_FOUND)?;
            let data = patiently(HELD_FOR, || std::fs::read(version.blob(i))).map_err(|e| io_error(&c.dir, &e))?;
            Ok((name, data))
        })
        .collect()
}

/// One blob as the public API lays it out: name, size, data.
const BLOB: usize = 24;

/// Blobs laid out as the title reads them: the blob array, then each name
/// (NUL-terminated) and its data, with pointers `base` plus offset.
fn layout(blobs: &[(String, Vec<u8>)], base: usize) -> Vec<u8> {
    let mut out = vec![0u8; blobs.len() * BLOB];
    for (i, (name, data)) in blobs.iter().enumerate() {
        let name_at = base + out.len();
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        let data_at = base + out.len();
        out.extend_from_slice(data);
        let entry = &mut out[i * BLOB..(i + 1) * BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    out
}

/// The names a title passes (`count` strings, or all blobs if null).
fn names(names: *const *const c_char, count: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    // SAFETY: the title passes `count` strings.
    let names = unsafe { std::slice::from_raw_parts(names, count as usize) };
    Some(names.iter().map(|&n| text(n).unwrap_or_default()).collect())
}

type This = *const Object;
type ContainerCallback = extern "system" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = extern "system" fn(*const BlobInfo, *mut c_void) -> bool;

#[repr(C)]
pub struct ContainerInfo {
    pub name: *const c_char,
    pub display_name: *const c_char,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified: i64,
    pub needs_sync: bool,
}

#[repr(C)]
pub struct BlobInfo {
    pub name: *const c_char,
    pub size: u32,
}

/// Calls `callback` with the information of each container that passes
/// `keep` until it returns false; never under our lock (it may call us).
fn report(root: &Path, keep: impl Fn(&str) -> bool, context: *mut c_void, callback: ContainerCallback) {
    let infos: Vec<(CString, CString, u32, u64, i64)> = {
        let _saves = saves_lock();
        containers(root)
            .into_iter()
            .filter(|(name, _)| keep(name))
            .filter_map(|(name, dir)| current_named(&dir, &name).ok().flatten())
            .map(|v| {
                let modified = std::fs::metadata(v.dir.join(MANIFEST))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                let size = v.sizes().iter().map(|(_, s)| s).sum();
                let count = v.blobs.len() as u32;
                (cstring(&v.name), cstring(&v.display), count, size, modified)
            })
            .collect()
    };
    for (name, display, blob_count, total_size, last_modified) in &infos {
        let info = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: *blob_count,
            total_size: *total_size,
            last_modified: *last_modified,
            needs_sync: false,
        };
        if !callback(&info, context) {
            break;
        }
    }
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

static INIT: u8 = 0;
static QUOTA_CALL: u8 = 0;
static DELETE: u8 = 0;
static READ: u8 = 0;
static SUBMIT: u8 = 0;

extern "system" fn initialize_async(
    _: This,
    _user: *const c_void,
    config: *const c_char,
    _sync_on_demand: bool,
    block: *mut AsyncBlock,
) -> HRESULT {
    let saves = runtime::title().saves();
    let result = if saves.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        Err(NO_ACCESS)
    } else {
        Ok((saves, text(config)))
    };
    xasync::pending_on(on_our_thread, block, (&raw const INIT).cast(), move || {
        let (saves, config) = result?;
        Provider::open(&saves, config.as_deref()).map(|p| xasync::bytes(give(p)))
    })
}
extern "system" fn initialize_result(
    _: This,
    block: *mut AsyncBlock,
    out: *mut *mut Provider,
) -> HRESULT {
    xasync::result(block, (&raw const INIT).cast(), out)
}
extern "system" fn close_provider(_: This, provider: *mut Provider) {
    take(provider);
}

extern "system" fn quota_async(
    _: This,
    provider: *const Provider,
    block: *mut AsyncBlock,
) -> HRESULT {
    let root = get(provider).ok_or(E_INVALIDARG).map(|p| p.root.clone());
    xasync::pending_on(on_our_thread, block, (&raw const QUOTA_CALL).cast(), move || {
        let provider = Provider { root: root? };
        Ok(xasync::bytes(provider.remaining() as i64))
    })
}
extern "system" fn quota_result(_: This, block: *mut AsyncBlock, out: *mut i64) -> HRESULT {
    xasync::result(block, (&raw const QUOTA_CALL).cast(), out)
}

extern "system" fn delete_async(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    block: *mut AsyncBlock,
) -> HRESULT {
    let what = match (get(provider), text(name)) {
        (Some(p), Some(name)) if valid_container(&name) => Ok((p.root.clone(), name)),
        (Some(_), Some(_)) => Err(INVALID_CONTAINER_NAME),
        _ => Err(E_INVALIDARG),
    };
    let unwritten = Unwritten::new();
    xasync::pending_on(on_our_thread, block, (&raw const DELETE).cast(), move || {
        let _unwritten = unwritten;
        let (root, name) = what?;
        done(delete(&root, &name))
    })
}
extern "system" fn delete_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const DELETE).cast(), 0, none, none.cast())
}

/// Reports the container if it exists; a missing one is no error, the
/// callback just does not run.
extern "system" fn container_info(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(name), Some(callback)) = (get(provider), text(name), callback) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    report(&p.root, |n| n == name, context, callback);
    S_OK
}

extern "system" fn enumerate_containers(
    _: This,
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(callback)) = (get(provider), callback) else {
        return E_INVALIDARG;
    };
    report(&p.root, |_| true, context, callback);
    S_OK
}

/// The container exists once an update to it is submitted.
extern "system" fn create_container(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    out: *mut *mut Container,
) -> HRESULT {
    let (Some(p), Some(name)) = (get(provider), text(name)) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    put(out, give(p.container(&name)))
}
extern "system" fn close_container(_: This, container: *mut Container) {
    take(container);
}

extern "system" fn enumerate_blobs(
    _: This,
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let (Some(c), Some(callback)) = (get(container), callback) else {
        return E_INVALIDARG;
    };
    let prefix = text(prefix).unwrap_or_default();
    let blobs = {
        let _saves = saves_lock();
        match current_named(&c.dir, &c.name) {
            Ok(version) => version.map(|v| v.sizes()).unwrap_or_default(),
            // Not "no blobs": the title could take the save for an empty one.
            Err(e) => return io_error(&c.dir, &e),
        }
    };
    for (name, size) in blobs.into_iter().filter(|(n, _)| n.starts_with(&prefix)) {
        let name = cstring(&name);
        let info = BlobInfo {
            name: name.as_ptr(),
            size: size as u32,
        };
        if !callback(&info, context) {
            break;
        }
    }
    S_OK
}

extern "system" fn read_blobs(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: *mut u32,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title passes its count.
    let wanted = unsafe { count.as_ref() }.copied().unwrap_or(0);
    let blobs = match read(c, names(blob_names, wanted)) {
        Ok(blobs) => blobs,
        Err(hr) => return hr,
    };
    let bytes = layout(&blobs, out as usize);
    if out.is_null() || size < bytes.len() {
        return BUFFER_TOO_SMALL;
    }
    // SAFETY: the buffer holds `size` bytes, checked above.
    unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    put(count, blobs.len() as u32)
}

/// The result of a call that hands out no data.
fn done(hr: HRESULT) -> Result<Vec<u8>, HRESULT> {
    if hr < 0 { Err(hr) } else { Ok(Vec::new()) }
}

/// Read on our thread; the result holds the layout with pointers relative to the
/// title's buffer, fixed up when the title takes it.
extern "system" fn read_async(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: u32,
    block: *mut AsyncBlock,
) -> HRESULT {
    let what = get(container).ok_or(E_INVALIDARG).map(|c| (c.clone(), names(blob_names, count)));
    xasync::pending_on(on_our_thread, block, (&raw const READ).cast(), move || {
        let (container, names) = what?;
        read(&container, names).map(|blobs| layout(&blobs, 0))
    })
}
extern "system" fn read_result(
    _: This,
    block: *mut AsyncBlock,
    size: usize,
    out: *mut u8,
    count: *mut u32,
) -> HRESULT {
    let mut used = 0;
    let hr = xasync::XAsyncGetResult(block, (&raw const READ).cast(), size, out.cast(), &mut used);
    // The documented error for a small buffer; the result stays for a
    // retry with a larger one.
    if hr == xasync::E_NOT_SUFFICIENT_BUFFER {
        return BUFFER_TOO_SMALL;
    }
    if hr < 0 {
        return hr;
    }
    // The first name follows the blob array, so its offset gives the count.
    let blobs = if used == 0 {
        0
    } else {
        // SAFETY: the result holds at least one blob entry.
        unsafe { out.cast::<usize>().read_unaligned() / BLOB }
    };
    for i in 0..blobs {
        for field in [0, 16] {
            // SAFETY: within the blob array just written.
            unsafe {
                let p = out.add(i * BLOB + field).cast::<usize>();
                p.write_unaligned(p.read_unaligned() + out as usize);
            }
        }
    }
    put(count, blobs as u32)
}

extern "system" fn create_update(
    _: This,
    container: *const Container,
    display: *const c_char,
    out: *mut *mut Update,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    put(
        out,
        give(Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: text(display),
            changes: Vec::new(),
        }),
    )
}
extern "system" fn close_update(_: This, update: *mut Update) {
    take(update);
}

extern "system" fn write_blob(
    _: This,
    update: *mut Update,
    name: *const c_char,
    data: *const u8,
    size: usize,
) -> HRESULT {
    // SAFETY: a handle we gave out; the title does not use it concurrently.
    let (Some(update), Some(name)) = (unsafe { update.as_mut() }, text(name)) else {
        return E_INVALIDARG;
    };
    if name.is_empty() || (data.is_null() && size > 0) {
        return E_INVALIDARG;
    }
    if size > MAX_UPDATE {
        return UPDATE_TOO_BIG;
    }
    let data = if size == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `size` bytes.
        unsafe { std::slice::from_raw_parts(data, size) }.to_vec()
    };
    update.changes.push((name, Some(data)));
    S_OK
}

extern "system" fn delete_blob(_: This, update: *mut Update, name: *const c_char) -> HRESULT {
    // SAFETY: as in `write_blob`.
    match (unsafe { update.as_mut() }, text(name)) {
        (Some(update), Some(name)) if !name.is_empty() => {
            update.changes.push((name, None));
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

extern "system" fn submit_async(_: This, update: *const Update, block: *mut AsyncBlock) -> HRESULT {
    // (A copy: the title may close the update as soon as this returns.)
    let update = get(update).cloned();
    let unwritten = Unwritten::new();
    let asked = std::time::Instant::now();
    xasync::pending_on(on_our_thread, block, (&raw const SUBMIT).cast(), move || {
        let _unwritten = unwritten;
        test_delay();
        let hr = update.map_or(E_INVALIDARG, |u| u.submit());
        let took = asked.elapsed();
        if took >= SLOW {
            tracing::info!(ms = took.as_millis() as u64, "game save: the disk took long; the game went on meanwhile");
        }
        done(hr)
    })
}
extern "system" fn submit_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const SUBMIT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<30> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),         // 0x18 initialize (blocking)
    initialize_async as *const (),     // 0x20
    initialize_result as *const (),    // 0x28
    close_provider as *const (),       // 0x30
    missing::<7> as *const (),         // 0x38 remaining quota (blocking)
    quota_async as *const (),          // 0x40
    quota_result as *const (),         // 0x48
    missing::<10> as *const (),        // 0x50 delete (blocking)
    delete_async as *const (),         // 0x58
    delete_result as *const (),        // 0x60
    container_info as *const (),       // 0x68
    enumerate_containers as *const (), // 0x70
    missing::<15> as *const (),        // 0x78 by name prefix
    create_container as *const (),     // 0x80
    close_container as *const (),      // 0x88
    missing::<18> as *const (),        // 0x90 all blob info
    enumerate_blobs as *const (),      // 0x98 by name prefix
    read_blobs as *const (),           // 0xa0
    read_async as *const (),           // 0xa8
    read_result as *const (),          // 0xb0
    create_update as *const (),        // 0xb8
    close_update as *const (),         // 0xc0
    write_blob as *const (),           // 0xc8
    delete_blob as *const (),          // 0xd0
    missing::<27> as *const (),        // 0xd8 submit (blocking)
    submit_async as *const (),         // 0xe0
    submit_result as *const (),        // 0xe8
]);

#[cfg(test)]
mod tests {
    use super::patiently;
    use std::io::Error;
    use std::time::Duration;

    /// A save asked for while the disk is busy: the title's call returns at once (it holds the
    /// lock its update thread needs), the call is pending, saves land in the order asked, and
    /// the end waits for them. (With the disk work inside the call the first submit never
    /// returned here.)
    #[test]
    fn a_save_does_not_hold_the_title_while_the_disk_is_busy() {
        use super::super::xasync::{AsyncBlock, E_PENDING, XAsyncGetStatus};
        let root = std::env::temp_dir().join(format!("larp-save-async-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let container = super::Provider { root: root.clone() }.container("slot");
        // The disk is busy: another operation has the saves.
        let busy = super::saves_lock();
        let (said, hears) = std::sync::mpsc::channel();
        let (dir, name) = (container.dir.clone(), container.name.clone());
        let title = std::thread::spawn(move || {
            let mut blocks: Vec<Box<AsyncBlock>> = Vec::new();
            for i in 0..8u8 {
                let update = super::give(super::Update {
                    name: name.clone(),
                    dir: dir.clone(),
                    display: None,
                    changes: vec![("data".into(), Some(vec![i; 1000]))],
                });
                let mut block = Box::new(AsyncBlock {
                    queue: std::ptr::null(),
                    context: std::ptr::null_mut(),
                    callback: None,
                    internal: [0; 4],
                });
                assert_eq!(super::submit_async(std::ptr::null(), update, &mut *block), 0);
                super::take(update);
                blocks.push(block);
            }
            let pending = blocks.iter_mut().all(|b| XAsyncGetStatus(&mut **b, false) == E_PENDING);
            said.send(pending).unwrap();
            blocks.iter_mut().all(|b| XAsyncGetStatus(&mut **b, true) == 0)
        });
        let returned = hears.recv_timeout(Duration::from_secs(10));
        assert!(super::UNWRITTEN.load(std::sync::atomic::Ordering::Acquire) >= 8);
        drop(busy);
        assert_eq!(returned, Ok(true), "the calls returned and were pending");
        assert!(title.join().unwrap(), "every save was written");
        let blobs = super::read(&container, None).unwrap();
        assert_eq!(blobs, [("data".to_owned(), vec![7u8; 1000])], "in the order asked");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The end waits for a save being written, not for ever, and then lets none begin.
    #[test]
    fn the_end_waits_for_a_save_being_written() {
        static LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());
        let (began, begun) = std::sync::mpsc::channel();
        let save = std::thread::spawn(move || {
            let _writing = LOCK.read().unwrap();
            began.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        begun.recv().unwrap();
        assert!(super::settled(&LOCK, Duration::from_millis(20)).is_none(), "still written");
        let held = super::settled(&LOCK, Duration::from_secs(10)).expect("written by then");
        assert!(save.is_finished() || save.join().is_ok());
        assert!(LOCK.try_read().is_err(), "a save begun after the end's wait");
        drop(held);
    }

    #[test]
    fn a_step_is_tried_again_only_while_another_program_holds_the_file() {
        let mut held = 3;
        let done = patiently(Duration::from_secs(10), || {
            held -= 1;
            if held > 0 { Err(Error::from_raw_os_error(32)) } else { Ok(7) }
        });
        assert_eq!((done.unwrap(), held), (7, 0));
        // Any other failure is the save's at once, and a hold that lasts is at the limit.
        let mut tries = 0;
        let full = patiently(Duration::from_secs(10), || -> std::io::Result<()> {
            tries += 1;
            Err(Error::from_raw_os_error(112))
        });
        assert_eq!((full.unwrap_err().raw_os_error(), tries), (Some(112), 1));
        let kept = patiently(Duration::ZERO, || -> std::io::Result<()> { Err(Error::from_raw_os_error(5)) });
        assert_eq!(kept.unwrap_err().raw_os_error(), Some(5));
    }

    /// An empty provider's folder for test `what`, and a container in it.
    fn slot(what: &str) -> (std::path::PathBuf, super::Container) {
        let root = std::env::temp_dir().join(format!("larp-save-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let container = super::Provider { root: root.clone() }.container("slot");
        (root, container)
    }

    fn save(c: &super::Container, value: u8) -> super::HRESULT {
        let changes = vec![("data".to_owned(), Some(vec![value; 100]))];
        super::Update { name: c.name.clone(), dir: c.dir.clone(), display: None, changes }.submit()
    }

    fn data(c: &super::Container) -> Result<u8, super::HRESULT> {
        super::read(c, None).map(|blobs| blobs[0].1[0])
    }

    /// Version `number` with `value`, beside whatever is there.
    fn version(c: &super::Container, number: u64, value: u8) {
        super::commit(&c.dir, number, &c.name, "", &[("data", super::Source::Data(&[value; 100]))]).unwrap();
    }

    fn listed(root: &std::path::Path) -> usize {
        super::containers(root).len()
    }

    /// The good version beside a damaged newest one is the save, and stays until a newer one
    /// is whole. (The older versions went before the newest had been looked at.)
    #[test]
    fn a_damaged_newest_version_does_not_cost_the_good_one_before_it() {
        type Damage = fn(&std::path::Path);
        let damages: [(&str, Damage); 5] = [
            ("cut", |v| std::fs::write(v.join("manifest"), [4, 0, 0, 0, b's']).unwrap()),
            ("zeros", |v| std::fs::write(v.join("manifest"), [0; 64]).unwrap()),
            ("empty", |v| std::fs::write(v.join("manifest"), []).unwrap()),
            ("none", |v| std::fs::remove_file(v.join("manifest")).unwrap()),
            ("blob", |v| std::fs::remove_file(v.join("0")).unwrap()),
        ];
        for (what, damage) in damages {
            let (root, c) = slot(what);
            version(&c, 3, 3);
            version(&c, 4, 4);
            damage(&c.dir.join("v4"));
            for _ in 0..2 {
                assert_eq!((listed(&root), data(&c)), (1, Ok(3)), "{what}");
                assert!(c.dir.join("v3").exists() && c.dir.join("v4").exists(), "{what}: nothing removed");
            }
            // The next save goes past both, and keeps the good one, not the damaged one.
            assert_eq!((save(&c, 5), data(&c)), (0, Ok(5)), "{what}");
            assert_eq!(versions(&c), ["v3", "v5"], "{what}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    fn versions(c: &super::Container) -> Vec<String> {
        let entries = std::fs::read_dir(&c.dir).unwrap().flatten();
        let mut names: Vec<_> = entries.map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    /// Every save keeps the one before it, which loads where the newest is damaged afterwards.
    /// Only the newest is listed and counted, and a deletion takes both.
    #[test]
    fn the_save_before_a_newest_one_damaged_later_loads() {
        let (root, c) = slot("before");
        for value in 1..=4 {
            assert_eq!(save(&c, value), 0);
        }
        assert_eq!(versions(&c), ["v3", "v4"]);
        assert_eq!((listed(&root), super::used_bytes(&root), data(&c)), (1, 100, Ok(4)));
        std::fs::write(c.dir.join("v4").join("manifest"), [0; 64]).unwrap();
        assert_eq!((listed(&root), super::used_bytes(&root), data(&c)), (1, 100, Ok(3)));
        assert_eq!(versions(&c), ["v3", "v4"]);
        assert_eq!((save(&c, 5), data(&c)), (0, Ok(5)));
        assert_eq!(versions(&c), ["v3", "v5"]);
        assert_eq!(super::delete(&root, "slot"), 0);
        assert_eq!((listed(&root), std::fs::read_dir(&root).unwrap().count()), (0, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An older version that cannot be read just now may be the only whole one: nothing goes.
    #[test]
    fn a_held_older_version_keeps_those_before_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let (root, c) = slot("held-before");
        for number in 1..=3 {
            version(&c, number, number as u8);
        }
        let manifest = c.dir.join("v2").join("manifest");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(manifest).unwrap();
        assert_eq!((listed(&root), versions(&c).len()), (1, 3));
        drop(held);
        assert_eq!((listed(&root), versions(&c)), (1, vec!["v2".to_owned(), "v3".to_owned()]));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without a whole version the slot can be saved again, and the damaged files stay.
    #[test]
    fn a_save_with_no_whole_version_is_put_aside() {
        let (root, c) = slot("aside");
        for round in 1..3 {
            version(&c, 1, 1);
            std::fs::write(c.dir.join("v1").join("manifest"), [0; 9]).unwrap();
            assert_eq!(listed(&root), 0);
            assert!(c.dir.join("v1").join("0").exists());
            assert_eq!((save(&c, 2), listed(&root), data(&c)), (0, 1, Ok(2)));
            let aside = c.dir.with_extension(format!("{round}.damaged"));
            assert_eq!(std::fs::read(aside.join("v1").join("0")).unwrap(), [1; 100]);
            assert_eq!(super::delete(&root, "slot"), 0);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file of an old version that another program holds open keeps neither the container
    /// from being listed nor the next save; the newest one held is an error that removes
    /// nothing.
    #[test]
    fn a_held_file_does_not_drop_the_container() {
        use std::os::windows::fs::OpenOptionsExt;
        let hold = |path: std::path::PathBuf| std::fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap();
        let (root, c) = slot("held");
        version(&c, 1, 1);
        version(&c, 2, 2);
        let held = hold(c.dir.join("v1").join("0"));
        assert_eq!((listed(&root), data(&c)), (1, Ok(2)));
        assert_eq!((save(&c, 3), data(&c)), (0, Ok(3)));
        assert!(c.dir.join("v1").exists());
        drop(held);
        assert_eq!((listed(&root), c.dir.join("v1").exists()), (1, false));

        version(&c, 4, 4);
        let held = hold(c.dir.join("v4").join("manifest"));
        assert!(super::current(&c.dir).is_err_and(|e| super::held_elsewhere(&e)));
        assert!(save(&c, 9) < 0);
        assert!(c.dir.join("v3").exists() && c.dir.join("v4").exists());
        drop(held);
        assert_eq!(data(&c), Ok(4));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A save of the old layout stays whole where one of its blobs cannot be read now.
    #[test]
    fn an_old_save_is_converted_whole_or_not_at_all() {
        use std::os::windows::fs::OpenOptionsExt;
        let (root, c) = slot("old");
        let old = root.join("slot");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("a"), [1]).unwrap();
        std::fs::write(old.join("b"), [2]).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(old.join("b")).unwrap();
        assert_eq!(listed(&root), 0);
        assert!(old.join("a").exists() && !c.dir.exists());
        drop(held);
        assert_eq!((listed(&root), old.exists()), (1, false));
        assert_eq!(super::read(&c, None).unwrap(), [("a".to_owned(), vec![1]), ("b".to_owned(), vec![2])]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
