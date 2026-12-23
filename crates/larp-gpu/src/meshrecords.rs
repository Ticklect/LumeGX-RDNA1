//! Mesh dispatches on a host without mesh shaders (D3D12 mesh shader tier 0: AMD RDNA 1, such as
//! the RX 5700 XT, and NVIDIA before Turing). The title's mesh program runs as a compute program
//! whose groups each write a record of what they output (`larp_shader::emit::mesh_records`) into
//! one buffer of ours, then a draw of ours reads the records back: one instance a group, three
//! vertices a primitive (`crate::pipeline::host::MeshRecords`, `crate::draw`). The buffer stays
//! an unordered access view for both: a UAV barrier orders the compute pass before the draw.
//! Each part of a dispatch writes at a place of its own in the buffer, taken in turn as a ring
//! through a host list ([`ring_on`], `crate::draw::State::records_place`): the next part's
//! compute pass needs no barrier behind the draw before it, only at the list's first part and
//! when the ring goes round. Before, every part wrote at the start, and a barrier before each
//! compute pass made the card finish the draw before (two drains a mesh dispatch, which were
//! most of the card's time on an RX 5700 XT). A dispatch whose records do not fit runs in parts.

use std::sync::OnceLock;

use crate::madeonce::{MadeOnce, Not};
use crate::shortmem::Of;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// The records' buffer.
pub(crate) struct Records {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) gpu: u64,
    pub(crate) bytes: u64,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Records {}
// SAFETY: as above; nothing here changes after it is made.
unsafe impl Sync for Records {}

pub(crate) const DIRECT_ROWS: u32 = 65_536;

/// Dispatch arguments `[k, 1, 1]` for every k, so a direct dispatch can be run as an indirect one.
pub(crate) struct DirectArgs(pub(crate) ID3D12Resource);
// SAFETY: a buffer nothing writes after it is made; D3D12 resources are free-threaded.
unsafe impl Send for DirectArgs {}
// SAFETY: as above.
unsafe impl Sync for DirectArgs {}

/// The [`DirectArgs`] table. `LARP_MESH_DIRECT_BATCH=0` turns direct dispatch batching off.
pub(crate) fn direct_args() -> Option<&'static DirectArgs> {
    static MADE: MadeOnce<DirectArgs> = MadeOnce::new();
    let size = u64::from(DIRECT_ROWS) * 12;
    MADE.get_or_try("mesh records' direct dispatch arguments", Of::Pc, size, || {
        if std::env::var("LARP_MESH_DIRECT_BATCH").is_ok_and(|v| v.trim() == "0") {
            return Err(Not::Off);
        }
        let host = crate::host::host().ok_or(Not::Off)?;
        let (buffer, data) = host
            .upload_buffer(crate::hostmem::Pool::Upload, size)
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        crate::host::name(&buffer, || "mesh records: direct dispatch arguments".to_owned());
        // SAFETY: `data` maps the whole new buffer, DIRECT_ROWS rows of three u32.
        let rows = unsafe { std::slice::from_raw_parts_mut(data.cast::<u32>(), DIRECT_ROWS as usize * 3) };
        for (k, row) in rows.chunks_exact_mut(3).enumerate() {
            row.copy_from_slice(&[k as u32, 1, 1]);
        }
        Ok(DirectArgs(buffer))
    })
}

/// Bytes of the whole buffer (both halves with [`halves_on`]).
fn bytes() -> u64 {
    if halves_on() { 2 * half_bytes() } else { half_bytes() }
}

/// Twice the records buffer, which batches share in pairs, so the second of a pair doesn't have to
/// wait for the previous batch's draws. `LARP_MESH_HALVES=0` turns it off.
pub(crate) fn halves_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_MESH_HALVES").is_ok_and(|v| v.trim() == "0"))
}

/// Bytes of one half (or the whole buffer) without `LARP_MESH_RECORDS_MB`: 128 MiB (64 before:
/// on an RX 5700 XT a quarter of the street's parts were records' extra parts, run whether their
/// groups were there or not, which 128 MiB left out, play32: its compute passes 11.5 to 5.2 ms a
/// frame, the whole card's 70 to 59). A part of a dispatch
/// takes as many groups as fit.
const HALF: u64 = 128 << 20;
/// The same on a 4 GB card, which is a third over its budget with the full size. The extra parts
/// above do not come back with it: a dispatch in parts has both halves ([`Records::bytes`]), as
/// much as the 128 MiB that left them out. What is left is a barrier more often, as the batches
/// are smaller ([`batch_for`]). Not on a 6 GB card: whether that costs time was not separated from
/// the drift of the runs that had it.
const HALF_4GB: u64 = 64 << 20;

/// Bytes of one half (or the whole buffer): `LARP_MESH_RECORDS_MB` (16 to 1024), else by the
/// card's size ([`half_for`]).
fn half_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let set = std::env::var("LARP_MESH_RECORDS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        half_for(set, crate::cardmem::card_size())
    })
}

/// [`half_bytes`] for `set` MB asked for and the card's `size`.
fn half_for(set: Option<u64>, size: crate::cardmem::CardSize) -> u64 {
    match set {
        Some(mb) => mb.clamp(16, 1024) << 20,
        None if size == crate::cardmem::CardSize::Gb4 => HALF_4GB,
        None => HALF,
    }
}

/// The records' buffer, made on first use; none if the host gives no memory for it (said once).
pub(crate) fn records() -> Option<&'static Records> {
    static MADE: MadeOnce<Records> = MadeOnce::new();
    let size = bytes();
    MADE.get_or_try("mesh records' buffer", Of::Card, size, || {
        let host = crate::host::host().ok_or(Not::Off)?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer (buffers start common: each list promotes it to
        // unordered access at its first use).
        let r = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
        };
        r?;
        let buffer = made.ok_or(Not::Off)?;
        crate::hostmem::committed(crate::hostmem::Pool::Bind, &heap, &buffer);
        crate::host::note_buffer("mesh records", &buffer, size);
        crate::host::name(&buffer, || "mesh records".to_owned());
        // SAFETY: a plain query of a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        tracing::info!(mib = size >> 20, "mesh records: buffer made");
        Ok(Records { buffer, gpu, bytes: size })
    })
}

/// Whether parts of mesh dispatches take places of their own in the records' buffer
/// (`LARP_MESH_RECORDS_RING`, on unless `0` or `off`), so that the draw before a part's compute
/// pass is not waited for. Off: every part at the start, with a barrier before it.
pub(crate) fn ring_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MESH_RECORDS_RING")
            .map(|v| {
                let v = v.trim();
                v != "0" && !v.eq_ignore_ascii_case("off")
            })
            .unwrap_or(true);
        tracing::info!(on, "mesh records: each part at a place of its own in the buffer, no wait for the draw before (LARP_MESH_RECORDS_RING)");
        on
    })
}

/// Parts placed in the ring and those of them that waited (a list's first, or the ring going
/// round), for the line every few thousand parts.
static PLACED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A part took its place in the ring ([`ring_on`]); `waited`: with a barrier before it.
pub(crate) fn placed(waited: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let n = PLACED[0].fetch_add(1, Relaxed) + 1;
    let w = PLACED[1].fetch_add(u64::from(waited), Relaxed) + u64::from(waited);
    if n == 1_000 || n % 200_000 == 0 {
        tracing::info!(parts = n, waited = w, "mesh records: parts placed in the ring, those after a barrier");
    }
}

/// Whether a mesh pipeline whose compute pass writes an index list draws its records indexed
/// (`LARP_MESH_RECORDS_INDEXED=1`; off by default: play29 on an RX 5700 XT drew the street's
/// records slower so, 27 ms a frame against 22, the transitions of the list a part adding to
/// what costs there, some 3,750 parts a frame of 12 us each whatever they draw): the card
/// shades each vertex of a
/// group once and reuses it for every primitive that names it
/// (`larp_shader::emit::mesh_records_vs_indexed`), where the plain draw shades three corners of
/// every primitive the program may declare (on an RX 5700 XT the records' draws were the
/// largest part of the card's time, and fewer pixels left them as they were). Off: the plain
/// draw, and the compute pass writes no list (`larp_shader` reads the same switch).
pub(crate) fn indexed_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MESH_RECORDS_INDEXED").is_ok_and(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("on")
        });
        tracing::info!(on, "mesh records: drawn indexed, each vertex shaded once (LARP_MESH_RECORDS_INDEXED)");
        on
    })
}

/// Bytes of the index list's buffer: `LARP_MESH_INDICES_MB` (4 to 256), else 16 MiB. A part of
/// a dispatch takes as many groups as both buffers hold.
fn index_bytes() -> u64 {
    let mb = std::env::var("LARP_MESH_INDICES_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(16, |mb| mb.clamp(4, 256));
    mb << 20
}

/// The index list's buffer ([`indexed_on`]), made on first use; none if the host gives no
/// memory for it (said once). Between mesh dispatches it is in the common state: a part's
/// compute pass writes it as an unordered access view, its draw reads it as the index buffer,
/// and the dispatch leaves it common again ([`transition`]).
pub(crate) fn indices() -> Option<&'static Records> {
    static MADE: MadeOnce<Records> = MadeOnce::new();
    let size = index_bytes();
    MADE.get_or_try("mesh records' index list buffer", Of::Card, size, || {
        let host = crate::host::host().ok_or(Not::Off)?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer, in the common state.
        let r = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
        };
        r?;
        let buffer = made.ok_or(Not::Off)?;
        crate::hostmem::committed(crate::hostmem::Pool::Bind, &heap, &buffer);
        crate::host::note_buffer("mesh record indices", &buffer, size);
        crate::host::name(&buffer, || "mesh record indices".to_owned());
        // SAFETY: a plain query of a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        tracing::info!(mib = size >> 20, "mesh records: index list buffer made");
        Ok(Records { buffer, gpu, bytes: size })
    })
}

/// A transition of `r`'s buffer, whole, from `before` to `after` (`None` if they are the same).
pub(crate) fn transition(
    r: &Records,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> Option<D3D12_RESOURCE_BARRIER> {
    (before != after).then(|| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(&r.buffer) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    })
}

/// A UAV barrier on `r`'s buffer.
pub(crate) fn uav(r: &Records) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(&r.buffer) },
            }),
        },
    }
}

/// The barriers in `barriers` that are there, in one call.
pub(crate) fn barriers(list: &ID3D12GraphicsCommandList, barriers: &[Option<D3D12_RESOURCE_BARRIER>]) {
    let some: Vec<D3D12_RESOURCE_BARRIER> = barriers.iter().flatten().cloned().collect();
    if !some.is_empty() {
        // SAFETY: an open list; the buffers live as long as the process.
        unsafe { crate::drawcalls::timed(crate::drawcalls::Call::Barrier, || list.ResourceBarrier(&some)) };
    }
}

/// Parts of mesh dispatches run as records: of direct dispatches, of indirect executions (every
/// part of every record up to the execution's most, run whether its groups are there or not),
/// indirect executions, and the largest most of one.
static PARTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A part of a mesh dispatch run as records was recorded (`indirect`: of an indirect execution).
pub(crate) fn part(indirect: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let n = PARTS[usize::from(indirect)].fetch_add(1, Relaxed) + 1;
    let all = n + PARTS[usize::from(!indirect)].load(Relaxed);
    if all % 250_000 == 0 {
        tracing::info!(
            direct = PARTS[0].load(Relaxed),
            indirect = PARTS[1].load(Relaxed),
            indirect_executions = PARTS[2].load(Relaxed),
            largest_most = PARTS[3].load(Relaxed),
            "mesh records: parts so far, of direct dispatches and of indirect executions (each record's parts up to their most)"
        );
    }
}

/// An indirect execution of mesh dispatches run as records, of at most `most` records.
pub(crate) fn indirect_execution(most: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    PARTS[2].fetch_add(1, Relaxed);
    PARTS[3].fetch_max(u64::from(most), Relaxed);
}

/// Whether the records' barriers name the stages they order (`LARP_MESH_RECORDS_SYNC`, `precise`
/// unless `legacy`): an enhanced buffer barrier from the part's compute pass to its draw's vertex
/// shading, and before a compute pass that writes a place used before, from the vertex shading
/// and compute of earlier parts to it. The legacy UAV barrier says no stage, and the driver waits
/// for all the work before it, the draws of earlier parts too; a frame of the street on an RX
/// 5700 XT runs some 3,500 parts (play30), each about 12 us whatever it draws.
pub(crate) fn precise_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_MESH_RECORDS_SYNC").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legacy"));
        tracing::info!(on, "mesh records: barriers that name the stages they order (LARP_MESH_RECORDS_SYNC)");
        on
    })
}

/// An enhanced barrier on `r`'s whole buffer, unordered access to unordered access, from the
/// stages `before` to the stages `after`.
fn buffer_barrier(list: &crate::host::HostList, r: &Records, before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC) {
    let b = D3D12_BUFFER_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(&r.buffer) },
        Offset: 0,
        Size: u64::MAX,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_BUFFER,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &b },
    };
    // SAFETY: an open list; the buffer lives as long as the process.
    unsafe { list.list7().Barrier(&[group]) };
}

/// Before a part's compute pass: with `wait` (the list's first part, or the ring went round) the
/// earlier parts' uses of the records' buffer `r` are finished, and `other` (a transition of
/// the index list) is recorded.
pub(crate) fn before_compute(list: &crate::host::HostList, r: &Records, wait: bool, other: Option<D3D12_RESOURCE_BARRIER>) {
    if precise_on() {
        if wait {
            buffer_barrier(list, r, D3D12_BARRIER_SYNC_VERTEX_SHADING | D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        }
        barriers(&list.list(), &[other]);
    } else {
        barriers(&list.list(), &[wait.then(|| uav(r)), other]);
    }
}

/// After a part's compute pass: its records written before its draw reads them, and `other` (a
/// transition of the index list) is recorded.
pub(crate) fn after_compute(list: &crate::host::HostList, r: &Records, other: Option<D3D12_RESOURCE_BARRIER>) {
    if precise_on() {
        buffer_barrier(list, r, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_VERTEX_SHADING);
        barriers(&list.list(), &[other]);
    } else {
        barriers(&list.list(), &[Some(uav(r)), other]);
    }
}

/// The most indirect mesh executions run as records gathered into one batch
/// (`LARP_MESH_RECORDS_BATCH`, 0 to 1024, else 128; 0: none, each runs at
/// once): their clamps, then their compute passes, then their draws, with
/// four barriers a batch instead of two or three an execution
/// (`crate::draw::State::flush_mesh`). Each record's groups take a place in
/// the records' buffer the clamp gives (`crate::indirect`
/// `mesh_records_batch_args`); a record the buffer has no room left for in
/// its batch runs after it ([`again_now`]) or empty, which the frame report
/// says. [`batch_now`] keeps the batches below that.
///
/// 128 by default: with 32, two thirds of the batches in the city ended only because they were
/// full. At 128 the largest batch took about 62 MB of a 128 MB half; 256 overflowed now and then.
/// In a smaller half fewer ([`batch_for`]).
pub(crate) fn batch_size() -> usize {
    static SIZE: OnceLock<usize> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let n = std::env::var("LARP_MESH_RECORDS_BATCH")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let n = batch_for(n, half_bytes());
        tracing::info!(n, "mesh records: indirect executions gathered into batches of at most this many (LARP_MESH_RECORDS_BATCH)");
        n
    })
}

/// [`batch_size`] for `set` asked for and halves of `half` bytes: 128, and in halves smaller than
/// [`HALF`] half of what their size would give, so that each record has twice the room it has in a
/// full half. The batches would shrink by themselves ([`Sizer`]), but only after one has asked for too
/// much, and what does not fit until then is drawn late ([`again_now`]) or not at all.
fn batch_for(set: Option<usize>, half: u64) -> usize {
    match set {
        Some(n) => n.min(1024),
        None if half >= HALF => 128,
        None => ((half >> 21) as usize).clamp(BATCH_EASY, 128),
    }
}

/// The largest group count a record of the run asked for, as the card reported it.
static LARGEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A list's last run had a record that asked for `groups` groups, the most of its records.
pub(crate) fn groups_asked(groups: u32) {
    LARGEST.fetch_max(groups, std::sync::atomic::Ordering::Relaxed);
}

/// Whether an indirect record with groups of `record_bytes` may go into a batch: its groups past
/// what a batch has for sure ([`batch_room`]) are not drawn, in the batch or after it
/// ([`again_now`]). Alone, a record has the whole buffer, in parts.
pub(crate) fn batch_holds(records: &Records, record_bytes: u32) -> bool {
    let largest = LARGEST.load(std::sync::atomic::Ordering::Relaxed);
    holds(batch_room(records), record_bytes, largest)
}

/// [`batch_holds`] for `room` bytes, the largest record so far having asked for `largest` groups:
/// always in a full half; in a smaller one where a quarter more groups than that fit, and at least
/// 2,560 (the largest records players' cards met had 1,500 to 2,900).
fn holds(room: u64, record_bytes: u32, largest: u32) -> bool {
    let groups = (u64::from(largest) * 5 / 4).clamp(2_560, 4_096);
    room >= HALF || groups * u64::from(record_bytes) <= room
}

/// The bytes of the records' buffer one batch has for sure: a half with [`halves_on`]. Two batches
/// in a row share the buffer, the second from where the first ended (`crate::draw`
/// `State::flush_mesh`), so one may ask for more where the other leaves it.
pub(crate) fn batch_room(records: &Records) -> u64 {
    if halves_on() { records.bytes / 2 } else { records.bytes }
}

/// The least a batch is made ahead of need. Smaller ones cost more barriers a frame, so they are
/// made only where a batch of this many is about to ask for more than its room ([`full`]): in
/// players' logs eight records asked for up to 187 MB of 128 (RX 5700 XT), and what did not fit was
/// not drawn. A record alone always fits (`crate::draw` `defer_mesh`, its groups a part).
const BATCH_EASY: usize = 8;
/// Frames after a change before what the card says is of batches made since.
const BATCH_SETTLES: u64 = 6;
/// Frames in which no batch asked for much before batches grow again.
const BATCH_CALM: u64 = 90;

/// The size of the batches as their room allows. How much a record asks for
/// is known to the card alone, so the batches follow what the last ones
/// asked for ([`asked`]): past three eighths of the room (seven, from
/// [`BATCH_EASY`] down) they are made smaller by halves, before one of them
/// asks for more than there is; after [`BATCH_CALM`] frames under three
/// sixteenths (three eighths, below [`BATCH_EASY`]), larger again up to
/// [`batch_size`]. Twice as large, they stay below what makes them smaller.
///
/// Three eighths, not five as before: the card says what a batch asked for some frames late, and a
/// scene that asks for much more at once must fit until then.
struct Sizer {
    now: usize,
    changed: u64,
    busy: u64,
    /// Until this frame, what a batch has no room for runs after it ([`again_now`]).
    again: u64,
}

/// Frames for which what a batch has no room for runs after it, from the last that asked for much.
const BATCH_AGAIN: u64 = 30;

/// Whether batches of `now` records that ask for `asked` of `room` bytes are to be smaller.
fn full(asked: u64, room: u64, now: usize) -> bool {
    now > 1 && asked * 8 > room * if now > BATCH_EASY { 3 } else { 7 }
}

/// Whether batches of `now` records that ask for `asked` of `room` bytes are not to grow.
fn busy(asked: u64, room: u64, now: usize) -> bool {
    asked * 16 >= room * if now < BATCH_EASY { 6 } else { 3 }
}

impl Sizer {
    /// A batch asked for `asked` of `room` bytes, read in frame `frame`.
    fn asked(&mut self, asked: u64, room: u64, frame: u64, most: usize) {
        self.now = self.now.min(most);
        let settled = frame >= self.changed + BATCH_SETTLES;
        if busy(asked, room, self.now) {
            self.busy = frame;
        }
        if full(asked, room, self.now) || asked > room {
            self.again = frame + BATCH_AGAIN;
        }
        let mut asked = asked;
        if settled && full(asked, room, self.now) {
            while full(asked, room, self.now) {
                // (stops at [`BATCH_EASY`] on its way down, for the other measure from there on)
                let half = self.now / 2;
                self.now = if self.now > BATCH_EASY { half.max(BATCH_EASY) } else { half };
                asked /= 2;
                self.changed = frame;
            }
        } else if self.now < most && frame >= self.busy.max(self.changed) + BATCH_CALM {
            self.now = (self.now * 2).min(most);
            self.changed = frame;
        }
    }
}

static SIZER: std::sync::Mutex<Sizer> = std::sync::Mutex::new(Sizer { now: usize::MAX, changed: 0, busy: 0, again: 0 });
/// [`Sizer::now`] and [`Sizer::again`], for the recording threads.
static BATCH_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
static AGAIN_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether what a batch has no room for in the records' buffer runs after it, an execution at a
/// time, each with the whole buffer (`LARP_MESH_RECORDS_AGAIN`: `1`, the default, while batches
/// ask for much of their room; `2`, always; `0`, never: it is not drawn).
///
/// Not always, for which ones are left out is known to the card alone: every execution of the
/// batch is recorded twice, with two barriers between, and those cost the card the same with
/// nothing to do (1.15 us an execution on an RX 5700 XT, some 3,500 of them a frame in the street;
/// predication skips no barrier, and made the empty executions no cheaper).
pub(crate) fn again_now() -> bool {
    static MODE: OnceLock<u8> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let mode = std::env::var("LARP_MESH_RECORDS_AGAIN").ok().and_then(|v| v.trim().parse::<u8>().ok()).map_or(1, |m| m.min(2));
        tracing::info!(mode, "mesh records: what a batch has no room for runs after it (LARP_MESH_RECORDS_AGAIN; 1: while batches ask for much)");
        mode
    });
    match mode {
        0 => false,
        1 => crate::frame::current() < AGAIN_UNTIL.load(std::sync::atomic::Ordering::Relaxed),
        _ => true,
    }
}

/// The most executions gathered into a batch now: [`batch_size`], or fewer
/// while batches ask for much of their room.
pub(crate) fn batch_now() -> usize {
    batch_size().min(BATCH_NOW.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`again_now`] on or off, until a batch's figures are read again.
#[cfg(test)]
pub(crate) fn set_again_for_test(on: bool) {
    AGAIN_UNTIL.store(if on { u64::MAX } else { 0 }, std::sync::atomic::Ordering::Relaxed);
}

/// The most a batch of a list's last run asked for, in bytes (0: it had none).
pub(crate) fn asked(bytes: u64) {
    if bytes == 0 {
        return;
    }
    let Some(records) = records() else { return };
    let mut sizer = SIZER.lock().unwrap_or_else(|e| e.into_inner());
    sizer.asked(bytes, batch_room(records), crate::frame::current(), batch_size());
    BATCH_NOW.store(sizer.now, std::sync::atomic::Ordering::Relaxed);
    AGAIN_UNTIL.store(sizer.again, std::sync::atomic::Ordering::Relaxed);
}

/// The command signature of a batched record's compute pass (`draw` false:
/// the records' address into root parameter `param`, then a dispatch) or of
/// its draw (the address, then a draw), under `root`, made once.
pub(crate) fn batch_signature(root: &ID3D12RootSignature, param: u32, draw: bool) -> Option<ID3D12CommandSignature> {
    type Made = Vec<(usize, u32, bool, ID3D12RootSignature, ID3D12CommandSignature)>;
    static MADE: std::sync::Mutex<Made> = std::sync::Mutex::new(Vec::new());
    let key = windows::core::Interface::as_raw(root) as usize;
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((.., s)) = made.iter().find(|(k, p, d, ..)| (*k, *p, *d) == (key, param, draw)) {
        return Some(s.clone());
    }
    let arguments = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                UnorderedAccessView: D3D12_INDIRECT_ARGUMENT_DESC_0_4 { RootParameterIndex: param },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: if draw { D3D12_INDIRECT_ARGUMENT_TYPE_DRAW } else { D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH },
            ..Default::default()
        },
    ];
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: crate::indirect::BATCH_RECORD_BYTES as u32,
        NumArgumentDescs: arguments.len() as u32,
        pArgumentDescs: arguments.as_ptr(),
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of two arguments under `root`, which has `param`.
    let r = unsafe { crate::host::host()?.device.CreateCommandSignature(&desc, root, &mut signature) };
    match (r, signature) {
        (Ok(()), Some(s)) => {
            made.push((key, param, draw, root.clone(), s.clone()));
            Some(s)
        }
        (r, _) => {
            tracing::warn!(error = ?r.err(), param, draw, "mesh records: no command signature for a batched record, its draws are dropped");
            None
        }
    }
}

/// Command signature for a batched dispatch or draw with no root argument. If the device refuses
/// it, batches fall back to the signatures with one.
pub(crate) fn plain_signature(draw: bool) -> Option<ID3D12CommandSignature> {
    static MADE: OnceLock<[Option<ID3D12CommandSignature>; 2]> = OnceLock::new();
    MADE.get_or_init(|| {
        let make = |draw: bool| {
            let arg = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: if draw { D3D12_INDIRECT_ARGUMENT_TYPE_DRAW } else { D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH },
                ..Default::default()
            };
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: crate::indirect::BATCH_RECORD_BYTES as u32,
                NumArgumentDescs: 1,
                pArgumentDescs: &arg,
                NodeMask: 0,
            };
            let mut s: Option<ID3D12CommandSignature> = None;
            // SAFETY: a description of one argument and no root signature.
            let r = unsafe { crate::host::host()?.device.CreateCommandSignature(&desc, None, &mut s) };
            if let Err(e) = r {
                tracing::warn!(%e, draw, "mesh records: no signature without a root argument, batches set the place as one");
            }
            s
        };
        [make(false), make(true)]
    })[usize::from(draw)]
    .clone()
}

/// Barrier between a batch's clamps and its passes, which read the place words.
pub(crate) fn clamp_to_records(list: &crate::host::HostList) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_VERTEX_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: an open list.
    unsafe { list.list7().Barrier(&[group]) };
}

/// A global barrier from compute shading to compute shading (unordered
/// access both): the batch's start (`crate::indirect`
/// `mesh_records_batch_start`) before its clamps.
pub(crate) fn compute_to_compute(list: &crate::host::HostList) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
    };
    // SAFETY: an open list.
    unsafe { list.list7().Barrier(&[group]) };
}

/// Batches run and the executions in them, and those whose clamp could not be
/// recorded (dropped), for a line every 1,000 batches.
static BATCHES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// A batch of `n` executions ran, `dropped` of them without a clamp.
pub(crate) fn batched(n: usize, dropped: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let b = BATCHES[0].fetch_add(1, Relaxed) + 1;
    let all = BATCHES[1].fetch_add(n as u64, Relaxed) + n as u64;
    let lost = BATCHES[2].fetch_add(dropped as u64, Relaxed) + dropped as u64;
    if b == 1 || b % 20_000 == 0 {
        tracing::info!(batches = b, executions = all, without_a_clamp = lost, "mesh records: batches run so far");
    }
}

/// A UAV barrier on the records' buffer.
pub(crate) fn barrier(list: &ID3D12GraphicsCommandList, r: &Records) {
    let b = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(&r.buffer) },
            }),
        },
    };
    // SAFETY: an open list; the buffer lives as long as the process.
    unsafe { list.ResourceBarrier(&[b]) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: u64 = 128 << 20;

    #[test]
    fn only_a_4_gb_card_gets_smaller_halves_and_fewer_records_a_batch() {
        use crate::cardmem::CardSize::{Gb4, Gb6, Gb8, Larger};
        for size in [Gb6, Gb8, Larger] {
            assert_eq!(half_for(None, size), 128 << 20);
        }
        assert_eq!(half_for(None, Gb4), 64 << 20);
        // Asked for: on any card.
        assert_eq!(half_for(Some(128), Gb4), 128 << 20);
        assert_eq!(half_for(Some(64), Larger), 64 << 20);
        assert_eq!(half_for(Some(1), Gb4), 16 << 20);
        assert_eq!([128 << 20, 64 << 20, 32 << 20, 16 << 20].map(|h| batch_for(None, h)), [128, 32, 16, 8]);
        assert_eq!(batch_for(None, 1 << 30), 128);
        assert_eq!(batch_for(Some(128), 64 << 20), 128);
        assert_eq!(batch_for(Some(0), 64 << 20), 0);
    }

    #[test]
    fn a_record_too_large_for_a_small_half_runs_alone() {
        // A full half takes every record, as before.
        assert!(holds(128 << 20, 64 << 10, 4_096));
        // In 64 MB: records of 16 KB a group up to 4,096 groups, of 24 KB while none was large.
        assert!(holds(64 << 20, 16 << 10, 4_562));
        assert!(holds(64 << 20, 24 << 10, 1_500));
        assert!(!holds(64 << 20, 24 << 10, 2_900));
        assert!(!holds(64 << 20, 32 << 10, 0));
    }

    /// What a batch of `n` records asks for where a full one of 128 asks for `full`.
    fn run(sizer: &mut Sizer, frames: std::ops::Range<u64>, full: u64) -> usize {
        for frame in frames {
            let n = sizer.now.min(128) as u64;
            sizer.asked(full * n / 128, ROOM, frame, 128);
        }
        sizer.now
    }

    #[test]
    fn batches_shrink_before_their_room_ends_and_grow_back() {
        let mut sizer = Sizer { now: usize::MAX, changed: 0, busy: 0, again: 0 };
        // A third of the room: as they are, and nothing runs twice.
        assert_eq!(run(&mut sizer, 10..200, 42 << 20), 128);
        assert_eq!(sizer.again, 0);
        // The city's usual 62 MB: smaller already, long before the room ends.
        assert_eq!(run(&mut sizer, 200..210, 62 << 20), 64);
        // It stays so, without going back and forth, and nothing runs twice for long.
        assert_eq!(run(&mut sizer, 210..1000, 62 << 20), 64);
        assert_eq!(sizer.again, 200 + BATCH_AGAIN);
        // Four times the room: small enough at once.
        assert_eq!(run(&mut sizer, 1000..1001, 512 << 20), 8);
        assert_eq!(run(&mut sizer, 1001..2000, 512 << 20), 8);
        assert_eq!(sizer.again, 1000 + BATCH_AGAIN);
        // Calm again.
        assert_eq!(run(&mut sizer, 2000..2400, 40 << 20), 128);
    }

    #[test]
    fn what_older_batches_asked_for_does_not_shrink_them_twice() {
        let mut sizer = Sizer { now: 128, changed: 0, busy: 0, again: 0 };
        for frame in 100..100 + BATCH_SETTLES {
            sizer.asked(100 << 20, ROOM, frame, 128);
        }
        assert_eq!(sizer.now, 32);
        sizer.asked(u64::from(u32::MAX) << 8, ROOM, 200, 128);
        assert_eq!(sizer.now, 1);
        // A smaller choice of the player's is kept.
        for frame in 10_000..11_000 {
            sizer.asked(1, ROOM, frame, 4);
        }
        assert_eq!(sizer.now, 4);
    }

    /// Eight records that ask for more than the room (187 MB of 128, a player's log): fewer a
    /// batch, until what they ask for fits; no fewer than that takes, and more again after.
    #[test]
    fn eight_records_too_large_for_the_room_are_split_further() {
        let mut sizer = Sizer { now: 8, changed: 0, busy: 0, again: 0 };
        let mut lost_until = 0;
        for frame in 100..2000 {
            let asked = (187 << 20) / 8 * sizer.now as u64;
            if asked > ROOM {
                lost_until = frame;
            }
            sizer.asked(asked, ROOM, frame, 128);
        }
        assert_eq!((sizer.now, lost_until), (4, 100));
        assert_eq!(run(&mut sizer, 2000..4000, 40 << 20), 128);
    }

    /// In the halves of a 4 GB card: the usual load leaves its batches of 32 as they are and runs
    /// nothing twice; too much for a half makes them as small as it takes, and never more than 32
    /// after.
    #[test]
    fn small_halves_keep_their_batches_and_shrink_as_far() {
        let most = batch_for(None, HALF_4GB);
        let mut sizer = Sizer { now: usize::MAX, changed: 0, busy: 0, again: 0 };
        // (62 MB in 128 records)
        for frame in 10..1000 {
            sizer.asked((62 << 20) / 128 * sizer.now.min(most) as u64, HALF_4GB, frame, most);
        }
        assert_eq!((sizer.now, sizer.again), (32, 0));
        // (records of 23 MB: two fit)
        for frame in 1000..2000 {
            sizer.asked((23 << 20) * sizer.now as u64, HALF_4GB, frame, most);
        }
        assert_eq!(sizer.now, 2);
        assert!(sizer.again < 2000);
        for frame in 2000..4000 {
            sizer.asked(1 << 20, HALF_4GB, frame, most);
        }
        assert_eq!(sizer.now, most);
    }

    /// A few large records that fit in the room do not cost all others their batches.
    #[test]
    fn large_records_that_fit_keep_batches_of_eight() {
        let mut sizer = Sizer { now: 8, changed: 0, busy: 0, again: 0 };
        for frame in 100..2000 {
            sizer.asked(100 << 20, ROOM, frame, 128);
        }
        assert_eq!((sizer.now, sizer.again), (8, 0));
        // Two of 70 MB side by side: apart, and no further once each has the room alone.
        for frame in 2000..4000 {
            sizer.asked(if sizer.now > 1 { 140 << 20 } else { 70 << 20 }, ROOM, frame, 128);
        }
        assert_eq!(sizer.now, 1);
    }
}
