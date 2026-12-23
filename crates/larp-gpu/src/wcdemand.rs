//! The title's write-combined heap, committed as it is used.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`,
//! the console's size for it) and its allocator hands out ranges of it;
//! an allocation that finds no room stops the title at a break. The
//! allocator keeps its books beside the heap, not in it, and takes and
//! frees through two entries of its class (`xmem_extheap_alloc_vfn`,
//! `xmem_extheap_free_vfn`).
//! Nothing of the title's needs a byte of the heap
//! outside a live allocation, and none relies on an allocation's memory
//! being cleared.
//!
//! So the heap is only reserved here ([`on_demand`], asked by
//! `XMemVirtualAlloc`), at a size no quality option reaches, and the two
//! entries are detoured: an allocation's pages are committed when the
//! allocator hands it out ([`allocated`]), and when it is freed the pages
//! no neighbour shares are given back ([`freeing`]). The process then
//! holds what the title has allocated, not the console's worst case.
//!
//! The pages are given back before the allocator hears of the free: until
//! then no other allocation can be handed their range, and one handed a
//! neighbouring range meanwhile commits its own pages again before its
//! caller has the address.
//!
//! On the console a freed range stays readable. A read or write of the
//! heap outside a live allocation (the title's after a free, or one of
//! ours of a buffer just released) faults here; the handler commits the
//! page and has the instruction run again, and the count is in the memory
//! line ([`figures`]).
//!
//! **At the first touch** (`LARP_WC_FIRST_TOUCH`). Much of the heap is render
//! targets and buffers that live on the card alone: no one touches their
//! title memory. On a PC with a small commit limit ([`SMALL_LIMIT`]) the
//! whole [`BLOCK`]s inside an allocation of [`LEAST`] or more are left
//! uncommitted when it is handed out, and committed one by one: by the same
//! handler at the first access from user code, and ahead of what the kernel
//! reads or writes there for us or the title, which faults nowhere
//! ([`touch`]). A page never touched holds zeros either way.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

/// The host's page.
const PAGE: usize = 4096;

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation and the protection its pages are committed with,
/// zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);
/// Live allocations by address: their lengths, and the bytes counted
/// committed at the hand-out (0: refused, [`freeing`] takes back no more).
static LIVE: Mutex<BTreeMap<usize, (usize, u64)>> = Mutex::new(BTreeMap::new());
/// What is committed at once of an allocation left uncommitted.
const BLOCK: usize = 256 << 10;
/// The least such an allocation is.
const LEAST: usize = 1 << 20;
/// The commit limit (memory and page file) under which it is done by itself.
const SMALL_LIMIT: u64 = 40 << 30;
/// The blocks the heap's reservation has at most.
const BLOCKS: usize = (4 << 30) / BLOCK;
/// By block of the reservation: left uncommitted at the hand-out, and
/// committed since.
static LEFT: [AtomicU64; BLOCKS / 64] = [const { AtomicU64::new(0) }; BLOCKS / 64];
static TOUCHED: [AtomicU64; BLOCKS / 64] = [const { AtomicU64::new(0) }; BLOCKS / 64];
/// Bytes left uncommitted now.
static UNTOUCHED: AtomicU64 = AtomicU64::new(0);
/// Whether large allocations are left uncommitted ([`reserved`]).
static FIRST_TOUCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bytes committed now and at most, pages committed by the handler, and
/// commits the host refused; then, since [`figures`] last took them, the
/// commits of [`allocated`], nanoseconds in them, the decommits of
/// [`freeing`] and nanoseconds in them (each under the live allocations'
/// lock, in every build).
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const COMMITS: usize = 4;
const COMMIT_NS: usize = 5;
const DECOMMITS: usize = 6;
const DECOMMIT_NS: usize = 7;
/// Frames presented when [`figures`] last took the per-frame counts.
static FIGURES_FRAME: AtomicU64 = AtomicU64::new(0);

/// The detours on the allocator's entries are in place for the allocator
/// object at `allocator`: from now on the heap's reservation is not
/// committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is the
/// heap's and is to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && crate::regions::is_wc_heap(kind, flags, protect)
}

/// The heap was reserved at `[base, base + len)`, its pages to be
/// committed with the host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + len, Relaxed);
    let switch = crate::caps::Switch::from_env_or("LARP_WC_FIRST_TOUCH", crate::caps::Switch::Auto);
    let limit = crate::commitmem::left_of()[1];
    let on = first_touch_for(switch, limit) && len <= BLOCKS * BLOCK && base.is_multiple_of(BLOCK);
    FIRST_TOUCH.store(on, Relaxed);
    tracing::info!(
        "write-combined heap: large allocations committed {} (LARP_WC_FIRST_TOUCH; a commit limit of {} MB)",
        if on { "at the first touch" } else { "when they are handed out" },
        limit >> 20
    );
    RANGE[0].store(base, Relaxed);
    install();
}

/// Whether large allocations are left uncommitted with `switch` and the
/// commit limit `limit` (0: not known).
fn first_touch_for(switch: crate::caps::Switch, limit: u64) -> bool {
    use crate::caps::Switch;
    match switch {
        Switch::Off => false,
        Switch::On => true,
        Switch::Auto => limit != 0 && limit < SMALL_LIMIT,
    }
}

/// The whole blocks inside `[from, to)` (from the reservation's start) that
/// an allocation there leaves uncommitted: none of a small one.
fn left_blocks(from: usize, to: usize) -> std::ops::Range<usize> {
    if to - from < LEAST {
        return 0..0;
    }
    from.div_ceil(BLOCK)..to / BLOCK
}

fn bit(map: &[AtomicU64], block: usize) -> bool {
    map[block / 64].load(Relaxed) & 1 << (block % 64) != 0
}

fn set(map: &[AtomicU64], block: usize) -> bool {
    map[block / 64].fetch_or(1 << (block % 64), Relaxed) & 1 << (block % 64) == 0
}

fn clear(map: &[AtomicU64], block: usize) -> bool {
    map[block / 64].fetch_and(!(1 << (block % 64)), Relaxed) & 1 << (block % 64) != 0
}

/// Commits `[from, to)` of the heap: whether it is.
fn commit(from: usize, to: usize) -> bool {
    // SAFETY: pages of the heap's reservation; committing a committed page
    // leaves it as it is.
    from >= to || !unsafe { VirtualAlloc(from as *const _, to - from, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null()
}

/// Commits block `block` of the reservation if it was left uncommitted and
/// is still: false if the system has no memory for it for as long as it is
/// asked. Called in a fault: takes no lock, allocates nothing.
fn commit_block(block: usize) -> bool {
    let at = RANGE[0].load(Relaxed) + block * BLOCK;
    let mut tries = 0;
    while !commit(at, at + BLOCK) {
        COUNTS[3].fetch_add(1, Relaxed);
        if !crate::shortmem::block_refused(BLOCK, tries) {
            return false;
        }
        tries += 1;
    }
    if set(&TOUCHED, block) {
        UNTOUCHED.fetch_sub(BLOCK as u64, Relaxed);
        let now = COUNTS[0].fetch_add(BLOCK as u64, Relaxed) + BLOCK as u64;
        COUNTS[1].fetch_max(now, Relaxed);
    }
    true
}

/// The kernel is about to read or write `[at, at + len)`, which faults
/// nowhere: what of it lies in blocks left uncommitted is committed.
pub fn touch(at: usize, len: usize) {
    if !FIRST_TOUCH.load(Relaxed) || len == 0 {
        return;
    }
    let base = RANGE[0].load(Relaxed);
    let (from, to) = (at.max(base), at.saturating_add(len).min(RANGE[1].load(Relaxed)));
    if base == 0 || from >= to {
        return;
    }
    for block in (from - base) / BLOCK..(to - base).div_ceil(BLOCK) {
        if bit(&LEFT, block) && !bit(&TOUCHED, block) {
            commit_block(block);
        }
    }
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(Relaxed);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

fn live() -> std::sync::MutexGuard<'static, BTreeMap<usize, (usize, u64)>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The allocator object `allocator` handed out `[at, at + len)`: its pages
/// are committed before the caller has the address.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let len = len.max(1);
    let (from, to) = (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let mut live = live();
    if let Some((_, counted)) = live.insert(at, (len, 0)) {
        // (Handed out twice: the first one's count goes.)
        COUNTS[0].fetch_sub(counted, Relaxed);
    }
    let started = std::time::Instant::now();
    let base = RANGE[0].load(Relaxed);
    let blocks = if FIRST_TOUCH.load(Relaxed) { left_blocks(from - base, to - base) } else { 0..0 };
    let left = blocks.len() * BLOCK;
    // The blocks left for the first touch, and what lies before and behind
    // them.
    let done = if blocks.is_empty() {
        commit(from, to)
    } else {
        blocks.clone().for_each(|b| {
            clear(&TOUCHED, b);
            set(&LEFT, b);
        });
        UNTOUCHED.fetch_add(left as u64, Relaxed);
        commit(from, base + blocks.start * BLOCK) & commit(base + blocks.end * BLOCK, to)
    };
    COUNTS[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[COMMITS].fetch_add(1, Relaxed);
    if !done {
        let error = std::io::Error::last_os_error();
        COUNTS[3].fetch_add(1, Relaxed);
        tracing::error!(at = format_args!("{at:#x}"), len, %error, "write-combined heap: an allocation's pages could not be committed");
        return;
    }
    let counted = (to - from - left) as u64;
    live.insert(at, (len, counted));
    let now = COUNTS[0].fetch_add(counted, Relaxed) + counted;
    COUNTS[1].fetch_max(now, Relaxed);
}

/// The allocator object `allocator` is about to free the allocation at
/// `at`: the pages no live neighbour shares are given back.
pub fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut live = live();
    let Some((len, counted)) = live.remove(&at) else {
        return;
    };
    let below = live.range(..at).next_back().map_or(0, |(&a, &(n, _))| a + n);
    let above = live.range(at..).next().map_or(usize::MAX, |(&a, _)| a);
    let from = (at & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let to = (at + len).next_multiple_of(PAGE).min(above & !(PAGE - 1));
    // What the commit counted and this does not give back stays counted
    // with the neighbours that share it: the figure is pages, not bytes
    // asked for, and a page two allocations share was counted by each.
    let (first, last) = (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let base = RANGE[0].load(Relaxed);
    let (mut untouched, mut touched) = (0, 0);
    if FIRST_TOUCH.load(Relaxed) {
        for block in left_blocks(first - base, last - base) {
            // (A fault that comes now is one outside a live allocation.)
            if clear(&LEFT, block) {
                *if clear(&TOUCHED, block) { &mut touched } else { &mut untouched } += BLOCK;
            }
        }
        UNTOUCHED.fetch_sub(untouched as u64, Relaxed);
    }
    COUNTS[0].fetch_sub(counted + touched as u64, Relaxed);
    if from < to {
        let started = std::time::Instant::now();
        // SAFETY: whole pages of the heap's reservation that no live
        // allocation reaches; the allocator has not freed the range yet,
        // so none is handed it meanwhile.
        unsafe { VirtualFree(from as *mut _, to - from, MEM_DECOMMIT) };
        COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[DECOMMITS].fetch_add(1, Relaxed);
    }
}

/// Bytes of the heap committed for live allocations now and at most (a
/// page two allocations share counted for each), pages the handler
/// committed for an access outside a live allocation, and commits the host
/// refused; then per frame since the last call, commits, milliseconds in
/// them, decommits and milliseconds in them. `None` while the heap is the
/// title's own commit.
pub(crate) fn figures() -> Option<([u64; 4], [f64; 4])> {
    if RANGE[0].load(Relaxed) == 0 {
        return None;
    }
    let now = crate::queue::presented();
    let frames = now.saturating_sub(FIGURES_FRAME.swap(now, Relaxed)).max(1) as f64;
    let per_frame = [COMMITS, COMMIT_NS, DECOMMITS, DECOMMIT_NS].map(|i| {
        let n = COUNTS[i].swap(0, Relaxed) as f64 / frames;
        if i == COMMIT_NS || i == DECOMMIT_NS { n / 1e6 } else { n }
    });
    Some((std::array::from_fn(|i| COUNTS[i].load(Relaxed)), per_frame))
}

/// Bytes of live allocations left uncommitted and not touched since.
pub(crate) fn untouched() -> u64 {
    UNTOUCHED.load(Relaxed)
}

/// Installs the handler for an access of the heap outside a live
/// allocation, once.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let block = (at - RANGE[0].load(Relaxed)) / BLOCK;
        if bit(&LEFT, block) {
            return if commit_block(block) { EXCEPTION_CONTINUE_EXECUTION } else { EXCEPTION_CONTINUE_SEARCH };
        }
        let page = at & !(PAGE - 1);
        // SAFETY: a page of the heap's reservation. No lock is taken: a
        // free giving the same page back at this moment leaves it to fault
        // once more.
        if unsafe { VirtualAlloc(page as *const _, PAGE, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if COUNTS[2].fetch_add(1, Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = what == 1,
                "write-combined heap: an access outside a live allocation, its page committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::Switch;

    const MB: usize = 1 << 20;

    #[test]
    fn by_itself_only_where_the_commit_limit_is_small() {
        let gb = |n: u64| n << 30;
        assert!(first_touch_for(Switch::Auto, gb(19)));
        assert!(first_touch_for(Switch::Auto, gb(35)));
        assert!(!first_touch_for(Switch::Auto, gb(48)));
        assert!(!first_touch_for(Switch::Auto, 0));
        assert!(!first_touch_for(Switch::Off, gb(19)));
        assert!(first_touch_for(Switch::On, gb(128)));
    }

    #[test]
    fn a_large_allocation_is_committed_where_it_is_touched_and_given_back_whole() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
        };
        const ALLOCATOR: usize = 0x1234;
        // SAFETY: a reservation of this test's.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 64 * MB, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let base_block = base.next_multiple_of(BLOCK);
        arm(ALLOCATOR);
        PROTECT.store(PAGE_READWRITE as usize, Relaxed);
        RANGE[1].store(base + 64 * MB, Relaxed);
        FIRST_TOUCH.store(true, Relaxed);
        RANGE[0].store(base_block, Relaxed);
        install();
        let committed = |from: usize, to: usize| {
            let (mut at, mut sum) = (from, 0);
            while at < to {
                // SAFETY: plain data the query fills in.
                let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: a sized out structure.
                unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
                let end = (info.BaseAddress as usize + info.RegionSize).min(to);
                if info.State == MEM_COMMIT {
                    sum += end - at;
                }
                at = end;
            }
            sum
        };
        // A small one is committed at once.
        let small = base_block + 32 * MB;
        allocated(ALLOCATOR, small, 700 << 10);
        assert_eq!(committed(small, small + MB), 700 << 10);
        // A large one, not on a block: its ends are, the rest is not.
        let (at, len) = (base_block + 3 * PAGE, 10 * MB);
        allocated(ALLOCATOR, at, len);
        let ends = len - 39 * BLOCK;
        assert_eq!(committed(at, at + len), ends);
        assert_eq!(untouched(), 39 * BLOCK as u64);
        // Read and written where it was left out: zeros, then what was put there.
        let there = (at + 5 * MB) as *mut u32;
        // SAFETY: inside the allocation; the handler commits it.
        unsafe {
            assert_eq!(there.read_volatile(), 0);
            there.write_volatile(7);
            assert_eq!(there.read_volatile(), 7);
        }
        assert_eq!(committed(at, at + len), ends + BLOCK);
        // The kernel's writes fault nowhere: committed ahead of them.
        touch(at + 7 * MB, BLOCK);
        assert_eq!(committed(at, at + len), ends + 3 * BLOCK);
        assert_eq!(COUNTS[0].load(Relaxed) as usize, (700 << 10) + ends + 3 * BLOCK);
        freeing(ALLOCATOR, at);
        assert_eq!(committed(at, at + len), 0);
        assert_eq!(untouched(), 0);
        freeing(ALLOCATOR, small);
        assert_eq!(COUNTS[0].load(Relaxed), 0);
        // One whose commit is refused (it reaches past the reservation) is
        // counted neither at the hand-out nor at its free.
        allocated(ALLOCATOR, base + 64 * MB - PAGE, 2 * PAGE);
        assert_eq!(COUNTS[0].load(Relaxed), 0);
        freeing(ALLOCATOR, base + 64 * MB - PAGE);
        assert_eq!(COUNTS[0].load(Relaxed), 0);
        RANGE[0].store(0, Relaxed);
        FIRST_TOUCH.store(false, Relaxed);
        super::ALLOCATOR.store(0, Relaxed);
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }
}
