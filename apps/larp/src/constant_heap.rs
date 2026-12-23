//! The title's heap of constants (`larp_game::hooks::ConstantHeap`): how full
//! it gets, and memory for what no longer fits.
//!
//! The constant blocks of materials and drawables, and their texture-index
//! tables, lie in one 18 MiB heap in the title's first graphics arena. A
//! block lives as long as its owner keeps it, not for a frame: the heap is
//! never reset, and a block given back is free three flips later. The title's
//! allocator has no failure: with no run of free units long enough it marks
//! the whole heap taken, writes far past its bitmap and hands out the
//! address 16 bytes before the heap, through which its callers write; with
//! every unit taken it reads far past the bitmap instead. ravana found this
//! (54878f46: a far camera with a narrow view, then freezes of seconds and a
//! lost device); the code here is our own.
//!
//! [`install`] places a count at the title's once-a-frame release of blocks,
//! which says at most once a minute how full the heap got ([`Fill`]). With
//! [`OVERFLOW`] it also makes the two places where the allocator finds no
//! room ask [`overflow_block`], and takes the overflow's blocks back where
//! the title frees them ([`block_freed`]). The allocator's own path has no
//! instruction more.
//!
//! The overflow needs no memory of its own. The arena is made larger than
//! what the title lays out in it, some 9 MiB of 47: the rest is mapped, lies
//! in the graphics heap's one buffer on the card and is fed like the heap
//! itself (`larp_gpu` `heapfeed`), and nothing uses it ([`spare`]).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use larp_game::hooks::{ConstantHeap, RecordRoom};

/// `LARP_CONSTANT_HEAP_OVERFLOW`: the full heap has its overflow unless `0`;
/// `test` also cuts the title's heap to an eighth, so that it runs full (a
/// half was never three quarters full in a city street). Seen in the game so:
/// 62,000 blocks in the overflow in four minutes, none without room, the
/// picture as without it.
const OVERFLOW: &str = "LARP_CONSTANT_HEAP_OVERFLOW";

/// The heap's unit, in bytes.
const UNIT: usize = 16;
/// The end of the overflow, kept as memory anything may be written to: what a
/// block gets once the overflow is full too. No block the title asks for is
/// longer (a 16-bit size, or four bytes for each of 255 textures).
const SPILL: usize = 64 << 10;
/// An overflow smaller than this is none.
const LEAST: usize = 1 << 20;

/// The heap is spoken of from this share of it taken on, in percent.
const SAID_FROM: usize = 75;
const SAID_EVERY: Duration = Duration::from_secs(60);
/// And however little of it is taken, this often: a player's log then says how
/// far from full it was.
const SAID_ANYWAY: Duration = Duration::from_secs(120);

/// The build's table and the image's base, once a hook is placed.
static TITLE: OnceLock<(ConstantHeap, RecordRoom, usize)> = OnceLock::new();
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static FREE: AtomicUsize = AtomicUsize::new(0);
static ROOM: Mutex<Room> = Mutex::new(Room::Unknown);
/// Blocks given from the overflow, and those it had no room for.
static GIVEN: AtomicU64 = AtomicU64::new(0);
static SPILLED: AtomicU64 = AtomicU64::new(0);
static FILL: Mutex<Fill> = Mutex::new(Fill::new());

/// The overflow, looked for at the first block it is asked for.
enum Room {
    Unknown,
    /// The arena is not laid out as the table says.
    Missing,
    Here(Units),
}

fn room() -> MutexGuard<'static, Room> {
    ROOM.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Units of [`UNIT`] bytes from `start`, a bit for each, set while taken.
struct Units {
    start: usize,
    count: usize,
    taken: Vec<u64>,
    /// Where the next search begins: after the last run given.
    next: usize,
    in_use: usize,
    most: usize,
}

impl Units {
    fn new(start: usize, bytes: usize) -> Self {
        let count = bytes / UNIT;
        Units { start, count, taken: vec![0; count.div_ceil(64)], next: 0, in_use: 0, most: 0 }
    }

    /// The address of `n` free units in a row, now taken.
    fn take(&mut self, n: usize) -> Option<usize> {
        if n == 0 || n > self.count {
            return None;
        }
        let at = self.free_run(self.next, n).or_else(|| self.free_run(0, n))?;
        for unit in at..at + n {
            self.taken[unit / 64] |= 1 << (unit % 64);
        }
        self.next = at + n;
        self.in_use += n;
        self.most = self.most.max(self.in_use);
        Some(self.start + at * UNIT)
    }

    /// The first run of `n` free units at or after `from`. Each step looks for
    /// the last unit taken in the run's place and goes on behind it.
    fn free_run(&self, from: usize, n: usize) -> Option<usize> {
        let mut at = from;
        while at + n <= self.count {
            if self.taken[at / 64] == u64::MAX {
                at = (at / 64 + 1) * 64;
                continue;
            }
            match self.last_taken(at, at + n) {
                None => return Some(at),
                Some(unit) => at = unit + 1,
            }
        }
        None
    }

    fn last_taken(&self, from: usize, to: usize) -> Option<usize> {
        let (first, last) = (from / 64, (to - 1) / 64);
        (first..=last).rev().find_map(|word| {
            let mut bits = self.taken[word];
            if word == first {
                bits &= u64::MAX << (from % 64);
            }
            if word == last {
                bits &= u64::MAX >> (63 - (to - 1) % 64);
            }
            (bits != 0).then(|| word * 64 + 63 - bits.leading_zeros() as usize)
        })
    }

    fn holds(&self, block: usize) -> bool {
        block.wrapping_sub(self.start) < self.count * UNIT
    }

    /// Gives `n` units from `block` back; one that is free already stays so.
    fn give_back(&mut self, block: usize, n: usize) {
        let first = (block - self.start) / UNIT;
        for unit in first..first.saturating_add(n).min(self.count) {
            let bit = 1 << (unit % 64);
            if self.taken[unit / 64] & bit != 0 {
                self.taken[unit / 64] &= !bit;
                self.in_use -= 1;
            }
        }
    }
}

/// The part of the arena `[arena, arena + arena_bytes)` behind the last thing
/// the title lays out in it, the `records_bytes` at `records`, from a page's
/// start: its address and bytes. `None` where the arena is not laid out so
/// (`heap_end` lies before the records) or little is left.
fn spare(heap_end: usize, records: usize, records_bytes: usize, arena: usize, arena_bytes: usize) -> Option<(usize, usize)> {
    let end = arena.checked_add(arena_bytes)?;
    let start = records.checked_add(records_bytes)?.checked_next_multiple_of(64 << 10)?;
    let known = arena != 0 && arena < heap_end && heap_end <= records && records_bytes != 0;
    let bytes = end.checked_sub(start)?;
    (known && bytes >= LEAST).then_some((start, bytes))
}

/// # Safety
/// `at` is a global of the mapped image, a `T` that any bits make.
unsafe fn global<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's.
    unsafe { (at as *const T).read_volatile() }
}

/// The heap's address and bytes.
fn heap(t: &ConstantHeap, image: usize) -> (usize, usize) {
    // SAFETY: globals of the image the table is for.
    unsafe { (global(image + t.start), global(image + t.bytes)) }
}

/// Where the title's allocator found no room for `units`: a block of the
/// overflow. With that full too, its last [`SPILL`] bytes: the block's
/// constants may then be another's, but the memory is there to write and for
/// the card to read. Never fails.
extern "system" fn overflow_block(units: u32) -> usize {
    let Some((t, records, image)) = TITLE.get() else {
        // (The hook that calls this is placed after the table is set.)
        std::process::abort();
    };
    let units = units as usize;
    let mut room = room();
    if let Room::Unknown = *room {
        let (start, bytes) = heap(t, *image);
        // SAFETY: globals of the image, written before the heap's first use.
        let spare = unsafe {
            spare(
                start + bytes,
                global(image + records.records),
                global::<u32>(image + records.bytes) as usize,
                global(image + records.arena),
                global(image + records.arena_bytes),
            )
        };
        *room = match spare {
            Some((start, bytes)) => {
                tracing::warn!(
                    "constant heap: full; further blocks go to {} KB of its arena that the title leaves unused ({OVERFLOW})",
                    bytes >> 10
                );
                Room::Here(Units::new(start, bytes - SPILL))
            }
            None => {
                tracing::warn!("constant heap: full, and its arena has no unused end; constants will be wrong ({OVERFLOW})");
                Room::Missing
            }
        };
    }
    if let Room::Here(free) = &mut *room {
        if let Some(block) = free.take(units) {
            GIVEN.fetch_add(1, Ordering::Relaxed);
            return block;
        }
        SPILLED.fetch_add(1, Ordering::Relaxed);
        if units * UNIT <= SPILL {
            return free.start + free.count * UNIT;
        }
    }
    // Memory of the heap's own, which other blocks have.
    heap(t, *image).0
}

/// The units the title's free counts for `bytes` rounded up to `unit`.
fn units_freed(bytes: usize, unit: usize) -> usize {
    let rounded = bytes.wrapping_add(unit).wrapping_sub(1) & unit.wrapping_neg();
    let units = (rounded.wrapping_add(UNIT - 1) >> 4) as i32;
    usize::try_from(units).unwrap_or(0)
}

/// In place of the title's free: a block of the heap goes to it as before, one
/// of the overflow comes back here. For any other (the overflow's end) the
/// title's would set bits past its bitmap: nothing.
extern "system" fn block_freed(block: usize, bytes: usize, unit: usize) {
    let Some((t, _, image)) = TITLE.get() else { return };
    let (start, length) = heap(t, *image);
    if block.wrapping_sub(start) < length {
        // SAFETY: the function as it was, stored before the detour was placed.
        let original: extern "system" fn(usize, usize, usize) = unsafe { std::mem::transmute(FREE.load(Ordering::Acquire)) };
        return original(block, bytes, unit);
    }
    if let Room::Here(free) = &mut *room()
        && free.holds(block)
    {
        free.give_back(block, units_freed(bytes, unit));
    }
}

/// How full the heap got since the last line said.
struct Fill {
    most: usize,
    said: Option<Instant>,
    /// When the first frame was noted.
    began: Option<Instant>,
    /// Blocks the overflow had given and had no room for, at that line.
    given: u64,
    spilled: u64,
}

impl Fill {
    const fn new() -> Self {
        Fill { most: 0, said: None, began: None, given: 0, spilled: 0 }
    }

    /// Notes `taken` of `units` at `now`; a line where one is due: from
    /// [`SAID_FROM`] percent on, or with the overflow used, and not within
    /// [`SAID_EVERY`] of the last; [`SAID_ANYWAY`] after the last in any case.
    fn note(&mut self, taken: usize, units: usize, given: u64, spilled: u64, now: Instant) -> Option<String> {
        self.most = self.most.max(taken);
        let (beside, lost) = (given - self.given, spilled - self.spilled);
        let began = *self.began.get_or_insert(now);
        let anyway = now.duration_since(self.said.unwrap_or(began)) >= SAID_ANYWAY;
        let due = self.said.is_none_or(|said| now.duration_since(said) >= SAID_EVERY);
        if !anyway && (!due || (self.most * 100 < units * SAID_FROM && beside + lost == 0)) {
            return None;
        }
        let mb = |units: usize| (units * UNIT) as f64 / f64::from(1 << 20);
        let mut line = format!(
            "constant heap: at most {:.1} of its {:.1} MB taken in a frame since the last line ({} %)",
            mb(self.most),
            mb(units),
            self.most * 100 / units.max(1)
        );
        if beside + lost != 0 {
            line.push_str(&format!("; {beside} blocks put in the overflow, {lost} for which it had no room"));
        }
        *self = Fill { most: 0, said: Some(now), began: self.began, given, spilled };
        Some(line)
    }
}

/// The bits set in the `words` 32-bit words at `bitmap`, which other threads
/// may change meanwhile.
///
/// # Safety
/// The words are mapped, and the processor has `popcnt` (the title needs a
/// newer one).
#[target_feature(enable = "popcnt")]
unsafe fn bits_set(bitmap: usize, words: usize) -> usize {
    use std::sync::atomic::AtomicU32;
    // SAFETY: the caller's; only read, as atomics.
    let words = unsafe { std::slice::from_raw_parts(bitmap as *const AtomicU32, words) };
    // SAFETY: two of the title's 32-bit words read as one of 64.
    let (head, body, tail) = unsafe { words.align_to::<AtomicU64>() };
    let ends: u32 = head.iter().chain(tail).map(|w| w.load(Ordering::Relaxed).count_ones()).sum();
    ends as usize + body.iter().map(|w| w.load(Ordering::Relaxed).count_ones() as usize).sum::<usize>()
}

/// In place of the title's once-a-frame release of the blocks given back three
/// flips ago: ahead of it the heap is as full as it gets in the frame.
extern "system" fn releasing() {
    if let Some((t, _, image)) = TITLE.get() {
        // SAFETY: globals of the image the table is for; the bitmap, which the
        // title makes once, is read only when there.
        let taken = unsafe {
            let (bitmap, words): (usize, u32) = (global(image + t.bitmap), global(image + t.bitmap_words));
            let units = global::<u32>(image + t.units) as usize;
            let counts = bitmap != 0 && std::arch::is_x86_feature_detected!("popcnt");
            counts.then(|| (units.saturating_sub(bits_set(bitmap, words as usize)), units))
        };
        if let Some((taken, units)) = taken {
            let (given, spilled) = (GIVEN.load(Ordering::Relaxed), SPILLED.load(Ordering::Relaxed));
            let line = FILL.lock().unwrap_or_else(PoisonError::into_inner).note(taken, units, given, spilled, Instant::now());
            if let Some(line) = line {
                tracing::info!("{line}");
            }
        }
    }
    // SAFETY: the function as it was, stored before the detour was placed.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    original();
}

/// What stands at the allocator's failure ([`ConstantHeap::no_run`]), called
/// there with the seven registers it saved still on the stack, the units
/// asked for in `edx` and the place for the block in `rcx`: asks
/// [`overflow_block`], and leaves through the allocator's own end with the
/// block in `rax`. The return address is not returned to; its slot and 24
/// bytes more are the called function's shadow space. `rbx` is free: the end
/// takes the caller's back from the stack.
fn no_run_stub(ask: usize, end: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0x89, 0xCB]; // mov rbx, rcx
    code.extend([0x89, 0xD1]); // mov ecx, edx
    code.extend([0x48, 0x83, 0xEC, 0x18]); // sub rsp, 18h
    code.extend([0x48, 0xB8]); // mov rax, ask
    code.extend((ask as u64).to_le_bytes());
    code.extend([0xFF, 0xD0]); // call rax
    code.extend([0x48, 0x83, 0xC4, 0x20]); // add rsp, 20h
    code.extend([0x48, 0x89, 0xD9]); // mov rcx, rbx
    code.extend([0xFF, 0x25, 0, 0, 0, 0]); // jmp [rip]
    code.extend((end as u64).to_le_bytes());
    code
}

/// The jump at [`ConstantHeap::all_taken`] to [`ConstantHeap::no_run`], `int3`
/// behind it.
fn to_no_run(t: &ConstantHeap) -> Option<[u8; 8]> {
    let mut code = [0xCC; 8];
    code[0] = 0xEB;
    code[1] = i8::try_from(t.no_run as i64 - (t.all_taken as i64 + 2)).ok()?.to_le_bytes()[0];
    Some(code)
}

/// Whether there is an overflow ([`OVERFLOW`]), and whether with a small heap.
fn asked(value: Option<&str>) -> (bool, bool) {
    match value.map(str::trim) {
        Some("0") => (false, false),
        Some(v) if v.eq_ignore_ascii_case("test") => (true, true),
        _ => (true, false),
    }
}

/// Whether the title's heap is cut to an eighth when it is laid out.
static SMALL: AtomicBool = AtomicBool::new(false);

/// Places the count, and with [`OVERFLOW`] the overflow, in the image at
/// `base`, if it is a build we have the places for. Before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let hooks = larp_game::hooks::hooks(blake3_hex);
    let Some((t, room)) = hooks.and_then(|h| Some((h.constant_heap?, h.heap_events.as_ref()?.record_pool.room))) else {
        tracing::debug!("hook: none for this build (constant heap)");
        return;
    };
    let (overflow, small) = asked(std::env::var(OVERFLOW).ok().as_deref());
    // SAFETY: the table is for this exact image (its hash), mapped at `base`,
    // and no title code runs yet.
    match unsafe { place(&t, room, base, overflow) } {
        Ok(()) if overflow => {
            SMALL.store(small, Ordering::Relaxed);
            tracing::info!("hook: the constant heap has an overflow ({OVERFLOW}{})", if small { "=test: the heap is cut to an eighth" } else { "" });
        }
        Ok(()) => {}
        Err(e) => tracing::warn!("hook: constant heap: {e}"),
    }
}

/// # Safety
/// `t` is the table of the image at `base`, none of whose code runs yet.
unsafe fn place(t: &ConstantHeap, room: RecordRoom, base: usize, overflow: bool) -> Result<(), String> {
    let _ = TITLE.set((*t, room, base));
    // SAFETY (all): the caller's; each compares the title's bytes first.
    unsafe {
        let f = t.release;
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, releasing as *const () as usize, &RELEASE)
            .map_err(|e| format!("its fill is not counted: {e}"))?;
        if !overflow {
            return Ok(());
        }
        // All of the overflow's places before any is written.
        let places: [(usize, &[u8]); 4] =
            [(t.free.rva, t.free.entry), (t.all_taken, &t.all_taken_code), (t.no_run, &t.no_run_code), (t.end, &t.end_code)];
        if let Some((rva, _)) = places.iter().find(|(rva, code)| std::slice::from_raw_parts((base + rva) as *const u8, code.len()) != *code) {
            return Err(format!("no overflow: title+{rva:#x} is not the code the table names"));
        }
        let failed = |e: larp_loader::DetourError| format!("no overflow: {e}");
        // The free first: no block of the overflow is out before it is known there.
        let f = t.free;
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, block_freed as *const () as usize, &FREE).map_err(failed)?;
        let stub = no_run_stub(overflow_block as *const () as usize, base + t.end);
        larp_loader::call_stub(base + t.no_run, &t.no_run_code, &stub).map_err(failed)?;
        let jump = to_no_run(t).ok_or("no overflow: out of a short jump's reach")?;
        larp_loader::patch(base + t.all_taken, &t.all_taken_code, &jump).map_err(failed)
    }
}

/// The title has just made the heap, on this thread, and nothing has asked for
/// a block yet: with `LARP_CONSTANT_HEAP_OVERFLOW=test` it is told it is
/// an eighth as large.
pub fn laid_out() {
    let Some((t, _, image)) = TITLE.get().filter(|_| SMALL.load(Ordering::Relaxed)) else { return };
    // SAFETY: globals of the image, u32 each, which only the function that
    // just returned writes.
    unsafe {
        let words = global::<u32>(image + t.bitmap_words) / 8;
        ((image + t.bitmap_words) as *mut u32).write_volatile(words);
        ((image + t.units) as *mut u32).write_volatile(words * 32);
    }
}

#[cfg(test)]
#[path = "constant_heap/tests.rs"]
mod tests;
