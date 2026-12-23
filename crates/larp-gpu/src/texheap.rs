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
//! The textures that are no targets are further cut by size class
//! ([`pool_heaps`]): a heap goes back to the system only when nothing is
//! left in it, so one small texture that outlives a scene pins a whole
//! heap of free space no later texture may be the right size to take
//! (a 6 GB log: 9 heaps at most a quarter full held 288 MB for some
//! 22 MB of textures). Textures of a size together leave holes of that
//! size, which the next textures of the size fit, and their heaps are
//! smaller, so what one survivor pins is smaller too. The classes'
//! heap sizes sum to the three pools' before, so the partly-filled
//! tail heap each pool keeps costs no more in all. The idea is the
//! size-classed texture heaps of the GPL-3.0-or-later forks the audit
//! read (free-in-heaps roughly halved at an 8 GB limit there); no code
//! is taken from them. `LARP_TEXHEAP_SIZE_CLASSES=0` puts every such
//! texture back in one pool of [`block`] heaps, as before.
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

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        pool_heap: *const u64,
        class_max: *const u64,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn larp_d3d12ma_heap_for(heaps: *mut c_void, device: *mut c_void, desc: *const D3D12_RESOURCE_DESC) -> u64;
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
    fn larp_d3d12ma_dedicated(heaps: *mut c_void, out: *mut u64);
    fn larp_d3d12ma_fill(heaps: *mut c_void, out: *mut Fill);
    fn larp_d3d12ma_occupancy(
        heaps: *mut c_void,
        textures: *const *mut c_void,
        count: u64,
        out: *mut u64,
    );
}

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

/// The pools, in the shim's order: textures that are no targets by size
/// class (at most [`CLASS_MAX`]`[0]`, at most [`CLASS_MAX`]`[1]`, larger),
/// targets, and the textures placed on 4 KiB. Targets keep one pool of
/// [`block`] heaps: they are few, large and long-lived, so classes would
/// mostly add tail heaps.
pub(crate) const POOLS: usize = 5;
const CLASS_MAX: [u64; 2] = [1 << 20, 4 << 20];

/// Whether the size classes are on (`LARP_TEXHEAP_SIZE_CLASSES=0`: off,
/// every texture that is no target in the large class's pool, as before
/// the classes).
fn classes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::caps::Switch::from_env_or("LARP_TEXHEAP_SIZE_CLASSES", crate::caps::Switch::On) != crate::caps::Switch::Off;
        if !on {
            tracing::info!("placed textures: one pool for the textures that are no targets, no size classes (LARP_TEXHEAP_SIZE_CLASSES=0)");
        }
        on
    })
}

/// Each pool's heap size for pools of `block` heaps with the classes
/// `on`: a quarter and a half of `block` for the two smaller classes
/// (8 and 16 MB on a small card, still at least eight and four of the
/// class's largest textures to a heap), `block` for the large class and
/// the targets, a quarter for the 4 KiB textures (at least 64 of their
/// largest). The five sum to three `block`s, what the three pools'
/// heaps summed to before the classes. With the classes off every pool
/// is `block`, as before.
fn pool_heaps(block: u64, on: bool) -> [u64; POOLS] {
    if on { [block / 4, block / 2, block, block, block / 4] } else { [block; POOLS] }
}

/// The pool a texture of `bytes` that is a target with `target`, placed
/// on 4 KiB with `on_small`, is cut from, the classes being `on`. The
/// shim routes by the same rule from the table it is given
/// (`d3d12ma/shim.cpp` `pool_index`); this is the rule said once, for
/// the tests.
#[cfg(test)]
fn pool_of(bytes: u64, target: bool, on_small: bool, on: bool) -> usize {
    if on_small {
        4
    } else if target {
        3
    } else if !on || bytes > CLASS_MAX[1] {
        2
    } else if bytes > CLASS_MAX[0] {
        1
    } else {
        0
    }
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
                    let heaps = pool_heaps(block(), classes_on());
                    let class_max = if classes_on() { CLASS_MAX } else { [0, 0] };
                    larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block(), heaps.as_ptr(), class_max.as_ptr(), &mut allocator).ok()?;
                    Ok(Allocator(allocator))
                })()
            };
            match made {
                Ok(allocator) => {
                    let heaps = pool_heaps(block(), classes_on());
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps in the layer's pools \
                         ({} MB by size class, targets {} MB, small {} MB), a heap made while the card's budget allows",
                        heaps[..3].iter().map(|h| (h >> 20).to_string()).collect::<Vec<_>>().join("/"),
                        heaps[3] >> 20,
                        heaps[4] >> 20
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
/// made for it), and the bytes it takes there. `None`, said once, if the
/// allocator or the host refuses it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, u64)> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    // The heap a texture of this description would have made for it: its
    // size class's, not always a whole `block`, so the budget is asked
    // for what growing would really take.
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds.
    let heap = unsafe { larp_d3d12ma_heap_for(allocator.0, host.device.as_raw(), desc) };
    // (Held as growing until this returns: the heap is in the allocator's count by then.)
    let (grow, _growing) = crate::cardmem::grow(heap);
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
        larp_core::diag::add(larp_core::diag::C::AllocFailures, 1);
        larp_core::diag::add(larp_core::diag::C::AllocFailureBytes, bytes);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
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
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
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
/// allocator's heaps (the rest are heaps of one texture); then heaps of
/// one texture made since the start and their bytes in all, and textures
/// that took free space of a heap there was (the shim asks for a hole
/// first, `LARP_TEXHEAP_HOLE_FIRST`); `None` before the first texture. A
/// pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 6]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    let mut dedicated = [0u64; 3];
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
        larp_d3d12ma_dedicated(allocator.0, dedicated.as_mut_ptr());
    }
    Some([count, pooled, all, dedicated[0], dedicated[1], dedicated[2]])
}

/// How full the heaps of the pools are ([`POOLS`]' order); `None` before
/// the first texture. A pass over every heap and its pieces under each
/// pool's read lock (a texture placed meanwhile waits): for a line now
/// and then, not a frame.
pub(crate) fn fill() -> Option<[Fill; POOLS]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut out = [Fill::default(); POOLS];
    // SAFETY: the allocator is live for the run; `out` holds `POOLS`.
    unsafe { larp_d3d12ma_fill(allocator.0, out.as_mut_ptr()) };
    Some(out)
}

/// The heap each of `textures` lies in, with that heap's bytes taken
/// and its size: `(heap, taken, size)` a texture, `heap` a key naming
/// the heap while it lives, `None` where the texture is in no pool heap
/// (a heap of its own: letting it go gives that heap back whole) or
/// before the first texture. One pass over the pools' heaps in the shim
/// (`larp_d3d12ma_occupancy`): for the kept textures' eviction
/// (`crate::mips`, G4-01), once a trim that drops, not a frame.
pub(crate) fn occupancy(textures: &[&ID3D12Resource]) -> Vec<Option<(u64, u64, u64)>> {
    use windows::core::Interface;
    let mut out = vec![0u64; textures.len() * 3];
    let Some(allocator) = ALLOCATOR.get().and_then(|a| a.as_ref()) else {
        return vec![None; textures.len()];
    };
    let raw: Vec<*mut c_void> = textures.iter().map(|t| t.as_raw()).collect();
    // SAFETY: the allocator is live for the run; the textures are the
    // caller's, live for the call; `out` holds three words a texture.
    unsafe {
        larp_d3d12ma_occupancy(
            allocator.0,
            raw.as_ptr(),
            raw.len() as u64,
            out.as_mut_ptr(),
        );
    }
    out.chunks_exact(3)
        .map(|c| (c[0] != 0 && c[2] != 0).then_some((c[0], c[1], c[2])))
        .collect()
}

/// The line of [`fill`]'s figures, MB but for the largest holes (KB).
/// Released heaps are those made less those there now.
pub(crate) fn fill_line(pools: &[Fill; POOLS]) -> String {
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
    let names = ["textures to 1 MB", "textures to 4 MB", "textures over 4 MB", "targets", "small"];
    names.iter().zip(pools).map(|(name, f)| one(name, f)).collect::<Vec<_>>().join("; ")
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
        let line = fill_line(&[f, Fill::default(), Fill::default(), Fill::default(), Fill::default()]);
        assert!(line.starts_with(
            "textures to 1 MB 3 heaps 192 MB, 114 free [empty 1, to 25% 1, to 50% 0, fuller 1], largest hole in a \
             used heap 3072 KB, to 25% hold 64 MB (50 free), made 5 released 2; textures to 4 MB 0 heaps"
        ), "{line}");
        assert!(line.contains("; targets 0 heaps"));
        assert!(line.contains("; small 0 heaps"));
    }

    #[test]
    fn a_texture_is_cut_from_its_size_classs_pool() {
        // The classes' bounds are the class's own: at most the bound is in it.
        assert_eq!(pool_of(64 << 10, false, false, true), 0);
        assert_eq!(pool_of(CLASS_MAX[0], false, false, true), 0);
        assert_eq!(pool_of(CLASS_MAX[0] + 1, false, false, true), 1);
        assert_eq!(pool_of(CLASS_MAX[1], false, false, true), 1);
        assert_eq!(pool_of(CLASS_MAX[1] + 1, false, false, true), 2);
        assert_eq!(pool_of(SMALL_BLOCK, false, false, true), 2);
        // Targets and the 4 KiB textures keep their pools whatever their size.
        assert_eq!(pool_of(64 << 10, true, false, true), 3);
        assert_eq!(pool_of(64 << 10, false, true, true), 4);
        // Off: one pool for every texture that is no target, as before.
        for bytes in [64 << 10, CLASS_MAX[0], CLASS_MAX[1], SMALL_BLOCK] {
            assert_eq!(pool_of(bytes, false, false, false), 2);
        }
    }

    #[test]
    fn the_small_block_is_half_the_block_and_both_hold_whole_pieces() {
        assert_eq!(BLOCK, 64 << 20);
        assert_eq!(SMALL_BLOCK, 32 << 20);
        assert_eq!(SMALL_BLOCK * 2, BLOCK);
        // Integrated size classes (pr18): bounds 1/4 MiB, pool heaps a
        // quarter/half/block/block/quarter of the block.
        assert_eq!(CLASS_MAX, [1 << 20, 4 << 20]);
        assert_eq!(POOLS, 5);
        assert_eq!(pool_heaps(BLOCK, true), [16 << 20, 32 << 20, 64 << 20, 64 << 20, 16 << 20]);
        assert_eq!(
            pool_heaps(SMALL_BLOCK, true),
            [8 << 20, 16 << 20, 32 << 20, 32 << 20, 8 << 20]
        );
        // Whole at the default 64 KiB placement and at 4 KiB, so a heap
        // is never part of a piece at either alignment.
        for block in [BLOCK, SMALL_BLOCK] {
            assert!(block.is_multiple_of(64 << 10));
            assert!(block.is_multiple_of(4 << 10));
        }
    }

    #[test]
    fn the_classes_heaps_sum_to_the_three_pools_before() {
        for block in [SMALL_BLOCK, BLOCK] {
            let heaps = pool_heaps(block, true);
            assert_eq!(heaps.iter().sum::<u64>(), 3 * block);
            // At least eight and four of a class's largest textures to its
            // heap, and 64 of the 4 KiB pool's largest (128 KiB), so a heap
            // is never mostly one texture.
            assert!(heaps[0] >= 8 * CLASS_MAX[0]);
            assert!(heaps[1] >= 4 * CLASS_MAX[1]);
            assert!(heaps[4] >= 64 * (128 << 10));
            assert_eq!(pool_heaps(block, false), [block; POOLS]);
        }
    }

    #[test]
    fn the_fill_line_rounds_down_and_never_releases_more_than_were_made() {
        let f = Fill {
            heaps: 2,
            bytes: (2 << 20) - 1,
            free: (1 << 20) - 1,
            hole: (1 << 10) - 1,
            low_bytes: (3 << 20) - 1,
            low_free: 1,
            made: 1,
            ..Fill::default()
        };
        let line = fill_line(&[f, Fill::default(), Fill::default(), Fill::default(), Fill::default()]);
        // MB and KB figures are whole units taken down, and made less
        // held saturates at none released rather than wrapping.
        assert!(line.starts_with(
            "textures to 1 MB 2 heaps 1 MB, 0 free [empty 0, to 25% 0, to 50% 0, fuller 0], largest hole in a used heap \
             0 KB, to 25% hold 2 MB (0 free), made 1 released 0;"
        ), "{line}");
    }
}
