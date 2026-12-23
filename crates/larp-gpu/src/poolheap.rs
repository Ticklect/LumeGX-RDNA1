//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `larp_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so a layout whose
//! reservation the title freed is dropped here and its heap goes with the
//! last resource in it.
//!
//! **The title's frame reset** (a change of the upscaler, its mode, the
//! TAA or motion blur in the layer's menu) places the pool again: the title
//! releases every object of it and makes them anew in the next
//! reservation. The host copies of the earlier placement then stay only
//! where something of the layer's still holds them, and with them that
//! placement's heap: 600 MB on a Series S drive. One holder outlives the
//! rest. A title slot of the shader-visible view heap holds the host
//! resource it shows until the title writes the slot again
//! (`crate::descriptor::host` `HostHeap`'s `kept`: a stale slot a shader
//! still reads must not be a freed resource), and the title does not write
//! again every slot it gave views of the first placement's textures. On an
//! 8 GB card (RX 5700 XT) that heap put the card's use 500 MB past its
//! budget, for the rest of the run. This build retains those slots until
//! normal title updates or heap destruction. A released title object does
//! not prove that the GPU has finished reading its shader-visible slot.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `larp_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.

mod packing;

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::core::Interface;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_HEAP_TIER_2, ID3D12Device1, ID3D12Heap, ID3D12Pageable, ID3D12Resource,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
    /// The member's laid-out size: what an unlike-description fallout
    /// duplicates in committed memory beside this reserved slot.
    size: u64,
}

/// A placement, including its owning generation and the driver's heap size.
/// The heap reference remains live through CreatePlacedResource and hold.
pub(crate) struct Placement {
    pub(crate) heap: ID3D12Heap,
    pub(crate) offset: u64,
    pub(crate) generation: u64,
    pub(crate) heap_bytes: u64,
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    /// Driver-reported heap size, queried once and used for attribution only.
    heaps: Vec<(ID3D12Heap, u64)>,
    places: HashMap<usize, Place>,
    /// Census only ([`census_line`]): members laid out, their bytes with a
    /// host copy each, the heaps' bytes, and when (`crate::host::now_ms`).
    members: usize,
    own_bytes: u64,
    heap_bytes: u64,
    laid_ms: u64,
}

/// One layout as the census remembers it after the layout itself is
/// dropped at a later placement: its heap may still be pinned by placed
/// copies ([`PLACED_ALIVE`]), and its bytes are then the stale-placement
/// reclaim candidate. Census only; nothing is released from this.
#[derive(Clone)]
struct Record {
    placement: u64,
    members: usize,
    own_bytes: u64,
    heap_bytes: u64,
    laid_ms: u64,
}

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    /// Every member by object, also one a later member at its address took
    /// the place of in `members`: the placement it was made in
    /// (`crate::regions::pool_placements`), until it ends.
    objects: HashMap<usize, u64>,
    layouts: Vec<Layout>,
    /// The last few layouts made, for [`census_line`] (capped where pushed).
    records: Vec<Record>,
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
/// Bytes duplicated by late/unlike fallout: a committed copy of its own
/// beside the heap slot reserved for it. Late textures count 0 here (their
/// size is not asked on that path), so the late figure is a floor.
const LATE_BYTES: usize = 8;
const UNLIKE_BYTES: usize = 9;
const COUNTS: usize = 10;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    s.objects.insert(object, crate::regions::pool_placements());
    s.members.insert(address, Member { object, end, desc, casts });
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    s.objects.remove(&object);
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

/// The title's objects of the pool's placements before `placement` that
/// are still alive.
fn earlier_objects(placement: u64) -> usize {
    state().as_ref().map_or(0, |s| s.objects.values().filter(|&&p| p < placement).count())
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and the offset. `None`: it is made with
/// memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Placement> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<Placement> {
    let found = place(address, &buffer_desc(size));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// What a resource placed in a heap of the pool's is the host copy of
/// ([`hold`]): a title texture (`crate::resource`) or title memory of a
/// buffer (`crate::shadow`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Texture,
    Buffer,
    /// A buffer placed in an owned-slab heap (`crate::ownedslab`), held
    /// through this module only so its heap outlives it. Not alias-pool
    /// memory: never counted as an earlier placement's, however old.
    SlabBuffer,
}

/// The resources placed in a heap through [`hold`], alive now, by their
/// [`Holder`]: the owning layout's placement (0 for a slab), their
/// [`Kind`], the resource and the
/// heap (interface pointers used only for accounting while the holder is
/// alive), copy bytes, creation time, and the heap's creation size. The
/// holder is the owner. The census does not need a second COM reference.
type LivePlacement = (u64, Kind, usize, usize, u64, u64, u64);
static PLACED_ALIVE: Mutex<BTreeMap<usize, LivePlacement>> = Mutex::new(BTreeMap::new());

fn placed_alive() -> std::sync::MutexGuard<'static, BTreeMap<usize, LivePlacement>> {
    PLACED_ALIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The private data under which a placed resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]):
/// its memory is other members' too, so what it held before the title took
/// it into use again is not what it was left with (#4307, from the
/// Imontlaji/larp RDNA 1 line).
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    let mut size = 0u32;
    // SAFETY: a plain query on a live object; no data is asked for, only its size.
    let asked = unsafe { resource.GetPrivateData(&KEY, &mut size, None) };
    held(&asked, size)
}

/// Whether a size query of private data ([`pooled`]) found some: the runtime
/// answers it with S_OK and the size; an answer of DXGI_ERROR_MORE_DATA (the
/// contract of a buffer too small) with a size is taken as found too, so the
/// answer does not hang on which of the two a runtime gives.
fn held(asked: &windows::core::Result<()>, size: u32) -> bool {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    size != 0 && asked.as_ref().map_or_else(|e| e.code() == DXGI_ERROR_MORE_DATA, |()| true)
}

#[cfg(test)]
mod held_tests {
    use super::held;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    /// A size query that found data says so by either answer, with a size; none
    /// found (DXGI_ERROR_NOT_FOUND, or no size) is not held.
    #[test]
    fn found_by_either_answer_with_a_size() {
        assert!(held(&Ok(()), 8));
        assert!(held(&Err(DXGI_ERROR_MORE_DATA.into()), 8));
        assert!(!held(&Ok(()), 0));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 8));
    }
}

/// `resource`, a host copy of `kind` and `bytes` bytes (0: not told)
/// placed in `heap`, holds it until the host destroys it, and is in
/// [`PLACED_ALIVE`] till then.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap, kind: Kind, bytes: u64, placement: u64, heap_bytes: u64) -> bool {
    let holder = Box::into_raw(Box::new(Holder { methods: &HOLDER_METHODS, refs: AtomicU32::new(1), _heap: heap.clone() }));
    let record = (
        placement, // from the owning layout, not a later counter after reset
        kind,
        resource.as_raw() as usize,
        heap.as_raw() as usize,
        bytes,
        crate::host::now_ms(),
        heap_bytes,
    );
    placed_alive().insert(holder as usize, record);
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with, and lets
    // it go at the end of this call (the holder with it, on a refusal).
    let holder = unsafe { windows::core::IUnknown::from_raw(holder.cast()) };
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the holder, and so to the heap, and releases it when it
    // destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, &holder) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// A placed resource's hold of its heap ([`hold`]): private data of the
/// resource, a minimal COM object (its first field the table of
/// `IUnknown`'s three methods) whose last release, as the host destroys
/// the resource, lets the heap go and takes the resource out of
/// [`PLACED_ALIVE`].
#[repr(C)]
struct Holder {
    methods: &'static HolderMethods,
    refs: AtomicU32,
    _heap: ID3D12Heap,
}

#[repr(C)]
struct HolderMethods {
    query: unsafe extern "system" fn(*mut c_void, *const windows::core::GUID, *mut *mut c_void) -> windows::core::HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static HOLDER_METHODS: HolderMethods =
    HolderMethods { query: Holder::query, add_ref: Holder::add_ref, release: Holder::release };

impl Holder {
    unsafe extern "system" fn query(
        this: *mut c_void,
        iid: *const windows::core::GUID,
        out: *mut *mut c_void,
    ) -> windows::core::HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Holder`.
        unsafe {
            if !iid.is_null() && *iid == windows::core::IUnknown::IID {
                Holder::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Holder`.
        unsafe { &*this.cast::<Holder>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Holder`.
        let left = unsafe { &*this.cast::<Holder>() }.refs.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) - 1;
        if left == 0 {
            placed_alive().remove(&(this as usize));
            // SAFETY: the last reference: made by `Box::into_raw` in `hold`.
            drop(unsafe { Box::from_raw(this.cast::<Holder>()) });
        }
        left
    }
}

// Deliberately no stale-descriptor sweep: a title release, a mode change,
// or an empty submitted queue does not retire recorded/replayable readers.
// The census below owns no driver objects and cannot modify a descriptor
// or lower a live heap's residency priority.

/// For the card's line (`crate::hostmem`): what of the pool's earlier
/// placements is still alive, if anything: the title's objects, and the
/// host copies still placed in those placements' heaps, which hold them,
/// over how many distinct heaps, of how many known bytes (buffers'; a
/// texture's are not told to [`hold`]), the oldest held how long ago.
/// Slab buffers ([`Kind::SlabBuffer`]) are not the pool's and never count.
pub(crate) fn earlier_alive() -> Option<String> {
    let placement = crate::regions::pool_placements();
    let objects = earlier_objects(placement);
    let (textures, buffers, heaps, known, oldest_ms, heap_mb) = {
        let alive = placed_alive();
        let earlier: Vec<_> =
            alive.values().filter(|&&(p, kind, ..)| p < placement && kind != Kind::SlabBuffer).collect();
        let of = |k: Kind| earlier.iter().filter(|entry| entry.1 == k).count();
        let heaps: std::collections::HashSet<usize> = earlier.iter().map(|entry| entry.3).collect();
        let mut seen = std::collections::HashSet::new();
        let heap_bytes: u64 = earlier
            .iter()
            .filter_map(|&&(_, _, _, heap_ptr, _, _, bytes)| seen.insert(heap_ptr).then_some(bytes))
            .sum();
        (
            of(Kind::Texture),
            of(Kind::Buffer),
            heaps.len(),
            earlier.iter().map(|entry| entry.4).sum::<u64>(),
            earlier.iter().map(|entry| entry.5).min(),
            heap_bytes >> 20,
        )
    };
    (objects + textures + buffers > 0).then(|| {
        format!(
            "the alias pool's earlier placements: {objects} title objects alive, host copies still placed in their \
             heaps {textures} of textures and {buffers} of buffers over {heaps} heap(s), {} MB of known buffer bytes, \
             {heap_mb} MB of stale heaps, oldest held {} s ago",
            known >> 20,
            oldest_ms.map_or(0, |held| crate::host::now_ms().saturating_sub(held) / 1000),
        )
    })
}

/// The reclaim census of the alias pool, for `crate::hostmem`'s periodic
/// and pressure lines: telemetry only, it releases nothing and changes no
/// residency. It exists because the logs could not say how much of the
/// pool is reclaimable: the live placement's heap is the title's render
/// targets (not reclaimable), an earlier placement's heap pinned by
/// surviving copies is (whole-heap, once its last copy goes), packing
/// waste is bounded by the own-each/heap gap only from above (sharing is
/// the point of the pool), and late/unlike fallout duplicates committed
/// bytes beside a reserved slot. Each is said separately so none is
/// double-counted with the title copies' census (`crate::shadow`): an
/// owned buffer placed here is alias-pool bytes, not copies-pool bytes.
pub(crate) fn census_line() -> String {
    let placement = crate::regions::pool_placements();
    let now = crate::host::now_ms();
    // Two observations, not a subtraction: a cached layout may reference
    // the very same heap as an old placed resource. Neither snapshot proves
    // absence of a recorded/replayable reader or physical residency.
    let (records, cached_old, cached_bytes): (Vec<Record>, u64, u64) =
        state().as_ref().map_or_else(|| (Vec::new(), 0, 0), |s| {
            let (count, bytes) = s.layouts.iter().filter(|l| l.placement < placement)
                .fold((0u64, 0u64), |(count, bytes), l| {
                    (count + 1, bytes.saturating_add(l.heap_bytes))
                });
            (s.records.clone(), count, bytes)
        });
    let alive: Vec<LivePlacement> = placed_alive().values().copied().collect();
    let count = |want: &dyn Fn(&LivePlacement) -> bool| {
        let (mut n, mut bytes) = (0u64, 0u64);
        for a in alive.iter().filter(|a| want(a)) {
            n += 1;
            bytes += a.4;
        }
        (n, bytes)
    };
    let (cur_tex, _) = count(&|a| a.0 == placement && a.1 == Kind::Texture);
    let (cur_buf, cur_buf_bytes) = count(&|a| a.0 == placement && a.1 == Kind::Buffer);
    let (old_tex, _) = count(&|a| a.0 < placement && a.1 == Kind::Texture);
    let (old_buf, old_buf_bytes) = count(&|a| a.0 < placement && a.1 == Kind::Buffer);
    let (slab, slab_bytes) = count(&|a| a.1 == Kind::SlabBuffer);
    let mut old_heaps = std::collections::HashSet::new();
    let stale_heap_bytes: u64 = alive.iter()
        .filter(|entry| entry.0 < placement && entry.1 != Kind::SlabBuffer)
        .filter_map(|entry| old_heaps.insert(entry.3).then_some(entry.6))
        .sum();
    let layouts = records
        .iter()
        .rev()
        .take(4)
        .map(|r| {
            format!(
                "placement {}: {} members, {} MB own-each in {} MB of heap(s), laid out {} s ago",
                r.placement,
                r.members,
                r.own_bytes >> 20,
                r.heap_bytes >> 20,
                now.saturating_sub(r.laid_ms) / 1000,
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "reclaim census, alias pool: placement {placement}, sharing {}; placed alive now {cur_tex} textures and \
         {cur_buf} buffers ({} MB known) of it, {old_tex} textures and {old_buf} buffers ({} MB known) of earlier \
         placements pinning {} live heap(s) totalling {} MB (held, not proven reclaimable); \
         layout cache still holds {cached_old} earlier layout(s) totalling {} MB (can overlap placed holders); \
         slab buffers {slab} ({} MB, not the pool's); fallout since the start: late {} (at least {} MB duplicated), \
         unlike {} ({} MB duplicated), refused {}, busy {}, no-heap {}; layouts: {}",
        u8::from(crate::cardmem::share_pool()),
        cur_buf_bytes >> 20,
        old_buf_bytes >> 20,
        old_heaps.len(),
        stale_heap_bytes >> 20,
        cached_bytes >> 20,
        slab_bytes >> 20,
        COUNT[LATE].load(Relaxed),
        COUNT[LATE_BYTES].load(Relaxed) >> 20,
        COUNT[UNLIKE].load(Relaxed),
        COUNT[UNLIKE_BYTES].load(Relaxed) >> 20,
        COUNT[REFUSED].load(Relaxed),
        COUNT[BUSY].load(Relaxed),
        COUNT[NO_HEAP].load(Relaxed),
        if layouts.is_empty() { "none yet".to_owned() } else { layouts },
    )
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Placement> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut g = state();
    let s = g.as_mut()?;
    if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
        // The layouts of placements before this one go, and of reservations
        // the title freed: their heaps stay with what is still placed in
        // them.
        let live = crate::regions::pool_ranges();
        s.layouts.retain(|l| l.placement == placement && live.contains(&l.range));
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if s.refused.contains(&(range.0, range.1, placement)) {
            return None;
        }
        match lay_out(&s.members, range, placement) {
            Ok(layout) => {
                s.records.push(Record {
                    placement: layout.placement,
                    members: layout.members,
                    own_bytes: layout.own_bytes,
                    heap_bytes: layout.heap_bytes,
                    laid_ms: layout.laid_ms,
                });
                if s.records.len() > 8 {
                    s.records.remove(0);
                }
                s.layouts.push(layout);
            }
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(Why::NoHeap) => {
                COUNT[NO_HEAP].fetch_add(1, Relaxed);
                s.refused.push((range.0, range.1, placement));
                return None;
            }
        }
    }
    let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            COUNT[LATE_BYTES].fetch_add(desc.Width, Relaxed);
        }
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        COUNT[UNLIKE_BYTES].fetch_add(place.size, Relaxed);
        return None;
    }
    let (heap, heap_bytes) = &layout.heaps[place.heap];
    Some(Placement { heap: heap.clone(), offset: place.offset, generation: layout.placement, heap_bytes: *heap_bytes })
}

enum Why {
    Busy,
    NoHeap,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
    }
    let one_heap = host.caps.resource_heap_tier >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let mut any = false;
        for page in under(address, m.end) {
            by_page.entry(page).or_default().push(ones.len());
            any = true;
        }
        if !any {
            continue;
        }
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                by_page.values_mut().for_each(|v| v.retain(|&i| i != ones.len()));
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that.
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
            )
        };
        ones.push(One { address, desc: m.desc, size, alignment, heap: if one_heap { 0 } else { kind(&m.desc) } });
    }
    let mut shares: Vec<Vec<bool>> = vec![vec![false; ones.len()]; ones.len()];
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                shares[i][j] = i != j;
            }
        }
    }
    // Largest first, each at the lowest offset (0, or the end of one
    // placed) where everything placed that it would overlap shares a page
    // with it.
    let mut order: Vec<usize> = (0..ones.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
    let heaps_n = if one_heap { 1 } else { 3 };
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut offsets = vec![0u64; ones.len()];
    for &i in &order {
        let one = &ones[i];
        offsets[i] = packing::place(&mut placed[one.heap], &shares[i], i, one.size, one.alignment)
            .ok_or(Why::NoHeap)?;
    }
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let mut heaps = Vec::new();
    let mut held = 0u64;
    // A placement names a heap only through an actual member. Never ask
    // the driver to allocate an empty class (or let its failure reject
    // an otherwise valid Tier-1 layout). Map logical classes to the
    // compact physical heap vector without changing any member offsets.
    let mut class_heaps = [0usize; 3];
    for (n, there) in placed.iter().enumerate() {
        if there.is_empty() {
            continue;
        }
        class_heaps[n] = heaps.len();
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        let reported_bytes = crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        // larpcity #3789 / #4650 (also in VODKA 0.5.3): the pool's members are the title's
        // render targets and depth buffers. Left at WDDM's default priority on a card of
        // under 10 GiB, this heap is the first thing the system moves to PC memory when a
        // new heap needs room, and the card then waits ~100 ms a frame on it (#4650: 25.9
        // -> 7.7 fps). Kept at HIGH (`LARP_RESIDENCY_ALIAS_POOL=0` leaves the default).
        if alias_pool_high()
            && let Ok(device) = host.device.cast::<ID3D12Device1>()
            && let Ok(pageable) = heap.cast::<ID3D12Pageable>()
        {
            let objects = [Some(pageable)];
            let priorities = [D3D12_RESIDENCY_PRIORITY_HIGH];
            // SAFETY: one live pageable and one priority for it.
            let asked = unsafe { device.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
            if let Err(error) = asked {
                tracing::warn!(?error, heap = n, "alias pool: the heap's residency priority stays the default");
            }
        }
        held += desc.SizeInBytes;
        heaps.push((heap, reported_bytes));
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::debug!(
        "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
         own each, {} MB in {} heap(s), members overlapping only where the title has them share a page",
        range.0,
        range.1 - range.0,
        ones.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.len(),
    );
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| (o.address, Place { heap: class_heaps[o.heap], offset: offsets[i], desc: o.desc, size: o.size }))
        .collect();
    Ok(Layout {
        range,
        placement,
        heaps,
        places,
        members: ones.len(),
        own_bytes: own,
        heap_bytes: held,
        laid_ms: crate::host::now_ms(),
    })
}

/// Whether the alias pool's heaps are kept at `D3D12_RESIDENCY_PRIORITY_HIGH`, so the
/// system pages other memory out first when the card is short of room
/// (`LARP_RESIDENCY_ALIAS_POOL`: on unless `0`).
fn alias_pool_high() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_RESIDENCY_ALIAS_POOL").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "alias pool: heaps at HIGH residency priority (LARP_RESIDENCY_ALIAS_POOL)");
        on
    });
    *ON
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused (each expected 0); layouts put off because the \
         pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
    );
}
