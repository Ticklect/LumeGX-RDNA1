//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! Large BCPack decodes are capped in flight (see [`LARGE_BCPACK`]): a
//! cluster of them finishing together is a completion hitch on the frame
//! threads and a burst of detiles behind it, so past the cap a worker
//! takes the next eligible request (a small one, another queue's, or a
//! high-priority queue's large one, which is the title's needed-now lane
//! and bypasses the cap) instead of starting another large decode. A
//! large decode itself yields the processor every few thousand blocks
//! (`larp_formats::bcpack::decode_chunked`), byte-identically.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use larp_formats::bcpack::{self, Tables};
use larp_gpu::mips::Destination;

mod destinations;
mod stats;
mod store;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
/// What a request reports when running it (or landing its mip level)
/// panicked on a worker ([`guarded`]): the worker fails it and lives, instead
/// of dying with the job running, its status never written and its lane's
/// close waiting forever. A fault on our side, so not `E_INVALIDARG`.
const WORKER_PANICKED: HRESULT = E_FAIL;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let seeks = seek_penalty(&file);
    tracing::debug!(path = name, iid = iid_text(iid), seek_penalty = ?seeks, "dstorage: file opened");
    let id = store::FileId::of(&name, &file);
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File::new(file, seeks, id));
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("LARP_DSTORAGE_STAGING_MB")
            .or_else(|_| std::env::var("DARNER_DSTORAGE_STAGING_MB"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|mb| mb.clamp(16, 512) << 20)
    })
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = staging_override().unwrap_or_else(|| u64::from(size));
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        let mut lanes = scheduler.lock();
        let previous = std::mem::replace(&mut lanes.staging, effective);
        if effective > previous && lanes.starved {
            // A queued read can now fit even without a new submit or a finish.
            scheduler.work.notify_all();
        }
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    file: std::fs::File,
    /// Handles the workers read through, reopened from `file` and given
    /// back after each read. A synchronous handle runs one read at a time,
    /// so workers sharing `file` would wait for each other's reads.
    readers: Mutex<Vec<std::fs::File>>,
    /// No more handles are opened: `file` is on a drive that seeks (or one
    /// the host can't tell), or the host refused to reopen it. Reads that
    /// find `readers` empty go through `file`, one at a time as before.
    no_readers: AtomicBool,
    /// What the decoded-result store knows it by (`None`: its size and
    /// time could not be read; nothing of it is stored).
    id: Option<store::FileId>,
}

impl File {
    /// `seeks`: whether the drive under `file` pays for seeks (`None`: the
    /// host can't tell). Reads go side by side only where it's known not to.
    fn new(file: std::fs::File, seeks: Option<bool>, id: Option<store::FileId>) -> Self {
        File { file, readers: Mutex::new(Vec::new()), no_readers: AtomicBool::new(seeks != Some(false)), id }
    }

    /// A handle of its own for one read: a returned one, else `file`
    /// reopened (`None` if the host refuses; read through `file` then).
    fn reader(&self) -> Option<std::fs::File> {
        if let Some(reader) = self.readers.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Some(reader);
        }
        if self.no_readers.load(Ordering::Relaxed) {
            return None;
        }
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
        const GENERIC_READ: u32 = 0x8000_0000;
        // SAFETY: `file` is an open handle; the new one is ours alone.
        let handle = unsafe { ReOpenFile(self.file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, 0) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            if !self.no_readers.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %std::io::Error::last_os_error(), "dstorage: reopening a file failed");
            }
            return None;
        }
        // SAFETY: a handle we just opened and nobody else owns.
        Some(unsafe { std::fs::File::from_raw_handle(handle) })
    }
}

/// Whether the drive under `file` pays for seeks (a spinning disk), where
/// reads side by side could cost more seeks than they save. `None` if the
/// host can't tell.
fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_GUID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty,
    };
    // `\\?\Volume{...}\the\path`: the volume is the part before the 4th `\`.
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: `path` holds `path.len()` characters.
        let n = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, VOLUME_NAME_GUID)
        } as usize;
        match n {
            0 => return None,
            n if n >= path.len() => path.resize(n + 1, 0),
            n => break path.truncate(n),
        }
    }
    let end = path.iter().enumerate().filter(|&(_, &c)| c == u16::from(b'\\')).nth(3)?.0;
    path.truncate(end);
    path.push(0);
    // SAFETY: a NUL-terminated path; no access is asked, only queries.
    let handle = unsafe {
        CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a handle we just opened and nobody else owns; closed on drop.
    let volume = unsafe { std::fs::File::from_raw_handle(handle) };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut size = 0u32;
    // SAFETY: both buffers are the sizes passed; the call is synchronous.
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut size,
            std::ptr::null_mut(),
        )
    };
    (ok != 0 && size as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    /// Workers started for it, and whether they run below normal
    /// ([`storage_workers_for`]); the large-decode cap derives from the
    /// count.
    workers: usize,
    below_normal: bool,
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// Large BCPack decodes running (urgent ones included), and the
    /// most that may be running for another low/normal one to start
    /// ([`LARGE_BCPACK`]).
    large_running: usize,
    large_cap: usize,
    /// Destination bytes of the large decodes running, and the worker
    /// count the urgent lane is bounded by.
    large_bytes: u64,
    workers: usize,
    /// The oldest large front the cap has refused, and the front a
    /// finish has reserved the next large start for: an urgent flood
    /// cannot starve a capped front past one finish.
    capped: Option<u64>,
    reserved: Option<u64>,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]), status
    /// entries not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, Request, Stamp, Option<Destination>)>,
    statuses: VecDeque<(u64, Status)>,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    /// A large BCPack decode, counted against the cap until it finishes.
    large: bool,
    large_bytes: u64,
    queued: Stamp,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            let asked = std::env::var("LARP_DSTORAGE_WORKERS")
                .or_else(|_| std::env::var("DARNER_DSTORAGE_WORKERS"))
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .map(|n| n.clamp(1, 64));
            let (workers, below_normal) = storage_workers_for(larp_gpu::threadpol::usable_processors(), asked);
            Some(Scheduler {
                workers,
                below_normal,
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    destinations: Default::default(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: staging_override().unwrap_or(STAGING),
                    large_running: 0,
                    large_cap: large_cap_for(workers),
                    large_bytes: 0,
                    workers,
                    capped: None,
                    reserved: None,
                    starved: false,
                    clock: [0; 3],
                    now: 0,
                    lane_now: [0; 3],
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let (workers, below_normal) = (scheduler.workers, scheduler.below_normal);
        let started = (0..workers)
            .filter(|&i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(move || work(scheduler, i, below_normal))
                    .is_ok()
            })
            .count();
        tracing::info!(workers = started, below_normal, "dstorage: workers");
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(stats::report);
    });
    Some(scheduler)
}

impl Scheduler {
    fn wake_submitted(&self, new_reads: usize) {
        // A status is resolved during submit or by a running read's finish;
        // it is not a job. One new read usually needs only one sleeper.
        // In the alternating experiment a particular sleeper may not be
        // eligible to take work, so keep its original broadcast.
        match new_reads {
            0 | 1 if larp_gpu::storageworkers::counting() => self.work.notify_all(),
            0 => (),
            1 => self.work.notify_one(),
            _ => self.work.notify_all(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

/// How many storage workers a PC with `logical` processors gets, and whether they run below
/// normal priority. `asked` is `LARP_DSTORAGE_WORKERS`: that many, at normal priority.
///
/// On 12 processors or fewer: one each, at most 4, at normal priority. On an i3-10105 (8 threads)
/// 4 workers served the same bytes as 8 in half the workers' time, with fewer slow frames; on 6-
/// and 8-core processors a worker per thread took turns with the title's own threads for little more read speed
/// (ka1qux/clancy-larp 8d36fe3; victory-bogdy's 2 + 2 workers, 43.7 to 15.9 hitches a minute on a
/// Ryzen 5 3600X). Not below normal there: with every processor busy, reads then wait for one.
///
/// On more than 12: 12 workers, below normal, so that a burst of reads leaves processors to the
/// threads the frame waits for. One worker per processor took them all.
fn storage_workers_for(logical: usize, asked: Option<usize>) -> (usize, bool) {
    match asked {
        Some(asked) => (asked, false),
        None => {
            let budget = larp_core::recording::thread_budget(logical);
            (budget.dstorage_workers, budget.dstorage_below_normal)
        }
    }
}

#[cfg(test)]
#[test]
fn small_processors_get_four_storage_workers() {
    assert_eq!(storage_workers_for(0, None), (1, false));
    assert_eq!(storage_workers_for(3, None), (3, false));
    assert_eq!(storage_workers_for(8, None), (4, false));
    assert_eq!(storage_workers_for(12, None), (4, false));
}

#[cfg(test)]
#[test]
fn large_processors_get_twelve_storage_workers_below_normal() {
    assert_eq!(storage_workers_for(13, None), (12, true));
    assert_eq!(storage_workers_for(16, None), (12, true));
    assert_eq!(storage_workers_for(32, None), (12, true));
}

#[cfg(test)]
#[test]
fn asked_storage_workers_keep_their_count_and_normal_priority() {
    assert_eq!(storage_workers_for(32, Some(32)), (32, false));
    assert_eq!(storage_workers_for(32, Some(12)), (12, false));
    assert_eq!(storage_workers_for(8, Some(8)), (8, false));
}

#[cfg(test)]
mod large_decode_tests {
    use super::*;

    fn request(options: u64, destination_size: u32) -> Request {
        Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size,
            source: std::ptr::null(),
            offset: 0,
            source_size: destination_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    /// Lanes with one front request each: (priority, options, size).
    fn fixture_lanes(cap: usize, fronts: &[(i8, u64, u32)]) -> Lanes {
        let mut lanes = Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging: STAGING,
            large_running: 0,
            large_cap: cap,
            large_bytes: 0,
            workers: 4,
            capped: None,
            reserved: None,
            starved: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
        };
        for (seq, &(priority, options, size)) in fronts.iter().enumerate() {
            let mut lane = Lane::new(priority, 16);
            lane.reads
                .push_back((seq as u64, request(options, size), Stamp::now(), None));
            lanes.lanes.insert(seq as u64, lane);
        }
        lanes
    }

    #[test]
    fn only_large_bcpack_destinations_are_capped() {
        assert!(large_bcpack(&request(7 << 1, LARGE_BCPACK)));
        assert!(!large_bcpack(&request(7 << 1, LARGE_BCPACK - 1)));
        assert!(!large_bcpack(&request(ZLIB, LARGE_BCPACK * 4)));
        assert!(!large_bcpack(&request(0, LARGE_BCPACK * 4)));
    }

    #[test]
    fn cap_holds_a_large_front_without_blocking_small_or_urgent() {
        // Two normal large fronts, a normal small front, a high-priority
        // large front; cap one large decode at a time.
        let mut lanes = fixture_lanes(
            1,
            &[
                (0, 7 << 1, LARGE_BCPACK),
                (0, 7 << 1, LARGE_BCPACK),
                (0, 7 << 1, 4096),
                (1, 7 << 1, LARGE_BCPACK),
            ],
        );
        let first = lanes.start().expect("first large starts");
        assert!(first.large && first.seq == 0);
        // The second large front is capped; the urgent large front
        // (least virtual time, and past the cap) and then the small
        // front run instead.
        let second = lanes.start().expect("urgent large bypasses the cap");
        assert!(second.large && second.seq == 3);
        let third = lanes.start().expect("small starts past the cap");
        assert!(!third.large && third.seq == 2);
        // Only the capped front waits now, and it starves the workers
        // until a finish wakes them. That finish reserves the next
        // large start for it, so it goes even though the urgent decode
        // is still running and counts against the cap.
        assert!(lanes.start().is_none() && lanes.starved);
        lanes.finish(&first, Ok(()));
        let fourth = lanes
            .start()
            .expect("reserved front starts after one finish");
        assert!(fourth.large && fourth.seq == 1);
    }

    #[test]
    fn byte_cap_and_urgent_bound_hold() {
        // Cap four by count, but two 8 MiB normal decodes already fill
        // the byte cap (4 slots x 4 MiB): the third waits.
        let mut lanes = fixture_lanes(
            4,
            &[
                (0, 7 << 1, 8 << 20),
                (0, 7 << 1, 8 << 20),
                (0, 7 << 1, 8 << 20),
            ],
        );
        assert!(lanes.start().is_some());
        assert!(lanes.start().is_some());
        assert!(lanes.start().is_none());
        // Urgent large decodes never take the last worker: four
        // workers, cap one, so at most three urgent run at once.
        let mut lanes = fixture_lanes(1, &[(1, 7 << 1, LARGE_BCPACK); 5]);
        for _ in 0..3 {
            assert!(lanes.start().expect("urgent starts").large);
        }
        assert!(lanes.start().is_none(), "the last worker stays free");
    }


    #[test]
    fn cancelling_the_reserved_front_does_not_strand_other_large_work() {
        let mut s = fixture_lanes(1, &[(0,14,LARGE_BCPACK);3]);
        let first = s.start().unwrap();
        assert!(s.start().is_none());
        s.finish(&first, Ok(()));
        assert_eq!(s.reserved, Some(1));
        assert!(s.cancel_large_front(1));
        s.lanes.remove(&1);
        assert_eq!(s.start().unwrap().seq, 2);
    }

    #[test]
    fn the_incoming_decode_counts_toward_the_byte_budget() {
        let mut s = fixture_lanes(4, &[(0,14,15 << 20),(0,14,8 << 20)]);
        assert!(s.start().is_some());
        assert!(s.start().is_none());
    }

    #[test]
    fn a_capped_front_is_remembered_only_if_it_precedes_the_selected_read() {
        for cap_first in [false, true] {
            let fronts = if cap_first {
                [(0, 14, LARGE_BCPACK), (0, 0, 4096)]
            } else {
                [(0, 0, 4096), (0, 14, LARGE_BCPACK)]
            };
            let mut lanes = fixture_lanes(1, &fronts);
            lanes.large_running = 1;
            assert!(!lanes.start().unwrap().large);
            assert_eq!(lanes.capped, cap_first.then_some(0));
            assert!(lanes.start().is_none());
            assert_eq!(lanes.capped, Some(if cap_first { 0 } else { 1 }));
        }
    }

    #[test]
    fn submit_counts_new_reads_not_already_waiting_work() {
        let mut lanes = fixture_lanes(1, &[(0, 0, 4096)]);
        assert_eq!(lanes.submit(99), 0);
        assert_eq!(lanes.submit(0), 0);
        lanes.next_seq = 1;
        lanes.lanes.get_mut(&0).unwrap().unsubmitted.extend(
            (0..2).map(|_| Command::Read(request(0, 8192), None)),
        );
        assert_eq!(lanes.submit(0), 2);
        assert_eq!(lanes.submit(0), 0);
        assert_eq!(lanes.lanes[&0].reads.len(), 3);
    }

    #[test]
    fn cap_scales_with_workers_and_never_to_zero() {
        // The environment override is read once per process; this checks
        // the derived shape only where no override is set.
        if std::env::var_os("LARP_BCPACK_LARGE_CONCURRENT").is_none() {
            assert_eq!(large_cap_for(1), 1);
            assert_eq!(large_cap_for(4), 2);
            assert_eq!(large_cap_for(12), 4);
        }
    }
}

/// A BCPack destination at least this large is a large decode: at the
/// scalar rate (BC7 roughly 50-67 ms per MiB) 256 KiB is some 13-17 ms
/// of one processor, long enough that several finishing together stall
/// the frame and land a detile burst behind them. Large decodes from
/// the low/normal priority classes run at most [`large_cap_for`] at
/// once and at most 4 MiB of destination per cap slot (two 16 MiB
/// decodes are not two 256 KiB ones); a high-priority queue's are the
/// title's needed-now lane: they bypass that cap but never take the
/// last worker (`workers - 1` large decodes at most, so a small or
/// frame thread always has somewhere to run), and a capped front a
/// finish has reserved the next large start for goes before them, so
/// an urgent flood delays it by at most one finish. Small requests
/// are uncapped. The cap never reorders a
/// queue: only each queue's front request is ever a candidate, as
/// before, so a capped queue waits while other queues' fronts run.
const LARGE_BCPACK: u32 = 256 << 10;

/// Whether `request` is a large BCPack decode ([`LARGE_BCPACK`]).
fn large_bcpack(request: &Request) -> bool {
    request.options & BCPACK != 0 && request.destination_size >= LARGE_BCPACK
}

/// How many large BCPack decodes may run at once among `workers`
/// storage workers: half of them, so the rest stay free for small and
/// urgent requests and the frame's threads get processors back during a
/// streaming cluster; at least one (a single worker still decodes) and
/// at most four (past that the cluster, not throughput, is the cost).
/// `LARP_BCPACK_LARGE_CONCURRENT=<n>` overrides, for an A/B.
fn large_cap_for(workers: usize) -> usize {
    static ASKED: OnceLock<Option<usize>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        std::env::var("LARP_BCPACK_LARGE_CONCURRENT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| if n == 0 { usize::MAX } else { n.clamp(1, 16) })
    });
    asked.unwrap_or_else(|| (workers / 2).clamp(1, 4))
}

/// Blocks of BCPack decoded between yield points in a large decode
/// (`larp_formats::bcpack::decode_chunked`): 4096 blocks is 64 KiB of
/// BC7, a few milliseconds at the scalar rate. `LARP_BCPACK_CHUNK_BLOCKS`
/// overrides (at most a million blocks, so the records buffer stays
/// bounded); 0 decodes without yield points, for an A/B. The cap's
/// override likewise: `LARP_BCPACK_LARGE_CONCURRENT=0` disables it.
fn bcpack_chunk_blocks() -> usize {
    static CHUNK: OnceLock<usize> = OnceLock::new();
    *CHUNK.get_or_init(|| {
        std::env::var("LARP_BCPACK_CHUNK_BLOCKS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.min(1 << 20))
            .unwrap_or(4096)
    })
}

/// A worker, numbered `index` from 0: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler, index: usize, below_normal: bool) {
    if below_normal {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
    // (After its own priority: that is the base `LARP_FRAME_THREADS` goes back to.)
    larp_gpu::threadpol::tag(larp_gpu::threadpol::Role::Background);
    let counting = larp_gpu::storageworkers::counting();
    let mut lanes = scheduler.lock();
    loop {
        // The storage workers' experiment (`LARP_DSTORAGE_WORKERS_ALTERNATE`) may have this
        // worker take no reads for now: it looks again at the next wake or soon after.
        if !larp_gpu::storageworkers::may_take(index) {
            lanes = scheduler
                .work
                .wait_timeout(lanes, std::time::Duration::from_millis(50))
                .map_or_else(|e| e.into_inner().0, |(lanes, _)| lanes);
            continue;
        }
        let Some(mut job) = lanes.start() else {
            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(lanes);
        let waited = job.queued.elapsed();
        let began = counting.then(std::time::Instant::now);
        stats::started(job.queued);
        let mut result = guarded(&job.request, "running the request", || execute(&job.request, job.into.as_ref()));
        if let Some(began) = began {
            larp_gpu::storageworkers::served(u64::from(job.request.destination_size), waited, began.elapsed());
        }
        // A read into a mip handle's transient buffer: its bytes are in
        // (or failed), and the buffer it completes is detiled and its copy
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose copy is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = job.into.take() {
            let ok = result.is_ok();
            let landed = guarded(&job.request, "landing the mip level", || {
                larp_gpu::mips::landed(into, ok);
                Ok(Served::Failed)
            });
            if landed.is_err() && ok {
                result = Err(WORKER_PANICKED);
            }
        }
        stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
        lanes = scheduler.lock();
        lanes.finish(&job, result.map(drop));
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

/// `run` with a panic caught: the request fails ([`WORKER_PANICKED`], said
/// once per kind of step) and the worker goes on to its `finish`. `run` holds
/// no scheduler lock and only reads the job, so unwinding out of it leaves
/// nothing of the scheduler held. From larpcity/larp 4c51d5324 (#4371).
fn guarded(request: &Request, doing: &'static str, run: impl FnOnce() -> Result<Served, HRESULT>) -> Result<Served, HRESULT> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(result) => result,
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("(not a string)");
            tracing::error!(
                doing,
                offset = request.offset,
                destination_size = request.destination_size,
                source_size = request.source_size,
                panic = message,
                "dstorage: a worker panicked; that request fails and the worker goes on"
            );
            Err(WORKER_PANICKED)
        }
    }
}

impl Lanes {
    /// A reservation names a front, not a queue that may no longer
    /// exist. Wake waiting workers when closing frees the reserved slot.
    fn cancel_large_front(&mut self, id: u64) -> bool {
        let Some(seq) = self.lanes.get(&id).and_then(|l| l.reads.front()).map(|r| r.0) else {
            return false;
        };
        if self.capped == Some(seq) { self.capped = None; }
        if self.reserved == Some(seq) {
            self.reserved = None;
            return true;
        }
        false
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any) and the large-decode
    /// cap ([`LARGE_BCPACK`]) lets it run. A front request either limit
    /// refuses does not block the queues behind it in virtual time: the
    /// next eligible front starts instead (a small request, or a
    /// high-priority queue's large one, which bypasses the cap), and the
    /// refused front keeps its place at its queue's head. Nothing
    /// eligible while reads wait is starvation: the next finish wakes
    /// the workers again.
    fn start(&mut self) -> Option<Job> {
        // Select the least eligible front directly, using precisely the same
        // total order as weighted round robin. No per-job allocation, sort,
        // or second HashMap lookup while the shared worker lock is held.
        type Order = (u64, usize, u64, u64, u64);
        let mut best: Option<(Order, u64, bool)> = None;
        let mut first_capped: Option<Order> = None;
        let mut waiting = false;
        let mut refused_staging = false;
        for (&id, lane) in &self.lanes {
            let Some((seq, request, _, _)) = lane.reads.front() else { continue };
            let seq = *seq;
            waiting = true;
            let class = lane.class;
            let order = (self.clock[class], class, lane.clock, seq, id);
            // A sorted scan would already have stopped at the winner.
            if best.is_some_and(|(winner, _, _)| order >= winner) { continue; }
            let staging = staging_bytes(request);
            if self.staged > 0 && self.staged + staging > self.staging {
                refused_staging = true;
                continue;
            }
            // The urgent lane: the title's high-priority class (2) is
            // needed now and bypasses the normal cap. There is no
            // distance or deadline in a request to rank by beyond its
            // queue's priority, which the round robin already weights
            // ~10x a level. It is still bounded (see `LARGE_BCPACK`):
            // never the last worker, and never past a reserved front.
            let large = large_bcpack(request);
            if large && self.reserved.is_some_and(|r| r != seq) {
                continue;
            }
            if large && class < 2 && self.reserved != Some(seq) {
                let byte_cap = (self.large_cap as u64).saturating_mul(4 << 20);
                if self.large_running >= self.large_cap
                    || (self.large_running > 0 && self.large_bytes.saturating_add(u64::from(request.destination_size)) > byte_cap)
                {
                    if self.capped.is_none() && first_capped.is_none_or(|prior| order < prior) {
                        first_capped = Some(order);
                    }
                    continue;
                }
            }
            if large && class >= 2 {
                let urgent_cap = if self.large_cap == usize::MAX {
                    usize::MAX
                } else {
                    self.workers.saturating_sub(1).max(1)
                };
                if self.large_running >= urgent_cap {
                    continue;
                }
            }
            best = Some((order, staging, large));
        }
        // Only a refusal before the winning rank was visited by the old
        // sorted scan. Remembering one after it would change who is next
        // under pressure. Preserve an existing reservation candidate.
        if let Some(capped) = first_capped
            && best.is_none_or(|(winner, _, _)| capped < winner)
        {
            self.capped = Some(capped.3);
        }
        let Some(((_, class, _, _, id), staging, large)) = best else {
            if waiting {
                self.starved = true;
                if refused_staging {
                    stats::refused();
                }
            }
            return None;
        };
        let lane = self.lanes.get_mut(&id)?;
        let (seq, request, queued, into) = lane.reads.pop_front()?;
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let large_bytes = if large { u64::from(request.destination_size) } else { 0 };
        if large {
            self.large_running += 1;
            self.large_bytes += large_bytes;
            if self.reserved == Some(seq) { self.reserved = None; }
            if self.capped == Some(seq) { self.capped = None; }
        }
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job { lane: id, seq, request, into, staging, large, large_bytes, queued })
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if job.large {
            self.large_running = self.large_running.saturating_sub(1);
            self.large_bytes = self.large_bytes.saturating_sub(job.large_bytes);
            // Reserve the next large start for the oldest capped front
            // still waiting, so urgent work cannot starve it.
            if self.reserved.is_none()
                && let Some(capped) = self.capped
                && self.lanes.values().any(|l| l.reads.front().is_some_and(|r| r.0 == capped))
            {
                self.reserved = Some(capped);
            }
        }
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills).
    fn submit(&mut self, id: u64) -> usize {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return 0;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return 0;
        };
        let before = lane.reads.len();
        if before == 0 {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let now = Stamp::now();
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => lane.reads.push_back((seq, request, now, into)),
                Command::Status(mut status) => {
                    status.submitted = now;
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        lane.flush();
        let new_reads = lane.reads.len() - before;
        stats::depth(self.lanes.values().map(|l| l.reads.len()).sum());
        new_reads
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Raw reads go straight to their
/// destination, memory sources need none (as on the console).
fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK) != 0;
    if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    if lanes.cancel_large_front(id) {
        scheduler.work.notify_all();
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, _) = command { destinations.remove(r.address_destination()); }
    }
    for (_, r, _, _) in lane.reads.drain(..) { destinations.remove(r.address_destination()); }
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    _page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`larp_gpu::pager` `install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`larp_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`larp_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`larp_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(Request, Option<Destination>),
    Status(Status),
}


/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| larp_gpu::mips::destination(at, len));
    queue(this, Command::Read(request, into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            return; // closed: dropped (a status releases its array)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with commands the title has not submitted: nothing would
        // ever make room. They go now.
        if !lane.unsubmitted.is_empty() {
            let new_reads = lanes.submit(id);
            scheduler.wake_submitted(new_reads);
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    if let Command::Read(r, _) = &command { destinations.add(r.address_destination()); }
    lane.unsubmitted.push(command);
}

extern "system" fn submit(this: QueueRef) {
    let _zone = larp_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::trace!(commands = pending, "dstorage: submit");
    let new_reads = lanes.submit(id);
    scheduler.wake_submitted(new_reads);
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Says why a request failed, and the file it read (by the path the title
/// opened it with); its result.
fn fail(request: &Request, hr: HRESULT, why: &str) -> HRESULT {
    let from_file = request.options & MEMORY_SOURCE == 0 && !request.source.is_null();
    let file = if from_file {
        file_id(request).map_or("(a file the host could not read the size of)", store::FileId::path)
    } else {
        "(memory)"
    };
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        file,
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}{}",
        damage_note(hr, from_file, why)
    );
    hr
}

/// What failed at the zlib stage ([`fail`]'s `why`).
const ZLIB_STAGE: &str = "zlib";

/// What a failure says of the game file it read: zlib data that does not
/// inflate, or a file that ends before the read, is a damaged or cut-short
/// copy (a download that did not finish, a bad disk). The title stops at
/// what it builds from the bytes: a player's levels.rpf had a block at
/// 18222034960 that does not inflate, and the title broke 70 ms later at
/// its check of a loaded resource's pointers (+0x4da6315,
/// gabztoo/LumeGX-RDNA1 #14); the same block of a good copy inflates to the
/// size asked. BCPack's own errors may be the decoder's: nothing said.
fn damage_note(hr: HRESULT, from_file: bool, why: &str) -> &'static str {
    match hr {
        INVALID_DATA if from_file && why == ZLIB_STAGE => {
            "; the game file's bytes there do not inflate: the file is most likely damaged (check the game's files, \
             or copy this one again)"
        }
        END_OF_FILE if from_file => {
            "; the game file ends before the read: it may be cut short (check the game's files, or copy this one \
             again)"
        }
        _ => "",
    }
}

#[cfg(test)]
#[test]
fn only_a_game_file_that_does_not_inflate_or_ends_early_is_called_damaged() {
    assert!(damage_note(INVALID_DATA, true, ZLIB_STAGE).contains("damaged"));
    assert!(damage_note(END_OF_FILE, true, "reading the source").contains("cut short"));
    // From memory, or a BCPack error (maybe the decoder's), or another result: nothing.
    assert_eq!(damage_note(INVALID_DATA, false, ZLIB_STAGE), "");
    assert_eq!(damage_note(END_OF_FILE, false, "copying"), "");
    assert_eq!(damage_note(INVALID_DATA, true, "bad BCPack block"), "");
    assert_eq!(damage_note(E_INVALIDARG, true, ZLIB_STAGE), "");
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
fn execute(request: &Request, into: Option<&Destination>) -> Result<Served, HRESULT> {
    let _zone = larp_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        let bounce = options & MEMORY_SOURCE == 0;
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                if !bounce {
                    return read_into(request, out).map(|()| size);
                }
                let mut data = vec![0; size];
                read_into(request, &mut data)?;
                out.copy_from_slice(&data);
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    // The store: a BCPack request from a file it holds is written from
    // there, through the same destination path as a decode.
    let wanted = store::wanted(request, file_id(request));
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || w.get()));
    if let (Some(wanted), Some(stored)) = (&wanted, stored) {
        let bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let n = unpacked_source(request, bc)
                .and_then(|source| unpack(request, bc, tables, &source, &mut decoded))
                .ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let source = unpacked_source(request, bc)?;
    let mut kept = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |out| {
            let n = unpack(request, bc, tables, &source, out)?;
            if let Some(wanted) = &wanted {
                kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
            }
            Ok(n)
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; the title keeps it open until the
    // request completes.
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

/// A compressed request's source as the last stage takes it: read, and
/// with zlib before BCPack (the console's order) inflated.
fn unpacked_source(request: &Request, bc: u8) -> Result<Cow<'static, [u8]>, HRESULT> {
    let source = read_source(request).map_err(|hr| fail(request, hr, "reading the source"))?;
    if bc != 0 && request.options & ZLIB != 0 {
        let mut packed = vec![0; request.intermediate_size as usize];
        let n = inflate(&source, &mut packed).map_err(|hr| fail(request, hr, ZLIB_STAGE))?;
        packed.truncate(n);
        return Ok(Cow::Owned(packed));
    }
    Ok(source)
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`, else zlib. Returns the bytes it produced.
fn unpack(request: &Request, bc: u8, tables: Option<&Tables>, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => stats::timed(Phase::Unpack, || {
            // A large decode yields the processor between chunks, so a
            // frame thread is not queued behind a whole texture; the
            // bytes are the plain decode's either way.
            let chunk = bcpack_chunk_blocks();
            if chunk > 0 && large_bcpack(request) {
                bcpack::decode_chunked(bc, source, out, tables, chunk, &mut std::thread::yield_now)
            } else {
                bcpack::decode(bc, source, out, tables)
            }
        })
        .map(|()| out.len())
        .map_err(|e| fail(request, INVALID_DATA, &e.to_string())),
        None => inflate(source, out).map_err(|hr| fail(request, hr, ZLIB_STAGE)),
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = larp_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into(source, out))
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables larp ships with.
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source(request: &Request) -> Result<Cow<'static, [u8]>, HRESULT> {
    let _zone = larp_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Cow::Borrowed(bytes));
    }
    let mut bytes = vec![0; size];
    read_into(request, &mut bytes)?;
    Ok(Cow::Owned(bytes))
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = larp_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

/// Win32 `ERROR_NO_SYSTEM_RESOURCES` (1450): transient kernel pool or MDL
/// exhaustion during a large or concurrent file read, near the PC's memory limits.
const ERROR_NO_SYSTEM_RESOURCES: i32 = 1450;

/// The smallest piece [`read_whole`] splits a read into after
/// [`ERROR_NO_SYSTEM_RESOURCES`].
const MIN_READ_CHUNK: usize = 64 << 10;

/// The waits between [`ERROR_NO_SYSTEM_RESOURCES`] retries once a piece is
/// at or below [`MIN_READ_CHUNK`].
const RESOURCE_RETRY_BACKOFFS: [std::time::Duration; 3] = [
    std::time::Duration::from_millis(10),
    std::time::Duration::from_millis(50),
    std::time::Duration::from_millis(200),
];

/// The most one request spends retrying after [`ERROR_NO_SYSTEM_RESOURCES`].
const RESOURCE_RETRY_DEADLINE: std::time::Duration = std::time::Duration::from_millis(500);

/// Fills `out` from `offset` with `read`. A failed request stops the title,
/// so a transient [`ERROR_NO_SYSTEM_RESOURCES`] goes on from the first
/// unread byte: a piece over [`MIN_READ_CHUNK`] is halved, one at or below
/// it is retried after [`RESOURCE_RETRY_BACKOFFS`], within
/// [`RESOURCE_RETRY_DEADLINE`]. Any other error, a premature end of file or
/// a spent budget fails at once, as before.
///
/// From larpcity/larp 40614d5ee (#255); GPL-3.0-or-later.
fn read_whole(
    out: &mut [u8],
    offset: u64,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    mut wait: impl FnMut(std::time::Duration),
    mut now: impl FnMut() -> std::time::Instant,
) -> Result<(), HRESULT> {
    let mut done = 0usize;
    let mut chunk_cap = out.len();
    let mut backoffs = RESOURCE_RETRY_BACKOFFS.into_iter();
    let mut retry_spent = std::time::Duration::ZERO;
    let mut in_retry = false;
    let mut splits = 0u32;
    let mut retries = 0u32;
    while done < out.len() {
        let Some(at) = u64::try_from(done).ok().and_then(|n| offset.checked_add(n)) else {
            return Err(END_OF_FILE);
        };
        let want = (out.len() - done).min(chunk_cap);
        let attempt_start = in_retry.then(&mut now);
        match read(&mut out[done..done + want], at) {
            Ok(0) => return Err(END_OF_FILE),
            Ok(n) => {
                if n > want {
                    return Err(E_FAIL);
                }
                done += n;
                in_retry = false;
            }
            Err(error) => {
                if error.raw_os_error() != Some(ERROR_NO_SYSTEM_RESOURCES) {
                    return Err(from_win32(&error));
                }
                if let Some(start) = attempt_start {
                    retry_spent = retry_spent.saturating_add(now().saturating_duration_since(start));
                }
                if retry_spent >= RESOURCE_RETRY_DEADLINE {
                    return Err(from_win32(&error));
                }
                in_retry = true;
                if want > MIN_READ_CHUNK {
                    chunk_cap = (want / 2).max(MIN_READ_CHUNK);
                    splits += 1;
                    continue;
                }
                let Some(delay) = backoffs.next() else {
                    return Err(from_win32(&error));
                };
                let sleep_for = delay.min(RESOURCE_RETRY_DEADLINE.saturating_sub(retry_spent));
                let sleep_start = now();
                wait(sleep_for);
                let waited = now().saturating_duration_since(sleep_start).max(sleep_for);
                retry_spent = retry_spent.saturating_add(waited);
                retries += 1;
            }
        }
    }
    if splits > 0 || retries > 0 {
        tracing::debug!(
            offset,
            size_bytes = out.len(),
            chunk_bytes = chunk_cap,
            splits,
            retries,
            "dstorage: a file read recovered after ERROR_NO_SYSTEM_RESOURCES"
        );
    }
    Ok(())
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; the title keeps it open.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let reader = state.reader();
    let file = reader.as_ref().unwrap_or(&state.file);
    let read = read_whole(
        out,
        request.offset,
        |buf, at| file.seek_read(buf, at),
        std::thread::sleep,
        std::time::Instant::now,
    );
    if let Some(reader) = reader {
        state.readers.lock().unwrap_or_else(|e| e.into_inner()).push(reader);
    }
    read
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`larp_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = larp_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    larp_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    larp_gpu::kernel_wrote(request.destination as usize, len);
    done.map(drop)
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// Spare slots follow, as on the factory: a method a newer interface adds
/// logs its offset instead of jumping into whatever lies past the table.
static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod read_retry_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::time::{Duration, Instant};

    fn refused() -> std::io::Error {
        std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES)
    }

    /// A read of `out` with calls numbered from 0: those in `refuse` fail with 1450, the
    /// others give at most `piece` bytes, each its offset's low byte. Returns the result,
    /// the offsets and lengths asked, and the waits.
    fn run(
        out: &mut [u8],
        refuse: &[usize],
        piece: usize,
    ) -> (Result<(), HRESULT>, Vec<(u64, usize)>, Vec<Duration>) {
        let clock = Cell::new(Instant::now());
        let asked = RefCell::new(Vec::new());
        let waits = RefCell::new(Vec::new());
        let result = read_whole(
            out,
            100,
            |buf, at| {
                let call = asked.borrow().len();
                asked.borrow_mut().push((at, buf.len()));
                if refuse.contains(&call) {
                    return Err(refused());
                }
                let n = buf.len().min(piece);
                for (i, b) in buf[..n].iter_mut().enumerate() {
                    *b = (at + i as u64) as u8;
                }
                Ok(n)
            },
            |d| {
                waits.borrow_mut().push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        (result, asked.into_inner(), waits.into_inner())
    }

    #[test]
    fn a_clean_read_is_one_call() {
        let mut out = vec![0u8; 300];
        let (result, asked, waits) = run(&mut out, &[], usize::MAX);
        assert_eq!(result, Ok(()));
        assert_eq!(asked, [(100, 300)]);
        assert!(waits.is_empty());
        assert!(out.iter().enumerate().all(|(i, b)| *b == (100 + i) as u8));
    }

    #[test]
    fn a_big_refused_read_is_halved_and_goes_on_from_the_first_unread_byte() {
        let c = MIN_READ_CHUNK;
        let mut out = vec![0u8; 4 * c];
        // The whole read refused, its halves met; then a half refused past the first piece.
        let (result, asked, waits) = run(&mut out, &[0], usize::MAX);
        assert_eq!(result, Ok(()));
        assert_eq!(asked, [(100, 4 * c), (100, 2 * c), (100 + 2 * c as u64, 2 * c)]);
        assert!(waits.is_empty(), "a split needs no wait");
        assert!(out.iter().enumerate().all(|(i, b)| *b == (100 + i) as u8));
        let mut out = vec![0u8; 4 * c];
        let (result, asked, waits) = run(&mut out, &[1], 3 * c);
        assert_eq!(result, Ok(()));
        // The rest is one piece of the smallest size: retried after a wait, from where it stopped.
        assert_eq!(asked[1], (100 + 3 * c as u64, c));
        assert_eq!(asked[2], (100 + 3 * c as u64, c));
        assert_eq!(waits, [RESOURCE_RETRY_BACKOFFS[0]]);
        assert!(out.iter().enumerate().all(|(i, b)| *b == (100 + i) as u8));
    }

    #[test]
    fn a_small_refused_read_is_retried_after_a_wait() {
        let mut out = vec![0u8; 512];
        let (result, asked, waits) = run(&mut out, &[0, 1], usize::MAX);
        assert_eq!(result, Ok(()));
        assert_eq!(asked.len(), 3);
        assert_eq!(waits, RESOURCE_RETRY_BACKOFFS[..2]);
    }

    #[test]
    fn a_read_refused_every_time_fails_with_its_error_within_the_budget() {
        let mut out = vec![0u8; 512];
        let (result, _, waits) = run(&mut out, &(0..100).collect::<Vec<_>>(), usize::MAX);
        assert_eq!(result, Err(from_win32(&refused())));
        assert!(waits.iter().sum::<Duration>() <= RESOURCE_RETRY_DEADLINE);
    }

    #[test]
    fn a_panic_on_a_worker_fails_its_request_and_returns() {
        let request = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: std::ptr::null(), offset: 40, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        assert_eq!(guarded(&request, "test", || panic!("a decoder index past its end")).map(drop), Err(WORKER_PANICKED));
        assert_eq!(guarded(&request, "test", || panic!("{}", String::from("owned"))).map(drop), Err(WORKER_PANICKED));
        assert!(matches!(guarded(&request, "test", || Ok(Served::Plain)), Ok(Served::Plain)));
        assert_eq!(guarded(&request, "test", || Err(END_OF_FILE)).map(drop), Err(END_OF_FILE));
    }

    #[test]
    fn another_error_fails_at_once() {
        let mut out = vec![0u8; 512];
        let mut calls = 0;
        let result = read_whole(
            &mut out,
            0,
            |_, _| {
                calls += 1;
                Err(std::io::Error::from_raw_os_error(5))
            },
            |_| panic!("no wait"),
            Instant::now,
        );
        assert_eq!(result, Err(from_win32(&std::io::Error::from_raw_os_error(5))));
        assert_eq!(calls, 1);
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    /// The queue's table has spare slots past the 2020 ones, each its own
    /// logging stub, so a newer method never jumps past the table.
    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|f| !f.is_null()));
        for (i, f) in spares.iter().enumerate() {
            assert!(!spares[..i].contains(f), "spare slot {} repeats", 12 + i);
        }
    }

    /// Workers reading one file at once each read through a handle of
    /// their own, which is kept for the next read.
    #[test]
    fn concurrent_reads_of_a_file_take_handles_of_their_own() {
        let path = std::env::temp_dir().join(format!("larp-dstorage-readers-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File {
            file: std::fs::File::open(&path).unwrap(),
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(false),
            id: None,
        };
        let (mut a, mut b) = (state.reader().unwrap(), state.reader().unwrap());
        let handles = [state.file.as_raw_handle(), a.as_raw_handle(), b.as_raw_handle()];
        assert!(handles[0] != handles[1] && handles[0] != handles[2] && handles[1] != handles[2]);
        // Each its own file object (a duplicated handle would share one, and
        // its reads would still wait for each other): positions are apart.
        use std::io::Seek;
        a.seek(std::io::SeekFrom::Start(9)).unwrap();
        assert_eq!(b.stream_position().unwrap(), 0);
        state.readers.lock().unwrap().extend([a, b]);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset: 40, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        let mut out = [0u8; 16];
        assert_eq!(read_from(&request, &mut out), Ok(()));
        assert_eq!(out[..], bytes[40..56]);
        let mut past = [0u8; 32];
        assert_eq!(read_from(&request, &mut past), Err(END_OF_FILE));
        // SAFETY: created above and not shared.
        assert_eq!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len(), 2);
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// Only a drive known not to seek reads side by side: one that seeks,
    /// or one the host can't tell, keeps reading through its one handle.
    #[test]
    fn only_a_drive_known_not_to_seek_reads_side_by_side() {
        let path = std::env::temp_dir().join(format!("larp-dstorage-seeks-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        for (seeks, side_by_side) in [(Some(false), true), (Some(true), false), (None, false)] {
            let state = File::new(std::fs::File::open(&path).unwrap(), seeks, None);
            assert_eq!(state.reader().is_some(), side_by_side, "{seeks:?}");
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            let request = Request {
                options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
                source: file.cast_const(), offset: 8, source_size: 16, intermediate_size: 0, tag: 0,
                name: std::ptr::null(),
            };
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request, &mut out), Ok(()));
            assert_eq!(out[..], bytes[8..24]);
            // A reopened handle is kept for the next read; none is opened otherwise.
            // SAFETY: created above and not shared.
            let kept = unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len();
            assert_eq!(kept, usize::from(side_by_side), "{seeks:?}");
            release::<File>(file.cast());
        }

        // The real query, through `open_file`: the file starts the way
        // `File::new` says for whatever this drive answers.
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), 0);
        // SAFETY: just created and not shared.
        let state = &unsafe { &*raw.cast::<Instance<File>>() }.state;
        assert_eq!(state.no_readers.load(Ordering::Relaxed), seek_penalty(&state.file) != Some(false));
        release::<File>(raw.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// A file the host refuses to reopen (here: held without sharing)
    /// stops trying and reads through its own handle, to the end and past.
    #[test]
    fn a_file_that_cannot_be_reopened_reads_through_its_own_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("larp-dstorage-unshared-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File {
            file: std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap(),
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(false),
            id: None,
        };
        assert!(state.reader().is_none());
        assert!(state.no_readers.load(Ordering::Relaxed));

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = |offset| Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        for _ in 0..2 {
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request(48), &mut out), Ok(()));
            assert_eq!(out[..], bytes[48..64]);
            assert_eq!(read_from(&request(56), &mut out), Err(END_OF_FILE));
        }
        // SAFETY: created above and not shared.
        assert!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().is_empty());
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }


    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }
}
