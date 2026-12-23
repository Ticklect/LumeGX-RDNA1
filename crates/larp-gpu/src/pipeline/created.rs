//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Five files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]).
//! [`DRAWN_FILE`]: the keys of the graphics pipelines a draw asked for
//! ([`note_drawn`], `LARP_KEEP_DRAWN`). [`DISPATCHED_FILE`]: the keys of
//! the compute pipelines a dispatch asked for ([`note_dispatched`]). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside. The startup pass also builds the writer's index. If a save
//! wins the race or no preload runs, the writer builds it instead. A file's
//! reading ends at the first record that does not read (one a kill cut
//! short), and the next append writes over it.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::PCSTR;

use super::Shader;
use super::host::GraphicsState;

const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
const QUADS_FILE: &str = "quad-pipelines.txt";
/// The keys of the graphics pipelines a draw asked for, a line each
/// ([`note_drawn`]): the next start keeps them once made (`make::drawn_before`).
/// A line is the key and the session it was last drawn in (`<key> <session>`);
/// a line of the first builds has the key alone ([`drawn_list`]).
const DRAWN_FILE: &str = "drawn-pipelines.txt";
/// The most entries the drawn list keeps, the most recently drawn first: each
/// kept pipeline holds its driver code in memory for the run (some 150 to 200
/// KB of the host's and 70 KB of the card's each, measured on an RX 7800 XT).
const DRAWN_CAP: usize = 6000;
/// Sessions an entry of the drawn list stays without being drawn again.
const DRAWN_AGE: u32 = 10;
/// The keys of the compute pipelines a dispatch asked for, a line each
/// ([`note_dispatched`]): a `drawn` hold makes those first
/// (`make::hold_drawn`). Appended to, never aged or capped: the title's
/// compute pipelines are one set of some 2,700, all created before its world.
const DISPATCHED_FILE: &str = "dispatched-pipelines.txt";

/// The stages a record names, by their number in it.
const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        Record { shaders: Vec::new(), count: 0, state: stream.then(Vec::new) }
    }

    pub(crate) fn shader(&mut self, s: &Shader) {
        let (Some(stage), Ok(hash)) = (STAGES.iter().position(|&n| n == s.stage), u64::from_str_radix(&s.hash, 16))
        else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&hash.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, kind: u32, at: *const u8, size: usize) {
        let Some(state) = &mut self.state else { return };
        let mut data = Vec::new();
        if kind == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    return;
                }
                let elements = std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                data.extend_from_slice(&layout.NumElements.to_le_bytes());
                for e in elements {
                    let name = CStr::from_ptr(e.SemanticName.0.cast()).to_bytes();
                    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    data.extend_from_slice(name);
                    for field in [
                        e.SemanticIndex,
                        e.Format.0 as u32,
                        e.InputSlot,
                        e.AlignedByteOffset,
                        e.InputSlotClass.0 as u32,
                        e.InstanceDataStepRate,
                    ] {
                        data.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(at.add(4), size.saturating_sub(4)) });
        }
        state.extend_from_slice(&kind.to_le_bytes());
        state.extend_from_slice(&(data.len() as u32).to_le_bytes());
        state.extend_from_slice(&data);
    }

    fn body(&self) -> Vec<u8> {
        let mut body = vec![self.count];
        body.extend_from_slice(&self.shaders);
        body.push(u8::from(self.state.is_some()));
        body.extend_from_slice(self.state.as_deref().unwrap_or_default());
        body
    }
}

/// This run's creations: their keys and their shaders' hashes, and what
/// of them is not looked up in the files yet (records by key, containers
/// by hash); and the pipelines a draw asked a quad mask variant of.
#[derive(Default)]
struct Noted {
    keys: HashSet<String>,
    fresh: Vec<(String, Vec<u8>)>,
    shaders: HashSet<String>,
    fresh_shaders: Vec<Arc<Shader>>,
    quads: HashSet<String>,
    fresh_quads: Vec<String>,
    drawn: HashSet<String>,
    fresh_drawn: Vec<String>,
    dispatched: HashSet<String>,
    fresh_dispatched: Vec<String>,
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if !noted.keys.contains(key) {
        noted.keys.insert(key.to_owned());
        noted.fresh.push((key.to_owned(), record.body()));
        for s in shaders {
            if !noted.shaders.contains(&s.hash) {
                noted.shaders.insert(s.hash.clone());
                noted.fresh_shaders.push(Arc::clone(s));
            }
        }
    }
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(key.to_owned()) {
        noted.fresh_quads.push(key.to_owned());
    }
}

/// A draw asked for the graphics pipeline with `key` (its first ask in
/// this run, `make::ready`).
pub(crate) fn note_drawn(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.drawn.insert(key.to_owned()) {
        noted.fresh_drawn.push(key.to_owned());
    }
}

/// A dispatch asked for the compute pipeline with `key` (its first ask in
/// this run, `make::ready`).
pub(crate) fn note_dispatched(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.dispatched.insert(key.to_owned()) {
        noted.fresh_dispatched.push(key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|n| {
        !n.fresh.is_empty()
            || !n.fresh_shaders.is_empty()
            || !n.fresh_quads.is_empty()
            || !n.fresh_drawn.is_empty()
            || !n.fresh_dispatched.is_empty()
    })
}

/// The files as the saves of this run know them: the keys of the list's
/// records, the hashes of the stored containers, each file's length up to
/// its last whole record, and the pipelines with a quad mask variant.
struct Disk {
    keys: HashSet<String>,
    whole: u64,
    shaders: HashSet<String>,
    shaders_whole: u64,
    quads: HashSet<String>,
    /// The drawn list was written anew this run (its aged and capped
    /// entries, [`drawn_kept`]); later saves append.
    drawn_rewritten: bool,
    /// The compute pipelines a dispatch of some run asked for.
    dispatched: HashSet<String>,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

/// Only NotFound describes a new catalogue. Treating permission/sharing/I/O errors
/// as empty gives append an offset of zero against an existing catalogue.
fn read_or_new(path: &Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result,
    }
}

fn read_disk(dir: &Path) -> std::io::Result<Disk> {
    let (records, whole) = parse(&read_or_new(&dir.join(FILE))?);
    let mut shaders = HashSet::new();
    let shaders_whole = visit_shaders(&read_or_new(&dir.join(SHADERS_FILE))?, |hash, _| {
        shaders.insert(hash.to_hex()[..16].to_owned());
    });
    Ok(Disk {
        keys: records.iter().map(|l| l.key().to_owned()).collect(),
        whole,
        shaders,
        shaders_whole,
        quads: quads(),
        drawn_rewritten: false,
        dispatched: dispatched(),
    })
}

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append<'a>(
    path: &Path,
    whole: u64,
    tag: &[u8; 8],
    bodies: impl Iterator<Item = &'a [u8]>,
) -> std::io::Result<u64> {
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    match file.metadata()?.len().cmp(&whole) {
        std::cmp::Ordering::Greater => file.set_len(whole)?, // drop a torn tail
        // Never extend a short file with zeros up to a stale writer offset.
        std::cmp::Ordering::Less => return Err(std::io::ErrorKind::UnexpectedEof.into()),
        // Ordinary append, including a container file with a live read mapping:
        // don't request SetEndOfFile to the size the file already has.
        std::cmp::Ordering::Equal => {}
    }
    file.seek(SeekFrom::Start(whole))?;
    // A cold cache can contain hundreds of MB. Stream the existing bytes
    // instead of collecting a second complete file in the writer.
    let mut out = std::io::BufWriter::with_capacity(256 * 1024, file);
    let mut end = whole;
    if whole == 0 {
        out.write_all(tag)?;
        end += tag.len() as u64;
    }
    for body in bodies {
        out.write_all(&(body.len() as u32).to_le_bytes())?;
        out.write_all(body)?;
        end += 4 + body.len() as u64;
    }
    out.flush()?;
    out.get_ref().sync_data()?;
    Ok(end)
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
pub(crate) fn save() -> Option<std::io::Result<(usize, usize)>> {
    let dir = super::blobs::dir()?;
    // Held over the writes: one save at a time.
    let mut disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    if disk.is_none() {
        if !waiting() {
            return None;
        }
        // A transient read error is not an empty cache. Retry before draining
        // the producer queues or touching either file's end offset.
        match read_disk(dir) {
            Ok(initial) => *disk = Some(initial),
            Err(e) => return Some(Err(e)),
        }
    }
    let (fresh, fresh_shaders, fresh_quads, fresh_drawn, fresh_dispatched) = {
        let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let noted = noted.as_mut()?;
        (
            std::mem::take(&mut noted.fresh),
            std::mem::take(&mut noted.fresh_shaders),
            std::mem::take(&mut noted.fresh_quads),
            std::mem::take(&mut noted.fresh_drawn),
            std::mem::take(&mut noted.fresh_dispatched),
        )
    };
    if fresh.is_empty()
        && fresh_shaders.is_empty()
        && fresh_quads.is_empty()
        && fresh_drawn.is_empty()
        && fresh_dispatched.is_empty()
    {
        return None;
    }
    let disk = disk.as_mut()?;
    let new_shaders: Vec<_> = fresh_shaders.into_iter().filter(|s| !disk.shaders.contains(&s.hash)).collect();
    let new: Vec<_> = fresh.into_iter().filter(|(key, _)| !disk.keys.contains(key)).collect();
    let new_quads: Vec<_> = fresh_quads.into_iter().filter(|key| !disk.quads.contains(key)).collect();
    // Each pipeline once a run (`note_drawn`), listed already or not: its
    // line with this session's number keeps it from ageing.
    let new_drawn = fresh_drawn;
    let new_dispatched: Vec<_> = fresh_dispatched.into_iter().filter(|key| !disk.dispatched.contains(key)).collect();
    let put_back =
        |new_shaders, new, new_quads: Vec<String>, new_drawn: Vec<String>, new_dispatched: Vec<String>| {
            if let Some(noted) = NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                noted.fresh_shaders.extend::<Vec<Arc<Shader>>>(new_shaders);
                noted.fresh.extend::<Vec<_>>(new);
                noted.fresh_quads.extend(new_quads);
                noted.fresh_drawn.extend(new_drawn);
                noted.fresh_dispatched.extend(new_dispatched);
            }
        };
    if !new_shaders.is_empty() {
        let containers: Vec<_> = new_shaders.iter().map(|s| s.container.bytes()).collect();
        match append(
            &dir.join(SHADERS_FILE),
            disk.shaders_whole,
            SHADERS_TAG,
            containers.iter().map(|c| &c[..]),
        ) {
            Ok(whole) => {
                disk.shaders_whole = whole;
                disk.shaders.extend(new_shaders.into_iter().map(|s| s.hash.clone()));
            }
            Err(e) => {
                put_back(new_shaders, new, new_quads, new_drawn, new_dispatched);
                return Some(Err(e));
            }
        }
    }
    if !new.is_empty() {
        match append(&dir.join(FILE), disk.whole, TAG, new.iter().map(|(_, body)| body.as_slice())) {
            Ok(whole) => disk.whole = whole,
            Err(e) => {
                put_back(Vec::new(), new, new_quads, new_drawn, new_dispatched);
                return Some(Err(e));
            }
        }
    }
    let count = new.len();
    disk.keys.extend(new.into_iter().map(|(key, _)| key));
    // A line each, appended; a line a kill cut short is a key no pipeline
    // has, read and ignored.
    let append_lines = |file: &str, keys: &[String]| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(file))
            .and_then(|mut f| f.write_all(keys.iter().map(|key| format!("{key}\n")).collect::<String>().as_bytes()))
    };
    if !new_quads.is_empty() {
        match append_lines(QUADS_FILE, &new_quads) {
            Ok(()) => disk.quads.extend(new_quads),
            Err(e) => {
                put_back(Vec::new(), Vec::new(), new_quads, new_drawn, new_dispatched);
                return Some(Err(e));
            }
        }
    }
    if !new_dispatched.is_empty() {
        match append_lines(DISPATCHED_FILE, &new_dispatched) {
            Ok(()) => {
                tracing::info!(
                    new = new_dispatched.len(),
                    listed_before = disk.dispatched.len(),
                    "pipelines: the compute pipelines dispatches asked for are listed for the next start"
                );
                disk.dispatched.extend(new_dispatched);
            }
            Err(e) => {
                put_back(Vec::new(), Vec::new(), Vec::new(), new_drawn, new_dispatched);
                return Some(Err(e));
            }
        }
    }
    if !new_drawn.is_empty() {
        let (kept, session) = drawn_kept();
        let lines = |entries: &mut dyn Iterator<Item = (&str, u32)>| {
            entries.map(|(key, session)| format!("{key} {session}\n")).collect::<String>()
        };
        let fresh_lines = lines(&mut new_drawn.iter().map(|key| (key.as_str(), *session)));
        // The run's first write puts the aged and capped list in place of
        // the file (whole, then renamed over it), and this session's lines
        // behind it; later writes append.
        let written = if disk.drawn_rewritten {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(DRAWN_FILE))
                .and_then(|mut f| f.write_all(fresh_lines.as_bytes()))
        } else {
            let mut text = lines(&mut kept.iter().map(|(key, session)| (key.as_str(), *session)));
            text.push_str(&fresh_lines);
            let whole = dir.join(format!("{DRAWN_FILE}.new"));
            std::fs::write(&whole, text).and_then(|()| std::fs::rename(&whole, dir.join(DRAWN_FILE)))
        };
        match written {
            Ok(()) => {
                tracing::info!(
                    new = new_drawn.len(),
                    kept_from_earlier_sessions = kept.len(),
                    session,
                    rewritten = !disk.drawn_rewritten,
                    "pipelines: the ones draws asked for are listed for the next start (LARP_KEEP_DRAWN)"
                );
                disk.drawn_rewritten = true;
            }
            Err(e) => {
                put_back(Vec::new(), Vec::new(), Vec::new(), new_drawn, Vec::new());
                return Some(Err(e));
            }
        }
    }
    Some(Ok((count, disk.keys.len())))
}

/// Visit only complete records, hashing each container once from its actual bytes.
fn visit_shaders<'a>(bytes: &'a [u8], mut visit: impl FnMut(blake3::Hash, &'a [u8])) -> u64 {
    let (containers, whole) = containers_in(bytes);
    for container in containers {
        visit(blake3::hash(container), container);
    }
    whole
}

/// The containers of the complete records, in the file's order, and the length up to the last.
fn containers_in(bytes: &[u8]) -> (Vec<&[u8]>, u64) {
    let mut containers = Vec::new();
    if !bytes.starts_with(SHADERS_TAG) {
        return (containers, 0);
    }
    let mut at = Reader(&bytes[SHADERS_TAG.len()..]);
    let mut whole = SHADERS_TAG.len();
    while let Some(container) = at.u32().and_then(|len| at.bytes(len as usize)) {
        whole += 4 + container.len();
        containers.push(container);
    }
    (containers, whole as u64)
}

/// `of` each of `items`, in their order, worked out on up to eight threads: the start waits for the
/// lists of earlier runs, some 90,000 pipelines and 200 MB of programs. A part no thread could be
/// started for is worked out on this one.
fn in_parts<T: Sync, R: Send>(items: &[T], of: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const LEAST: usize = 256;
    let threads = crate::threadpol::usable_processors().clamp(1, 8);
    let size = items.len().div_ceil(threads).max(LEAST);
    let of = &of;
    std::thread::scope(|scope| {
        let parts: Vec<_> = items
            .chunks(size)
            .map(|part| {
                let spawned = std::thread::Builder::new().name("larp-pipelines-lists".into()).spawn_scoped(scope, move || {
                    larp_core::stack::commit();
                    part.iter().map(of).collect::<Vec<R>>()
                });
                (part, spawned)
            })
            .collect();
        let mut all = Vec::with_capacity(items.len());
        for (part, spawned) in parts {
            match spawned {
                Ok(thread) => all.extend(thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))),
                Err(_) => all.extend(part.iter().map(of)),
            }
        }
        all
    })
}

/// Where each container lies in a mapping of the file, by its whole hash.
pub(super) type Places = HashMap<[u8; 32], std::ops::Range<usize>>;

/// The containers' file mapped, and where each container lies in it, hashed there. `None`
/// while the file ends in a record cut short: the next save cuts it to its last whole one,
/// which a mapped file does not allow.
pub(super) fn mapped_containers() -> Option<(Arc<super::kept::Mapping>, Places)> {
    let dir = super::blobs::dir()?;
    // No save meanwhile.
    let _disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    places_in(&dir.join(SHADERS_FILE))
}

fn places_in(path: &Path) -> Option<(Arc<super::kept::Mapping>, Places)> {
    let map = super::kept::Mapping::of(&std::fs::File::open(path).ok()?).ok()?;
    let mut places = HashMap::new();
    let base = map.as_ptr() as usize;
    let whole = visit_shaders(&map, |hash, container| {
        let at = container.as_ptr() as usize - base;
        places.insert(*hash.as_bytes(), at..at + container.len());
    });
    (whole == map.len() as u64).then(|| (Arc::new(map), places))
}

pub(crate) fn container_bytes() -> Vec<u8> {
    super::blobs::dir().and_then(|dir| std::fs::read(dir.join(SHADERS_FILE)).ok()).unwrap_or_default()
}

/// The listed thread owns this index. Many recipes name the same shader: a
/// repeat should neither hash its bytes again nor contend with live creations.
pub(crate) struct ListedShaders<'a>(HashMap<String, (blake3::Hash, &'a [u8], Option<Arc<Shader>>)>, u64);

impl<'a> ListedShaders<'a> {
    /// Each container is hashed from its actual bytes, as [`visit_shaders`] does, on several threads.
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        let (containers, whole) = containers_in(bytes);
        let hashes = in_parts(&containers, |container| blake3::hash(container));
        let entries = containers
            .into_iter()
            .zip(hashes)
            .map(|(container, full)| (full.to_hex()[..16].to_owned(), (full, container, None)))
            .collect();
        Self(entries, whole)
    }

    pub(crate) fn resolve(&mut self, stage: &'static str, short: &str) -> Option<Arc<Shader>> {
        let (full, bytes, held) = self.0.get_mut(short)?;
        Some(held.get_or_insert_with(|| super::shader_hashed(stage, bytes, *full)).clone())
    }
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    let Some(dir) = super::blobs::dir() else { return HashSet::new() };
    let listed = std::fs::read_to_string(dir.join(QUADS_FILE)).unwrap_or_default();
    listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// The keys of the compute pipelines a dispatch of some run asked for
/// ([`DISPATCHED_FILE`]).
pub(crate) fn dispatched() -> HashSet<String> {
    let Some(dir) = super::blobs::dir() else { return HashSet::new() };
    let listed = std::fs::read_to_string(dir.join(DISPATCHED_FILE)).unwrap_or_default();
    listed.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// The keys of the graphics pipelines a draw of an earlier run asked for
/// and the list keeps ([`drawn_kept`]), and this session's number.
pub(crate) fn drawn() -> (HashSet<String>, u32) {
    let (kept, session) = drawn_kept();
    (kept.iter().map(|(key, _)| key.clone()).collect(), *session)
}

/// The keys of [`drawn`] with the session each was last drawn in, the most recently drawn first.
pub(crate) fn drawn_by_age() -> &'static [(String, u32)] {
    &drawn_kept().0
}

/// The drawn list as this run reads it once ([`drawn_list`] of
/// [`DRAWN_FILE`]): what it keeps, and this session's number. The run's
/// first save writes it back so ([`save`]).
fn drawn_kept() -> &'static (Vec<(String, u32)>, u32) {
    static KEPT: OnceLock<(Vec<(String, u32)>, u32)> = OnceLock::new();
    KEPT.get_or_init(|| {
        let text = super::blobs::dir()
            .and_then(|dir| std::fs::read_to_string(dir.join(DRAWN_FILE)).ok())
            .unwrap_or_default();
        drawn_list(&text, DRAWN_CAP, DRAWN_AGE)
    })
}

/// Reads the drawn list's `text`: each key with the last session it was
/// drawn in (the highest of its lines), this session's number (one above
/// the highest in the text), the entries drawn in the last `age` sessions,
/// and of those the `cap` most recently drawn (of one session, the later
/// lines). A line without a number (of the first builds) counts as this
/// session's; a line a kill cut short is a key no pipeline has, kept until
/// it ages.
fn drawn_list(text: &str, cap: usize, age: u32) -> (Vec<(String, u32)>, u32) {
    let lines: Vec<(&str, Option<u32>)> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let key = parts.next()?;
            Some((key, parts.next().and_then(|n| n.parse::<u32>().ok())))
        })
        .collect();
    let session = lines.iter().filter_map(|&(_, n)| n).max().unwrap_or(0).saturating_add(1);
    // Each key's last session and its last line.
    let mut last: HashMap<&str, (u32, usize)> = HashMap::new();
    for (at, &(key, n)) in lines.iter().enumerate() {
        let n = n.unwrap_or(session);
        let entry = last.entry(key).or_insert((n, at));
        *entry = (entry.0.max(n), at);
    }
    let mut kept: Vec<(&str, u32, usize)> = last
        .into_iter()
        .filter(|&(_, (n, _))| session - n.min(session) <= age)
        .map(|(key, (n, at))| (key, n, at))
        .collect();
    kept.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    kept.truncate(cap);
    (kept.into_iter().map(|(key, n, _)| (key.to_owned(), n)).collect(), session)
}

/// One creation read back from the file.
pub(crate) struct Listed {
    /// Stage and container hash, as `Shader` has them.
    pub(crate) shaders: Vec<(&'static str, String)>,
    /// A stream's subobjects, type and data; `None` if it was no stream.
    state: Option<Vec<(u32, Vec<u8>)>>,
    /// [`Listed::key`], once worked out: it writes the whole state out as text.
    key: OnceLock<String>,
}

impl Listed {
    /// The graphics state the title's call made of these subobjects.
    pub(crate) fn graphics(&self) -> Option<Box<GraphicsState>> {
        let mut graphics = Box::new(GraphicsState::default());
        for (kind, data) in self.state.as_ref()? {
            if *kind == INPUT_LAYOUT {
                let Some((names, elements)) = input_layout(data) else { continue };
                let layout =
                    D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: elements.as_ptr(), NumElements: elements.len() as u32 };
                let mut subobject = [0u64; 3];
                subobject[0] = u64::from(*kind);
                // SAFETY: the layout fits at +8 of the 24 bytes; the state
                // copies the elements and their names (`names` and
                // `elements` live until after the call).
                unsafe {
                    subobject.as_mut_ptr().cast::<u8>().add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().write_unaligned(layout);
                    graphics.read(*kind, subobject.as_ptr().cast());
                }
                drop(names);
            } else {
                // The type, then the data as the title had it at +4; the
                // room of the largest subobject, so a short record reads
                // zeros.
                let mut subobject = [0u8; 4 + 336];
                subobject[..4].copy_from_slice(&kind.to_le_bytes());
                let len = data.len().min(336);
                subobject[4..4 + len].copy_from_slice(&data[..len]);
                // SAFETY: a whole subobject of any type the state reads.
                unsafe { graphics.read(*kind, subobject.as_ptr()) };
            }
        }
        Some(graphics)
    }

    /// The key the title pipeline has across runs (`make::key_of`).
    pub(crate) fn key(&self) -> &str {
        self.key.get_or_init(|| {
            super::make::key_of(self.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())), self.graphics().as_deref())
        })
    }
}

/// An input layout's names and elements from a record's data.
fn input_layout(data: &[u8]) -> Option<(Vec<CString>, Vec<D3D12_INPUT_ELEMENT_DESC>)> {
    let mut at = Reader(data);
    let count = at.u32()?;
    let mut names = Vec::new();
    let mut fields = Vec::new();
    for _ in 0..count {
        let len = at.u32()? as usize;
        names.push(CString::new(at.bytes(len)?).ok()?);
        fields.push([at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?]);
    }
    let elements = names
        .iter()
        .zip(fields)
        .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: f[0],
            Format: DXGI_FORMAT(f[1] as i32),
            InputSlot: f[2],
            AlignedByteOffset: f[3],
            InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
            InstanceDataStepRate: f[5],
        })
        .collect();
    Some((names, elements))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
}

/// One record's body.
fn listed(body: &[u8]) -> Option<Listed> {
    let mut at = Reader(body);
    let mut shaders = Vec::new();
    for _ in 0..at.u8()? {
        let stage = *STAGES.get(usize::from(at.u8()?))?;
        shaders.push((stage, format!("{:016x}", at.u64()?)));
    }
    let state = match at.u8()? {
        0 => None,
        _ => {
            let mut state = Vec::new();
            while !at.0.is_empty() {
                let kind = at.u32()?;
                let len = at.u32()? as usize;
                state.push((kind, at.bytes(len)?.to_vec()));
            }
            Some(state)
        }
    };
    Some(Listed { shaders, state, key: OnceLock::new() })
}

/// The records of a file's bytes, and the length up to the last whole one
/// (0 for a file of another tag, or none).
fn parse(bytes: &[u8]) -> (Vec<Listed>, u64) {
    let mut records = Vec::new();
    if !bytes.starts_with(TAG) {
        return (records, 0);
    }
    let mut at = Reader(&bytes[TAG.len()..]);
    let mut whole = TAG.len();
    while let Some(record) = at.u32().and_then(|len| Some((len, at.bytes(len as usize)?))).and_then(|(len, body)| {
        listed(body).map(|l| (len, l))
    }) {
        whole += 4 + record.0 as usize;
        records.push(record.1);
    }
    (records, whole as u64)
}

/// Reuse the shader hashes and pipeline keys already needed by the listed
/// thread. Never replace the writer's offsets if a save has run meanwhile.
pub(crate) fn preload(bytes: &[u8]) -> (Vec<Listed>, ListedShaders<'_>, HashSet<String>) {
    let stored = ListedShaders::new(bytes);
    let mut targets = HashSet::new();
    let Some(dir) = super::blobs::dir() else { return (Vec::new(), stored, targets) };
    let Ok(records) = std::fs::read(dir.join(FILE)) else { return (Vec::new(), stored, targets) };
    let (list, whole) = parse(&records);
    drop(records);
    let quads = quads();
    // Each key is worked out here, once ([`Listed::key`]).
    in_parts(&list, |listed| {
        listed.key();
    });
    let mut keys = HashSet::with_capacity(list.len());
    for listed in &list {
        let key = listed.key();
        if quads.contains(key) && let Some(g) = listed.graphics() {
            targets.insert(g.target_set());
        }
        keys.insert(key.to_owned());
    }
    // A missing/unreadable shader file must be retried by the writer.
    if stored.1 != 0 && whole != 0 && let Ok(mut disk) = DISK.try_lock() && disk.is_none() {
        *disk = Some(Disk {
            keys,
            whole,
            shaders: stored.0.keys().cloned().collect(),
            shaders_whole: stored.1,
            quads,
            drawn_rewritten: false,
            dispatched: dispatched(),
        });
    }
    (list, stored, targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[(String, u32)]) -> Vec<&str> {
        list.iter().map(|(key, _)| key.as_str()).collect()
    }

    #[test]
    fn catalogue_retry_and_stale_offsets_do_not_destroy_warm_records() {
        let dir = std::env::temp_dir().join(format!("larp-cache-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("records");
        let _ = std::fs::remove_file(&path);
        assert!(read_or_new(&path).unwrap().is_empty()); // fresh
        assert!(read_or_new(&dir).is_err()); // an I/O failure, not a new file
        let one = append(&path, 0, TAG, [b"one".as_slice()].into_iter()).unwrap();
        let warm = std::fs::read(&path).unwrap();
        assert_eq!(append(&path, one + 1, TAG, [b"lost".as_slice()].into_iter()).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(std::fs::read(&path).unwrap(), warm);
        // Windows' in-use container view holds the original file prefix. A
        // successful ordinary append must not resize that mapped prefix.
        #[cfg(windows)]
        let map = super::super::kept::Mapping::of(&std::fs::File::open(&path).unwrap()).unwrap();
        let two = append(&path, one, TAG, [b"two".as_slice()].into_iter()).unwrap();
        assert_eq!(two, one + 7);
        assert!(std::fs::read(&path).unwrap().starts_with(&warm));
        #[cfg(windows)]
        {
            assert_eq!(&map[..], &warm[..]);
            drop(map);
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn failed_shader_catalogue_read_leaves_the_other_catalogue_for_retry() {
        let dir = std::env::temp_dir().join(format!("larp-cache-read-error-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let shader_file = dir.join(SHADERS_FILE);
        // Header + one valid zero-stage/no-stream recipe.
        let end = append(&file, 0, TAG, [b"\0\0".as_slice()].into_iter()).unwrap();
        let original = std::fs::read(&file).unwrap();
        std::fs::create_dir(&shader_file).unwrap(); // both Windows and Unix refuse a byte read
        assert!(read_disk(&dir).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        std::fs::remove_dir(&shader_file).unwrap();
        let disk = read_disk(&dir).unwrap();
        assert_eq!(disk.whole, end);
        assert_eq!(disk.shaders_whole, 0);
        assert_eq!(disk.keys.len(), 1);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn drawn_list_reads_lines_of_the_first_builds_as_this_session() {
        // The first builds wrote the key alone; blank lines and a line a
        // kill cut short (a key without its number) read as keys.
        let (kept, session) = drawn_list("aaa\n\nbbb\nccc\n", DRAWN_CAP, DRAWN_AGE);
        assert_eq!(session, 1);
        assert_eq!(kept.len(), 3);
        assert!(kept.iter().all(|&(_, n)| n == 1));
        // Mixed: unnumbered lines count as the session after the highest.
        let (kept, session) = drawn_list("aaa 3\nbbb\nccc 2 \n  ddd   1\neee x\n", DRAWN_CAP, DRAWN_AGE);
        assert_eq!(session, 4);
        let get = |k: &str| kept.iter().find(|(key, _)| key == k).map(|&(_, n)| n);
        assert_eq!(get("aaa"), Some(3));
        assert_eq!(get("bbb"), Some(4));
        assert_eq!(get("ccc"), Some(2));
        assert_eq!(get("ddd"), Some(1));
        assert_eq!(get("eee"), Some(4));
        assert_eq!(drawn_list("", DRAWN_CAP, DRAWN_AGE), (Vec::new(), 1));
    }

    #[test]
    fn drawn_list_keeps_a_key_by_its_last_session() {
        let (kept, session) = drawn_list("aaa 1\nbbb 2\naaa 5\nbbb 1\n", DRAWN_CAP, DRAWN_AGE);
        assert_eq!(session, 6);
        assert_eq!(kept, vec![("aaa".to_owned(), 5), ("bbb".to_owned(), 2)]);
    }

    #[test]
    fn drawn_list_drops_entries_not_drawn_for_more_than_its_age() {
        // Session 13: drawn in 3 (10 sessions ago) stays, in 2 (11 ago) goes.
        let text = "old 2\nedge 3\nnew 12\n";
        let (kept, session) = drawn_list(text, DRAWN_CAP, 10);
        assert_eq!(session, 13);
        assert_eq!(keys(&kept), ["new", "edge"]);
        // Drawn again since: its later line keeps it.
        let (kept, _) = drawn_list("old 2\nnew 12\nold 11\n", DRAWN_CAP, 10);
        assert_eq!(keys(&kept), ["new", "old"]);
    }

    #[test]
    fn drawn_list_caps_at_the_most_recently_drawn() {
        let mut text = String::new();
        for i in 0..10 {
            text.push_str(&format!("s1-{i} 1\n"));
        }
        for i in 0..10 {
            text.push_str(&format!("s2-{i} 2\n"));
        }
        let (kept, session) = drawn_list(&text, 15, DRAWN_AGE);
        assert_eq!(session, 3);
        assert_eq!(kept.len(), 15);
        // All of session 2, then session 1's later lines.
        assert!(kept[..10].iter().all(|(key, n)| key.starts_with("s2-") && *n == 2));
        assert_eq!(keys(&kept[10..]), ["s1-9", "s1-8", "s1-7", "s1-6", "s1-5"]);
        // The real cap, and a list written back reads the same.
        let mut many = String::new();
        for i in 0..(DRAWN_CAP + 500) {
            many.push_str(&format!("k{i} {}\n", 1 + i / 1000));
        }
        let (kept, session) = drawn_list(&many, DRAWN_CAP, DRAWN_AGE);
        assert_eq!(kept.len(), DRAWN_CAP);
        assert_eq!(session, 8);
        let written: String = kept.iter().map(|(key, n)| format!("{key} {n}\n")).collect();
        let (again, session_again) = drawn_list(&written, DRAWN_CAP, DRAWN_AGE);
        assert_eq!(session_again, session);
        let mut a = kept.clone();
        let mut b = again;
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }

    #[test]
    fn streamed_cache_replaces_torn_tail_and_keeps_large_records() {
        let dir = std::env::temp_dir().join(format!("larp-cache-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join(SHADERS_FILE);
        let first = b"first shader".as_slice();
        let large = vec![0x45; 300 * 1024];
        let end = append(&file, 0, SHADERS_TAG, [first, &large].into_iter()).unwrap();
        let mut expected = SHADERS_TAG.to_vec();
        for body in [first, &large] {
            expected.extend_from_slice(&(body.len() as u32).to_le_bytes());
            expected.extend_from_slice(body);
        }
        assert_eq!(std::fs::read(&file).unwrap(), expected);
        assert_eq!(end, expected.len() as u64);
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(&[255; 19]).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        let index = ListedShaders::new(&bytes);
        assert_eq!(index.1, end);
        assert_eq!(index.0.len(), 2);
        let last = b"last".as_slice();
        let new_end = append(&file, index.1, SHADERS_TAG, std::iter::once(last)).unwrap();
        expected.extend_from_slice(&(last.len() as u32).to_le_bytes());
        expected.extend_from_slice(last);
        assert_eq!(new_end, expected.len() as u64);
        assert_eq!(std::fs::read(&file).unwrap(), expected);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn listed_shaders_share_live_creations_and_ignore_a_torn_last_record() {
        let data = b"synthetic listed shader";
        let mut file = SHADERS_TAG.to_vec();
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(data);
        let whole = file.len();
        file.extend_from_slice(&12u32.to_le_bytes());
        file.push(9);
        let mut count = 0;
        assert_eq!(visit_shaders(&file, |_, _| count += 1), whole as u64);
        assert_eq!(count, 1);
        let live = super::super::shader("pixel", data);
        let mut stored = ListedShaders::new(&file);
        assert!(stored.resolve("pixel", "not in the file").is_none());
        for _ in 0..2 { assert!(Arc::ptr_eq(&live, &stored.resolve("pixel", &live.hash).unwrap())); }
    }

    /// Containers move from our copies into the mapped file, which saves go on appending to; a
    /// container changed on disk, and a file cut short, are left where they are.
    #[test]
    fn containers_are_read_from_the_mapped_file() {
        use super::super::kept::{Bytes, Container};
        let dir = std::env::temp_dir().join(format!("larp-containers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(SHADERS_FILE);
        let programs: Vec<Vec<u8>> = (1..=4u8).map(|n| vec![n; 5000 * usize::from(n)]).collect();
        let hash = |p: &[u8]| *blake3::hash(p).as_bytes();
        let whole = append(&path, 0, SHADERS_TAG, programs.iter().map(|p| &p[..])).unwrap();
        {
            let (map, places) = places_in(&path).unwrap();
            let held = Container::new(&programs[2]);
            assert_eq!(held.move_to(&map, places[&hash(&programs[2])].clone()), Some(15000));
            assert!(matches!(held.bytes(), Bytes::File(..)));
            assert_eq!(held.bytes()[..], programs[2][..]);
            // A later save, while it is mapped.
            let more = append(&path, whole, SHADERS_TAG, [&b"more"[..]].into_iter()).unwrap();
            assert_eq!(more, whole + 8);
            assert_eq!(held.bytes()[..], programs[2][..]);
            assert_eq!(places_in(&path).unwrap().1.len(), 5);
        }
        // One container changed on disk: not found by its hash, so its copy stays.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[8 + 4 + 10] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let (map, places) = places_in(&path).unwrap();
        assert!(!places.contains_key(&hash(&programs[0])) && places.contains_key(&hash(&programs[1])));
        drop(map);
        // The last one cut short; no file.
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(places_in(&path).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(places_in(&path).is_none());
    }

    /// Every listed pixel program with a kill whose killed lanes go on with their quad, in
    /// both forms (`LARP_NO_LIVE_QUADS`): as the translator makes it by default, where the
    /// kill asks the quad's four lanes (`isHelperLane`, `QuadReadLaneAt`) or every lane
    /// goes on, and with the lanes leaving at the kill, where no kill does either and the
    /// program still translates. Names the two programs of issue #353 if the list has them.
    #[test]
    #[ignore = "offline: LARP_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn listed_pixel_programs_translate_without_live_quads() {
        use larp_shader::emit::{live_quad_kills, live_quads_lowered, translate, translate_leaving_at_kills};
        let Some(dir) = std::env::var_os("LARP_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let stored = ListedShaders::new(&bytes);
        let [mut programs, mut kills, mut asked, mut went_on, mut changed, mut failed] = [0usize; 6];
        let mut named = Vec::new();
        for (short, (_, container, _)) in &stored.0 {
            let n = live_quad_kills(container);
            if n == 0 {
                continue;
            }
            let Ok(live) = translate(container) else { continue };
            let [quads, all] = live_quads_lowered();
            // (One that fell back by itself is in the other form already.)
            if quads + all == 0 {
                continue;
            }
            programs += 1;
            kills += n;
            asked += quads as usize;
            went_on += all as usize;
            match translate_leaving_at_kills(container) {
                Ok(left) => {
                    assert_eq!(live_quads_lowered(), [0, 0], "{short}: a kill still asks its quad");
                    changed += usize::from(left.dxil != live.dxil);
                    if ["c10e7d95d8266d2a", "43fc2af1f70920f1"].contains(&short.as_str()) {
                        named.push(format!("{short}: {quads} kills ask their quad, {} -> {} bytes", live.dxil.len(), left.dxil.len()));
                    }
                }
                Err(e) => {
                    failed += 1;
                    println!("{short}: does not translate with its killed lanes leaving at the kill: {e}");
                }
            }
        }
        println!(
            "containers={} pixel programs in the live-quads form={programs} (kills {kills}: {asked} ask their quad, \
             {went_on} have every lane go on); with the lanes leaving at the kill: {changed} differ, {failed} do not translate",
            stored.0.len()
        );
        for line in &named {
            println!("{line}");
        }
        assert!(programs > 0, "the list has no pixel program in the live-quads form");
        assert_eq!(failed, 0);
        assert_eq!(changed, programs, "a program is the same in both forms");
    }

    /// Which of the pixel programs named in device-removed reports are in the live-quads form,
    /// and the DXIL size of both forms. Prints only; for picking `LARP_NO_LIVE_QUADS`' default.
    #[test]
    #[ignore = "offline: LARP_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn crash_programs_in_the_live_quads_form() {
        use larp_shader::emit::{live_quad_kills, live_quads_lowered, translate, translate_leaving_at_kills};
        let Some(dir) = std::env::var_os("LARP_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let stored = ListedShaders::new(&bytes);
        let named = ["c10e7d95d8266d2a", "43fc2af1f70920f1", "a686a374bbf863c1", "59b1ba494f18c894"];
        let [mut form, mut bytes_live, mut bytes_left] = [0usize; 3];
        for (short, (_, container, _)) in &stored.0 {
            let watched = named.contains(&short.as_str());
            let kills = live_quad_kills(container);
            if kills == 0 {
                if watched {
                    println!("{short}: no kill in the live-quads form");
                }
                continue;
            }
            let Ok(live) = translate(container) else { continue };
            let [quads, all] = live_quads_lowered();
            if quads + all == 0 {
                if watched {
                    println!("{short}: {kills} kills, but it translated in the other form already");
                }
                continue;
            }
            form += 1;
            let Ok(left) = translate_leaving_at_kills(container) else { continue };
            bytes_live += live.dxil.len();
            bytes_left += left.dxil.len();
            if watched {
                println!(
                    "{short}: {kills} kills ({quads} ask their quad, {all} have every lane go on), dxil {} -> {} bytes",
                    live.dxil.len(),
                    left.dxil.len()
                );
            }
        }
        for short in named {
            if !stored.0.contains_key(short) {
                println!("{short}: not in this cache");
            }
        }
        println!("pixel programs in the live-quads form: {form}; dxil {bytes_live} -> {bytes_left} bytes in all");
    }

    /// The title's creations as a table, for the shipped list to be made from players' logs, which
    /// name waits by their programs and not by key (`docs/shipped-pipelines.md`): written to
    /// `LARP_LIST_OUT`, a line each in the order created.
    #[test]
    #[ignore = "offline: LARP_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn the_creations_as_a_table() {
        use std::fmt::Write as _;
        let (Some(dir), Some(out)) = (std::env::var_os("LARP_LIST_BENCH_DIR"), std::env::var_os("LARP_LIST_OUT")) else { return };
        let dir = std::path::PathBuf::from(dir);
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let mut stored = ListedShaders::new(&bytes);
        let list = parse(&std::fs::read(dir.join(FILE)).unwrap()).0;
        let mut text = String::from("key\tvariant\tstate\tshaders\tbytes\tnames\tleavable\ttargets\n");
        for listed in &list {
            let shaders: Option<Vec<_>> = listed.shaders.iter().map(|(stage, hash)| stored.resolve(stage, hash)).collect();
            let Some(shaders) = shaders else { continue };
            let graphics = listed.graphics();
            let targets = graphics.as_ref().map(|g| g.target_set()).unwrap_or_default().replace(['\t', '\n'], " ");
            let p = super::super::make::Pending::new(shaders, graphics);
            let _ = writeln!(text, "{}\t{}\t{targets}", p.key(), p.table_columns());
        }
        std::fs::write(out, text).unwrap();
        println!("{} creations", list.len());
    }

    /// Every key of the shipped list is one the title creates, as this cache's list has its
    /// creations: a variant's is made from its pipeline's.
    #[test]
    #[ignore = "offline: LARP_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn the_shipped_keys_are_of_pipelines_the_title_creates() {
        let Some(dir) = std::env::var_os("LARP_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        let created: HashSet<String> = parse(&std::fs::read(dir.join(FILE)).unwrap()).0.iter().map(|l| l.key().to_owned()).collect();
        let variants: HashSet<String> = created.iter().map(|k| super::super::make::quad_key(k)).collect();
        let text = include_str!("../../../larp-game/src/hot_pipelines/b99f876b74d4a77f.txt");
        let mut unknown = std::collections::BTreeMap::new();
        let mut of = std::collections::BTreeMap::new();
        for (kind, key) in text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' ')) {
            let key = key.split(' ').next().unwrap();
            *of.entry(kind).or_insert(0) += 1;
            if !created.contains(key) && !(kind == "g" && variants.contains(key)) {
                *unknown.entry(kind).or_insert(0) += 1;
            }
        }
        // Each of the late forms is the title's own pipeline to the last bit of its state.
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let mut stored = ListedShaders::new(&bytes);
        let shipped = super::super::shipped::parse(text);
        let mut late = 0;
        for listed in parse(&std::fs::read(dir.join(FILE)).unwrap()).0.iter().filter(|l| shipped.late.contains_key(l.key())) {
            let shaders = listed.shaders.iter().map(|(stage, hash)| stored.resolve(stage, hash)).collect::<Option<Vec<_>>>().unwrap();
            for form in super::super::make::late_forms(&super::super::make::Pending::new(shaders, listed.graphics()), &shipped) {
                assert!(created.contains(form.key()), "{}", listed.key());
                late += 1;
            }
        }
        assert_eq!(late, shipped.late.values().map(Vec::len).sum::<usize>());
        println!("{} creations; keys by kind {of:?}, not among them {unknown:?}", created.len());
        // (a few were gathered on another card, whose formats differ: `crate::resource::target_format`)
        assert!(unknown.iter().all(|(kind, n)| *kind == "g" && *n < 20));
    }

    /// What a first start is held for by the rule itself: each pipeline the title creates before its
    /// world, its lane, and by family how many programs those bring and what they cost.
    #[test]
    #[ignore = "offline: LARP_LIST_BENCH_DIR is a private, populated pipeline cache; alone, with LARP_PIPELINE_HOLD=drawn"]
    fn what_a_first_start_is_held_for() {
        use super::super::make::{held_for, Pending};
        const FIRST: usize = 83_498;
        let Some(dir) = std::env::var_os("LARP_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        super::super::shipped::use_list(include_str!("../../../larp-game/src/hot_pipelines/b99f876b74d4a77f.txt"));
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let mut stored = ListedShaders::new(&bytes);
        let mut rows = std::collections::BTreeMap::<_, [u64; 3]>::new();
        let mut programs = HashSet::new();
        let mut all: Vec<_> = Vec::new();
        for listed in parse(&std::fs::read(dir.join(FILE)).unwrap()).0.iter().take(FIRST) {
            let shaders = listed.shaders.iter().map(|(stage, hash)| stored.resolve(stage, hash)).collect::<Option<Vec<_>>>().unwrap();
            let own: Vec<String> = listed.shaders.iter().filter(|s| s.0 != "vertex").map(|s| s.1.clone()).collect();
            all.push((held_for(&Pending::new(shaders, listed.graphics())), own));
        }
        all.sort_by_key(|((lane, ..), _)| *lane);
        for ((lane, family, ms), own) in all {
            assert!(lane != "3 later" || family == "World" && ms < 500, "{family} {ms} {own:?}");
            let new = own.into_iter().filter(|h| programs.insert(h.clone())).count() as u64;
            let row = rows.entry((lane, family)).or_default();
            *row = [row[0] + 1, row[1] + new, row[2] + if new == 0 { 0 } else { u64::from(ms) }];
        }
        for ((lane, family), [n, programs, ms]) in rows {
            println!("{lane} | {family} | {n} | {programs} | {} s", ms / 1000);
        }
    }

    #[test]
    fn parts_come_back_in_order() {
        for n in [0u32, 1, 255, 256, 257, 5_000] {
            let items: Vec<u32> = (0..n).collect();
            assert_eq!(in_parts(&items, |i| i * 2), items.iter().map(|i| i * 2).collect::<Vec<_>>());
        }
    }

    /// The lists as the start reads them, and as it did before on one thread with a pipeline's key
    /// worked out wherever it was asked for: the same keys, shaders and lanes.
    #[test]
    #[ignore = "offline timing: LARP_LIST_BENCH_DIR is a private, populated pipeline cache; alone"]
    fn compare_the_reading_of_the_lists() {
        use super::super::make::{Pending, held_for, key_of};
        use std::time::Instant;
        let Some(dir) = std::env::var_os("LARP_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        super::super::shipped::use_list(include_str!("../../../larp-game/src/hot_pipelines/b99f876b74d4a77f.txt"));
        let records = std::fs::read(dir.join(FILE)).unwrap();
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let ms = |since: Instant| since.elapsed().as_secs_f64() * 1000.0;
        let fresh = |l: &Listed| key_of(l.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())), l.graphics().as_deref());
        let resolved = |stored: &mut ListedShaders<'_>, l: &Listed| -> Vec<Arc<Shader>> {
            l.shaders.iter().map(|(stage, hash)| stored.resolve(stage, hash).unwrap()).collect()
        };
        let mut expected: Option<Vec<String>> = None;
        // (the first round of each also makes the shaders: only the later ones compare)
        for round in 0..3 {
            let began = Instant::now();
            let mut entries = HashMap::new();
            visit_shaders(&bytes, |full, container| {
                entries.insert(full.to_hex()[..16].to_owned(), (full, container, None));
            });
            let mut stored = ListedShaders(entries, bytes.len() as u64);
            let hashed = ms(began);
            let list = parse(&records).0;
            let parsed = ms(began);
            let keys: Vec<String> = list.iter().map(fresh).collect();
            let keyed = ms(began);
            // (`probe_driver`)
            assert_eq!(list.iter().map(fresh).filter(|k| k.is_empty()).count(), 0);
            let probed = ms(began);
            let old: Vec<Pending> = list
                .iter()
                .map(|l| {
                    let _ = l.graphics().is_some() && fresh(l).is_empty();
                    Pending::new(resolved(&mut stored, l), l.graphics())
                })
                .collect();
            println!(
                "before {round}: hashed {hashed:.0}, parsed {parsed:.0}, keyed {keyed:.0}, probe's keys {probed:.0}, pending {:.0} ms",
                ms(began)
            );

            let began = Instant::now();
            let mut stored = ListedShaders::new(&bytes);
            let hashed = ms(began);
            let list = parse(&records).0;
            let parsed = ms(began);
            in_parts(&list, |l| {
                l.key();
            });
            let keyed = ms(began);
            let new: Vec<Pending> = list
                .iter()
                .map(|l| Pending::keyed(resolved(&mut stored, l), l.graphics(), l.key().to_owned()))
                .collect();
            println!("now {round}: hashed {hashed:.0}, parsed {parsed:.0}, keyed {keyed:.0}, pending {:.0} ms", ms(began));

            assert_eq!(old.len(), new.len());
            for ((a, b), key) in old.iter().zip(&new).zip(&keys) {
                assert!(a.key() == key && b.key() == key);
            }
            assert_eq!(expected.get_or_insert_with(|| keys.clone()), &keys);
            let began = Instant::now();
            let lanes: Vec<_> = new.iter().map(held_for).collect();
            println!("lanes {round}: {:.0} ms", ms(began));
            assert!(lanes == old.iter().map(held_for).collect::<Vec<_>>());
        }
    }

    #[test]
    #[ignore = "offline timing: LARP_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn compare_listed_shader_resolution() {
        use std::time::Instant;
        let Some(dir) = std::env::var_os("LARP_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        let recipes = parse(&std::fs::read(dir.join(FILE)).unwrap()).0;
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let mut expected = None;
        for fast in [false, true, true, false] {
            let began = Instant::now();
            let mut stored = ListedShaders::new(&bytes);
            let mut used = 0;
            let mut fingerprint = blake3::Hasher::new();
            for r in &recipes {
                for (stage, short) in &r.shaders {
                    let s = if fast { stored.resolve(stage, short).unwrap() }
                        else { super::super::shader(stage, stored.0.get(short).unwrap().1) };
                    fingerprint.update(s.stage.as_bytes());
                    fingerprint.update(s.hash.as_bytes());
                    used += 1;
                }
            }
            let digest = fingerprint.finalize();
            assert_eq!(expected.get_or_insert(digest), &digest);
            println!("listed resolver cached={fast} records={} references={used} containers={} ms={:.2}", recipes.len(), stored.0.len(), began.elapsed().as_secs_f64() * 1000.0);
        }
    }
}
