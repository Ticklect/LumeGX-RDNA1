use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};

use crate::Converter;

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        Self::from_parts(converter, &[input])
    }

    /// The key of the input made of `parts` in order, hashed as they are (no
    /// copy of them joined): the same as [`CacheKey::new`] of their concatenation.
    pub fn from_parts(converter: &dyn Converter, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(converter.id().as_bytes());
        h.update(&[0]);
        h.update(&converter.version().to_le_bytes());
        for part in parts {
            h.update(part);
        }
        CacheKey(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Entries waiting for the background writer, at most; one more is not kept
/// on disk (counted, [`CacheStats::dropped`]).
const WRITER_QUEUE_CAP: usize = 4096;

/// Bytes of entries waiting for the background writer, at most.
const PENDING_BYTES: usize = 64 << 20;

/// What [`Cache::get_or_insert_with`] writes after each entry's bytes:
/// `[payload][blake3(payload): 32 bytes][TRAILER_MAGIC]`. An entry whose
/// trailer does not match its bytes (a write cut short) is made again.
const TRAILER_MAGIC: &[u8; 8] = b"LRPCHK1\0";
const TRAILER_HASH: usize = 32;
const TRAILER_LEN: usize = TRAILER_HASH + TRAILER_MAGIC.len();

/// What an entry's trailer says of its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Integrity {
    /// The trailer matched and is cut off: the payload remains.
    Verified,
    /// No trailer (or not one of ours): the decoder alone judges the bytes.
    Unframed,
    /// A trailer whose hash is not the payload's: a torn or damaged write.
    Corrupt,
}

fn verify_trailer(bytes: &mut Vec<u8>) -> Integrity {
    let len = bytes.len();
    if len < TRAILER_LEN || !bytes.ends_with(TRAILER_MAGIC) {
        return Integrity::Unframed;
    }
    let payload = len - TRAILER_LEN;
    if blake3::hash(&bytes[..payload]).as_bytes()[..] != bytes[payload..payload + TRAILER_HASH] {
        return Integrity::Corrupt;
    }
    bytes.truncate(payload);
    Integrity::Verified
}

fn trailer(payload: &[u8]) -> [u8; TRAILER_LEN] {
    let mut t = [0u8; TRAILER_LEN];
    t[..TRAILER_HASH].copy_from_slice(blake3::hash(payload).as_bytes());
    t[TRAILER_HASH..].copy_from_slice(TRAILER_MAGIC);
    t
}

/// What one read of an entry found.
enum DiskRead<T> {
    Hit(T),
    Missing,
    /// There but not usable (unreadable, or the decoder refused it): replaced.
    Unusable,
    /// Its trailer does not match: replaced.
    Corrupt,
}

enum WriteJob {
    Entry { path: PathBuf, bytes: Arc<[u8]>, replace: bool },
    Flush(SyncSender<()>),
}

/// Entries handed to the writer and not yet written, by path: a look-up
/// finds them there.
#[derive(Debug, Default)]
struct Pending {
    entries: HashMap<PathBuf, Arc<[u8]>>,
    bytes: usize,
}

/// What became of the entries made since the cache was opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Written to disk.
    pub written: u64,
    /// Never handed to the writer: its queue or its memory was full, or it
    /// has no thread. Made again at the next start.
    pub dropped: u64,
    /// Handed to the writer, whose write failed (a full disk, a folder that
    /// takes no files, a rename refused). Made again at the next start.
    pub failed: u64,
    /// Read with a trailer that did not match (a write cut short): made again
    /// and replaced.
    pub corrupt: u64,
}

#[derive(Debug)]
struct Inner {
    root: PathBuf,
    queue_cap: usize,
    pending_cap: usize,
    pending: Arc<Mutex<Pending>>,
    writer: OnceLock<Option<SyncSender<WriteJob>>>,
    written: Arc<AtomicU64>,
    dropped: AtomicU64,
    failed: Arc<AtomicU64>,
    corrupt: AtomicU64,
    /// Each set by the first of its kind, which is said: the rest are counted.
    said_dropped: AtomicBool,
    said_failed: Arc<AtomicBool>,
    said_corrupt: AtomicBool,
    /// Held by a test to stop the writer before its next entry.
    #[cfg(test)]
    gate: Arc<Mutex<()>>,
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    inner: Arc<Inner>,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        larp_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Self::at(root, WRITER_QUEUE_CAP, PENDING_BYTES))
    }

    fn at(root: PathBuf, queue_cap: usize, pending_cap: usize) -> Self {
        Cache {
            inner: Arc::new(Inner {
                root,
                queue_cap,
                pending_cap,
                pending: Arc::default(),
                writer: OnceLock::new(),
                written: Arc::default(),
                dropped: AtomicU64::new(0),
                failed: Arc::default(),
                corrupt: AtomicU64::new(0),
                said_dropped: AtomicBool::new(false),
                said_failed: Arc::default(),
                said_corrupt: AtomicBool::new(false),
                #[cfg(test)]
                gate: Arc::default(),
            }),
        }
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.inner.root.join(&hex[..2]).join(&hex[2..])
    }

    /// What became of the entries made since the cache was opened.
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            written: self.inner.written.load(Ordering::Relaxed),
            dropped: self.inner.dropped.load(Ordering::Relaxed),
            failed: self.inner.failed.load(Ordering::Relaxed),
            corrupt: self.inner.corrupt.load(Ordering::Relaxed),
        }
    }

    /// Entries handed to the writer and not yet written (or failed).
    pub fn waiting(&self) -> usize {
        self.inner.pending.lock().unwrap_or_else(|e| e.into_inner()).entries.len()
    }

    /// Waits up to `timeout` for the entries handed to the writer to be
    /// written; true when none is left waiting.
    pub fn flush(&self, timeout: std::time::Duration) -> bool {
        let Some(Some(sender)) = self.inner.writer.get() else {
            return true;
        };
        let began = std::time::Instant::now();
        let (tx, rx) = sync_channel(1);
        let mut barrier = WriteJob::Flush(tx);
        loop {
            match sender.try_send(barrier) {
                Ok(()) => return rx.recv_timeout(timeout.saturating_sub(began.elapsed())).is_ok(),
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
                Err(std::sync::mpsc::TrySendError::Full(job)) => barrier = job,
            }
            if began.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn note_dropped(&self, why: &str, bytes: usize) {
        let n = self.inner.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.inner.said_dropped.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "cache: an entry of {bytes} bytes is not kept on disk ({why}); {n} so far, each is made again at the \
                 next start (said once; the count is in the cache's summary)"
            );
        }
    }

    fn note_corrupt(&self, path: &Path) {
        let n = self.inner.corrupt.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.inner.said_corrupt.swap(true, Ordering::Relaxed) {
            let name = path.strip_prefix(&self.inner.root).unwrap_or(path);
            tracing::warn!(
                entry = %name.display(),
                "cache: an entry failed its integrity check (a write cut short); {n} so far, each is made again and \
                 replaced (said once)"
            );
        }
    }

    /// The value kept for `key` (in the writer's queue, or on disk, as
    /// `decode` reads it), else the one `convert` makes now, given at once
    /// while its bytes are written by a background thread: a write that is
    /// dropped or fails loses only the entry, never the value. Concurrent
    /// callers of one key make it once. Returns `(value, hit)`.
    ///
    /// `decode` must refuse bytes that are not a whole entry (zeroed,
    /// truncated, or longer): the trailer catches a torn write, `decode`
    /// what a crash leaves after the rename. An error of `convert` is given
    /// as it is and nothing is kept.
    pub fn get_or_insert_with<T>(
        &self,
        key: &CacheKey,
        decode: impl Fn(&[u8]) -> Option<T>,
        convert: impl FnOnce() -> Result<(T, Vec<u8>)>,
    ) -> Result<(T, bool)> {
        let path = self.path_for(key);
        let pending = || -> Option<T> {
            let bytes = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner()).entries.get(&path).cloned()?;
            decode(&bytes)
        };
        let read = || -> DiskRead<T> {
            let _zone = larp_tracy::zone!("cache: read");
            match std::fs::read(&path) {
                Ok(mut bytes) => {
                    if verify_trailer(&mut bytes) == Integrity::Corrupt {
                        return DiskRead::Corrupt;
                    }
                    match decode(&bytes) {
                        Some(value) => DiskRead::Hit(value),
                        None => DiskRead::Unusable,
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => DiskRead::Missing,
                Err(_) => DiskRead::Unusable,
            }
        };
        if let Some(value) = pending() {
            return Ok((value, true));
        }
        if let DiskRead::Hit(value) = read() {
            return Ok((value, true));
        }
        // A miss: one caller makes it, the others of this key wait for it.
        let flight = Flight::new(&path);
        let _made_here = flight.lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = pending() {
            return Ok((value, true));
        }
        let replace = match read() {
            DiskRead::Hit(value) => return Ok((value, true)),
            DiskRead::Missing => false,
            DiskRead::Unusable => true,
            DiskRead::Corrupt => {
                self.note_corrupt(&path);
                true
            }
        };
        let (value, bytes) = convert()?;
        // Queued before the flight ends: its waiters find it there.
        self.enqueue(path.clone(), bytes, replace);
        Ok((value, false))
    }

    fn enqueue(&self, path: PathBuf, bytes: Vec<u8>, replace: bool) {
        let Some(sender) = self.inner.writer.get_or_init(|| spawn_writer(&self.inner)) else {
            self.note_dropped("no writer thread", bytes.len());
            return;
        };
        let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.entries.contains_key(&path) {
            return;
        }
        if bytes.len() > self.inner.pending_cap.saturating_sub(pending.bytes) {
            drop(pending);
            self.note_dropped("the writer is behind: its memory is full", bytes.len());
            return;
        }
        let bytes: Arc<[u8]> = bytes.into();
        if sender.try_send(WriteJob::Entry { path: path.clone(), bytes: bytes.clone(), replace }).is_ok() {
            pending.bytes += bytes.len();
            pending.entries.insert(path, bytes);
        } else {
            drop(pending);
            self.note_dropped("the writer is behind: its queue is full", bytes.len());
        }
    }

    /// Returns the cached output for `input`, converting it first if needed.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let looking = larp_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        let found = path.is_file();
        drop(looking);
        if found {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(path);
        }
        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let _zone = larp_tracy::zone!("cache: write");
        let dir = path.parent().expect("hashed path has a parent");
        std::fs::create_dir_all(dir)?;
        // Write-then-rename so readers never see partial output.
        let tmp = tempfile_in(dir);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let written = file.write_all(&output);
        drop(file);
        let published = written.and_then(|()| std::fs::rename(&tmp, &path));
        if published.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        published?;
        Ok(path)
    }
}

/// The writer: one thread that writes what [`Cache::enqueue`] hands it, in
/// order. A failed write is counted and the first is said.
fn spawn_writer(inner: &Inner) -> Option<SyncSender<WriteJob>> {
    let (sender, jobs) = sync_channel(inner.queue_cap);
    let pending = inner.pending.clone();
    let (written, failed, said_failed) = (inner.written.clone(), inner.failed.clone(), inner.said_failed.clone());
    #[cfg(test)]
    let gate = inner.gate.clone();
    let spawned = std::thread::Builder::new().name("larp-cache-writer".into()).spawn(move || {
        larp_core::stack::commit();
        for job in jobs {
            match job {
                WriteJob::Entry { path, bytes, replace } => {
                    #[cfg(test)]
                    drop(gate.lock().unwrap_or_else(|e| e.into_inner()));
                    match write_entry(&path, &bytes, replace) {
                        Ok(()) => {
                            written.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            let n = failed.fetch_add(1, Ordering::Relaxed) + 1;
                            if !said_failed.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    error = %format!("{e:#}"),
                                    path = %path.display(),
                                    "cache: an entry could not be written; {n} so far, each is made again at the next \
                                     start (said once; the count is in the cache's summary)"
                                );
                            }
                        }
                    }
                    let mut state = pending.lock().unwrap_or_else(|e| e.into_inner());
                    state.entries.remove(&path);
                    state.bytes -= bytes.len();
                }
                WriteJob::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    match spawned {
        Ok(_) => Some(sender),
        Err(e) => {
            tracing::warn!(error = %e, "cache: no writer thread; what is made is not kept on disk this run");
            None
        }
    }
}

/// Writes `payload` and its trailer beside `path`, then renames it there, so
/// a reader sees a whole entry or none. Without `replace` an entry already
/// there (another process's) is kept.
fn write_entry(path: &Path, payload: &[u8], replace: bool) -> Result<()> {
    let _zone = larp_tracy::zone!("cache: write");
    if !replace && is_usable(path) {
        return Ok(());
    }
    let dir = path.parent().expect("hashed path has a parent");
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // A name left by a process that crashed is passed over.
    let (tmp, mut file) = loop {
        let candidate = tempfile_in(dir);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", candidate.display())),
        }
    };
    // No sync per file: a crash of the process leaves the pages to the system;
    // one of the system's is caught by the trailer or by the decoder.
    let written = file.write_all(payload).and_then(|()| file.write_all(&trailer(payload)));
    drop(file);
    let published = written.and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = published {
        let _ = std::fs::remove_file(&tmp);
        // Another process published it meanwhile: it is kept.
        if !replace && is_usable(path) {
            return Ok(());
        }
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// An entry is never empty: an empty file is a write cut short.
fn is_usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

type FlightMap = HashMap<PathBuf, Arc<Mutex<()>>>;

/// The keys being made now, each with the lock its callers wait on.
fn flights() -> &'static Mutex<FlightMap> {
    static FLIGHTS: OnceLock<Mutex<FlightMap>> = OnceLock::new();
    FLIGHTS.get_or_init(Mutex::default)
}

struct Flight<'a> {
    path: &'a Path,
    lock: Option<Arc<Mutex<()>>>,
}

impl<'a> Flight<'a> {
    fn new(path: &'a Path) -> Self {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        let lock = Arc::clone(active.entry(path.to_path_buf()).or_default());
        Self { path, lock: Some(lock) }
    }

    fn lock(&self) -> &Mutex<()> {
        self.lock.as_deref().expect("live flight")
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        // Released under the map's lock, so the last caller to leave removes it.
        drop(self.lock.take());
        if active.get(self.path).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            active.remove(self.path);
        }
    }
}

fn tempfile_in(dir: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let root = tempfile_in(&std::env::temp_dir());
            std::fs::create_dir(&root).unwrap();
            Dir(root)
        }

        fn cache(&self) -> Cache {
            Cache::at(self.0.clone(), WRITER_QUEUE_CAP, PENDING_BYTES)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Id;

    impl Converter for Id {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, _: &[u8]) -> Result<Vec<u8>> {
            unreachable!("keys only")
        }
    }

    fn key(input: &[u8]) -> CacheKey {
        CacheKey::new(&Id, input)
    }

    /// An entry of the tests: its magic, the value's length, then the value; a decoder that
    /// refuses any other length, as the cache asks of one.
    fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
        let (&len, value) = bytes.strip_prefix(b"E1")?.split_first()?;
        (value.len() == usize::from(len)).then(|| value.to_vec())
    }

    fn entry(value: &[u8]) -> Vec<u8> {
        [&b"E1"[..], &[value.len() as u8], value].concat()
    }

    fn get(cache: &Cache, k: &CacheKey, value: &[u8], made: &AtomicUsize) -> (Vec<u8>, bool) {
        cache
            .get_or_insert_with(k, decode, || {
                made.fetch_add(1, Ordering::Relaxed);
                Ok((value.to_vec(), entry(value)))
            })
            .unwrap()
    }

    fn settle(cache: &Cache) {
        assert!(cache.flush(Duration::from_secs(10)));
    }

    #[test]
    fn parts_key_as_their_concatenation() {
        assert_eq!(CacheKey::from_parts(&Id, &[b"ab", b"", b"c"]), CacheKey::new(&Id, b"abc"));
    }

    #[test]
    fn a_miss_gives_the_value_at_once_and_the_next_start_reads_it() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        let k = key(b"one");
        let cache = dir.cache();
        assert_eq!(get(&cache, &k, b"v", &made), (b"v".to_vec(), false));
        settle(&cache);
        assert_eq!(cache.stats().written, 1);
        // Another start: from the disk, with its trailer checked.
        let again = dir.cache();
        assert_eq!(get(&again, &k, b"other", &made), (b"v".to_vec(), true));
        assert_eq!(made.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_truncated_entry_is_made_again_and_replaced() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        let k = key(b"torn");
        let cache = dir.cache();
        get(&cache, &k, b"value", &made);
        settle(&cache);
        let path = cache.path_for(&k);
        let whole = std::fs::read(&path).unwrap();
        // Cut inside the trailer, then inside the payload: neither is served.
        for cut in [whole.len() - 3, 3] {
            std::fs::write(&path, &whole[..cut]).unwrap();
            let fresh = dir.cache();
            assert_eq!(get(&fresh, &k, b"value", &made), (b"value".to_vec(), false), "cut at {cut}");
            settle(&fresh);
            assert_eq!(std::fs::read(&path).unwrap(), whole, "replaced whole");
        }
        // A payload changed under an intact trailer is caught by the hash.
        let mut flipped = whole.clone();
        flipped[2] ^= 1;
        std::fs::write(&path, &flipped).unwrap();
        let fresh = dir.cache();
        assert_eq!(get(&fresh, &k, b"value", &made), (b"value".to_vec(), false));
        assert_eq!(fresh.stats().corrupt, 1);
        assert_eq!(made.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn a_failed_rename_loses_the_entry_not_the_value() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        let k = key(b"rename");
        let cache = dir.cache();
        // A folder where the entry goes: the rename onto it fails.
        let path = cache.path_for(&k);
        std::fs::create_dir_all(path.join("in-the-way")).unwrap();
        assert_eq!(get(&cache, &k, b"v", &made), (b"v".to_vec(), false));
        settle(&cache);
        assert_eq!(cache.stats(), CacheStats { written: 0, dropped: 0, failed: 1, corrupt: 0 });
        // No file left beside it.
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left.len(), 1, "{left:?}");
        // And the next start makes it again.
        assert_eq!(get(&dir.cache(), &k, b"v", &made), (b"v".to_vec(), false));
    }

    #[test]
    fn a_cache_folder_that_takes_no_files_still_gives_every_value() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        let cache = dir.cache();
        let keys: Vec<CacheKey> = (0..64u8).map(|i| key(&[i])).collect();
        // Each shard folder taken by a file: no entry can be written under it.
        for k in &keys {
            let shard = cache.path_for(k).parent().unwrap().to_path_buf();
            if !shard.exists() {
                std::fs::write(&shard, b"").unwrap();
            }
        }
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(get(&cache, k, &[i as u8], &made), (vec![i as u8], false));
        }
        settle(&cache);
        assert_eq!(cache.stats().failed, 64);
        assert_eq!(cache.stats().written, 0);
    }

    #[test]
    fn a_full_queue_drops_entries_and_counts_them() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        // Room for no entry's bytes.
        let cache = Cache::at(dir.0.clone(), WRITER_QUEUE_CAP, 1);
        assert_eq!(get(&cache, &key(b"a"), b"value", &made), (b"value".to_vec(), false));
        assert_eq!(cache.stats().dropped, 1);
    }

    #[test]
    fn concurrent_callers_make_a_key_once() {
        const THREADS: usize = 16;
        let dir = Dir::new();
        let cache = dir.cache();
        let made = AtomicUsize::new(0);
        let start = Barrier::new(THREADS);
        let k = key(b"shared");
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    start.wait();
                    let got = cache
                        .get_or_insert_with(&k, decode, || {
                            made.fetch_add(1, Ordering::Relaxed);
                            std::thread::sleep(Duration::from_millis(30));
                            Ok((b"v".to_vec(), entry(b"v")))
                        })
                        .unwrap();
                    assert_eq!(got.0, b"v");
                });
            }
        });
        assert_eq!(made.load(Ordering::Relaxed), 1);
        settle(&cache);
        assert!(!flights().lock().unwrap().contains_key(&cache.path_for(&k)));
    }

    #[test]
    fn concurrent_writers_of_two_starts_leave_one_whole_entry() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        // Two caches on one folder, as two processes: each makes every key.
        let (a, b) = (dir.cache(), dir.cache());
        let keys: Vec<CacheKey> = (0..200u32).map(|i| key(&i.to_le_bytes())).collect();
        std::thread::scope(|s| {
            for cache in [&a, &b] {
                let (keys, made) = (&keys, &made);
                s.spawn(move || {
                    for (i, k) in keys.iter().enumerate() {
                        get(cache, k, &(i as u32).to_le_bytes(), made);
                    }
                });
            }
        });
        settle(&a);
        settle(&b);
        let reader = dir.cache();
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(get(&reader, k, b"never", &made), ((i as u32).to_le_bytes().to_vec(), true));
        }
        let s = [a.stats(), b.stats()];
        assert_eq!(s.iter().map(|s| s.failed + s.dropped).sum::<u64>(), 0, "{s:?}");
    }

    #[test]
    fn a_flush_waits_for_every_queued_entry_and_no_longer_than_asked() {
        let dir = Dir::new();
        let made = AtomicUsize::new(0);
        let cache = dir.cache();
        // Nothing queued, no writer yet: at once.
        assert!(cache.flush(Duration::ZERO));
        let keys: Vec<CacheKey> = (0..500u32).map(|i| key(&i.to_le_bytes())).collect();
        for (i, k) in keys.iter().enumerate() {
            get(&cache, k, &(i as u32).to_le_bytes(), &made);
        }
        assert!(cache.flush(Duration::from_secs(30)));
        assert_eq!(cache.waiting(), 0);
        assert_eq!(cache.stats().written, 500);
        for k in &keys {
            assert!(cache.path_for(k).is_file());
        }
        // A writer held up (as by a slow disk: here before its next write):
        // the flush gives up after its time, and the entries are written once it goes on.
        let held = cache.inner.gate.lock().unwrap();
        let more: Vec<CacheKey> = (500..600u32).map(|i| key(&i.to_le_bytes())).collect();
        for k in &more {
            get(&cache, k, b"m", &made);
        }
        let began = std::time::Instant::now();
        assert!(!cache.flush(Duration::from_millis(200)));
        assert!(began.elapsed() < Duration::from_secs(5), "bounded");
        drop(held);
        assert!(cache.flush(Duration::from_secs(30)));
        assert_eq!(cache.stats().written, 600);
    }

    #[test]
    fn an_error_of_the_conversion_keeps_nothing() {
        let dir = Dir::new();
        let cache = dir.cache();
        let k = key(b"err");
        let got = cache.get_or_insert_with(&k, decode, || -> Result<(Vec<u8>, Vec<u8>)> { anyhow::bail!("refused") });
        assert_eq!(format!("{:#}", got.unwrap_err()), "refused");
        settle(&cache);
        assert!(!cache.path_for(&k).exists());
    }
}
