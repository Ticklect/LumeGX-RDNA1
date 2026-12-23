//! The streamed textures' heaps compacted while the card is short of memory.
//!
//! A heap of `crate::texheap` goes back to the system only when nothing is
//! left in it. After a change of scene many hold a texture or two, and a
//! full 8 GB card has hundreds of MB free in them, which only a texture that
//! happens to fit can use, while the system moves what is past the budget
//! to the PC's memory (stutter, blurred textures). Here the textures left in
//! such heaps are moved into the free space of fuller ones, and the heaps
//! go back. `LARP_TEXHEAP_COMPACT` (`crate::cardmem::compacts`): on a small
//! card by default, and at work only while the card is short of memory
//! (`crate::cardmem::short`).
//!
//! **What is moved.** Each look ([`LOOK_FRAMES`]) reads the heaps' own
//! counts, not their pieces, and picks up to [`MOST_HEAPS`] heaps at most
//! half taken, emptiest first ([`choose`]): only while the pool has more
//! free space than new textures are to find there, only what fits the other
//! heaps' free space, and no heap that filled lately ([`Quiet`]). Then the
//! handles are gone through once, a few hundred at a time under their lock,
//! for the textures in those heaps. A heap is emptied only if every piece
//! in it is accounted for ([`Found::covers`]): a kept texture, which is
//! dropped, or a texture shown by handles that may move ([`movable`]). One
//! piece of another kind would keep the heap, and the moves be for nothing.
//!
//! **A move** is three steps, the second and third on the submitting thread,
//! each at most once a frame and for one batch ([`MOST_TEXTURES`],
//! [`MOST_BYTES`], [`MOST_SLOTS`]):
//! 1. A thread of its own makes the texture's twin in a fuller heap
//!    (`crate::texheap::relocate`; never in a new heap): the costly part,
//!    under no lock of the handles'.
//! 2. The copy of every subresource is queued with the handles' own
//!    ([`super::Op`]), on the graphics queue ahead of the submission's
//!    lists. Nothing shows the twin yet: slots, views and read-backs go on
//!    with the old texture.
//! 3. Once the copy runs before every list that can read a slot written now
//!    (`Hosted::copied_before_any_reader`), the handles are exchanged as at
//!    a level change ([`super::exchange`]), the store's texture is the twin
//!    too, and the slots showing the handles are made again at once: there is
//!    nothing to hold them for.
//!
//! Before 2 and 3 each texture is judged again under the handles' lock
//! ([`still`]): one released, exchanged, taken by another handle or given to
//! the title as an object meanwhile stays, and its twin goes. A handle's
//! texture never changes in place (a change has a texture of its own), so
//! the copy is the texture. The old one is let go as any other: slots,
//! staged views and queued copies hold it, and its piece is free after the
//! last submission that may read it (`crate::host::retire`).
//!
//! The way of going about it, a texture moved by the exchange its level
//! change uses, is from larp's `MrHumanRebel` branch (measured there on a
//! 6 GB card), and that the exchange belongs on the submitting thread behind
//! the copy is from vodka; both GPL-3.0-or-later.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{HANDLE, Mips, Name, Op, Record, exchange, handle_of, record_in, with_mips};
use crate::texevents::{Hosted, heap_key};
use crate::texheap::HeapFill;

/// Frames between two looks at the heaps, and after one that could move
/// nothing it chose.
const LOOK_FRAMES: u64 = 30;
const IDLE_FRAMES: u64 = 120;
/// Frames a heap is left alone after it filled by [`GROWN`] of its size.
const QUIET_FRAMES: u64 = 60;
const GROWN: u64 = 16;
/// Frames a moved texture stays at its place.
const STAY_FRAMES: u64 = 600;
/// Frames a heap that could not be emptied is left alone: the first time,
/// and at most (doubled each time).
const REFUSED_FRAMES: u64 = 120;
const REFUSED_MOST: u64 = 1920;
/// Heaps emptied by one plan.
const MOST_HEAPS: usize = 8;
/// A batch: textures, bytes, slots to make again. One texture past a bound
/// is a batch alone.
const MOST_TEXTURES: usize = 32;
const MOST_BYTES: u64 = 16 << 20;
const MOST_SLOTS: usize = 128;
/// Batches placed and not exchanged yet: what is on the card twice.
const MOST_BATCHES: usize = 4;
/// Handles, or kept textures, looked at under one hold of their lock.
const CHUNK: usize = 512;
/// Seconds between two info lines.
const LINE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// The choice.

/// When each heap last filled: the least it held since, and the frame.
#[derive(Default)]
struct Quiet(HashMap<u64, (u64, u64)>);

impl Quiet {
    /// The heaps of `pool` as they are in frame `frame`. One not seen before
    /// has just filled.
    fn note(&mut self, pool: u32, heaps: &[HeapFill], frame: u64) {
        let there: HashSet<u64> = heaps.iter().map(|h| heap_key(pool, h.id)).collect();
        self.0.retain(|key, _| *key >> 48 != u64::from(pool) || there.contains(key));
        for h in heaps {
            let (least, since) = self.0.entry(heap_key(pool, h.id)).or_insert((h.taken(), frame));
            if h.taken() > *least + h.size / GROWN {
                (*least, *since) = (h.taken(), frame);
            }
            *least = (*least).min(h.taken());
        }
    }

    fn quiet(&self, key: u64, frame: u64) -> bool {
        self.0.get(&key).is_some_and(|&(_, since)| since + QUIET_FRAMES <= frame)
    }
}

/// The free space a pool keeps, for the textures of the next frames: two
/// heaps and a sixteenth of its bytes.
fn slack(heaps: &[HeapFill]) -> u64 {
    let size = heaps.iter().map(|h| h.size).max().unwrap_or(0);
    2 * size + heaps.iter().map(|h| h.size).sum::<u64>() / 16
}

/// The heaps to empty, by number, emptiest first: at most half taken,
/// `may` be, while the pool keeps its [`slack`] and what they hold fits
/// three quarters of the free space of the fuller heaps left (that space
/// is in pieces). None unless two heaps can go.
fn choose(heaps: &[HeapFill], may: impl Fn(u64) -> bool) -> Vec<u64> {
    let slack = slack(heaps);
    let mut left: u64 = heaps.iter().map(|h| h.free).sum();
    let size = heaps.iter().map(|h| h.size).max().unwrap_or(0);
    if left < slack + 2 * size {
        return Vec::new();
    }
    let mut order: Vec<&HeapFill> = heaps.iter().filter(|h| h.pieces > 0).collect();
    order.sort_by_key(|h| h.taken());
    let mut room: u64 = order.iter().map(|h| h.free).sum();
    let mut need = 0;
    let mut chosen = Vec::new();
    for h in order {
        if chosen.len() == MOST_HEAPS || h.taken() > h.size / 2 {
            break;
        }
        // (Not a place for the textures of those after it either: they hold
        // more.)
        room -= h.free;
        if !may(h.id) {
            continue;
        }
        if left - h.size < slack || need + h.taken() > room / 4 * 3 {
            break;
        }
        left -= h.size;
        need += h.taken();
        chosen.push(h.id);
    }
    chosen
}

/// A batch being filled, by [`MOST_TEXTURES`], [`MOST_BYTES`] and
/// [`MOST_SLOTS`].
#[derive(Default)]
struct Filling {
    textures: usize,
    bytes: u64,
    slots: usize,
}

impl Filling {
    /// Whether a texture of `bytes` shown by `slots` slots still goes in.
    fn takes(&self, bytes: u64, slots: usize) -> bool {
        self.textures == 0
            || (self.textures < MOST_TEXTURES && self.bytes + bytes <= MOST_BYTES && self.slots + slots <= MOST_SLOTS)
    }

    fn add(&mut self, bytes: u64, slots: usize) {
        self.textures += 1;
        self.bytes += bytes;
        self.slots += slots;
    }
}

/// The heaps that could not be emptied: how often in a row, and until when
/// each is left alone.
#[derive(Default)]
struct Refused(HashMap<u64, (u32, u64)>);

impl Refused {
    fn add(&mut self, key: u64, frame: u64) {
        let (times, until) = self.0.entry(key).or_default();
        *until = frame + (REFUSED_FRAMES << (*times).min(8)).min(REFUSED_MOST);
        *times += 1;
    }

    fn may(&self, key: u64, frame: u64) -> bool {
        self.0.get(&key).is_none_or(|&(_, until)| until <= frame)
    }
}

// ---------------------------------------------------------------------------
// The textures of the heaps chosen.

/// A texture in a heap being emptied, with the handles that show it.
struct Texture {
    old: Arc<Hosted>,
    handles: Vec<u64>,
    name: Option<Name>,
}

/// What was found in one heap being emptied.
#[derive(Default)]
struct Found {
    textures: Vec<Texture>,
    /// The kept textures: when each was kept.
    kept: Vec<u64>,
    /// It holds a texture that may not move.
    fixed: bool,
}

impl Found {
    /// Whether what was found is all the heap's `pieces`.
    fn covers(&self, pieces: u64) -> bool {
        !self.fixed && (self.textures.len() + self.kept.len()) as u64 == pieces
    }
}

/// Whether a texture of `d` is copied whole by a copy of each of its
/// subresources, mip by slice: one sample, one plane, no target.
fn plain(d: &D3D12_RESOURCE_DESC) -> bool {
    d.SampleDesc.Count == 1
        && d.Flags.0 & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) == 0
        && !matches!(
            d.Format,
            DXGI_FORMAT_NV12
                | DXGI_FORMAT_NV11
                | DXGI_FORMAT_P010
                | DXGI_FORMAT_P016
                | DXGI_FORMAT_P208
                | DXGI_FORMAT_420_OPAQUE
                | DXGI_FORMAT_R24G8_TYPELESS
                | DXGI_FORMAT_D24_UNORM_S8_UINT
                | DXGI_FORMAT_R32G8X24_TYPELESS
                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        )
}

/// Its subresources ([`plain`]).
fn subresources(d: &D3D12_RESOURCE_DESC) -> u32 {
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    u32::from(d.MipLevels).max(1) * slices
}

/// Whether the texture `r` shows may move now: its content is on the card
/// ahead of every list sent, no change of the handle is open (its levels are
/// about to be another texture's), it did not move lately, and the title
/// has no hand on it but the handle.
fn movable(r: &Record, hosted: &Hosted, frame: u64) -> bool {
    r.changes.is_empty()
        && hosted.copied_before_any_reader()
        && hosted.moved().is_none_or(|at| at + STAY_FRAMES <= frame)
        && plain(hosted.desc())
        && r.loaded.as_ref().is_none_or(|l| l.sent && l.unsent.is_none() && !l.had_object)
}

/// The shown and the kept textures in the heaps `keys`. Goes through every
/// handle, [`CHUNK`] under each hold of their lock; which heap a texture lies
/// in is asked outside it, once in its life.
fn find(keys: &HashSet<u64>, frame: u64) -> HashMap<u64, Found> {
    let mut found: HashMap<u64, Found> = keys.iter().map(|&k| (k, Found::default())).collect();
    let passed = |h: &Hosted| h.heap_known().is_some_and(|k| k.is_none_or(|k| !keys.contains(&k)));
    let mut by_texture: HashMap<usize, (u64, usize)> = HashMap::new();
    let mut from = 0;
    loop {
        let (seen, end) = with_mips(|m| {
            let to = (from + CHUNK).min(m.slots.len());
            let seen: Vec<_> = (from..to)
                .filter_map(|i| {
                    let slot = &m.slots[i];
                    let r = slot.record.as_ref()?;
                    let (_, _, hosted) = r.shown.as_ref()?;
                    if passed(hosted) {
                        return None;
                    }
                    let handle = handle_of(i as u32, slot.generation);
                    Some((handle, hosted.clone(), r.shown_name, movable(r, hosted, frame)))
                })
                .collect();
            (seen, to == m.slots.len())
        });
        from += CHUNK;
        for (handle, hosted, name, may) in seen {
            let Some(heap) = hosted.heap() else { continue };
            let Some(f) = found.get_mut(&heap) else { continue };
            f.fixed |= !may;
            match by_texture.get(&(Arc::as_ptr(&hosted) as usize)) {
                Some(&(_, at)) => f.textures[at].handles.push(handle),
                None => {
                    by_texture.insert(Arc::as_ptr(&hosted) as usize, (heap, f.textures.len()));
                    f.textures.push(Texture { old: hosted, handles: vec![handle], name });
                }
            }
        }
        if end {
            break;
        }
    }
    let mut after = 0;
    loop {
        let (seen, last) = with_mips(|m| {
            let mut last = None;
            let mut seen = Vec::new();
            for (&since, name) in m.store.kept.range(after..).take(CHUNK) {
                last = Some(since);
                if let Some(s) = m.store.by_name.get(name)
                    && !passed(&s.hosted)
                {
                    seen.push((since, s.hosted.clone()));
                }
            }
            (seen, last)
        });
        for (since, hosted) in seen {
            if let Some(f) = hosted.heap().and_then(|h| found.get_mut(&h)) {
                f.kept.push(since);
            }
        }
        let Some(last) = last else { break };
        after = last + 1;
    }
    found
}

// ---------------------------------------------------------------------------
// The moves.

/// A texture on its way to another place.
struct Move {
    texture: Texture,
    twin: Arc<Hosted>,
}

struct Batch {
    moves: Vec<Move>,
    /// Its copies are queued.
    copied: bool,
}

/// The batches placed, oldest first, and their number (read at every
/// submission).
static BATCHES: Mutex<VecDeque<Batch>> = Mutex::new(VecDeque::new());
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// Whether every handle of `t` shows it still and no other user of the
/// store's texture came. Before the copy the handles' changes and objects
/// are judged too ([`movable`]); a change opened since then has a texture of
/// its own, and takes the levels it keeps from whichever the handle shows.
fn still(m: &mut Mips, t: &Texture, frame: u64, copied: bool) -> bool {
    let shown = t.handles.iter().all(|&handle| {
        record_in(&mut m.slots, handle).is_ok_and(|r| {
            r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &t.old))
                && r.shown_name == t.name
                && r.loaded.as_ref().is_none_or(|l| !l.had_object)
                && (copied || movable(r, &t.old, frame))
        })
    });
    shown
        && t.name.is_none_or(|name| {
            m.store.by_name.get(&name).is_some_and(|s| Arc::ptr_eq(&s.hosted, &t.old) && s.users as usize == t.handles.len())
        })
}

/// Step 2 for `moves`: the copies queued, and each twin named as sent with
/// them (an exchange at a handle that names none: `Host::mips_send` notes the
/// submission the copy goes ahead of, and finds no slot to make). Those that
/// may not move any more are returned.
fn copy(moves: &mut Vec<Move>, frame: u64) -> Vec<Move> {
    let (stay, gone) = with_mips(|m| std::mem::take(moves).into_iter().partition(|v: &Move| still(m, &v.texture, frame, false)));
    *moves = stay;
    let mut ops = Vec::with_capacity(moves.len() * 2);
    for v in moves.iter() {
        let all = (0..subresources(v.texture.old.desc())).map(|i| (i, i)).collect();
        ops.push(Op::Copy { from: v.texture.old.clone(), into: v.twin.clone(), subresources: all });
        ops.push(Op::Shows { handle: HANDLE, hosted: v.twin.clone() });
    }
    super::queue(ops);
    gone
}

/// Step 3: the handles and the store show the twins from now on. What was
/// moved, textures and bytes.
fn show(moves: &[Move], frame: u64) -> (u64, u64) {
    let (mut textures, mut bytes) = (0, 0);
    with_mips(|m| {
        for v in moves {
            if !still(m, &v.texture, frame, true) {
                continue;
            }
            for &handle in &v.texture.handles {
                let Ok(r) = record_in(&mut m.slots, handle) else { continue };
                let Some((first, shape, _)) = r.shown.clone() else { continue };
                exchange(handle, r, first, shape.clone(), v.twin.clone(), Vec::new());
                r.shown = Some((first, shape, v.twin.clone()));
            }
            if let Some(s) = v.texture.name.and_then(|name| m.store.by_name.get_mut(&name)) {
                s.hosted = v.twin.clone();
            }
            textures += 1;
            bytes += v.twin.bytes().unwrap_or(0);
        }
    });
    (textures, bytes)
}

/// The submitting thread's part, at every submission before the handles' ops
/// are taken: once a frame one batch shown and one copied, and the thread
/// that places them woken where it has something to do.
pub(super) fn submission() {
    let Some(worker) = worker() else { return };
    let frame = clock();
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    if LAST.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    if WAITING.load(Ordering::Acquire) > 0 {
        let began = Instant::now();
        if step(frame) {
            worker.unpark();
        }
        let us = began.elapsed().as_micros() as u64;
        STEPS[0].fetch_add(1, Ordering::Relaxed);
        STEPS[1].fetch_add(us, Ordering::Relaxed);
        STEPS[2].fetch_max(us, Ordering::Relaxed);
    }
    if !BUSY.load(Ordering::Acquire) && NEXT.load(Ordering::Relaxed) <= frame {
        if short() {
            BUSY.store(true, Ordering::Release);
            worker.unpark();
        } else {
            NEXT.store(frame + LOOK_FRAMES, Ordering::Relaxed);
        }
    }
}

/// [`submission`]'s work on the batches. Whether one is done with.
fn step(frame: u64) -> bool {
    let mut gone = Vec::new();
    let mut done = None;
    {
        let mut batches = BATCHES.lock().unwrap_or_else(|e| e.into_inner());
        if batches.front().is_some_and(|b| b.copied && b.moves.iter().all(|v| v.twin.copied_before_any_reader())) {
            done = batches.pop_front();
            WAITING.store(batches.len(), Ordering::Release);
        }
        if let Some(b) = batches.iter_mut().find(|b| !b.copied) {
            gone = copy(&mut b.moves, frame);
            b.copied = true;
        }
    }
    let mut stayed = gone.len() as u64;
    if let Some(b) = &done {
        let (textures, bytes) = show(&b.moves, frame);
        MOVED[0].fetch_add(textures, Ordering::Relaxed);
        MOVED[1].fetch_add(bytes, Ordering::Relaxed);
        stayed += b.moves.len() as u64 - textures;
    }
    MOVED[2].fetch_add(stayed, Ordering::Relaxed);
    // (The textures of both go outside the locks.)
    done.is_some()
}

/// Textures moved, their bytes, and those placed that stayed after all.
static MOVED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// [`submission`]'s steps, their microseconds, and the longest.
static STEPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The thread has a look asked for or under way; the frame of the next.
static BUSY: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(0);

#[cfg(not(test))]
fn clock() -> u64 {
    crate::frame::current()
}
#[cfg(not(test))]
fn short() -> bool {
    crate::cardmem::short()
}
#[cfg(not(test))]
fn on(host: &crate::host::Host) -> bool {
    crate::cardmem::compacts(host)
}
#[cfg(test)]
use tests::{clock, on, short};

/// The thread that looks and places; none with `LARP_TEXHEAP_COMPACT` off.
fn worker() -> Option<&'static std::thread::Thread> {
    static WORKER: OnceLock<Option<std::thread::Thread>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let host = crate::host::host()?;
            if !on(host) {
                return None;
            }
            let made = std::thread::Builder::new().name("larp-tex-compact".into()).spawn(move || {
                larp_core::stack::commit();
                use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                // SAFETY: this thread's own handle.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let mut c = Compactor::default();
                loop {
                    while !BUSY.load(Ordering::Acquire) {
                        std::thread::park();
                    }
                    let next = c.round(host);
                    c.line();
                    NEXT.store(clock() + next, Ordering::Relaxed);
                    BUSY.store(false, Ordering::Release);
                }
            });
            match made {
                Ok(t) => Some(t.thread().clone()),
                Err(e) => {
                    tracing::warn!(error = %e, "streamed textures' heaps: no thread to compact them: they stay as they are");
                    None
                }
            }
        })
        .as_ref()
}

/// The placing thread's own state.
#[derive(Default)]
struct Compactor {
    quiet: Quiet,
    refused: Refused,
    /// Heaps emptied that may not have gone yet, and their size.
    leaving: BTreeMap<u64, u64>,
    since: Totals,
    said: Option<Instant>,
}

/// What was done since the start, beside [`MOVED`].
#[derive(Default, Clone, Copy)]
struct Totals {
    looks: u64,
    look_us: u64,
    placed: u64,
    place_us: u64,
    kept: u64,
    kept_bytes: u64,
    given_back: u64,
    given_back_bytes: u64,
    refused: u64,
    /// The pools' heaps, bytes and free bytes at the first plan since the
    /// last line; the line says what they are then.
    before: Option<[u64; 3]>,
}

/// The heaps of the pools that are compacted: their count, bytes and free
/// bytes.
fn pools() -> [u64; 3] {
    let mut sum = [0; 3];
    for h in crate::texheap::MOVABLE.iter().flat_map(|&p| crate::texheap::heaps(p)) {
        sum[0] += 1;
        sum[1] += h.size;
        sum[2] += h.free;
    }
    sum
}

impl Compactor {
    /// One look, and what it finds to do, to its end. The frames until the
    /// next.
    fn round(&mut self, host: &crate::host::Host) -> u64 {
        let _zone = larp_tracy::zone!("mips: a look at the textures' heaps");
        let began = Instant::now();
        let frame = clock();
        let mut keys = HashSet::new();
        let mut order = Vec::new();
        let mut heaps_now = Vec::new();
        for pool in crate::texheap::MOVABLE {
            let heaps = crate::texheap::heaps(pool);
            self.quiet.note(pool, &heaps, frame);
            let chosen = choose(&heaps, |id| {
                let key = heap_key(pool, id);
                self.quiet.quiet(key, frame) && self.refused.may(key, frame)
            });
            if !chosen.is_empty() {
                crate::texheap::sort(pool);
            }
            order.extend(chosen.into_iter().map(|id| heap_key(pool, id)));
            heaps_now.extend(heaps.iter().map(|h| heap_key(pool, h.id)));
        }
        self.leave(&heaps_now);
        self.since.looks += 1;
        if order.is_empty() {
            self.since.look_us += began.elapsed().as_micros() as u64;
            return LOOK_FRAMES;
        }
        keys.extend(order.iter().copied());
        let mut found = find(&keys, frame);
        // (After the search: a texture placed there meanwhile is one more
        // than was found.)
        let pieces: HashMap<u64, HeapFill> =
            crate::texheap::MOVABLE.iter().flat_map(|&p| crate::texheap::heaps(p).into_iter().map(move |h| (heap_key(p, h.id), h))).collect();
        self.since.look_us += began.elapsed().as_micros() as u64;
        let mut work = Vec::new();
        for key in order {
            let Some(heap) = pieces.get(&key) else { continue };
            let Some(f) = found.remove(&key).filter(|f| f.covers(heap.pieces)) else {
                self.refuse(key, frame);
                continue;
            };
            work.push((key, heap.size, f));
        }
        if work.is_empty() {
            return IDLE_FRAMES;
        }
        self.since.before.get_or_insert_with(pools);
        let avoid: Vec<u64> = work.iter().map(|(key, ..)| *key).collect();
        for (_, _, f) in &work {
            self.drop_kept(&f.kept, frame);
        }
        self.place(host, work, &avoid);
        // Until the last is shown, so that the next look sees where they
        // went.
        while WAITING.load(Ordering::Acquire) > 0 {
            std::thread::park_timeout(Duration::from_millis(100));
        }
        LOOK_FRAMES
    }

    /// Kept textures dropped: they would be moved only to be dropped next.
    fn drop_kept(&mut self, kept: &[u64], frame: u64) {
        for some in kept.chunks(64) {
            // (Dropped outside the lock.)
            let mut gone = Vec::with_capacity(some.len());
            with_mips(|m| {
                for since in some {
                    let hosted = m.store.kept.get(since).and_then(|n| m.store.by_name.get(n)).map(|s| s.hosted.clone());
                    if let Some(bytes) = m.store.drop_kept(*since, frame) {
                        self.since.kept += 1;
                        self.since.kept_bytes += bytes;
                        gone.extend(hosted);
                    }
                }
            });
        }
    }

    /// Step 1 for the textures of the heaps `work`, largest first in each
    /// heap, in batches as those before them are done with. `avoid`: the
    /// heaps being emptied, no place for any of them.
    fn place(&mut self, host: &crate::host::Host, work: Vec<(u64, u64, Found)>, avoid: &[u64]) {
        let mut batch = Vec::new();
        let mut filling = Filling::default();
        for (key, size, mut f) in work {
            let of_pool: Vec<u64> = avoid.iter().filter(|a| *a >> 48 == key >> 48).map(|a| a & ((1 << 48) - 1)).collect();
            f.textures.sort_by_key(|t| std::cmp::Reverse(t.old.bytes()));
            let mut whole = true;
            for t in f.textures {
                let bytes = t.old.bytes().unwrap_or(0);
                let slots = t.handles.iter().map(|&h| crate::texevents::slots_shown(h)).sum();
                if !filling.takes(bytes, slots) {
                    send(std::mem::take(&mut batch));
                    filling = Filling::default();
                }
                let began = Instant::now();
                let made = t.old.made().and_then(|old| crate::texheap::relocate(host, old, D3D12_RESOURCE_STATE_COPY_DEST, &of_pool));
                self.since.place_us += began.elapsed().as_micros() as u64;
                let Some((texture, bytes)) = made else {
                    whole = false;
                    break;
                };
                self.since.placed += 1;
                crate::host::name(&texture, || {
                    // SAFETY: a plain query of a live object.
                    let d = unsafe { texture.GetDesc() };
                    format!("texture {}x{} f{} flags {:#x} moved", d.Width, d.Height, d.Format.0, d.Flags.0)
                });
                let twin = t.old.moved_to(texture, bytes, clock());
                filling.add(bytes, slots);
                batch.push(Move { texture: t, twin });
            }
            if whole {
                self.leaving.insert(key, size);
            } else {
                self.refuse(key, clock());
            }
        }
        if !batch.is_empty() {
            send(batch);
        }
    }

    fn refuse(&mut self, key: u64, frame: u64) {
        self.refused.add(key, frame);
        self.since.refused += 1;
    }

    /// The heaps emptied that are not among those there `now` went back.
    /// One still there stays noted: it goes with its last texture.
    fn leave(&mut self, now: &[u64]) {
        let there: HashSet<u64> = now.iter().copied().collect();
        self.refused.0.retain(|key, _| there.contains(key));
        let since = &mut self.since;
        self.leaving.retain(|key, size| {
            let stays = there.contains(key);
            if !stays {
                since.given_back += 1;
                since.given_back_bytes += *size;
            }
            stays
        });
    }

    /// Says what was done, now and then, where there was something.
    fn line(&mut self) {
        if self.since.before.is_none() || self.said.is_some_and(|at| at.elapsed() < LINE) {
            return;
        }
        let Some(before) = self.since.before.take() else { return };
        self.said = Some(Instant::now());
        tracing::info!("{}", self.said_as(before, pools()));
    }

    fn said_as(&self, before: [u64; 3], now: [u64; 3]) -> String {
        let mb = |b: u64| b >> 20;
        let of = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let s = &self.since;
        let each = |us: u64, n: u64| us.checked_div(n).unwrap_or(0);
        format!(
            "streamed textures' heaps compacted (LARP_TEXHEAP_COMPACT): {} heaps {} MB ({} free) before, {} heaps {} MB \
             ({} free) now; since the start {} heaps ({} MB) given back, {} textures ({} MB) moved, {} kept ones ({} MB) \
             dropped, {} placed that stayed, {} heaps left as they were; {} looks of {} us, a place {} us, on the \
             submitting thread {} us a step, at most {} us",
            before[0],
            mb(before[1]),
            mb(before[2]),
            now[0],
            mb(now[1]),
            mb(now[2]),
            s.given_back,
            mb(s.given_back_bytes),
            of(&MOVED[0]),
            mb(of(&MOVED[1])),
            s.kept,
            mb(s.kept_bytes),
            of(&MOVED[2]),
            s.refused,
            s.looks,
            each(s.look_us, s.looks),
            each(s.place_us, s.placed),
            each(of(&STEPS[1]), of(&STEPS[0])),
            of(&STEPS[2]),
        )
    }
}

/// A batch for the submitting thread, once fewer than [`MOST_BATCHES`] wait
/// for it.
fn send(moves: Vec<Move>) {
    while WAITING.load(Ordering::Acquire) >= MOST_BATCHES {
        std::thread::park_timeout(Duration::from_millis(100));
    }
    let mut batches = BATCHES.lock().unwrap_or_else(|e| e.into_inner());
    batches.push_back(Batch { moves, copied: false });
    WAITING.store(batches.len(), Ordering::Release);
}

#[cfg(test)]
mod tests;
