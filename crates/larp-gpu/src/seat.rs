//! Which memory the alias pool really lies in on a nearly full card.
//!
//! The heap the title's targets lie in ([`crate::poolheap`]) is made again at
//! the title's frame reset, right after the old one went. Where it is larger
//! than what went and the card is full, it finds no room and is placed in the
//! PC's memory: the system moves nothing else out for it. Nothing says so:
//! the use counts it as the card's, and is even under the budget. Every pass
//! over the targets then goes through the bus (12 to 16 GB/s inside such a
//! heap against 400 on an RDNA 4 card; 280 ms a frame against 42 in play on
//! an RDNA 1 card of 8 GB), and it stays so until something else gives up as
//! much memory: at `D3D12_RESIDENCY_PRIORITY_HIGH` a pool made so was there
//! still after 8 s of use. Waiting before it is made changes nothing, nor
//! does evicting it and having it back.
//!
//! A card with room is no safe case: a pool of 857 MB went to the PC's memory
//! on that card with 1.5 GB of its budget free. So every heap of the pool is
//! ranked and asked about, and:
//! - **room first** ([`make_room`]): once the reset's old copies went, the
//!   streamed textures' heaps are evicted. The new pool, and the targets the
//!   title makes beside it, are made with that room. The first submission
//!   after brings the heaps back ([`entering`]);
//! - **ranked before it is placed** ([`make`]): the heap is made not
//!   resident, given the highest priority, then made resident. A pool of that
//!   priority the system also brings back by itself, in 3 to 5 s;
//! - **asked, not assumed** ([`Probe`]): the card copies some MB out of the
//!   new heap and times it against a buffer of its own memory and one of the
//!   PC's. A heap in the PC's memory is made once more, while nothing lies in
//!   it yet, with the streamed textures evicted if they were not. An earlier
//!   placement's heap is taken again only if it is not there ([`keeps`]). Where the two known ones are read alike, the check is blind: it
//!   says so, and nothing is made again or moved on its word;
//! - **looked at after** ([`Watch`]): once a second for a minute, by the same
//!   copy and by the frames' times against those before the reset. Twice bad
//!   in a row, the streamed textures are evicted again and the pool alone is
//!   used until the system has moved it back ([`draw_in`]: 0.3 to 2 s, and not
//!   every time: the reason to look before anything lies in the heap). A line
//!   says how it stands.
//!
//! **No list reads what is evicted.** Every submission of the layer's passes
//! [`entering`], which holds [`GATE`] shared while the lists are handed over
//! and first brings back what is away. Evicting takes the gate alone, then
//! waits until the layer's queues have run all they were given ([`drain`]);
//! if that takes too long nothing is evicted.
//!
//! Evicting for a new pool is after clancy's alias pool, which evicts the
//! heaps it lets go of; a priority given before the memory is made resident
//! after fatality. `LARP_POOL_SEAT=0`: none of this.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use crate::host::Host;

const MB: u64 = 1 << 20;

pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LARP_POOL_SEAT", "the alias pool kept in the card's memory over a frame reset")
}

fn on(host: &Host) -> bool {
    asked() && !host.caps.uma
}

/// Held shared while lists are handed to a queue, alone while heaps go away
/// or come back.
static GATE: RwLock<()> = RwLock::new(());
/// The heaps evicted now, and whether there are any.
static AWAY: Mutex<Vec<ID3D12Heap>> = Mutex::new(Vec::new());
static ANY_AWAY: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// To be held while lists are handed to a queue: what is away is resident
/// again when this returns, and nothing goes away while it is held.
pub(crate) fn entering() -> RwLockReadGuard<'static, ()> {
    loop {
        let gate = GATE.read().unwrap_or_else(|e| e.into_inner());
        if !ANY_AWAY.load(Ordering::Acquire) {
            return gate;
        }
        drop(gate);
        bring_back();
    }
}

fn pages(heaps: &[ID3D12Heap]) -> Vec<Option<ID3D12Pageable>> {
    heaps.iter().map(|h| h.cast().ok()).collect()
}

fn bytes(heaps: &[ID3D12Heap]) -> u64 {
    // SAFETY: plain queries on live heaps.
    heaps.iter().map(|h| unsafe { h.GetDesc() }.SizeInBytes).sum()
}

fn resident(device: &ID3D12Device, heaps: &[ID3D12Heap]) {
    if heaps.is_empty() {
        return;
    }
    let pages = pages(heaps);
    let start = Instant::now();
    // SAFETY: live heaps, each evicted once before.
    while let Err(e) = unsafe { device.MakeResident(&pages) } {
        // (A list that names one not resident loses the device: asked again until the system has
        // the memory, as nothing can run without them.)
        // SAFETY: a plain query.
        let lost = unsafe { device.GetDeviceRemovedReason() }.is_err();
        if lost || start.elapsed() > Duration::from_secs(10) {
            tracing::error!(error = %e, mb = bytes(heaps) >> 20, "card memory: evicted heaps could not be made resident again");
            return;
        }
        crate::shortmem::give_back(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn bring_back() {
    let _gate = GATE.write().unwrap_or_else(|e| e.into_inner());
    let heaps = std::mem::take(&mut *lock(&AWAY));
    if let Some(host) = crate::host::host() {
        let start = Instant::now();
        resident(&host.device, &heaps);
        if !heaps.is_empty() {
            tracing::info!(
                "card memory: {} heaps of streamed textures, {} MB, resident again in {} ms",
                heaps.len(),
                bytes(&heaps) / MB,
                start.elapsed().as_millis()
            );
        }
    }
    ANY_AWAY.store(false, Ordering::Release);
}

/// Evicts `heaps`, with the gate held alone and the queues drained. Whether they are away.
fn send_away(device: &ID3D12Device, heaps: Vec<ID3D12Heap>) -> bool {
    // SAFETY: live heaps that no list handed over still reads (the caller's drain).
    if heaps.is_empty() || unsafe { device.Evict(&pages(&heaps)) }.is_err() {
        return false;
    }
    lock(&AWAY).extend(heaps);
    ANY_AWAY.store(true, Ordering::Release);
    true
}

/// Whether the layer's queues have run all they were given, waited for up to `most` (a queue may
/// wait for a value the title has yet to signal). With the gate held alone.
fn drain(host: &Host, most: Duration) -> bool {
    static FENCE: Mutex<Option<(ID3D12Fence, u64)>> = Mutex::new(None);
    let mut fence = lock(&FENCE);
    let start = Instant::now();
    for queue in host.all_queues() {
        if fence.is_none() {
            // SAFETY: plain creation.
            *fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok().map(|f| (f, 0));
        }
        let Some((f, at)) = fence.as_mut() else { return false };
        *at += 1;
        // SAFETY: a live queue and fence.
        if unsafe { queue.Signal(&*f, *at) }.is_err() {
            return false;
        }
        // SAFETY: a plain query.
        while unsafe { f.GetCompletedValue() } < *at {
            if start.elapsed() > most {
                // (The signal is still to come: the next drain has a fence of its own. The queue
                // holds this one until then.)
                std::mem::forget(fence.take());
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    true
}

/// How long the queues are waited for before anything is evicted.
const DRAIN: Duration = Duration::from_millis(250);

/// Whether the pool the title makes next may find no room: `before` and `after` of the card's
/// memory in use as the old copies went, a pool a quarter larger than what went, and `target`.
fn needs_room(before: u64, after: u64, target: u64) -> bool {
    after + before.saturating_sub(after) / 4 * 5 > target
}

fn target(budget: u64) -> u64 {
    budget - budget / 16
}

/// At the title's frame reset, its old copies gone (`crate::poolheap::pool_reserved`; the card has
/// run what it was sent): the streamed textures' heaps go away if the new pool may need the room.
/// `before`: the card's memory in use before the old copies went.
pub(crate) fn make_room(before: u64) {
    let Some(host) = crate::host::host().filter(|h| on(h)) else { return };
    let Some([own, _]) = host.video_memory_groups() else { return };
    if own[0] == 0 || !needs_room(before, own[1], target(own[0])) {
        return;
    }
    let start = Instant::now();
    let (away, n, mb) = evict(host, crate::texheap::movable_heaps());
    tracing::info!(
        away,
        ms = start.elapsed().as_millis() as u64,
        "alias pool: {} MB of the card's {} MB in use as its new heap is to be made: {n} heaps of streamed textures, {mb} MB, \
         evicted until the next submission (LARP_POOL_SEAT)",
        own[1] / MB,
        own[0] / MB,
    );
}

/// `heaps` away until the next submission, unless some are already or the queues are busy too long:
/// whether they are, how many, their MB. Not with [`STATE`] held.
fn evict(host: &Host, heaps: Vec<ID3D12Heap>) -> (bool, usize, u64) {
    let (n, mb) = (heaps.len(), bytes(&heaps) / MB);
    let _gate = GATE.write().unwrap_or_else(|e| e.into_inner());
    let away = !ANY_AWAY.load(Ordering::Acquire) && drain(host, DRAIN) && send_away(&host.device, heaps);
    (away, n, mb)
}

/// A heap of the pool's, and a buffer over it for the probe to read (none where the host's heaps
/// hold no buffers beside textures).
struct Seat {
    heap: ID3D12Heap,
    over: Option<ID3D12Resource>,
}

impl Seat {
    fn new(host: &Host, heap: ID3D12Heap) -> Seat {
        let over = host.uav_buffer_from(&heap, 0, bytes(std::slice::from_ref(&heap)));
        Seat { heap, over }
    }
}

struct State {
    pool: Vec<Seat>,
    probe: Option<Probe>,
    watch: Watch,
}

static STATE: Mutex<State> = Mutex::new(State { pool: Vec::new(), probe: None, watch: Watch::NEW });

/// The title reserves its pool again: nothing here holds the old heaps, and the frames' times
/// from here on are held against those before.
pub(crate) fn pool_goes() {
    let mut state = lock(&STATE);
    if let Some(probe) = &mut state.probe {
        probe.wait(Duration::from_secs(1));
    }
    state.pool.clear();
    state.watch.reset(Instant::now());
}

/// The times a heap found in the PC's memory is made in all.
const MAKES: u32 = 3;

/// A heap of `desc` for the pool, ranked above the rest ([`crate::poolheap::stay_on_card`]) with
/// `high` and seen to be in the card's memory: some ms of the card's time.
pub(crate) fn make(host: &Host, desc: &D3D12_HEAP_DESC, high: bool) -> windows::core::Result<ID3D12Heap> {
    if on(host) {
        return make_seated(host, desc, high, true, &crate::texheap::movable_heaps);
    }
    let heap = create(host, desc)?;
    if high {
        crate::poolheap::stay_on_card(host, &heap);
    }
    Ok(heap)
}

fn create(host: &Host, desc: &D3D12_HEAP_DESC) -> windows::core::Result<ID3D12Heap> {
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    unsafe { host.device.CreateHeap(desc, &mut heap) }?;
    heap.ok_or_else(windows::core::Error::empty)
}

/// [`make`]: the first heap `ranked` before it is placed (the later ones always are), `movable` what
/// may be evicted for a second.
fn make_seated(
    host: &Host,
    desc: &D3D12_HEAP_DESC,
    high: bool,
    ranked: bool,
    movable: &dyn Fn() -> Vec<ID3D12Heap>,
) -> windows::core::Result<ID3D12Heap> {
    let start = Instant::now();
    let rank = |heap: ID3D12Heap| {
        if high {
            crate::poolheap::stay_on_card(host, &heap);
        }
        heap
    };
    let placed_ranked = || -> windows::core::Result<ID3D12Heap> {
        let desc = D3D12_HEAP_DESC { Flags: desc.Flags | D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT, ..*desc };
        let heap = rank(create(host, &desc)?);
        // SAFETY: a live heap.
        unsafe { host.device.MakeResident(&pages(std::slice::from_ref(&heap))) }?;
        Ok(heap)
    };
    let (mut makes, mut evicted) = (0, 0);
    let (seat, at, rates) = loop {
        makes += 1;
        let heap = if ranked || makes > 1 { placed_ranked() } else { create(host, desc).map(rank) };
        let seat = Seat::new(host, heap.or_else(|_| create(host, desc).map(rank))?);
        let (at, rates) = asked_about(host, &seat);
        if at != Some(false) || makes == MAKES {
            break (seat, at, rates);
        }
        // (Nothing lies in it yet.)
        drop(seat);
        if makes == 1 {
            let (away, _, mb) = evict(host, movable());
            evicted = if away { mb } else { 0 };
        }
    };
    tracing::info!(
        makes,
        evicted_mb = evicted,
        ms = start.elapsed().as_millis() as u64,
        "alias pool: its new heap of {} MB lies in {}{rates} (LARP_POOL_SEAT)",
        desc.SizeInBytes / MB,
        place(at),
    );
    let heap = seat.heap.clone();
    lock(&STATE).pool.push(seat);
    Ok(heap)
}

/// Where `seat` lies, asked until the check is awake, and the figures for a line.
fn asked_about(host: &Host, seat: &Seat) -> (Option<bool>, String) {
    let mut state = lock(&STATE);
    if state.probe.is_none() {
        state.probe = Probe::new(host);
    }
    let Some(probe) = &mut state.probe else { return (None, String::new()) };
    let at = probe.ask_awake(std::slice::from_ref(seat));
    (at, probe.rates())
}

/// Whether `heap`, of an earlier placement, may serve the pool again: not if it lies in the PC's
/// memory. If it may, it is looked at like a new one.
pub(crate) fn keeps(host: &Host, heap: &ID3D12Heap) -> bool {
    if !on(host) {
        return true;
    }
    let seat = Seat::new(host, heap.clone());
    let (at, rates) = asked_about(host, &seat);
    tracing::info!("alias pool: an earlier heap of {} MB lies in {}{rates} (LARP_POOL_SEAT)", bytes(&[heap.clone()]) / MB, place(at));
    if at == Some(false) {
        return false;
    }
    lock(&STATE).pool.push(seat);
    true
}

fn place(on_card: Option<bool>) -> &'static str {
    match on_card {
        Some(true) => "the card's memory",
        Some(false) => "the PC's memory",
        None => "memory it cannot tell",
    }
}

/// The longest [`draw_in`] goes on: a hitch, against minutes of frames many times longer.
const DRAW_IN: Duration = Duration::from_millis(1500);

/// With the streamed textures away and no other work on the card, the pool's heaps are used until
/// the system has moved them to the card's memory: the time that took, `None` if it did not or
/// the probe cannot tell (they are used all the same, for as long as the move takes at the most).
fn draw_in(pool: &[Seat], probe: &mut Probe) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < DRAW_IN {
        match probe.ask(pool) {
            Some(true) => return Some(start.elapsed()),
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    None
}

/// A frame was presented, `us` after the one before. On the presenting thread, no list being
/// handed over by it.
pub(crate) fn frame(us: u32) {
    let now = Instant::now();
    let mut held = lock(&STATE);
    let state = &mut *held;
    state.watch.frame(us);
    if !state.watch.due(now) || state.pool.is_empty() {
        // (Looked at for long enough: its 36 MB of the card's go.)
        if state.watch.next.is_none() && state.probe.as_ref().is_some_and(|p| p.wait(Duration::ZERO)) {
            state.probe = None;
        }
        return;
    }
    let Some(host) = crate::host::host().filter(|h| on(h)) else { return };
    let Some([own, _]) = host.video_memory_groups() else { return };
    let full = own[0] != 0 && own[1] > own[0] / 100 * 80;
    let mut on_card = None;
    if state.probe.is_none() {
        state.probe = Probe::new(host);
    }
    if let Some(probe) = &mut state.probe {
        on_card = probe.done();
        probe.send(&state.pool);
    }
    let median = state.watch.median();
    let act = state.watch.looked(now, on_card, full);
    let mut done = None;
    if act == Act::Seat {
        // (With the state let go: a settle waits for threads that may want it.)
        drop(held);
        let start = Instant::now();
        crate::host::settle_for_fence();
        let heaps = crate::texheap::movable_heaps();
        let mb = bytes(&heaps) / MB;
        let gate = GATE.write().unwrap_or_else(|e| e.into_inner());
        held = lock(&STATE);
        let state = &mut *held;
        if let Some(probe) = &mut state.probe
            && drain(host, DRAIN)
        {
            send_away(&host.device, heaps);
            done = Some((mb, draw_in(&state.pool, probe).is_some(), start.elapsed().as_millis()));
        }
        drop(gate);
        state.watch.seated(Instant::now(), done.is_some_and(|d| d.1));
    }
    let state = &mut *held;
    if act == Act::Nothing {
        return;
    }
    let bad = act == Act::Seat || !state.watch.good;
    let line = format!(
        "card memory: {:.0} s after the title's frame reset: {}: frames of {:.1} ms, {:.1} before it; the alias pool in {}{}; {} MB \
         in use of a budget of {} MB{}",
        state.watch.since(now),
        if bad { "slow" } else { "good" },
        median,
        state.watch.before,
        place(on_card),
        state.probe.as_ref().map_or(String::new(), Probe::rates),
        own[1] / MB,
        own[0] / MB,
        match (&act, done) {
            (Act::Seat, Some((mb, moved, ms))) => format!(
                "; with {mb} MB of streamed textures evicted for {ms} ms the pool {} (LARP_POOL_SEAT)",
                if moved { "is in the card's memory" } else { "was not seen to move there" }
            ),
            (Act::Seat, None) => "; the card was busy too long to move the pool".to_owned(),
            _ => String::new(),
        }
    );
    if bad {
        tracing::warn!("{line}");
    } else {
        tracing::info!("{line}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Nothing,
    /// How it stands is said.
    Say,
    /// The pool is seated again.
    Seat,
}

/// The frames held against those before a reset: when to look, what to do.
struct Watch {
    /// The last frames' times in us, of before the reset until one, then of after.
    last: VecDeque<u32>,
    from: Option<Instant>,
    next: Option<Instant>,
    /// When the next line is due.
    say: Option<Instant>,
    before: f64,
    on_card: Option<bool>,
    good: bool,
    bad: u32,
    seats: u32,
}

/// The frames a median is of.
const LAST: usize = 15;
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// How long after a reset it is looked at, and when the first line comes (frame generation is back
/// by then and has taken its memory, unless frames are slow).
const LOOK_FOR: Duration = Duration::from_secs(60);
const SAY_AFTER: Duration = Duration::from_secs(5);
/// The most times one reset's pool is seated again: each is a hitch of up to a second or two.
const SEATS: u32 = 3;

impl Watch {
    const NEW: Watch = Watch {
        last: VecDeque::new(),
        from: None,
        next: None,
        say: None,
        before: 0.0,
        on_card: None,
        good: true,
        bad: 0,
        seats: 0,
    };

    fn frame(&mut self, us: u32) {
        if self.last.len() == LAST {
            self.last.pop_front();
        }
        self.last.push_back(us);
    }

    /// In ms; 0 with no frame.
    fn median(&self) -> f64 {
        let mut last: Vec<u32> = self.last.iter().copied().collect();
        last.sort_unstable();
        last.get(last.len() / 2).map_or(0.0, |&us| f64::from(us) / 1e3)
    }

    fn reset(&mut self, now: Instant) {
        // (Two resets in a row: what counts is before the first.)
        let before = if self.from.is_some() && self.last.len() < LAST { self.before } else { self.median() };
        *self = Watch { before, from: Some(now), next: Some(now + LOOK_EVERY), say: Some(now + SAY_AFTER), ..Watch::NEW };
    }

    fn since(&self, now: Instant) -> f64 {
        self.from.map_or(0.0, |from| (now - from).as_secs_f64())
    }

    fn due(&self, now: Instant) -> bool {
        self.next.is_some_and(|next| now >= next)
    }

    /// Whether the frames are far longer than before the reset. (A dearer setting alone may double
    /// a frame.)
    fn slow(&self) -> bool {
        self.last.len() >= 5 && self.before > 0.0 && self.median() > (self.before * 2.5).max(self.before + 50.0)
    }

    /// A look: `on_card` whether the pool is in the card's memory, if asked; `full` whether the
    /// card's memory is nearly full.
    fn looked(&mut self, now: Instant, on_card: Option<bool>, full: bool) -> Act {
        let Some(from) = self.from else { return Act::Nothing };
        self.next = (now - from < LOOK_FOR).then(|| now + LOOK_EVERY);
        self.on_card = on_card.or(self.on_card);
        let bad = on_card == Some(false) || full && self.slow();
        self.bad = if bad { self.bad + 1 } else { 0 };
        self.good = !bad;
        // (With the pool on the card by the probe, or the probe blind, slow frames alone are the
        // reason: tried for once.)
        if self.bad >= 2 && self.seats < if on_card == Some(false) { SEATS } else { 1 } {
            return Act::Seat;
        }
        if self.say.is_some_and(|at| now >= at) {
            self.say = None;
            return Act::Say;
        }
        Act::Nothing
    }

    fn seated(&mut self, now: Instant, on_card: bool) {
        self.seats += 1;
        self.bad = 0;
        self.last.clear();
        self.next = Some(now + LOOK_EVERY);
        self.say = Some(now + SAY_AFTER);
        self.on_card = on_card.then_some(true);
    }
}

/// Copies out of the pool's heaps, timed by the card: whether each lies in its own memory.
///
/// A list of ours on a queue of ours reads [`SAMPLES`] pieces of each heap, spread over it, into a
/// small buffer; before that, as much out of a buffer of the card's memory, none of it twice (a
/// piece read again comes from the card's cache, five times faster), and some out of one of the PC's. The two known ones show what this card's copies can tell apart at that moment
/// ([`lies`]). What the bytes are does not matter, and nothing of the pool's is written.
struct Probe {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    sent: u64,
    /// The heaps the last list asked about; 0: none, or its answer was taken.
    asked: usize,
    times: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// Copied to.
    to: ID3D12Resource,
    /// Copied from as memory of the card's.
    own: ID3D12Resource,
    /// Copied from as memory of the PC's.
    pcs: ID3D12Resource,
    ticks: f64,
    /// The last answer in bytes a second: the card's memory, the PC's, the slowest heap.
    last: [f64; 3],
}
// SAFETY: D3D12 objects are free-threaded, and the state's lock is held to use them.
unsafe impl Send for Probe {}

const SAMPLES: u64 = 8;
/// As many are enough over the bus: half a millisecond.
const PCS_SAMPLES: u64 = 2;
const PIECE: u64 = 4 * MB;
/// The heaps a probe asks about at the most.
const HEAPS: usize = 4;

/// The timed groups before the heaps': the PC's memory, the card's.
const KNOWN: usize = 2;
/// How long a blind check is made again: the card's clocks are down after a second without work.
const AWAKE: Duration = Duration::from_millis(100);

/// Whether memory read at `rate` bytes a second is the card's, with the card's own read at `own` and
/// the PC's at `pcs`: the nearer of the two, by ratio. `None`, the check is blind, unless those two are
/// well apart (its own buffers lie in the PC's memory themselves, the card's clocks are down, or its
/// copies are no faster than the bus).
fn lies(rate: f64, own: f64, pcs: f64) -> Option<bool> {
    (own > pcs * 3.0).then(|| rate * rate > own * pcs)
}

impl Probe {
    fn new(host: &Host) -> Option<Probe> {
        Probe::with(host, D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() })
    }

    /// `own`: what its buffers of the card's memory are made in.
    fn with(host: &Host, own: D3D12_HEAP_PROPERTIES) -> Option<Probe> {
        let d = &host.device;
        let kind = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let small = |heap: D3D12_HEAP_PROPERTIES, flags, size: u64, state| -> windows::core::Result<ID3D12Resource> {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            unsafe { d.CreateCommittedResource(&heap, flags, &desc, state, None, &mut made) }?;
            made.ok_or_else(windows::core::Error::empty)
        };
        let made = || -> windows::core::Result<Probe> {
            // SAFETY: plain creation.
            unsafe {
                let queue: ID3D12CommandQueue = d.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
                let allocator: ID3D12CommandAllocator = d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.Close()?;
                let mut times: Option<ID3D12QueryHeap> = None;
                let count = 2 * (HEAPS + KNOWN) as u32;
                d.CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 },
                    &mut times,
                )?;
                // (Ranked before they are placed, as the pool's heap is: made plainly on a full card
                // they would lie in the PC's memory themselves.)
                let ranked = |size| -> windows::core::Result<ID3D12Resource> {
                    let one = small(own, D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT, size, D3D12_RESOURCE_STATE_COMMON)?;
                    crate::poolheap::stay_on_card(host, &one);
                    d.MakeResident(&[Some(one.cast()?)])?;
                    Ok(one)
                };
                Ok(Probe {
                    ticks: queue.GetTimestampFrequency()? as f64,
                    last: [0.0; 3],
                    queue,
                    allocator,
                    list,
                    fence: d.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    sent: 0,
                    asked: 0,
                    times: times.ok_or_else(windows::core::Error::empty)?,
                    back: small(kind(D3D12_HEAP_TYPE_READBACK), D3D12_HEAP_FLAG_NONE, u64::from(count) * 8, D3D12_RESOURCE_STATE_COPY_DEST)?,
                    to: ranked(PIECE)?,
                    own: ranked(SAMPLES * PIECE)?,
                    pcs: small(kind(D3D12_HEAP_TYPE_UPLOAD), D3D12_HEAP_FLAG_NONE, PIECE, D3D12_RESOURCE_STATE_GENERIC_READ)?,
                })
            }
        };
        made().inspect_err(|e| tracing::warn!(error = %e, "alias pool: where its heap lies cannot be asked")).ok()
    }

    /// Asks about `pool`; not while the last list still runs.
    fn send(&mut self, pool: &[Seat]) {
        if !self.wait(Duration::ZERO) {
            return;
        }
        let over: Vec<&ID3D12Resource> = pool.iter().filter_map(|s| s.over.as_ref()).take(HEAPS).collect();
        self.asked = 0;
        if over.is_empty() {
            return;
        }
        // SAFETY: the allocator's last list has run; live resources, ranges inside them; the pool's
        // heaps are resident until the caller has waited for this.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                self.allocator.Reset()?;
                self.list.Reset(&self.allocator, None)?;
                let timed = |n: usize, copies: &dyn Fn()| {
                    self.list.EndQuery(&self.times, D3D12_QUERY_TYPE_TIMESTAMP, 2 * n as u32);
                    copies();
                    self.list.EndQuery(&self.times, D3D12_QUERY_TYPE_TIMESTAMP, 2 * n as u32 + 1);
                };
                timed(0, &|| {
                    for _ in 0..PCS_SAMPLES {
                        self.list.CopyBufferRegion(&self.to, 0, &self.pcs, 0, PIECE);
                    }
                });
                timed(1, &|| {
                    for i in 0..SAMPLES {
                        self.list.CopyBufferRegion(&self.to, 0, &self.own, i * PIECE, PIECE);
                    }
                });
                for (n, from) in over.iter().enumerate() {
                    let size = from.GetDesc().Width;
                    let piece = PIECE.min(size);
                    timed(n + KNOWN, &|| {
                        for i in 0..SAMPLES {
                            let at = (size - piece) / (SAMPLES - 1) * i / 256 * 256;
                            self.list.CopyBufferRegion(&self.to, 0, *from, at, piece);
                        }
                    });
                }
                let count = 2 * (over.len() + KNOWN) as u32;
                self.list.ResolveQueryData(&self.times, D3D12_QUERY_TYPE_TIMESTAMP, 0, count, &self.back, 0);
                self.list.Close()?;
                self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
                self.queue.Signal(&self.fence, self.sent + 1)
            })()
        };
        if sent.is_ok() {
            self.sent += 1;
            self.asked = over.len();
        }
    }

    /// Whether the last list has run, waited for up to `most`.
    fn wait(&self, most: Duration) -> bool {
        // SAFETY: plain calls on a live fence.
        unsafe {
            if self.fence.GetCompletedValue() >= self.sent {
                return true;
            }
            if most.is_zero() {
                return false;
            }
            let Ok(event) = windows::Win32::System::Threading::CreateEventW(None, false, false, None) else { return false };
            let _ = self.fence.SetEventOnCompletion(self.sent, event);
            windows::Win32::System::Threading::WaitForSingleObject(event, most.as_millis() as u32);
            let _ = windows::Win32::Foundation::CloseHandle(event);
            self.fence.GetCompletedValue() >= self.sent
        }
    }

    /// The last answer's figures, for a line.
    fn rates(&self) -> String {
        let [own, pcs, heap] = self.last.map(|r| r / 1e9);
        let blind = if lies(heap, own, pcs).is_none() { ": cannot tell, the two known ones are read alike" } else { "" };
        format!(", read at {heap:.0} GB/s, the card's memory at {own:.0}, the PC's at {pcs:.0}{blind}")
    }

    /// The last list's answer, once it has run: whether every heap lies in the card's memory.
    fn done(&mut self) -> Option<bool> {
        if self.asked == 0 || !self.wait(Duration::ZERO) {
            return None;
        }
        let heaps = std::mem::take(&mut self.asked);
        let mut at = [0u64; 2 * (HEAPS + KNOWN)];
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of as many values, whose writer has run.
        unsafe {
            self.back.Map(0, None, Some(&mut data)).ok()?;
            std::ptr::copy_nonoverlapping(data.cast::<u64>(), at.as_mut_ptr(), at.len());
            self.back.Unmap(0, None);
        }
        let rate = |n: usize, pieces: u64| {
            (pieces * PIECE) as f64 * self.ticks / at[2 * n + 1].saturating_sub(at[2 * n]).max(1) as f64
        };
        let heap = (KNOWN..KNOWN + heaps).map(|n| rate(n, SAMPLES)).fold(f64::MAX, f64::min);
        self.last = [rate(1, SAMPLES), rate(0, PCS_SAMPLES), heap];
        lies(heap, self.last[0], self.last[1])
    }

    /// [`Probe::send`] and its answer, waited for.
    fn ask(&mut self, pool: &[Seat]) -> Option<bool> {
        self.wait(Duration::from_secs(1));
        self.send(pool);
        self.wait(Duration::from_secs(1));
        self.done()
    }

    /// [`Probe::ask`], again for up to [`AWAKE`] while the check is blind. The PC's memory is an answer
    /// only three times in a row: one read is slow now and then as the card's clocks change.
    fn ask_awake(&mut self, pool: &[Seat]) -> Option<bool> {
        let start = Instant::now();
        let mut slow = 0;
        loop {
            let at = self.ask(pool);
            slow = if at == Some(false) { slow + 1 } else { 0 };
            if at == Some(true) || slow == 3 || start.elapsed() > AWAKE || pool.iter().all(|s| s.over.is_none()) {
                return at;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_is_made_only_on_a_card_nearly_full() {
        // As seen on a card of 8 GB: 1,012 MB went, and the new pool of 1,138 MB found no room.
        assert!(needs_room(6918 * MB, 5906 * MB, target(6969 * MB)));
        // A card with room is left alone.
        assert!(!needs_room(9000 * MB, 7900 * MB, target(15000 * MB)));
        assert!(!needs_room(4500 * MB, 3500 * MB, target(6969 * MB)));
    }

    #[test]
    fn memory_behind_the_bus_is_told_from_the_cards() {
        assert_eq!(lies(430e9, 700e9, 14e9), Some(true));
        assert_eq!(lies(13e9, 700e9, 14e9), Some(false));
        // The card busy with other work: all are slower.
        assert_eq!(lies(25e9, 60e9, 8e9), Some(true));
        assert_eq!(lies(7e9, 60e9, 8e9), Some(false));
    }

    #[test]
    fn a_check_that_reads_the_cards_memory_at_the_buss_speed_is_blind() {
        // As seen on a card of 8 GB behind PCIe 3.0: called the card's memory once.
        assert_eq!(lies(16e9, 17e9, 14e9), None);
        assert_eq!(lies(3e9, 17e9, 14e9), None);
        assert_eq!(lies(f64::MAX, 0.0, 0.0), None);
    }

    #[test]
    fn a_blind_check_moves_nothing_unless_frames_are_slow() {
        let at = |t: Instant, s: u64| t + Duration::from_secs(s);
        let (mut w, t) = watch(42_000);
        (0..15).for_each(|_| w.frame(52_000));
        assert!((1..60).all(|s| w.looked(at(t, s), None, true) != Act::Seat));
        let (mut w, t) = watch(42_000);
        let mut seats = 0;
        for s in 1..60 {
            (0..15).for_each(|_| w.frame(282_000));
            if w.looked(at(t, s), None, true) == Act::Seat {
                w.seated(at(t, s), false);
                seats += 1;
            }
        }
        assert_eq!(seats, 1);
    }

    fn watch(before_us: u32) -> (Watch, Instant) {
        let (mut w, t) = (Watch::NEW, Instant::now());
        (0..20).for_each(|_| w.frame(before_us));
        w.reset(t);
        (w, t)
    }

    #[test]
    fn a_pool_in_the_pcs_memory_is_seated_again_at_the_second_look() {
        let (mut w, t) = watch(42_000);
        let at = |s: u64| t + Duration::from_secs(s);
        assert!(!w.due(t) && w.due(at(1)));
        assert_eq!(w.looked(at(1), Some(false), true), Act::Nothing);
        assert_eq!(w.looked(at(2), Some(false), true), Act::Seat);
        w.seated(at(3), true);
        // It is good then, and said once.
        let acts: Vec<Act> = (4..12).map(|s| w.looked(at(s), Some(true), true)).collect();
        assert_eq!(acts.iter().filter(|&&a| a == Act::Say).count(), 1);
        assert!(!acts.contains(&Act::Seat) && w.good);
        // The looks end.
        w.looked(at(61), Some(true), true);
        assert!(!w.due(at(100)));
    }

    #[test]
    fn frames_far_longer_than_before_count_on_a_full_card_alone() {
        let (mut w, t) = watch(42_000);
        let at = |s: u64| t + Duration::from_secs(s);
        (0..5).for_each(|_| w.frame(282_000));
        assert_eq!(w.looked(at(1), None, false), Act::Nothing);
        assert_eq!(w.looked(at(2), None, false), Act::Nothing);
        assert_eq!(w.looked(at(3), Some(true), true), Act::Nothing);
        assert_eq!(w.looked(at(4), Some(true), true), Act::Seat);
        w.seated(at(4), true);
        // With the pool on the card it is tried once.
        (0..5).for_each(|_| w.frame(282_000));
        assert!((5..30).all(|s| w.looked(at(s), Some(true), true) != Act::Seat));
        // A setting that costs a fifth more is no fault.
        let (mut w, t) = watch(42_000);
        (0..15).for_each(|_| w.frame(52_000));
        assert_eq!(w.looked(t + LOOK_EVERY, Some(true), true), Act::Nothing);
        assert_eq!(w.looked(t + LOOK_EVERY * 2, Some(true), true), Act::Nothing);
        assert!(w.good);
    }

    #[test]
    fn a_pool_in_the_pcs_memory_counts_on_a_card_with_room_too() {
        let (mut w, t) = watch(40_000);
        assert_eq!(w.looked(t + LOOK_EVERY, Some(false), false), Act::Nothing);
        assert_eq!(w.looked(t + LOOK_EVERY * 2, Some(false), false), Act::Seat);
    }

    #[test]
    fn seating_ends_after_some_tries() {
        let (mut w, t) = watch(42_000);
        let seats = (1..60u64)
            .filter(|&s| {
                let now = t + Duration::from_secs(s);
                let seat = w.looked(now, Some(false), true) == Act::Seat;
                if seat {
                    w.seated(now, false);
                }
                seat
            })
            .count();
        assert_eq!(seats, SEATS as usize);
        assert!(!w.good);
    }
}

#[cfg(test)]
mod card_tests {
    use super::*;

    fn desc(mb: u64) -> D3D12_HEAP_DESC {
        D3D12_HEAP_DESC {
            SizeInBytes: mb * MB,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 65536,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        }
    }

    fn heap(host: &Host, mb: u64) -> ID3D12Heap {
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { host.device.CreateHeap(&desc(mb), &mut heap) }.unwrap();
        heap.unwrap()
    }

    /// The check on a card with room: right after a rest, awake, and with its own buffers in the PC's
    /// memory (where it must say that it cannot tell, of either memory).
    #[test]
    #[ignore = "a test of the card and its driver"]
    fn a_blind_check_says_so() {
        let host = crate::host::host().expect("a host device");
        let pool = Seat::new(host, heap(host, 256));
        let pool = std::slice::from_ref(&pool);
        let mut probe = Probe::new(host).unwrap();
        for rest in [0, 1000, 2000, 5000] {
            std::thread::sleep(Duration::from_millis(rest));
            for n in 0..6 {
                let at = probe.ask(pool);
                eprintln!("after {rest} ms, {n}: {at:?}{}", probe.rates());
            }
            std::thread::sleep(Duration::from_millis(rest));
            let start = Instant::now();
            assert_eq!(probe.ask_awake(pool), Some(true));
            eprintln!("awake after {} ms{}", start.elapsed().as_millis(), probe.rates());
        }
        let pcs = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut blind = Probe::with(host, pcs).unwrap();
        let start = Instant::now();
        assert_eq!(blind.ask_awake(pool), None);
        eprintln!("blind, {} ms{}", start.elapsed().as_millis(), blind.rates());
    }

    /// The title's reset on a full card, without the title: a pool of 1,078 MB in use beside heaps
    /// that fill the card goes, one of 1,138 MB is made at once, all is used, and so back and
    /// forth. `SEAT_WAY`: `plain` as before (the fault: the larger pool lies in the PC's memory),
    /// `seat` as now, `new` as now with nothing evicted before, `again` the same with the first heap
    /// placed as before (what the check and the second making do), `cure` made as before, then
    /// [`draw_in`]. `seat`, `new` and `again` must end in the card's memory (`draw_in` fails now and then,
    /// `cure` is only told). `SEAT_OVER`: MB in use past the
    /// budget, below 0 a card with room.
    #[test]
    #[ignore = "fills the card's memory for some seconds, and as much of the PC's commit"]
    fn a_pool_made_on_a_full_card_lies_in_the_cards_memory() {
        let host = crate::host::host().expect("a host device");
        let own = || host.video_memory_groups().unwrap()[0];
        let set = |name: &str, or: i64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
        let (rounds, over) = (set("SEAT_ROUNDS", 6), set("SEAT_OVER", 300));
        let ways = std::env::var("SEAT_WAY").unwrap_or("seat new again cure".into());
        let fill = own()[0].saturating_add_signed(over * MB as i64);
        let needs = fill - own()[1] + 3000 * MB;
        if crate::commitmem::left() < needs {
            eprintln!("{} MB of commit left, {} MB wanted: skipped", crate::commitmem::left() / MB, needs / MB);
            return;
        }
        let mut probe = Probe::new(host).unwrap();
        let plain = |mb: u64| {
            let heap = heap(host, mb);
            crate::poolheap::rank(host, &heap, D3D12_RESIDENCY_PRIORITY_HIGH);
            Seat::new(host, heap)
        };
        let mut pool = plain(1078);
        let mut cold: Vec<ID3D12Heap> = Vec::new();
        while own()[1] + 128 * MB < fill {
            cold.push(heap(host, 128));
        }
        let all: Vec<Seat> = cold.iter().cloned().map(|h| Seat::new(host, h)).collect();
        eprintln!("{} of {} MB in use", own()[1] / MB, own()[0] / MB);
        let firsts = std::cell::Cell::new(0);
        let mut bad = 0;
        for way in ways.split_whitespace() {
            for round in 0..rounds {
                // All of it is read, as frames do: memory never used takes no room on the card.
                let read = |probe: &mut Probe| all.chunks(HEAPS).for_each(|c| {
                    probe.ask(c);
                });
                read(&mut probe);
                probe.ask(std::slice::from_ref(&pool));
                let mb = if bytes(std::slice::from_ref(&pool.heap)) == 1078 * MB { 1138 } else { 1078 };
                let start = Instant::now();
                drop(pool);
                if matches!(way, "seat" | "new" | "again") {
                    if way == "seat" {
                        assert!(send_away(&host.device, cold[..8].to_vec()));
                    }
                    let heap = make_seated(host, &desc(mb), true, way != "again", &|| {
                        firsts.set(firsts.get() + 1);
                        cold[..8].to_vec()
                    });
                    let heap = heap.unwrap();
                    lock(&STATE).pool.clear();
                    pool = Seat::new(host, heap);
                    drop(entering());
                } else {
                    pool = plain(mb);
                }
                let made = probe.ask_awake(std::slice::from_ref(&pool));
                let ms = start.elapsed().as_millis();
                let mut cured = None;
                if way == "cure" && made == Some(false) {
                    // (As the layer ranks it now.)
                    crate::poolheap::stay_on_card(host, &pool.heap);
                    assert!(send_away(&host.device, cold[..8].to_vec()));
                    cured = draw_in(std::slice::from_ref(&pool), &mut probe);
                    drop(entering());
                }
                read(&mut probe);
                let end = probe.ask_awake(std::slice::from_ref(&pool));
                eprintln!("{way} {round}: {mb} MB on the card {made:?} after {ms} ms, moved in {cured:?}, in the end {end:?}{}", probe.rates());
                bad += u32::from(!matches!(way, "plain" | "cure") && end != Some(true));
            }
        }
        eprintln!("{} first heaps lay in the PC's memory and were made again", firsts.get());
        assert_eq!(bad, 0);
    }
}
