//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`block`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).
//!
//! On a card short of memory the textures left in nearly empty heaps are
//! moved into the free space of fuller ones, so that those heaps go back
//! (`crate::mips::compact`; [`heaps`], [`relocate`]).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Heap, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void) -> HRESULT;
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    fn larp_d3d12ma_fill(heaps: *mut c_void, out: *mut Fill);
    fn larp_d3d12ma_heaps(heaps: *mut c_void, pool: u32, out: *mut HeapFill, most: u64) -> u64;
    fn larp_d3d12ma_heaps_held(heaps: *mut c_void, pool: u32, out: *mut *mut c_void, most: u64) -> u64;
    fn larp_d3d12ma_sort(heaps: *mut c_void, pool: u32);
    fn larp_d3d12ma_heap_of(heaps: *mut c_void, texture: *mut c_void, pool: *mut u32) -> u64;
    fn larp_d3d12ma_relocate(
        heaps: *mut c_void,
        device: *mut c_void,
        old: *mut c_void,
        state: i32,
        avoid: *const u64,
        avoided: u64,
        texture: *mut *mut c_void,
        bytes: *mut u64,
    ) -> HRESULT;
}

/// One heap of a pool (`d3d12ma/inside.cpp`'s `LarpHeapFill`): its number,
/// size and free bytes, and the pieces taken in it.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct HeapFill {
    pub(crate) id: u64,
    pub(crate) size: u64,
    pub(crate) free: u64,
    pub(crate) pieces: u64,
}

impl HeapFill {
    pub(crate) fn taken(&self) -> u64 {
        self.size.saturating_sub(self.free)
    }
}

/// The pools whose textures can be moved to another place
/// (`crate::mips::compact`): those of textures that are no targets.
pub(crate) const MOVABLE: [u32; 2] = [0, 2];

/// The heaps of pool `pool`, looked at for a plan (a pool of the title's
/// has some fifty): a few loads each under the pool's read lock.
const MOST_HEAPS: usize = 1024;

/// How full the heaps of one pool are (`d3d12ma/inside.cpp`'s
/// `LarpPoolFill`): heaps and their bytes and free bytes; heaps empty, up
/// to a quarter taken, up to a half, fuller; the bytes and free bytes of
/// those up to a quarter taken (not empty); the largest free range in a
/// heap that is not empty; heaps made since the start.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Fill {
    pub(crate) heaps: u64,
    pub(crate) bytes: u64,
    pub(crate) free: u64,
    pub(crate) empty: u64,
    pub(crate) quarter: u64,
    pub(crate) half: u64,
    pub(crate) fuller: u64,
    pub(crate) low_bytes: u64,
    pub(crate) low_free: u64,
    pub(crate) hole: u64,
    pub(crate) made: u64,
}

/// The size of a heap of the pools' (the allocator's own default size for its heaps), and on a
/// card whose heaps of buffers are small too (`crate::heaps::small`).
const BLOCK: u64 = 64 << 20;
const SMALL_BLOCK: u64 = 32 << 20;

/// The size of the pools' heaps: textures of up to this are cut from them.
///
/// A heap goes back to the system only when nothing is left in it, and after a change of scene
/// many hold a texture or two: hundreds of MB lie free in them on an 8 GB card at its budget.
/// What one texture keeps is half as much in a heap of half the size.
pub(crate) fn block() -> u64 {
    static SIZE: OnceLock<u64> = OnceLock::new();
    *SIZE.get_or_init(|| if crate::heaps::small() { SMALL_BLOCK } else { BLOCK })
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block(), &mut allocator).ok()?;
                    Ok(Allocator(allocator))
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        block() >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it), and the bytes it takes there. The host's error, said once,
/// if it refuses it; no error: there is no allocator.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Result<(ID3D12Resource, u64), Option<windows::core::Error>> {
    let allocator = allocator(host).ok_or(None)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    // (Held as growing until this returns: the heap is in the allocator's count by then.)
    let (grow, _growing) = crate::cardmem::grow(block());
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        let error = windows::core::Error::from(made);
        crate::shortmem::refused(crate::shortmem::Of::Card, block(), &error);
        return Err(Some(error));
    }
    crate::shortmem::granted(crate::shortmem::Of::Card, bytes);
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Ok((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// Whether a texture the host refused may be asked for again now: it may
/// take a new heap.
pub(crate) fn may_ask() -> bool {
    crate::shortmem::may_ask(crate::shortmem::Of::Card, block())
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

/// How full the heaps of the three pools are (textures that are no targets,
/// targets, textures on 4 KiB); `None` before the first texture. A pass
/// over every heap and its pieces under each pool's read lock (a texture
/// placed meanwhile waits): for a line now and then, not a frame.
pub(crate) fn fill() -> Option<[Fill; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut out = [Fill::default(); 3];
    // SAFETY: the allocator is live for the run; `out` holds three.
    unsafe { larp_d3d12ma_fill(allocator.0, out.as_mut_ptr()) };
    Some(out)
}

/// The line of [`fill`]'s figures, MB but for the largest holes (KB).
/// Released heaps are those made less those there now.
pub(crate) fn fill_line(pools: &[Fill; 3]) -> String {
    let mb = |b: u64| b >> 20;
    let one = |name: &str, f: &Fill| {
        format!(
            "{name} {} heaps {} MB, {} free [empty {}, to 25% {}, to 50% {}, fuller {}], largest hole in a used heap {} KB, \
             to 25% hold {} MB ({} free), made {} released {}",
            f.heaps,
            mb(f.bytes),
            mb(f.free),
            f.empty,
            f.quarter,
            f.half,
            f.fuller,
            f.hole >> 10,
            mb(f.low_bytes),
            mb(f.low_free),
            f.made,
            f.made.saturating_sub(f.heaps)
        )
    };
    let [a, b, c] = pools;
    format!("{}; {}; {}", one("textures", a), one("targets", b), one("small", c))
}

/// The heaps of the pools whose textures are only read ([`MOVABLE`]), for `crate::seat`.
pub(crate) fn movable_heaps() -> Vec<ID3D12Heap> {
    let Some(Some(allocator)) = ALLOCATOR.get() else { return Vec::new() };
    let mut all = Vec::new();
    for pool in MOVABLE {
        let mut out = [std::ptr::null_mut(); MOST_HEAPS];
        // SAFETY: the allocator is live for the run; `out` holds that many, each with a reference
        // that is ours.
        unsafe {
            let n = larp_d3d12ma_heaps_held(allocator.0, pool, out.as_mut_ptr(), MOST_HEAPS as u64) as usize;
            all.extend(out[..n].iter().map(|&heap| ID3D12Heap::from_raw(heap)));
        }
    }
    all
}

impl Allocator {
    fn heaps(&self, pool: u32) -> Vec<HeapFill> {
        let mut out = vec![HeapFill::default(); MOST_HEAPS];
        // SAFETY: the allocator is live for the run; `out` holds that many.
        let n = unsafe { larp_d3d12ma_heaps(self.0, pool, out.as_mut_ptr(), MOST_HEAPS as u64) };
        out.truncate(n as usize);
        out
    }

    fn sort(&self, pool: u32) {
        // SAFETY: the allocator is live for the run.
        unsafe { larp_d3d12ma_sort(self.0, pool) }
    }

    fn heap_of(&self, texture: &ID3D12Resource) -> Option<(u32, u64)> {
        let mut pool = 0;
        // SAFETY: the allocator and the texture are live; the out pointer is ours.
        let id = unsafe { larp_d3d12ma_heap_of(self.0, texture.as_raw(), &mut pool) };
        (id != 0).then_some((pool, id))
    }

    fn relocate(
        &self,
        host: &crate::host::Host,
        old: &ID3D12Resource,
        state: D3D12_RESOURCE_STATES,
        avoid: &[u64],
    ) -> Option<(ID3D12Resource, u64)> {
        let mut texture = std::ptr::null_mut();
        let mut bytes = 0;
        // SAFETY: the allocator, the device and the texture are live; `avoid`
        // is that many numbers; the out pointers are ours.
        let made = unsafe {
            larp_d3d12ma_relocate(
                self.0,
                host.device.as_raw(),
                old.as_raw(),
                state.0,
                avoid.as_ptr(),
                avoid.len() as u64,
                &mut texture,
                &mut bytes,
            )
        };
        if made.is_err() || texture.is_null() {
            return None;
        }
        // SAFETY: a reference the call gave us.
        Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
    }
}

/// The heaps of pool `pool` one by one; none before the first texture.
pub(crate) fn heaps(pool: u32) -> Vec<HeapFill> {
    ALLOCATOR.get().and_then(|a| a.as_ref()).map(|a| a.heaps(pool)).unwrap_or_default()
}

/// Has pool `pool` look for room in its fullest heaps first from here on
/// (the allocator keeps that order only roughly), so that new textures fill
/// the heaps with least room and not one being emptied.
pub(crate) fn sort(pool: u32) {
    if let Some(a) = ALLOCATOR.get().and_then(|a| a.as_ref()) {
        a.sort(pool);
    }
}

/// The pool and the number of the heap `texture` lies in (for its life);
/// `None`: a heap of its own, or not placed here.
pub(crate) fn heap_of(texture: &ID3D12Resource) -> Option<(u32, u64)> {
    ALLOCATOR.get()?.as_ref()?.heap_of(texture)
}

/// A texture like `old` (no target) in `state`, placed in the free space of
/// a heap of the same pool that holds more than `old`'s and is not in
/// `avoid`, the fullest that has room, and the bytes it takes. `None`: none
/// has room. Never makes a heap; `old` stays as it is.
pub(crate) fn relocate(
    host: &crate::host::Host,
    old: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
    avoid: &[u64],
) -> Option<(ID3D12Resource, u64)> {
    ALLOCATOR.get()?.as_ref()?.relocate(host, old, state, avoid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fill_line_names_each_pool_and_its_released_heaps() {
        let f = Fill {
            heaps: 3,
            bytes: 3 * BLOCK,
            free: BLOCK + (50 << 20),
            empty: 1,
            quarter: 1,
            half: 0,
            fuller: 1,
            low_bytes: BLOCK,
            low_free: 50 << 20,
            hole: 3 << 20,
            made: 5,
        };
        let line = fill_line(&[f, Fill::default(), Fill::default()]);
        assert!(line.starts_with(
            "textures 3 heaps 192 MB, 114 free [empty 1, to 25% 1, to 50% 0, fuller 1], largest hole in a used heap \
             3072 KB, to 25% hold 64 MB (50 free), made 5 released 2; targets 0 heaps"
        ), "{line}");
        assert!(line.contains("; small 0 heaps"));
    }
}
