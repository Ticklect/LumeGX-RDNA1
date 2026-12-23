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
//! budget, for the rest of the run. So once the title
//! has released every object of the earlier placements, the slots that
//! still show those copies are made null ([`let_go_stale`]): a shader that
//! reads one reads nothing, where the console reads stale memory.
//!
//! That is done as the title reserves the next pool ([`pool_reserved`]). In
//! a reset the title waits for its frames, releases the pool's objects, runs
//! the callbacks that make its other targets again, and only then reserves
//! the pool. A host copy is made at its first use, so at that moment the
//! earlier copies are all of no use and none of the new ones is made. Let go
//! there, the two never lie on the card together: done up to a second of
//! frames later, as it was, both did, 8.2 to 9.3 GB in use on a card of 8.
//! The targets outside the pool that the reset released go the same way
//! ([`ENDED`]). What the title has not released by then waits for
//! [`let_go_stale`].
//!
//! The slots are not the only holders, and one copy is enough to keep a heap.
//! The others let go by counts of frames or at their next use, which on a
//! full card is a trap: two pools stood on one of 8 GB, the system moved
//! memory at every frame, a frame took 280 ms for it, and the 45 or so frames
//! to the last holder's turn took 14 s. So all of them let go here
//! ([`let_go_of`]):
//! - the staged views tables name (`crate::descriptor::stage`), swept a
//!   quarter every fourth frame, and each thread's set of views of per-frame
//!   memory, kept to its next frame;
//! - host lists that ran, which kept the copies their card copies wrote until
//!   their next submission, a turn of the title's ring of lists away
//!   (`crate::host::HostList`: now given back as the list is), and those the
//!   thread that gives lists back had not come to
//!   (`crate::host::landed_let_go`), with the lists sent ahead of
//!   submissions;
//! - the pass over the buffer views shaders pick by index (`crate::draw`), to
//!   its next run, and copies numbered for shaders that read by address
//!   (`crate::memory`).
//!
//! None of it frees what the card may still read. The submissions sent have
//! landed ([`pool_reserved`] settles them first); a view that ends goes only
//! when no list recorded before is still to run (the order of lists), a copy
//! only when the submissions running at that moment have finished
//! (`crate::host::retire`), and a list the title recorded and has not
//! submitted holds what it names itself. What stays for one of these goes
//! with it, by the card's fence.
//!
//! An earlier heap is also of use: the new placement's
//! copies go into the heap of any earlier one, where one is of
//! its size ([`best`]): nothing the title has lies in them any more, and the
//! card is done with all of it. One that does not serve is let go before a
//! new one is made ([`Making::fill`]). Of the last placement's alone, a run of
//! changes that make the pool larger and smaller in turn left a heap a
//! change behind: 9.5 GB of them after 150.
//!
//! **A heap the host refuses** for want of memory is not given up for the
//! placement at once: every member would then ask for memory of its own, 2.5
//! GB in one run where the heap was 0.9, just when there is least. The
//! caches are let go (`crate::shortmem`), an earlier heap of any larger size
//! is taken, and else the ask is made again for a second, with the earlier
//! heaps that do not serve let go. All that with [`STATE`] let go: a thread
//! that ends an object, and the look once a second, take it. A thread that
//! asks for a place meanwhile waits for the outcome ([`ASKED`]), also for a
//! bounded time, as its copy made on its own would be more memory asked for.
//! What gives memory back (the thread that lands submissions, the one that
//! cuts the caches) waits for neither.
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
use std::time::{Duration, Instant};

use windows::core::Interface;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap, ID3D12Resource,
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
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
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
    /// Reservations (with their placement) no heap could be made for: not
    /// tried again.
    refused: Vec<(usize, usize, u64)>,
    /// Reservations (as `refused`) a thread asks the host again for a heap
    /// of, with the lock let go.
    asking: Vec<(usize, usize, u64)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// A reservation left [`State::asking`].
static ASKED: std::sync::Condvar = std::sync::Condvar::new();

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
const COUNTS: usize = 8;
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

/// Where a host copy is placed. A copy counts to the placement whose layout
/// it is of, for what lets an earlier one's go: the title may have placed the
/// pool anew before the copy is made.
pub(crate) struct Spot {
    pub(crate) heap: ID3D12Heap,
    pub(crate) offset: u64,
    pub(crate) placement: u64,
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed. `None`: it is made with memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Spot> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<Spot> {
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
    /// A copy outside the pool that holds a heap shared with other such
    /// copies (`crate::ownedslab`): it is of no placement, and a frame reset
    /// does not end it.
    Slab,
}

/// The resources placed in the pool's heaps, alive now, by their
/// [`Holder`]: the placement of the heap (`crate::regions::pool_placements`),
/// their [`Kind`], and the resource (its interface pointer, which names it
/// while it lives: the holder ends with it).
static PLACED_ALIVE: Mutex<BTreeMap<usize, (u64, Kind, usize)>> = Mutex::new(BTreeMap::new());

/// The heaps of placements before `placement` that something placed in them
/// still keeps, each once.
fn earlier_heaps(placement: u64) -> Vec<ID3D12Heap> {
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    for (&holder, &(p, kind, _)) in placed_alive().iter() {
        if p < placement && kind != Kind::Slab {
            // SAFETY: a holder takes itself out of the map, under its lock,
            // before it is freed.
            let heap = unsafe { &(*(holder as *const Holder))._heap };
            if !heaps.contains(heap) {
                heaps.push(heap.clone());
            }
        }
    }
    heaps
}

fn placed_alive() -> std::sync::MutexGuard<'static, BTreeMap<usize, (u64, Kind, usize)>> {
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
mod reset_tests {
    use super::{D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, ENDED_FOR, Ended, LetGo, best, fits, kept_free, large_enough, let_go_when};
    use std::time::{Duration, Instant};

    #[test]
    fn an_earlier_heap_serves_if_it_is_large_enough_and_not_much_larger() {
        let of = |mb: u64| D3D12_HEAP_DESC { SizeInBytes: mb << 20, Alignment: 64 << 10, ..Default::default() };
        assert!(fits(&of(800), &of(800)));
        assert!(fits(&of(1000), &of(800)));
        assert!(!fits(&of(1001), &of(800)));
        assert!(!fits(&of(799), &of(800)));
        assert!(!fits(&of(800), &D3D12_HEAP_DESC { Alignment: 4 << 20, ..of(800) }));
        assert!(!fits(&of(800), &D3D12_HEAP_DESC { Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, ..of(800) }));
    }

    #[test]
    fn the_smallest_earlier_heap_that_serves_is_taken() {
        let of = |mb: u64| D3D12_HEAP_DESC { SizeInBytes: mb << 20, Alignment: 64 << 10, ..Default::default() };
        // As the heaps of a run of changes between two sizes: neither makes a third.
        let there = [of(805), of(1000), of(860)];
        assert_eq!(best(&there, &of(805)), Some(0));
        assert_eq!(best(&there, &of(859)), Some(2));
        assert_eq!(best(&there, &of(900)), Some(1));
        assert_eq!(best(&there, &of(1100)), None);
        assert_eq!(best(&[], &of(805)), None);
    }

    #[test]
    fn a_refused_heap_takes_any_earlier_one_large_enough() {
        let of = |mb: u64| D3D12_HEAP_DESC { SizeInBytes: mb << 20, Alignment: 64 << 10, ..Default::default() };
        let there = [of(1600), of(613), of(1200)];
        assert_eq!(best(&there, &of(800)), None);
        assert_eq!(large_enough(&there, &of(800)), Some(2));
        assert_eq!(large_enough(&there, &of(613)), Some(1));
        assert_eq!(large_enough(&there, &of(1601)), None);
        assert_eq!(large_enough(&there, &D3D12_HEAP_DESC { Alignment: 4 << 20, ..of(800) }), None);
    }

    #[test]
    fn targets_are_kept_from_the_first_of_the_pool_that_ends() {
        let now = Instant::now();
        let mut open: Option<Ended<u32>> = None;
        // Outside a reset nothing is kept, nor asked for.
        Ended::note(&mut open, false, now, || unreachable!());
        assert!(open.is_none());
        Ended::note(&mut open, true, now, || vec![1]);
        Ended::note(&mut open, false, now, || vec![2, 3]);
        Ended::note(&mut open, true, now, Vec::new);
        assert_eq!(open.as_ref().map(|e| e.held.clone()), Some(vec![1, 2, 3]));
        assert!(Ended::over(&mut open, now + ENDED_FOR).is_empty());
        assert_eq!(Ended::over(&mut open, now + ENDED_FOR + Duration::from_millis(1)), [1, 2, 3]);
        assert!(open.is_none());
    }

    #[test]
    fn the_switch_names_when() {
        assert_eq!(let_go_when(None), LetGo::AtReset);
        assert_eq!(let_go_when(Some("1")), LetGo::AtReset);
        assert_eq!(let_go_when(Some("late")), LetGo::Late);
        assert_eq!(let_go_when(Some("slots")), LetGo::Slots);
        assert_eq!(let_go_when(Some("0")), LetGo::Never);
    }

    #[test]
    fn an_earlier_heap_of_no_use_goes_before_the_new_one_is_made() {
        let of = |mb: u64| D3D12_HEAP_DESC { SizeInBytes: mb << 20, Alignment: 64 << 10, ..Default::default() };
        // A larger pool than before: the old heap is too small for it, and goes unless a copy holds it.
        assert_eq!(kept_free(&[of(1078), of(1078)], &[false, true], &[of(1138)]), [false, true]);
        // One that serves a heap still to come stays.
        assert_eq!(kept_free(&[of(300)], &[false], &[of(1138), of(290)]), [true]);
        // Much too large is of no use either.
        assert_eq!(kept_free(&[of(1600)], &[false], &[of(805)]), [false]);
    }
}

#[cfg(test)]
mod card_tests {
    use super::*;
    use std::sync::Arc;

    /// Every kind of holder left after a reset has a copy placed in one heap: the heap goes as they
    /// are told, with no frame begun.
    #[test]
    #[ignore = "requires D3D12, no title"]
    fn an_earlier_heap_goes_with_no_frame_begun() {
        let host = crate::host::host().expect("a host device");
        const MB: u64 = 1 << 20;
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: 64 * MB,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: PAGE as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.unwrap();
        let heap = heap.unwrap();
        let placed = |n: u64, kind: Kind| {
            let buffer = host.uav_buffer_from(&heap, n * MB, MB).unwrap();
            assert!(hold(&buffer, &heap, kind, crate::regions::pool_placements()));
            buffer
        };
        let shadow = |n: u64| Arc::new(crate::shadow::Shadow::for_test(&placed(n, Kind::Buffer), n * MB, MB, false, false));
        let alone = crate::host::references(&heap);
        let frame = crate::frame::current();
        let next = crate::regions::pool_placements() + 1;
        // (A list keeps its own till it is given back.)
        let list = crate::host::lists_that_ran_for_test(shadow(0), shadow(1));
        assert_eq!(earlier_copies(next, Kind::Buffer).len(), 1, "a list given back holds nothing");
        crate::descriptor::stage::tests::ended_view_of(5, placed(2, Kind::Texture));
        crate::host::reap_now(0, placed(3, Kind::Texture));
        assert!(earlier_copies(next, Kind::Texture).len() + earlier_copies(next, Kind::Buffer).len() >= 2);

        crate::host::settle_for_fence();
        assert!(crate::host::landed_let_go(LET_GO_WAIT));
        let went = let_go_of(&stale_copies(next).into_iter().collect());
        assert!(crate::host::reaped(Duration::from_secs(5)));
        assert_eq!((went.views, went.waiting), (1, 0));
        assert_eq!(crate::frame::current(), frame);
        assert!(stale_copies(next).is_empty() && earlier_heaps(next).is_empty());
        assert_eq!(crate::host::references(&heap), alone, "only the test holds the heap");
        drop(list);
    }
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

/// `resource`, a host copy of `kind` placed in `heap` by the layout of
/// `placement` ([`Spot`]), holds it until the host destroys it, and is in [`PLACED_ALIVE`] till then.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap, kind: Kind, placement: u64) -> bool {
    let holder = Box::into_raw(Box::new(Holder { methods: &HOLDER_METHODS, refs: AtomicU32::new(1), _heap: heap.clone() }));
    placed_alive().insert(holder as usize, (placement, kind, resource.as_raw() as usize));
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

/// The placement whose earlier placements' textures [`let_go_stale`] last
/// let the view slots go of.
static LET_GO: AtomicU64 = AtomicU64::new(0);
/// The latest placement of the pool that was reserved with every object of
/// the ones before it released and the card done with every list sent.
static DONE_WITH: AtomicU64 = AtomicU64::new(0);

/// `LARP_POOL_LET_GO_STALE`: when the view slots let an earlier placement's
/// copies go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LetGo {
    /// `0`: never.
    Never,
    /// `late`: at the once-a-second look only.
    Late,
    /// `slots`: as [`LetGo::AtReset`], the view slots of textures alone; the
    /// other holders in their own time.
    Slots,
    /// As the title reserves the next pool, and at that look what was not
    /// released by then.
    AtReset,
}

fn let_go_when(value: Option<&str>) -> LetGo {
    match value.map(str::trim) {
        Some("0") => LetGo::Never,
        Some("late") => LetGo::Late,
        Some("slots") => LetGo::Slots,
        _ => LetGo::AtReset,
    }
}

fn let_go() -> LetGo {
    static WHEN: std::sync::LazyLock<LetGo> =
        std::sync::LazyLock::new(|| let_go_when(std::env::var("LARP_POOL_LET_GO_STALE").ok().as_deref()));
    *WHEN
}

/// Whether every holder lets an earlier placement's copies go, not the view
/// slots alone.
pub(crate) fn whole() -> bool {
    matches!(let_go(), LetGo::AtReset | LetGo::Late)
}

/// How long the title's reset waits at the longest for each of the layer's two
/// threads that let go of what landed: a wait that runs out costs memory for a
/// while, not correctness.
const LET_GO_WAIT: Duration = Duration::from_millis(50);

/// What [`let_go_of`] did: view slots made null; staged views ended, what of
/// them waits for lists yet to run; slots of the pass over buffer views, copies
/// numbered.
#[derive(Default)]
struct Went {
    slots: u64,
    views: usize,
    waiting: usize,
    picks: usize,
    numbered: usize,
}

/// Every holder of the host resources `stale` (by interface pointer), whose
/// title objects are released, lets them go (module notes, "The title's frame
/// reset").
fn let_go_of(stale: &std::collections::HashSet<usize>) -> Went {
    // The slots first: what looks at them after finds them null.
    let mut went = Went { slots: crate::descriptor::unmake_showing(stale), ..Default::default() };
    if whole() {
        went.picks = crate::draw::heap_pass_let_go(stale);
        went.numbered = crate::memory::let_go_of(stale);
        [went.views, went.waiting] = crate::descriptor::stage::let_go_of(stale);
    }
    went
}

/// The host copies an earlier placement than `placement` may still have
/// somewhere: of its textures, and with [`whole`] of its buffers.
fn stale_copies(placement: u64) -> Vec<usize> {
    let mut stale = earlier_copies(placement, Kind::Texture);
    if whole() {
        stale.extend(earlier_copies(placement, Kind::Buffer));
    }
    stale
}

/// How long [`ENDED`] keeps what it was given when no pool is reserved.
const ENDED_FOR: Duration = Duration::from_secs(5);

/// The host copies of targets whose title objects ended since `since`.
struct Ended<T> {
    since: Instant,
    held: Vec<T>,
}

impl<T> Ended<T> {
    /// A target's object ended at `now`, a `member` of the pool or not. A
    /// member's end is the start of a reset; other targets are kept only
    /// from then on.
    fn note(open: &mut Option<Self>, member: bool, now: Instant, host: impl FnOnce() -> Vec<T>) {
        if open.is_none() && member {
            *open = Some(Ended { since: now, held: Vec::new() });
        }
        if let Some(e) = open {
            e.held.extend(host());
        }
    }

    /// What is held, if that is for longer than [`ENDED_FOR`] at `now`.
    fn over(open: &mut Option<Self>, now: Instant) -> Vec<T> {
        open.take_if(|e| now.saturating_duration_since(e.since) > ENDED_FOR).map_or_else(Vec::new, |e| e.held)
    }
}

/// The host copies of the targets the title released since a reset began,
/// kept until it reserves the pool ([`pool_reserved`]): a view slot is then
/// asked for them by address, which names them only while they live. None
/// outside a reset.
static ENDED: Mutex<Option<Ended<ID3D12Resource>>> = Mutex::new(None);

fn ended() -> std::sync::MutexGuard<'static, Option<Ended<ID3D12Resource>>> {
    ENDED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's `object` ends, a texture the card writes with these host
/// textures (`crate::resource`; called before they are let go and before
/// [`gone`]).
pub(crate) fn ending(object: usize, host: impl FnOnce() -> Vec<ID3D12Resource>) {
    if !matches!(let_go(), LetGo::AtReset | LetGo::Slots) {
        return;
    }
    let member = state().as_ref().is_some_and(|s| s.objects.contains_key(&object));
    Ended::note(&mut ended(), member, Instant::now(), host);
}

/// The host copies of `kind` placed in the heaps of placements before
/// `placement` and alive.
fn earlier_copies(placement: u64, kind: Kind) -> Vec<usize> {
    placed_alive().values().filter(|&&(p, k, _)| p < placement && k == kind).map(|&(_, _, resource)| resource).collect()
}

/// The title reserved its pool (`crate::regions`; on its render thread, no
/// lock held): what the reset released goes now, before a copy of the new
/// placement is made (module notes, "The title's frame reset").
pub(crate) fn pool_reserved() {
    let held = ended().take().map_or_else(Vec::new, |e| e.held);
    let placement = crate::regions::pool_placements();
    if placement > 1 {
        crate::ownheap::reset_begins();
        crate::seat::pool_goes();
    }
    pool_let_go(placement, held);
    if placement > 1 {
        crate::ownheap::reset_let_go();
    }
}

/// [`pool_reserved`]'s letting go, for `placement`; `held`: what the title
/// released since its reset began.
fn pool_let_go(placement: u64, held: Vec<ID3D12Resource>) {
    if !matches!(let_go(), LetGo::AtReset | LetGo::Slots) || placement <= 1 {
        held.into_iter().for_each(crate::host::retire);
        return;
    }
    let objects = earlier_objects(placement);
    let start = Instant::now();
    let in_use = || crate::host::host().and_then(|h| h.video_memory_groups()).map_or(0, |[own, _]| own[1] >> 20);
    let before = in_use();
    // The card is done with every list sent, so what the slots let go of
    // ends at once.
    crate::host::settle_for_fence();
    let settled = start.elapsed();
    let mut in_time = !whole() || crate::host::landed_let_go(LET_GO_WAIT);
    // (After the wait: what the lists that landed held alone is gone.)
    let mut stale: std::collections::HashSet<usize> = held.iter().map(|r| r.as_raw() as usize).collect();
    let targets = stale.len();
    if objects == 0 {
        stale.extend(stale_copies(placement));
        DONE_WITH.store(placement, Relaxed);
    }
    if stale.is_empty() {
        return;
    }
    let went = let_go_of(&stale);
    held.into_iter().for_each(crate::host::retire);
    in_time &= !whole() || crate::host::reaped(LET_GO_WAIT);
    let left = [Kind::Texture, Kind::Buffer].map(|kind| earlier_copies(placement, kind).len());
    let heaps = descs(&earlier_heaps(placement));
    tracing::info!(
        placement,
        copies = stale.len(),
        targets,
        slots = went.slots,
        views = went.views,
        waiting_for_lists = went.waiting,
        picks = went.picks,
        numbered = went.numbered,
        in_time,
        objects_left = objects,
        textures_left = left[0],
        buffers_left = left[1],
        heaps_held = heaps.len(),
        heaps_held_mb = heaps.iter().map(|d| d.SizeInBytes).sum::<u64>() >> 20,
        settled_ms = settled.as_millis() as u64,
        ms = start.elapsed().as_millis() as u64,
        "alias pool: the title reserves it again: the host copies its frame reset released let go before the new ones \
         are made; the card's own memory in use {before} -> {} MB (LARP_POOL_LET_GO_STALE)",
        in_use()
    );
    if objects == 0 {
        crate::seat::make_room(before << 20);
    }
}

/// Once a second (`crate::hostmem::second`), for what [`pool_reserved`] did
/// not find released yet: once the title has released
/// every object of the pool's earlier placements, whatever still holds their
/// host copies lets them go ([`let_go_of`]) and, with the last of
/// them, the earlier placements' heaps (module notes, "The title's frame
/// reset"). Once per placement. `LARP_POOL_LET_GO_STALE=0`: the slots keep
/// them.
pub(crate) fn let_go_stale() {
    let over = Ended::over(&mut ended(), Instant::now());
    over.into_iter().for_each(crate::host::retire);
    let placement = crate::regions::pool_placements();
    if let_go() == LetGo::Never || placement <= 1 || LET_GO.load(Relaxed) >= placement || earlier_objects(placement) > 0 {
        return;
    }
    LET_GO.store(placement, Relaxed);
    let stale: std::collections::HashSet<usize> = stale_copies(placement).into_iter().collect();
    if stale.is_empty() {
        return;
    }
    let went = let_go_of(&stale);
    tracing::info!(
        placement,
        copies = stale.len(),
        slots = went.slots,
        views = went.views,
        waiting_for_lists = went.waiting,
        "alias pool: the title released its earlier placement's objects, and some of their host copies were held \
         still: the view slots and views showing them let go, and with the last of them their heap goes \
         (LARP_POOL_LET_GO_STALE)"
    );
}

/// For the card's line (`crate::hostmem`): what of the pool's earlier
/// placements is still alive, if anything: the title's objects, and the
/// host copies still placed in those placements' heaps, which hold them.
pub(crate) fn earlier_alive() -> Option<String> {
    let placement = crate::regions::pool_placements();
    let objects = earlier_objects(placement);
    let [textures, buffers] = [Kind::Texture, Kind::Buffer].map(|k| earlier_copies(placement, k).len());
    (objects + textures + buffers > 0).then(|| {
        format!(
            "the alias pool's earlier placements: {objects} title objects alive, host copies still placed in their \
             heaps {textures} of textures and {buffers} of buffers"
        )
    })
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

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<Spot> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let this = (range.0, range.1, placement);
    let mut g = state();
    let mut until: Option<Instant> = None;
    while g.as_ref()?.asking.contains(&this) {
        let left = until.get_or_insert_with(|| Instant::now() + ASKED_FOR).saturating_duration_since(Instant::now());
        if left.is_zero() {
            COUNT[BUSY].fetch_add(1, Relaxed);
            return None;
        }
        g = ASKED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    // (A wait may outlast the placement: its layouts would drop the next one's.)
    if until.is_some() && crate::regions::pool_placements() != placement {
        return None;
    }
    let s = g.as_mut()?;
    if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
        // The layouts of placements before this one go, and of reservations
        // the title freed: their heaps stay with what is still placed in
        // them.
        let live = crate::regions::pool_ranges();
        let free: Vec<ID3D12Heap> = if DONE_WITH.load(Relaxed) == placement {
            let mut free: Vec<ID3D12Heap> =
                s.layouts.iter().filter(|l| l.placement < placement).flat_map(|l| l.heaps.iter().cloned()).collect();
            for heap in earlier_heaps(placement) {
                if !free.contains(&heap) {
                    free.push(heap);
                }
            }
            free
        } else {
            Vec::new()
        };
        s.layouts.retain(|l| l.placement == placement && live.contains(&l.range));
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if s.refused.contains(&this) {
            return None;
        }
        let host = crate::host::host()?;
        let mut making = match lay_out(host, &s.members, range, placement, free) {
            Ok(making) => making,
            Err(Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
        };
        let mut made = making.fill(host);
        if let Err(e) = &made
            && crate::shortmem::for_want_of_memory(e)
        {
            // (Module notes, "A heap the host refuses".)
            s.asking.push(this);
            drop(g);
            made = making.fill_short(host);
            g = state();
            g.as_mut()?.asking.retain(|a| *a != this);
            ASKED.notify_all();
            // The title took the pool away meanwhile: nothing to keep.
            if crate::regions::pool_placements() != placement {
                return None;
            }
        }
        let s = g.as_mut()?;
        match made {
            Ok(()) => s.layouts.push(making.done()),
            Err(e) => {
                tracing::warn!(error = %e, "alias pool: no heap for its host copies: each gets memory of its own");
                COUNT[NO_HEAP].fetch_add(1, Relaxed);
                s.refused.push(this);
                return None;
            }
        }
    }
    let layout = g.as_ref()?.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    Some(Spot { heap: layout.heaps[place.heap].clone(), offset: place.offset, placement })
}

/// How long a thread waits for another that asks for the heap again: longer
/// than that one takes ([`Making::fill_short`]).
const ASKED_FOR: Duration = Duration::from_secs(5);

/// How long a refused heap is asked for again: longer than other asks, as a
/// page file takes a moment to grow by that much, and what is made without
/// the heap takes more memory than it.
const PATIENCE: Duration = Duration::from_secs(3);

/// The pages' table was busy: the layout is put off.
struct Busy;

/// A layout whose heaps are being had, in order.
struct Making {
    layout: Layout,
    /// What each heap of the layout must be.
    asked: Vec<D3D12_HEAP_DESC>,
    /// Heaps of earlier placements that nothing of the title's lies in any
    /// more.
    free: Vec<ID3D12Heap>,
    /// The members, the bytes of a host copy each, and the members with or
    /// without pages: for the counts and the line.
    members: usize,
    own: u64,
    listed: usize,
}

/// The heaps' descriptions.
fn descs(heaps: &[ID3D12Heap]) -> Vec<D3D12_HEAP_DESC> {
    // SAFETY: plain queries on live heaps.
    let desc = |heap: &ID3D12Heap| unsafe { heap.GetDesc() };
    // (How it was made is no part of what it is.)
    let same = |d: D3D12_HEAP_DESC| D3D12_HEAP_DESC { Flags: d.Flags & !D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT, ..d };
    heaps.iter().map(|heap| same(desc(heap))).collect()
}

impl Making {
    /// Takes the heaps still lacking: each an earlier one that [`fits`], or
    /// one made. The host's error at the first it refuses.
    fn fill(&mut self, host: &crate::host::Host) -> windows::core::Result<()> {
        while let Some(asked) = self.asked.get(self.layout.heaps.len()).copied() {
            let heap = match best(&descs(&self.free), &asked) {
                // (One the system has moved to the PC's memory is slower than a new one is to make.)
                Some(at) if !crate::seat::keeps(host, &self.free[at]) => {
                    self.free.swap_remove(at);
                    continue;
                }
                Some(at) => self.earlier(at, &asked),
                None => {
                    self.let_go_unfit();
                    self.make(host, &asked)?
                }
            };
            self.layout.heaps.push(heap);
        }
        Ok(())
    }

    /// Before a heap is made: the earlier ones that serve for none still
    /// lacking and that no copy lies in any more go, so that the old and the
    /// new do not stand on the card together. (One a copy still holds would
    /// not go for that; it stays of use if the host refuses the new one.)
    fn let_go_unfit(&mut self) {
        if !whole() || self.free.is_empty() {
            return;
        }
        let held = earlier_heaps(self.layout.placement);
        let held: Vec<bool> = self.free.iter().map(|heap| held.contains(heap)).collect();
        let keep = kept_free(&descs(&self.free), &held, &self.asked[self.layout.heaps.len()..]);
        let mut keep = keep.into_iter();
        self.free.retain(|_| keep.next().unwrap_or(true));
    }

    /// [`Making::fill`] after the host refused a heap for want of memory
    /// (module notes, "A heap the host refuses"). Called with no lock of
    /// this module's held. Said in one line.
    fn fill_short(&mut self, host: &crate::host::Host) -> windows::core::Result<()> {
        let start = Instant::now();
        let left = crate::commitmem::left();
        let needed: u64 = self.asked[self.layout.heaps.len()..].iter().map(|d| d.SizeInBytes).sum();
        let given = crate::shortmem::give_back(GIVE_BACK_FOR);
        let (mut larger, mut let_go, mut asks) = (0u64, 0usize, 0u32);
        let mut made = Ok(());
        while let Some(asked) = self.asked.get(self.layout.heaps.len()).copied() {
            if let Some(at) = large_enough(&descs(&self.free), &asked) {
                let heap = self.earlier(at, &asked);
                self.layout.heaps.push(heap);
                larger += 1;
                continue;
            }
            // Those no heap still lacking can take only hold memory now.
            let lacking = &self.asked[self.layout.heaps.len()..];
            let before = self.free.len();
            self.free.retain(|heap| {
                // SAFETY: a plain query on a live heap.
                let there = unsafe { heap.GetDesc() };
                lacking.iter().any(|asked| large_enough(&[there], asked).is_some())
            });
            let_go += before - self.free.len();
            let (got, n) =
                crate::shortmem::again_for(PATIENCE, || self.make(host, &asked), || start.elapsed(), std::thread::sleep);
            asks += n;
            match got {
                Ok(heap) => self.layout.heaps.push(heap),
                Err(e) => {
                    made = Err(e);
                    break;
                }
            }
        }
        let outcome = match (&made, larger, asks) {
            (Err(_), ..) => "refused still",
            (Ok(()), 1.., 0) => "an earlier placement's larger heap taken",
            (Ok(()), 1.., _) => "had, one of them an earlier placement's larger heap",
            (Ok(()), ..) => "had when asked again",
        };
        let g = given.unwrap_or_default();
        tracing::warn!(
            "alias pool: the host refused {} MB of heap for want of memory: {outcome}, after {asks} more asks and {} ms; \
             let go for it{}: {} empty heaps {} MB, {} kept mip textures {} MB, {} host copies {} MB, {let_go} heaps of \
             earlier placements; commit left {} MB, now {} MB",
            needed >> 20,
            start.elapsed().as_millis(),
            if given.is_none() { " (none, or not done yet)" } else { "" },
            g.heaps[0],
            g.heaps[1] >> 20,
            g.kept[0],
            g.kept[1] >> 20,
            g.copies[0],
            g.copies[1] >> 20,
            left >> 20,
            crate::commitmem::left() >> 20,
        );
        made
    }

    /// The free heap `at`, for `asked`.
    fn earlier(&mut self, at: usize, asked: &D3D12_HEAP_DESC) -> ID3D12Heap {
        let heap = self.free.swap_remove(at);
        // SAFETY: a plain query on a live heap.
        let bytes = unsafe { heap.GetDesc() }.SizeInBytes;
        tracing::info!(
            "alias pool: placement {} takes the heap of an earlier one, {} MB for the {} MB it needs",
            self.layout.placement,
            bytes >> 20,
            asked.SizeInBytes >> 20
        );
        heap
    }

    /// A heap made for `desc`.
    fn make(&self, host: &crate::host::Host, desc: &D3D12_HEAP_DESC) -> windows::core::Result<ID3D12Heap> {
        let (range, n) = (self.layout.range, self.layout.heaps.len());
        // (Without it each member gets memory of its own, more in all: with
        // the heap leaving the driver short, the caches go and the page file
        // is grown first.)
        if !crate::shortmem::leaves_room(desc.SizeInBytes) {
            return Err(crate::shortmem::no_room());
        }
        // larpcity #3789 / #4650 (also in VODKA 0.5.3): the pool's members are the title's
        // render targets and depth buffers. Left at WDDM's default priority on a card of
        // under 10 GiB, this heap is the first thing the system moves to PC memory when a
        // new heap needs room, and the card then waits ~100 ms a frame on it (#4650: 25.9
        // -> 7.7 fps). Kept above the rest (`LARP_RESIDENCY_ALIAS_POOL=0` leaves the default).
        let heap = crate::seat::make(host, desc, alias_pool_high())?;
        crate::shortmem::granted(crate::shortmem::Of::Card, desc.SizeInBytes);
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        Ok(heap)
    }

    /// The layout with all its heaps, counted.
    fn done(self) -> Layout {
        let held: u64 = descs(&self.layout.heaps).iter().map(|d| d.SizeInBytes).sum();
        COUNT[LAID_OUT].fetch_add(1, Relaxed);
        LAST[0].store(self.members as u64, Relaxed);
        LAST[1].store(self.own, Relaxed);
        LAST[2].store(held, Relaxed);
        let range = self.layout.range;
        tracing::debug!(
            "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
             own each, {} MB in {} heap(s), members overlapping only where the title has them share a page",
            range.0,
            range.1 - range.0,
            self.members,
            self.listed,
            self.own >> 20,
            held >> 20,
            self.layout.heaps.len(),
        );
        self.layout
    }
}

/// How long a refused heap waits for the caches to be let go before it is
/// asked for again; they go on after it.
const GIVE_BACK_FOR: Duration = Duration::from_millis(250);

/// Whether the heap `there` serves for the heap `asked`: of its kind and
/// alignment, no smaller, and no more than a quarter larger.
fn fits(there: &D3D12_HEAP_DESC, asked: &D3D12_HEAP_DESC) -> bool {
    let sizes = asked.SizeInBytes..=asked.SizeInBytes.saturating_add(asked.SizeInBytes / 4);
    there.Flags == asked.Flags && there.Alignment >= asked.Alignment && sizes.contains(&there.SizeInBytes)
}

/// Which of the heaps `there` serves for the heap `asked`: the smallest that
/// [`fits`].
fn best(there: &[D3D12_HEAP_DESC], asked: &D3D12_HEAP_DESC) -> Option<usize> {
    (0..there.len()).filter(|&i| fits(&there[i], asked)).min_by_key(|&i| there[i].SizeInBytes)
}

/// Which of the earlier heaps `there` stay while a new one is made: those a
/// copy holds (`held`), and those that serve for one `lacking`.
fn kept_free(there: &[D3D12_HEAP_DESC], held: &[bool], lacking: &[D3D12_HEAP_DESC]) -> Vec<bool> {
    there.iter().zip(held).map(|(t, &held)| held || lacking.iter().any(|asked| fits(t, asked))).collect()
}

/// [`best`] with no bound on how much larger: for a heap the host refused.
fn large_enough(there: &[D3D12_HEAP_DESC], asked: &D3D12_HEAP_DESC) -> Option<usize> {
    (0..there.len())
        .filter(|&i| {
            let t = &there[i];
            t.Flags == asked.Flags && t.Alignment >= asked.Alignment && t.SizeInBytes >= asked.SizeInBytes
        })
        .min_by_key(|&i| there[i].SizeInBytes)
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
/// `free`: heaps of earlier placements that nothing of the title's lies in
/// any more, the [`best`] of them taken. Its heaps are had after
/// ([`Making::fill`]).
fn lay_out(
    host: &crate::host::Host,
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    placement: u64,
    free: Vec<ID3D12Heap>,
) -> Result<Making, Busy> {
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Busy)?;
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
        // (None: sizes no heap has, which is refused when it is asked for.)
        offsets[i] = packing::place(&mut placed[one.heap], &shares[i], i, one.size, one.alignment).unwrap_or(0);
    }
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let asked = placed
        .iter()
        .enumerate()
        .map(|(n, there)| {
            let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
            let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
            D3D12_HEAP_DESC {
                SizeInBytes: top.next_multiple_of(alignment),
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Alignment: alignment,
                Flags: flags[n],
            }
        })
        .collect();
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| (o.address, Place { heap: o.heap, offset: offsets[i], desc: o.desc }))
        .collect();
    Ok(Making {
        layout: Layout { range, placement, heaps: Vec::new(), places },
        asked,
        free,
        members: ones.len(),
        own: ones.iter().map(|o| o.size).sum(),
        listed: members.range(range.0..range.1).count(),
    })
}

/// Whether the alias pool's heaps are kept at the highest residency priority, so the
/// system pages other memory out first when the card is short of room
/// (`LARP_RESIDENCY_ALIAS_POOL`: on unless `0`).
pub(crate) fn alias_pool_high() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_RESIDENCY_ALIAS_POOL").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "alias pool: heaps at the highest residency priority (LARP_RESIDENCY_ALIAS_POOL)");
        on
    });
    *ON
}

/// `object`, a heap or a committed resource, is among the last the system
/// moves to the PC's memory when the card is past its budget, and brought back if it is there.
/// (At `D3D12_RESIDENCY_PRIORITY_HIGH`, as before, a pool once there stayed: `crate::seat`.)
pub(crate) fn stay_on_card(host: &crate::host::Host, object: &impl windows::core::Interface) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_MAXIMUM};
    rank(host, object, if crate::seat::asked() { D3D12_RESIDENCY_PRIORITY_MAXIMUM } else { D3D12_RESIDENCY_PRIORITY_HIGH });
}

pub(crate) fn rank(
    host: &crate::host::Host,
    object: &impl windows::core::Interface,
    priority: windows::Win32::Graphics::Direct3D12::D3D12_RESIDENCY_PRIORITY,
) {
    use windows::Win32::Graphics::Direct3D12::*;
    let (Ok(device), Ok(pageable)) = (host.device.cast::<ID3D12Device1>(), object.cast::<ID3D12Pageable>()) else {
        return;
    };
    // SAFETY: one live pageable and one priority for it.
    let asked = unsafe {
        device.SetResidencyPriority(1, [Some(pageable)].as_ptr(), [priority].as_ptr())
    };
    if let Err(error) = asked {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(?error, "card memory: a residency priority stays the default (said once)"));
    }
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
