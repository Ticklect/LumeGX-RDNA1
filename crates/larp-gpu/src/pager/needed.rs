//! The loan for the title's loads.
//!
//! A load the full pool refuses stays with the title's loader, which tries it
//! again at every pass, in the order the loads came, for as long as it takes:
//! nothing is given up. With a lowered budget and a scene that keeps the pool
//! full that can be for ever, and the title then plays without the part: a
//! house stays empty, an actor whose animations are not in stands still (a
//! cutscene waits ten seconds for its parts, then starts without them).
//!
//! What a full pool should cost is texture detail, not objects. The title asks
//! for detail (the finer levels of a streamed texture) by a way of its own that
//! never comes to the pager; it holds it to the budget it reads. What does come
//! here on the loader's thread is everything else: models, collision,
//! animations, map data, and the base of a texture dictionary, without which a
//! model that names it does not appear. So a loader's load that the lowered
//! budget refuses outside the streaming pause raises the budget by what is
//! missing and nothing more ([`lends`]), up to a bound:
//! - for the title's scripts and the cutscenes they start ([`SCRIPTS`], by the
//!   mark of who asked, which goes on to all a request pulls in) the title's own
//!   budget;
//! - for the interface's movies ([`SCREENS`]: the phone, menus, the parts of the HUD), from
//!   their second try on, what a menu may take (`menu_ceiling`): a screen that is asked for
//!   does not open without them, and the menu's own loan does not know the phone;
//! - for any other refused for [`LATE`], the same less [`KEPT`], which stays for the movies
//!   and scripts: clothes, models and the base of textures come late, not after half a minute.
//!   The title is told of a full pool with such a loan, as if the load were still refused;
//! - for all others what the card has free under its target, less [`RESERVE`]; for texture
//!   dictionaries ([`TEXTURES`]) also what is free in the streamed textures' heaps, which are
//!   on the card already (`cardmem::texture_room`). Geometry does not go there;
//! - with no room on the card at most [`GIVE_WAY`] past the lowered budget, and
//!   only while the textures hold more than half their share ([`Bound`]).
//!
//! The budget raised is the use itself, so no texture gains detail from a loan,
//! and it comes down with the use at every release (`Locked::settle`). The title
//! is told that the pool is full, which is what starts its thinning of textures,
//! only while they hold more than what they are to keep: it also throws out
//! objects of the world while it is told so.
//!
//! The loader holds a bounded number of loads, and the refused ones keep their
//! places: once they fill it the title hands no new request over, a script's
//! neither. There ([`before_issue`]) the requests of scripts and of the interface
//! alone are let past the bound, a few at a time.
//!
//! A refused load is tried again only once something it depends on has changed
//! ([`stamp`]), and a pass of the loader with nothing but such loads ends with a
//! short wait for a release ([`pass`]): the title's loader spins otherwise.
//!
//! (That a lowered pool leaves loads waiting for ever was seen by the vodka
//! project too, which keeps the title's pool whole for it. That a lowered pool
//! should grow while the card has room is clancy-larp's, ceb155c and 84d6553.)

use super::*;
use std::sync::Condvar;
use std::time::{Duration, Instant};

/// The sources the title gives requests of its scripts and of cutscenes: the
/// ones its issue of requests keeps in one lane of their own.
const SCRIPTS: std::ops::RangeInclusive<u16> = 40..=43;
/// The store of the interface's movies, by the title's name for it.
const SCREENS: &str = "ScaleformStore";
/// The store of texture dictionaries.
const TEXTURES: &str = "TxdStore";
/// The sources the title knows, and one more for any other.
const SOURCES: usize = 48;
/// How many loads' numbers are remembered as needed: the loader makes further
/// records for a load (its staging memory), with its number and no source.
const REMEMBERED: usize = 256;
/// A script's load refused for longer than this is said.
const LONG: Duration = Duration::from_secs(5);
/// A load not tried for this long is gone.
const GONE: Duration = Duration::from_secs(10);
/// The loan is said at most this often.
const SAY: Duration = Duration::from_secs(60);

/// The title's issue of requests (`before_issue`): what it lets into the loader
/// at once, by its mode, and how far past that needed ones go.
const IN_FLIGHT: u32 = 512;
const IN_FLIGHT_MOST: u32 = 1024;
const PAST: u32 = 128;
/// Let past at one issue.
const AT_ONCE: u32 = 32;
/// Records of the loader left for what it makes itself.
const SPARE: u32 = 64;

/// Left of the card's room by a load that is no script's: what was handed out
/// is on the card only some frames later, and others take from the room too.
const RESERVE: u64 = 256 << 20;
/// The most such loads pass the lowered budget by where the card has no room.
const GIVE_WAY: u64 = 128 << 20;
/// Such a load refused for this long is lent for up to [`late_ceiling`].
const LATE: Duration = Duration::from_secs(1);
/// What those leave of a menu's loan to the interface's movies and the scripts.
const KEPT: u64 = 128 << 20;
/// The longest a pass with nothing to do waits for a release.
const NAP: Duration = Duration::from_millis(1);

/// Whose load it is, by its source.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Who {
    /// A script's or a cutscene's.
    Script,
    /// A movie of the interface ([`SCREENS`]).
    Screen,
    /// Anyone else's.
    Other,
    /// Anyone else's, refused for [`LATE`].
    Late,
}

thread_local! {
    /// The load this thread is getting memory for, where it may be lent for.
    pub(super) static LOADING: std::cell::Cell<Option<Who>> = const { std::cell::Cell::new(None) };
    /// Whether that load is one the free space of the textures' heaps is room for ([`in_heaps`]).
    pub(super) static IN_HEAPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the pool's budget refused a hand-out of the load this thread is at.
    static REFUSED_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// This pass of the loader: loads that were tried, and loads left out.
    static PASS: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Where the title keeps what tells its loads apart: addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Stores {
    /// The table of the numbers' ranges (a pointer to entries of 16 bytes,
    /// rising: the store, its first number at +8, its index at +12) and how many
    /// there are (two bytes).
    pub ranges: usize,
    pub count: usize,
    /// The bytes of texture detail in use, by category ([`CATEGORIES`] of eight).
    pub detail: usize,
}

static STORES: OnceLock<Stores> = OnceLock::new();

/// Called once, before the title runs.
pub fn install(stores: Stores) {
    let _ = STORES.set(stores);
}

/// The sum of the lowered category budgets: the texture detail's share of the pool.
pub(super) static SHARE: AtomicU64 = AtomicU64::new(0);
/// What the card has room for ([`by_room`]), for textures too, and the look it is from. Written
/// under the title's lock.
static BY_ROOM: AtomicU64 = AtomicU64::new(0);
static BY_HEAPS: AtomicU64 = AtomicU64::new(0);
static BY_ROOM_LOOK: AtomicU64 = AtomicU64::new(u64::MAX);

/// The texture detail in the pool, in bytes; 0 where it is not known.
pub(super) fn detail() -> u64 {
    let Some(s) = STORES.get() else { return 0 };
    // SAFETY: the title's counts, eight bytes on eight in its image. Read without the title's
    // lock: each is as it is at that moment.
    (0..CATEGORIES).map(|i| unsafe { (s.detail as *const i64).add(i).read_volatile() }.max(0) as u64).sum()
}

/// Whether the title's count of texture detail is known.
pub(super) fn counts_detail() -> bool {
    STORES.get().is_some()
}

/// What a load that is no script's may fill the pool to, and what the textures keep.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Bound {
    /// By the card: the use at its last look and the room then, less [`RESERVE`].
    by_room: u64,
    /// The most the pool may hold.
    ceiling: u64,
}

impl Bound {
    fn of(by_room: u64, detail: u64, share: u64, lowered: u64, own: u64) -> Bound {
        let give = detail.saturating_sub(share / 2).min(GIVE_WAY);
        Bound { by_room, ceiling: by_room.max(lowered.saturating_add(give)).min(own) & !0xFFFF }
    }
    /// Whether the textures are to make room for a pool of `to` bytes: down to their share
    /// where the card has room for it, to half of it where not.
    fn takes_back(&self, to: u64, detail: u64, share: u64) -> bool {
        detail > if to <= self.by_room { share } else { share / 2 }
    }
}

/// [`Bound::by_room`] at the card's last look, and that look: only a new look moves it, as what
/// the pool takes meanwhile comes off the room once it is on the card. (Down as fast as up.)
/// The second is with the free space of the textures' heaps. A texture that finds no hole there
/// leaves that sum where it is, as any load does: all of them together pass the card's target by
/// at most what is counted of that space less [`RESERVE`], 256 MB.
fn by_room(used: u64) -> ([u64; 2], u64) {
    let (look, room) = crate::cardmem::room();
    if BY_ROOM_LOOK.load(Relaxed) == look {
        return ([BY_ROOM.load(Relaxed), BY_HEAPS.load(Relaxed)], look);
    }
    let to = |room: Option<u64>| room.map_or(0, |r| used.saturating_add(r).saturating_sub(RESERVE));
    let (of, textures) = crate::cardmem::texture_room();
    ([to(room), to(if of == look { textures } else { room })], look)
}

/// By the card's own room alone.
fn bound(used: u64) -> Bound {
    Bound::of(by_room(used).0[0], detail(), SHARE.load(Relaxed), LOWERED.load(Relaxed), OWN.load(Relaxed))
}

/// The most the pool may hold for the load this thread is at, where it is no script's or movie's
/// and did not wait long.
fn ceiling(used: u64) -> u64 {
    let own = bound(used).ceiling;
    if IN_HEAPS.get() { own.max(by_room(used).0[1].min(OWN.load(Relaxed)) & !0xFFFF) } else { own }
}

/// Whether a load of the store `store` goes into the free space of the textures' heaps, and there
/// is some to count.
fn in_heaps(store: u8) -> bool {
    crate::cardmem::texture_room().1 > crate::cardmem::room().1 && is_textures(store)
}

/// Tries refused, by source, since they were last said ([`refused_by_source`]).
static REFUSED: [AtomicU64; SOURCES] = [const { AtomicU64::new(0) }; SOURCES];
/// Tries refused since the start, and as the last issue saw it.
static TRIES: AtomicU64 = AtomicU64::new(0);
static TRIES_SEEN: AtomicU64 = AtomicU64::new(0);
/// Requests let past the loader's bound since the loan was last said.
static LET_PAST: AtomicU64 = AtomicU64::new(0);
/// A loan of this kind stands ([`LENT`]), and it was said ([`SAID`]).
static OPEN: AtomicU8 = AtomicU8::new(0);
const LENT: u8 = 1;
const SAID: u8 = 2;
/// Tries left out as nothing had changed, and waits of a pass, since they were last said.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static NAPS: AtomicU64 = AtomicU64::new(0);

/// A load that was refused and is not in yet.
struct Wait {
    since: Instant,
    tried: Instant,
    said: bool,
    /// The store its number is of ([`Stores::ranges`]).
    store: u8,
    /// What it was refused by, where that was the pool's budget ([`stamp`]).
    stamp: Option<[u64; 4]>,
}

impl Wait {
    /// Whether the load is refused for [`LATE`] at `now` (and is still that load: [`GONE`]).
    fn late(&self, now: Instant) -> bool {
        now.duration_since(self.tried) < GONE && now.duration_since(self.since) >= LATE
    }
}

/// The loads of one store that waited since this was last said.
#[derive(Default)]
struct Kind {
    waited: u64,
    longest: Duration,
}

struct Known {
    /// Numbers of needed loads, the latest last, with their source.
    ids: std::collections::VecDeque<(u32, u16)>,
    /// Loads refused and not in yet, by number.
    waits: std::collections::HashMap<u32, Wait>,
    /// By store.
    kinds: BTreeMap<u8, Kind>,
    /// Loans and the most lent since they were last said, and when that was.
    loans: u64,
    most: u64,
    said: Option<Instant>,
}

static KNOWN: OnceLock<Mutex<Known>> = OnceLock::new();

fn known() -> std::sync::MutexGuard<'static, Known> {
    let new = || {
        Mutex::new(Known {
            ids: Default::default(),
            waits: Default::default(),
            kinds: BTreeMap::new(),
            loans: 0,
            most: 0,
            said: None,
        })
    };
    KNOWN.get_or_init(new).lock().unwrap_or_else(|e| e.into_inner())
}

/// Whose loads are lent for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lent {
    Nobody,
    Scripts,
    All,
}

/// `LARP_STREAM_LOAN_NEEDED`: all loads unless `scripts`, or `0` / `off`; nobody's with the other
/// loans off.
fn mode() -> Lent {
    #[cfg(test)]
    {
        tests::WHOSE.get()
    }
    #[cfg(not(test))]
    {
        static MODE: OnceLock<Lent> = OnceLock::new();
        *MODE.get_or_init(|| {
            if stream_loan_on() { lent(std::env::var("LARP_STREAM_LOAN_NEEDED").ok().as_deref()) } else { Lent::Nobody }
        })
    }
}

fn lent(value: Option<&str>) -> Lent {
    match value.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") => Lent::Nobody,
        Some(v) if v.eq_ignore_ascii_case("scripts") => Lent::Scripts,
        _ => Lent::All,
    }
}

/// The source by which the load `id`, marked `source`, is needed.
fn needed(k: &mut Known, id: u32, source: u16) -> Option<u16> {
    let at = k.ids.iter().rposition(|&(i, _)| i == id);
    if SCRIPTS.contains(&source) {
        if at.is_none() {
            if k.ids.len() == REMEMBERED {
                k.ids.pop_front();
            }
            k.ids.push_back((id, source));
        }
        return Some(source);
    }
    // Asked for by someone else since: that one's mark counts.
    if source != 0 {
        return None;
    }
    at.map(|i| k.ids[i].1)
}

/// All a refusal for the pool's budget goes by, now: with none of it changed the same load is
/// refused again. (That a load has become [`Who::Late`] is a change, and that its store is known.)
fn stamp(who: Option<Who>, heaps: bool) -> [u64; 4] {
    let t = title();
    let how = u64::from(t.streaming_pause())
        | u64::from(in_menu()) << 1
        | u64::from(heaps) << 2
        | who.map_or(0, |w| w as u64 + 1) << 3;
    [t.used(), t.budget(), crate::cardmem::room().0, how]
}

/// A hand-out was refused for the pool's budget on this thread.
pub(super) fn refused_here() {
    REFUSED_HERE.set(true);
}

/// The title's loader gets the memory of one load: `run` is its own function,
/// which asks for each chunk ([`alloc_map`]) and gives all back if one is
/// refused. The result is `run`'s, 0 for refused. A load that would be refused
/// as before ([`stamp`]) is, without it.
///
/// # Safety
/// `map` is the load's resource map, alive for the call, as for [`alloc_map`].
pub unsafe fn load(id: u32, source: u16, map: *mut u8, run: impl FnOnce() -> u8) -> u8 {
    if LOWERED.load(Relaxed) == 0 {
        return run();
    }
    let mode = mode();
    let (script, who, was, heaps) = {
        let mut k = known();
        let asks = mode != Lent::Nobody && (source == 0 || SCRIPTS.contains(&source));
        let script = if asks { needed(&mut k, id, source) } else { None };
        let who = match (mode, script) {
            (Lent::Nobody, _) | (Lent::Scripts, None) => None,
            (_, Some(_)) => Some(Who::Script),
            // (By the wait: its store is looked up once, as the first try is refused.)
            (Lent::All, None) if k.waits.get(&id).is_some_and(|w| is_screen(w.store)) => Some(Who::Screen),
            (Lent::All, None) if k.waits.get(&id).is_some_and(|w| w.late(Instant::now())) => Some(Who::Late),
            (Lent::All, None) => Some(Who::Other),
        };
        let w = k.waits.get(&id);
        let heaps = matches!(who, Some(Who::Other | Who::Late)) && w.is_some_and(|w| in_heaps(w.store));
        (script, who, w.and_then(|w| w.stamp), heaps)
    };
    let same = mode != Lent::Nobody && was.is_some_and(|was| was == stamp(who, heaps));
    let (ran, left_out) = PASS.get();
    let done = if same {
        PASS.set((ran, left_out + 1));
        LEFT_OUT.fetch_add(1, Relaxed);
        title().starve();
        0
    } else {
        PASS.set((ran + 1, left_out));
        REFUSED_HERE.set(false);
        LOADING.set(who);
        IN_HEAPS.set(heaps);
        let done = run();
        LOADING.set(None);
        IN_HEAPS.set(false);
        done
    };
    if done == 0 {
        TRIES.fetch_add(1, Relaxed);
        REFUSED[usize::from(source).min(SOURCES - 1)].fetch_add(1, Relaxed);
        if matches!(who, Some(Who::Script | Who::Screen | Who::Late)) && (same || REFUSED_HERE.get()) {
            limit::long_refused();
        }
    }
    let by = if same { was } else { (done == 0 && REFUSED_HERE.get()).then(|| stamp(who, heaps)) };
    // SAFETY: by the contract.
    waited(id, script, done != 0, by, Instant::now(), || unsafe { estimate(map) });
    done
}

/// A load was refused (`by` as its [`stamp`]) or came in at `now`; one of a script
/// (`script`, its source) refused for long is said, and said again as it comes in.
fn waited(id: u32, script: Option<u16>, done: bool, by: Option<[u64; 4]>, now: Instant, size: impl FnOnce() -> u64) {
    let mut k = known();
    if done {
        let Some(w) = k.waits.remove(&id) else { return };
        let long = now.duration_since(w.since);
        let kind = k.kinds.entry(w.store).or_default();
        kind.longest = kind.longest.max(long);
        drop(k);
        if w.said {
            tracing::info!(
                source = script,
                "streamed memory: what a script or cutscene waited for is in after {:.1} s",
                long.as_secs_f64()
            );
        }
        return;
    }
    // Another load of the same number where the last try is long ago: the first one ended elsewhere.
    if k.waits.get(&id).is_none_or(|w| now.duration_since(w.tried) >= GONE) {
        let store = store_of(id);
        k.kinds.entry(store).or_default().waited += 1;
        k.waits.insert(id, Wait { since: now, tried: now, said: false, store, stamp: None });
    }
    let Some(w) = k.waits.get_mut(&id) else { return };
    w.tried = now;
    w.stamp = by;
    let Some(source) = script else { return };
    if w.said || now.duration_since(w.since) < LONG {
        return;
    }
    w.said = true;
    let waiting = k.waits.len();
    drop(k);
    let t = title();
    tracing::warn!(
        source,
        size_kb = size() >> 10,
        in_use_mb = t.used() >> 20,
        budget_mb = t.budget() >> 20,
        title_mb = OWN.load(Relaxed) >> 20,
        waiting,
        "streamed memory: what a script or cutscene needs is refused for more than {} s (a mission may play without it)",
        LONG.as_secs()
    );
}

/// Bytes at `at`, or `None` where they cannot be read: for the log, of what the title may be
/// changing.
fn peek<const N: usize>(at: usize) -> Option<[u8; N]> {
    use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
    let mut to = [0u8; N];
    let mut done = 0;
    // SAFETY: the kernel copies at most `N` bytes into `to` and fails on what is not mapped.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, to.as_mut_ptr().cast(), N, &mut done) };
    (ok != 0 && done == N).then_some(to)
}

/// The most ranges looked through (the title has some fifty).
const RANGES: usize = 256;
/// The index said for a number of no store.
const NO_STORE: u8 = u8::MAX;

/// The entries of the title's table of ranges: store, first number, index.
fn ranges() -> Vec<(u64, u32, u8)> {
    let read = || {
        let s = STORES.get()?;
        let first = u64::from_le_bytes(peek(s.ranges)?) as usize;
        let count = usize::from(u16::from_le_bytes(peek(s.count)?)).min(RANGES);
        let entry = |i: usize| {
            let e = peek::<16>(first + 16 * i)?;
            let (store, number) = (e[..8].try_into().ok()?, e[8..12].try_into().ok()?);
            Some((u64::from_le_bytes(store), u32::from_le_bytes(number), e[12]))
        };
        (0..count).map(entry).collect::<Option<Vec<_>>>()
    };
    read().unwrap_or_default()
}

/// The index of the store the number `id` is of. Asked once a wait; the table stands once the
/// title loads anything, so it is read once.
fn store_of(id: u32) -> u8 {
    static TABLE: Mutex<Vec<(u64, u32, u8)>> = Mutex::new(Vec::new());
    let id = id & 0x0FFF_FFFF;
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if table.is_empty() {
        *table = ranges();
    }
    table.iter().take_while(|&&(_, first, _)| first <= id).last().map_or(NO_STORE, |&(.., index)| index)
}

/// Whether the store of index `store` is [`SCREENS`].
fn is_screen(store: u8) -> bool {
    static INDEX: OnceLock<u8> = OnceLock::new();
    is_store(store, SCREENS, &INDEX)
}

/// Whether the store of index `store` is [`TEXTURES`].
fn is_textures(store: u8) -> bool {
    static INDEX: OnceLock<u8> = OnceLock::new();
    is_store(store, TEXTURES, &INDEX)
}

/// Whether the store of index `store` is the one named `name`, whose index is kept in `known`.
fn is_store(store: u8, name: &str, known: &OnceLock<u8>) -> bool {
    if store == NO_STORE {
        return false;
    }
    let index = known.get().copied().or_else(|| {
        let at = ranges().into_iter().find(|r| name_at(r.0).as_deref() == Some(name))?;
        Some(*known.get_or_init(|| at.2))
    });
    index == Some(store)
}

/// The name of the store at `at`: a string of the title's at +24, in place where its last byte
/// says so.
fn name_at(at: u64) -> Option<String> {
    let s = peek::<16>(at as usize + 24)?;
    let text = if s[15] & 0x80 != 0 {
        s.get(..usize::from(s[15] & 0x7F))?.to_vec()
    } else {
        let len = usize::from(u16::from_le_bytes([s[8], s[9]]));
        peek::<64>(u64::from_le_bytes(s[..8].try_into().ok()?) as usize)?.get(..len)?.to_vec()
    };
    let plain = !text.is_empty() && text.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_');
    plain.then(|| String::from_utf8_lossy(&text).into_owned())
}

/// What waited since this was last asked, by kind of load, the most first:
/// `name loads/longest wait in seconds/waiting now`.
pub(super) fn waited_by_kind() -> String {
    let now = Instant::now();
    let mut waiting = BTreeMap::<u8, u64>::new();
    let kinds = {
        let mut k = known();
        k.waits.retain(|_, w| now.duration_since(w.tried) < GONE);
        let mut kinds = std::mem::take(&mut k.kinds);
        for w in k.waits.values() {
            *waiting.entry(w.store).or_default() += 1;
            let kind = kinds.entry(w.store).or_default();
            kind.longest = kind.longest.max(now.duration_since(w.since));
        }
        kinds
    };
    if kinds.is_empty() {
        return String::new();
    }
    let ranges = ranges();
    let name = |store: u8| {
        let at = ranges.iter().find(|r| r.2 == store).and_then(|r| name_at(r.0));
        at.unwrap_or_else(|| format!("store{store}"))
    };
    let mut by: Vec<_> = kinds.into_iter().collect();
    by.sort_by_key(|(_, k)| std::cmp::Reverse(k.waited));
    by.iter()
        .take(12)
        .map(|(s, k)| format!("{} {}/{:.1}/{}", name(*s), k.waited, k.longest.as_secs_f64(), waiting.get(s).unwrap_or(&0)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// For the line of refusals: texture detail in the pool, its share, and what a load may fill
/// the pool to, in MB; tries left out and waits of a pass since this was last asked.
pub(super) fn figures() -> [u64; 5] {
    let ceiling = if mode() == Lent::All { bound(title().used()).ceiling } else { LOWERED.load(Relaxed) };
    [
        detail() >> 20,
        SHARE.load(Relaxed) >> 20,
        ceiling >> 20,
        LEFT_OUT.swap(0, Relaxed),
        NAPS.swap(0, Relaxed),
    ]
}

/// What a sleeping pass waits for ([`pass`]).
static BELL: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
static ASLEEP: AtomicU8 = AtomicU8::new(0);

/// One pass of the title's loader over the loads that wait for memory. With
/// nothing but loads left out it ends with a wait for a release, at most
/// [`NAP`]: the loader makes its next pass at once while any load waits. Out of
/// the title's locks, on the loader's thread.
pub fn pass(run: impl FnOnce() -> u8) -> u8 {
    PASS.set((0, 0));
    let done = run();
    if let (0, 1..) = PASS.get() {
        NAPS.fetch_add(1, Relaxed);
        let bell = BELL.0.lock().unwrap_or_else(|e| e.into_inner());
        ASLEEP.store(1, Relaxed);
        drop(BELL.1.wait_timeout(bell, NAP));
        ASLEEP.store(0, Relaxed);
    }
    done
}

/// Memory was given back.
pub(super) fn wake() {
    if ASLEEP.load(Relaxed) != 0 {
        drop(BELL.0.lock().unwrap_or_else(|e| e.into_inner()));
        BELL.1.notify_one();
    }
}

/// Takes what the card has room for at its last look, the pool's use `used`. Under the title's lock.
pub(super) fn hold_look(used: u64) {
    let (room, look) = by_room(used);
    BY_ROOM.store(room[0], Relaxed);
    BY_HEAPS.store(room[1], Relaxed);
    BY_ROOM_LOOK.store(look, Relaxed);
}

/// The most the pool may hold for the load this thread is getting memory for, where it may be
/// lent for.
pub(super) fn cap(used: u64) -> Option<u64> {
    Some(match LOADING.get()? {
        Who::Script => OWN.load(Relaxed),
        Who::Screen => bound(used).ceiling.max(menu_ceiling(LOWERED.load(Relaxed))),
        Who::Other => ceiling(used),
        Who::Late => ceiling(used).max(late_ceiling(LOWERED.load(Relaxed))),
    })
}

/// The most the pool may hold for a load refused for [`LATE`], with its budget at `lowered`.
fn late_ceiling(lowered: u64) -> u64 {
    menu_ceiling(lowered).saturating_sub(KEPT).max(lowered)
}

/// Whether a loan that fills the pool to `to` is made only as its load waited for so long: the
/// title is to give memory back for it, as for a load that is refused.
pub(super) fn only_late(used: u64, to: u64) -> bool {
    LOADING.get() == Some(Who::Late) && to > ceiling(used)
}

/// Whether a hand-out of `asked` bytes on this thread is for a load that may be
/// lent for and fits under its bound (module comment): the budget to raise the
/// pool's to, the use with it and nothing more.
pub(super) fn lends(used: u64, asked: u64) -> Option<u64> {
    let most = cap(used)?;
    if LOWERED.load(Relaxed) == 0 {
        return None;
    }
    let to = used.checked_add(asked)?.checked_add(0xFFFF)? & !0xFFFF;
    (to <= most).then_some(to)
}

impl Locked {
    /// [`Locked::lend`] outside the streaming pause, for a load: true where the
    /// budget is raised to fit the hand-out ([`lends`]). The title's flag of a
    /// refusal is set as if it had been refused while the textures are to make
    /// room for it ([`Bound::takes_back`]), and with one past the bound of other
    /// loads ([`only_late`]).
    pub(super) fn lend_needed(&self, asked: u64) -> bool {
        let used = self.used();
        hold_look(used);
        let Some(to) = lends(used, asked) else { return false };
        self.set_budget(to.max(self.budget()));
        if bound(used).takes_back(to, detail(), SHARE.load(Relaxed)) || only_late(used, to) {
            self.starve();
        }
        LOANS.fetch_add(1, Relaxed);
        OPEN.fetch_or(LENT, Relaxed);
        let lowered = LOWERED.load(Relaxed);
        let mut k = known();
        k.loans += 1;
        k.most = k.most.max(to.saturating_sub(lowered));
        if k.said.is_none_or(|at| at.elapsed() >= SAY) {
            k.said = Some(Instant::now());
            let (loans, most) = (std::mem::take(&mut k.loans), std::mem::take(&mut k.most));
            drop(k);
            OPEN.fetch_or(SAID, Relaxed);
            tracing::info!(
                loans,
                let_past = LET_PAST.swap(0, Relaxed),
                detail_mb = detail() >> 20,
                share_mb = SHARE.load(Relaxed) >> 20,
                textures_to_mb = by_room(used).0[1].min(OWN.load(Relaxed)) >> 20,
                "streamed memory: the pool is full at its {} MB and the game's loads need more: lent for them and not for \
                 texture detail, at most {:.1} MB so far, now up to {} MB by the card's room, for scripts and cutscenes to \
                 the game's own {} MB, for what waited {} s to {} MB (LARP_STREAM_LOAN_NEEDED; said at most once a minute)",
                lowered >> 20,
                most as f64 / 1048576.0,
                bound(used).ceiling >> 20,
                OWN.load(Relaxed) >> 20,
                LATE.as_secs(),
                bound(used).ceiling.max(late_ceiling(lowered)) >> 20
            );
        }
        true
    }
}

/// The budget is back at the lowered one: whether to say so. Loans for loads come and go by the second, so only after one that was said.
pub(super) fn say_back() -> bool {
    let open = OPEN.swap(0, Relaxed);
    open & LENT == 0 || open & SAID != 0
}

/// Tries refused since this was last asked, by the source of the load, the most first
/// (`source:tries`).
pub(super) fn refused_by_source() -> String {
    let mut by: Vec<(usize, u64)> =
        REFUSED.iter().enumerate().map(|(i, n)| (i, n.swap(0, Relaxed))).filter(|&(_, n)| n != 0).collect();
    by.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    by.iter().take(8).map(|(s, n)| format!("{s}:{n}")).collect::<Vec<_>>().join(" ")
}

/// Offsets in the title's request manager: its mode, the loads in the loader as
/// its last look found them, and the threads' lists (their count, the address
/// of the first; in each the number of requests and their address).
const MODE: usize = 0;
const LOADS: usize = 91432;
const LISTS: usize = 91916;
const LIST_AT: usize = 91920;
const LIST_SIZE: usize = 11432;
const LIST_COUNT: usize = 20;
const LIST_REQUESTS: usize = 24;
/// A request: its number, its priority, and its source at +8.
const REQUEST: usize = 12;
const REQUEST_SOURCE: usize = 8;

/// The title is about to hand its requests to the loader. Where the pool
/// refuses loads and those that wait fill the loader, so that it would hand
/// over none and drop its lists (it makes them again at the next update), the
/// lists are cut to the needed requests and the count of loads is lowered for
/// this call, for at most [`AT_ONCE`] of them, [`PAST`] past the bound in all.
/// The count to put back ([`after_issue`]).
///
/// # Safety
/// `manager` is the title's request manager, and this its thread that issues.
pub unsafe fn before_issue(manager: *mut u8) -> Option<(u32, u32)> {
    if LOWERED.load(Relaxed) == 0 || mode() == Lent::Nobody {
        return None;
    }
    let tries = TRIES.load(Relaxed);
    if TRIES_SEEN.swap(tries, Relaxed) == tries {
        return None;
    }
    // SAFETY: the manager's fields, by the contract.
    let word = |at: usize| unsafe { manager.add(at).cast::<u32>().read_unaligned() };
    let bound = if matches!(word(MODE), 1 | 2) { IN_FLIGHT_MOST } else { IN_FLIGHT };
    let loads = word(LOADS);
    let most = (bound + PAST).min(IN_FLIGHT_MOST - SPARE);
    if loads < bound || loads >= most {
        return None;
    }
    // SAFETY: as above; the lists the title is about to read, on this thread.
    let kept = unsafe { keep_needed(manager) };
    if kept == 0 {
        return None;
    }
    let let_past = kept.min(AT_ONCE).min(most - loads);
    LET_PAST.fetch_add(u64::from(let_past), Relaxed);
    let lowered = bound - let_past;
    // SAFETY: as above.
    unsafe { manager.add(LOADS).cast::<u32>().write_unaligned(lowered) };
    Some((loads, lowered))
}

/// After the title's issue: the count [`before_issue`] lowered is put back.
///
/// # Safety
/// As [`before_issue`].
pub unsafe fn after_issue(manager: *mut u8, was: Option<(u32, u32)>) {
    let Some((loads, lowered)) = was else { return };
    // SAFETY: by the contract.
    unsafe {
        let at = manager.add(LOADS).cast::<u32>();
        if at.read_unaligned() == lowered {
            at.write_unaligned(loads);
        }
    }
}

/// Cuts the threads' lists to the requests of scripts and of the interface, in their order; how many are left.
///
/// # Safety
/// As [`before_issue`].
unsafe fn keep_needed(manager: *mut u8) -> u32 {
    let mut kept = 0;
    let screens = mode() == Lent::All;
    // SAFETY: the lists and their requests, by the contract, as the title's issue walks them.
    unsafe {
        let lists = manager.add(LISTS).cast::<u32>().read_unaligned() as usize;
        let first = manager.add(LIST_AT).cast::<*mut u8>().read_unaligned();
        for i in 0..lists {
            let list = first.add(i * LIST_SIZE);
            let count = list.add(LIST_COUNT).cast::<u32>();
            let n = count.read_unaligned() as usize;
            if n == 0 {
                continue;
            }
            let requests = list.add(LIST_REQUESTS).cast::<*mut u8>().read_unaligned();
            let mut to = 0;
            for r in 0..n {
                let from = requests.add(r * REQUEST);
                if SCRIPTS.contains(&from.add(REQUEST_SOURCE).cast::<u16>().read_unaligned())
                    || screens && is_screen(store_of(from.cast::<u32>().read_unaligned()))
                {
                    if to != r {
                        std::ptr::copy_nonoverlapping(from, requests.add(to * REQUEST), REQUEST);
                    }
                    to += 1;
                }
            }
            count.write_unaligned(to as u32);
            kept += to as u32;
        }
    }
    kept
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::tests::{MIB, map_of, title_of_statics};
    use super::*;

    thread_local! {
        pub(super) static WHOSE: std::cell::Cell<Lent> = const { std::cell::Cell::new(Lent::All) };
    }

    const LOWER: u64 = 2000 * MIB;

    static T_DETAIL: [std::sync::atomic::AtomicI64; CATEGORIES] =
        [const { std::sync::atomic::AtomicI64::new(0) }; CATEGORIES];
    /// The title's table of stores: its entries, their address, their count.
    static T_TABLE: OnceLock<(Vec<u8>, usize, u16)> = OnceLock::new();

    /// A store of the title's shape, its name in place or by address.
    fn store(name: &'static str) -> u64 {
        let mut at = vec![0u8; 40];
        if name.len() < 15 {
            at[24..24 + name.len()].copy_from_slice(name.as_bytes());
            at[39] = 0x80 | name.len() as u8;
        } else {
            let mut long = name.as_bytes().to_vec();
            long.resize(64, 0);
            at[24..32].copy_from_slice(&(long.leak().as_ptr() as u64).to_le_bytes());
            at[32..34].copy_from_slice(&(name.len() as u16).to_le_bytes());
        }
        at.leak().as_ptr() as u64
    }

    /// The texture detail in use, in the title's place, with its table of stores.
    pub(in super::super) fn set_detail(bytes: u64) {
        let table = T_TABLE.get_or_init(|| {
            let mut e = Vec::new();
            for (name, first, index) in [
                (TEXTURES, 0u32, 3u32),
                ("ExternalAllocationsStore", 100, 1),
                ("ClipStore", 1000, 7),
                (SCREENS, 5000, 9),
            ] {
                e.extend_from_slice(&store(name).to_le_bytes());
                e.extend_from_slice(&first.to_le_bytes());
                e.extend_from_slice(&index.to_le_bytes());
            }
            let at = e.as_ptr() as usize;
            (e, at, 4)
        });
        install(Stores {
            ranges: std::ptr::from_ref(&table.1) as usize,
            count: std::ptr::from_ref(&table.2) as usize,
            detail: T_DETAIL.as_ptr() as usize,
        });
        T_DETAIL[0].store(bytes as i64, Relaxed);
        T_DETAIL[7].store(-1, Relaxed);
    }

    /// Nothing known of the loads of another test.
    pub(in super::super) fn forget() {
        let mut k = known();
        k.ids.clear();
        k.waits.clear();
        k.kinds.clear();
        (k.loans, k.most, k.said) = (0, 0, None);
    }

    /// The pool full at its lowered budget, nothing known from another test.
    fn full() -> std::sync::MutexGuard<'static, ()> {
        let serial = title_of_statics(LOWER, LOWER);
        forget();
        // No room on the card and no texture detail: nothing but a script's load is lent for.
        crate::cardmem::set_room(Some(0));
        set_detail(0);
        SHARE.store(738 * MIB, Relaxed);
        OPEN.store(0, Relaxed);
        TRIES.store(0, Relaxed);
        TRIES_SEEN.store(0, Relaxed);
        for n in &REFUSED {
            n.store(0, Relaxed);
        }
        WHOSE.set(Lent::All);
        LOADING.set(None);
        IN_HEAPS.set(false);
        serial
    }

    /// One load of `size` bytes, its chunk asked for under the title's lock and counted as in use.
    pub(in super::super) fn try_load(id: u32, source: u16, size: u64) -> bool {
        let mut map = map_of(&[size]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        let done = unsafe {
            load(id, source, map.as_mut_ptr(), || {
                let t = Locked::take();
                t.settle();
                let free = limit::active(&t).is_none() && t.used() + size <= t.budget();
                let fits = free || t.lend(size);
                if fits {
                    t.set_used(t.used() + size);
                } else {
                    refused_here();
                    t.starve();
                }
                t.settle();
                u8::from(fits)
            })
        };
        done != 0
    }

    fn give_back(size: u64) {
        let t = Locked::take();
        t.set_used(t.used() - size);
        t.settle();
    }

    #[test]
    fn without_room_or_textures_to_take_from_only_a_scripts_load_is_lent_for() {
        let _serial = full();
        for source in [0, 1, 16, 17, 25, 36, 39, 44, 46, 900] {
            assert!(!try_load(7, source, 4 * MIB), "source {source}");
        }
        for (n, source) in SCRIPTS.enumerate() {
            assert!(try_load(100 + n as u32, source, 4 * MIB));
            let t = title();
            // Not a page more than the use: the next of another source is refused as before.
            assert_eq!(t.budget(), LOWER + (n as u64 + 1) * 4 * MIB);
            assert_eq!(t.budget(), t.used());
            assert!(!try_load(8, 1, PAGE as u64));
        }
        // The title is told the pool is full: it goes on making room.
        assert!(Locked::take().starved());
    }

    #[test]
    fn the_loan_goes_back_as_the_use_falls() {
        let _serial = full();
        assert!(try_load(1, 40, 64 * MIB));
        assert!(!say_back_would_wait());
        give_back(24 * MIB);
        assert_eq!(title().budget(), LOWER + 40 * MIB);
        give_back(100 * MIB);
        assert_eq!(title().budget(), LOWER);
        assert!(!try_load(2, 1, 64 * MIB), "what is free under the lowered budget is all there is");
        assert!(try_load(3, 1, 60 * MIB));
    }

    /// Whether the end of the loan that stands would not be said (nothing is changed).
    fn say_back_would_wait() -> bool {
        OPEN.load(Relaxed) == LENT
    }

    #[test]
    fn only_a_loan_that_was_said_is_said_to_be_back() {
        let _serial = full();
        assert!(say_back(), "a pause's or a menu's loan is, as before");
        assert!(try_load(1, 40, MIB));
        assert!(say_back());
        assert!(try_load(2, 40, MIB));
        assert!(!say_back(), "the second within the minute");
    }

    #[test]
    fn nothing_is_lent_past_the_titles_own_budget() {
        let _serial = full();
        assert!(!try_load(1, 40, 1978 * MIB));
        assert_eq!(title().budget(), LOWER);
        assert!(try_load(3, 40, 1977 * MIB));
        assert_eq!(title().budget(), 3977 * MIB);
        assert!(!try_load(2, 40, PAGE as u64));
    }

    #[test]
    fn a_further_record_of_a_needed_load_is_needed_too() {
        let _serial = full();
        assert!(!try_load(5, 0, MIB));
        assert!(try_load(5, 40, MIB));
        assert!(try_load(5, 0, MIB));
        assert!(!try_load(6, 0, MIB));
        assert!(!try_load(5, 2, MIB), "asked for by another source");
        // The numbers remembered are bounded.
        for id in 1000..1000 + REMEMBERED as u32 {
            assert!(try_load(id, 40, PAGE as u64));
        }
        assert_eq!(known().ids.len(), REMEMBERED);
        assert!(!try_load(5, 0, MIB));
    }

    #[test]
    fn off_or_with_the_titles_own_budget_nothing_changes() {
        let _serial = full();
        WHOSE.set(Lent::Nobody);
        assert!(!try_load(1, 40, MIB));
        assert_eq!(title().budget(), LOWER);
        WHOSE.set(Lent::All);
        LOWERED.store(0, Relaxed);
        assert!(!try_load(1, 40, MIB));
        assert_eq!(title().budget(), LOWER);
    }

    /// The interface's movies, whoever asks for them, may take what a menu may, from the second
    /// try on; nothing else does.
    #[test]
    fn a_screens_load_is_lent_for_as_in_a_menu() {
        let _serial = full();
        assert!(!try_load(5001, 6, 4 * MIB), "the first try finds its store");
        assert!(try_load(5001, 6, 4 * MIB));
        assert_eq!((title().budget(), title().used()), (LOWER + 4 * MIB, LOWER + 4 * MIB), "nothing for textures");
        assert!(!try_load(1001, 6, MIB) && !try_load(1001, 6, MIB));
        assert!(!try_load(5002, 6, 381 * MIB) && !try_load(5002, 6, 381 * MIB), "past a menu's bound");
        assert!(!try_load(5003, 6, 380 * MIB) && try_load(5003, 6, 380 * MIB));
        give_back(384 * MIB);
        assert_eq!(title().budget(), LOWER);
        WHOSE.set(Lent::Scripts);
        assert!(!try_load(5004, 6, MIB) && !try_load(5004, 6, MIB));
    }

    /// The load `id`, refused before, was first refused this much earlier.
    pub(in super::super) fn age(id: u32, by: Duration) {
        let mut k = known();
        let w = k.waits.get_mut(&id).expect("it waits");
        w.since = w.since.checked_sub(by).expect("the PC runs for that long");
    }

    /// A load refused for long is tried again though nothing else changed, and may then take what
    /// a menu may, less what is kept for the interface.
    #[test]
    fn a_load_refused_for_long_is_lent_for() {
        let _serial = full();
        LEFT_OUT.store(0, Relaxed);
        assert!(!try_load(1001, 6, 4 * MIB) && !try_load(1001, 6, 4 * MIB));
        age(1001, LATE / 2);
        assert!(!try_load(1001, 6, 4 * MIB));
        assert_eq!(LEFT_OUT.load(Relaxed), 2, "left out, as nothing changed");
        age(1001, LATE / 2);
        assert!(try_load(1001, 6, 4 * MIB));
        assert_eq!((title().budget(), title().used()), (LOWER + 4 * MIB, LOWER + 4 * MIB), "nothing for textures");
        // In: the next of that number waits anew.
        assert!(!try_load(1001, 6, MIB) && !try_load(1001, 6, MIB));
        // One not tried for long is another load.
        {
            let mut k = known();
            let w = k.waits.get_mut(&1001).unwrap();
            w.since = w.since.checked_sub(GONE).unwrap();
            w.tried = w.tried.checked_sub(GONE).unwrap();
        }
        assert!(!try_load(1001, 6, MIB));
        // Up to its bound and no further; the rest is the interface's, and past it the scripts'.
        for (id, size) in [(1002, 253 * MIB), (1003, 252 * MIB), (1004, PAGE as u64)] {
            assert!(!try_load(id, 6, size));
            age(id, LATE);
            assert_eq!(try_load(id, 6, size), id == 1003, "{id}");
        }
        assert_eq!(title().used(), LOWER + 384 * MIB - KEPT);
        assert!(!try_load(5001, 6, KEPT) && try_load(5001, 6, KEPT));
        assert!(!try_load(5002, 6, MIB) && !try_load(5002, 6, MIB));
        assert!(try_load(2, 40, MIB));
        // With the title's own budget close by, nothing of what is kept is given.
        assert_eq!(late_ceiling(3900 * MIB), 3900 * MIB);
        assert_eq!(late_ceiling(3977 * MIB - 200 * MIB), 3977 * MIB - KEPT);
    }

    /// With what late loads may take used up, the title is told of a full pool by their loans and
    /// by every load after them, and as it gives memory back the pool comes down.
    #[test]
    fn what_late_loads_took_comes_back() {
        let _serial = full();
        let told = || {
            let t = Locked::take();
            let told = t.starved();
            t.unstarve();
            told
        };
        for id in 1001..1005 {
            assert!(!try_load(id, 6, 64 * MIB));
            age(id, LATE);
            told();
            assert!(try_load(id, 6, 64 * MIB));
            assert!(told(), "with no texture detail to take back too");
        }
        assert!(!told(), "nothing waits: no objects are thrown out for what was lent");
        // Full for the late ones: any other load tells it, at its first try and at those left out.
        assert!(!try_load(1005, 6, MIB) && told());
        assert!(!try_load(1005, 6, MIB) && told());
        age(1005, LATE);
        assert!(!try_load(1005, 6, MIB) && told());
        assert!(!try_load(1005, 6, MIB) && told());
        // What it gives back goes to those that waited, not to a new one.
        give_back(MIB);
        assert!(!try_load(1006, 6, MIB) && told());
        assert!(try_load(1005, 6, MIB));
        // Down with the use to the lowered budget, where all loads are served again.
        give_back(100 * MIB);
        assert_eq!(title().budget(), LOWER + 156 * MIB);
        give_back(200 * MIB);
        assert_eq!(title().budget(), LOWER);
        assert!(try_load(1006, 6, MIB));
        // Under the bound of all loads a late one tells no more than another.
        crate::cardmem::set_room(Some(RESERVE + 100 * MIB));
        assert!(!try_load(1007, 6, 200 * MIB));
        age(1007, LATE);
        told();
        assert!(try_load(1007, 6, 50 * MIB) && !told());
    }

    /// What is free in the textures' heaps lets in texture dictionaries and nothing else, less the
    /// reserve; geometry, scripts' bounds and the thinning go by the card's own room as before.
    #[test]
    fn free_space_of_the_textures_heaps_is_lent_to_texture_dictionaries_alone() {
        let _serial = full();
        let target = 6000 * MIB;
        crate::cardmem::set_card(target, target, 400 * MIB);
        // The first try finds the store, as for a movie.
        assert!(!try_load(1, 6, 100 * MIB) && try_load(1, 6, 100 * MIB));
        assert_eq!((title().budget(), title().used()), (LOWER + 100 * MIB, LOWER + 100 * MIB), "nothing for detail");
        for id in [101, 1001, 5001] {
            assert!(!try_load(id, 6, 45 * MIB), "{id}");
        }
        assert!(!try_load(1001, 6, MIB) && !try_load(1001, 6, MIB), "no geometry");
        assert!(!try_load(2, 6, 45 * MIB) && !try_load(2, 6, 45 * MIB), "400 less the reserve");
        assert!(!try_load(3, 6, 44 * MIB) && try_load(3, 6, 44 * MIB));
        // In the holes: the card's use is the same, the space is less, and so there is no more.
        crate::cardmem::set_card(target, target, 256 * MIB);
        assert!(!try_load(4, 6, PAGE as u64) && !try_load(4, 6, PAGE as u64));
        // As new heaps, as no hole fitted: no more either.
        crate::cardmem::set_card(target + 144 * MIB, target, 400 * MIB);
        assert!(!try_load(4, 6, PAGE as u64) && !try_load(4, 6, PAGE as u64));
        // Past the target by more than that space there is none.
        crate::cardmem::set_card(target + 400 * MIB, target, 400 * MIB);
        assert!(!try_load(4, 6, PAGE as u64) && !try_load(4, 6, PAGE as u64));
        // However much is free, the target is passed by no more than this.
        give_back(144 * MIB);
        crate::cardmem::set_card(target, target, 2000 * MIB);
        assert!(!try_load(5, 6, 257 * MIB) && !try_load(5, 6, 257 * MIB));
        assert!(!try_load(6, 6, 256 * MIB) && try_load(6, 6, 256 * MIB));
    }

    /// The textures are thinned for a dictionary let into their heaps' space as on a card without
    /// room, and a late one within that space tells the title of nothing more.
    #[test]
    fn a_dictionary_in_the_heaps_space_does_not_spare_the_detail() {
        let _serial = full();
        let told = || {
            let t = Locked::take();
            let told = t.starved();
            t.unstarve();
            told
        };
        crate::cardmem::set_card(6000 * MIB, 6000 * MIB, 500 * MIB);
        for (id, detail, late, tells) in [(1, 500, false, true), (2, 300, false, false), (3, 300, true, false)] {
            set_detail(detail * MIB);
            // Past what any load may take, so that the first try is refused.
            assert!(!try_load(id, 6, 140 * MIB));
            if late {
                age(id, LATE);
            }
            told();
            assert!(try_load(id, 6, 140 * MIB));
            assert_eq!(told(), tells, "{id}");
            give_back(140 * MIB);
            crate::cardmem::set_card(6000 * MIB, 6000 * MIB, 500 * MIB);
        }
    }

    /// The pass goes on past an old load that does not fit: those behind it are tried.
    #[test]
    fn an_old_load_that_does_not_fit_holds_up_no_other_of_the_pass() {
        let _serial = full();
        let one = |sizes: &[(u32, u64)]| {
            let mut fit = Vec::new();
            pass(|| {
                fit.extend(sizes.iter().filter(|&&(id, size)| try_load(id, 6, size)).map(|&(id, _)| id));
                1
            });
            fit
        };
        let loads = [(1001, 300 * MIB), (1002, 8 * MIB), (5001, 8 * MIB), (1003, 8 * MIB)];
        assert_eq!(one(&loads), []);
        age(1001, 30 * LATE);
        age(1003, LATE);
        assert_eq!(one(&loads), [5001, 1003]);
        assert_eq!(one(&loads[..2]), []);
        age(1002, LATE);
        assert_eq!(one(&loads[..2]), [1002]);
    }

    /// With no lowered budget, none lent, only scripts lent for, or in a menu, a load refused for
    /// long is as any other.
    #[test]
    fn a_late_load_changes_nothing_where_loads_are_not_lent_for() {
        let _serial = full();
        for whose in [Lent::Nobody, Lent::Scripts] {
            WHOSE.set(whose);
            assert!(!try_load(1001, 6, MIB));
            age(1001, LATE);
            assert!(!try_load(1001, 6, MIB), "{whose:?}");
        }
        WHOSE.set(Lent::All);
        LOWERED.store(0, Relaxed);
        assert!(!try_load(1001, 6, MIB));
        LOWERED.store(LOWER, Relaxed);
        super::super::tests::T_MENU.store(true, Relaxed);
        for (id, size) in [(1002, 385 * MIB), (1003, 384 * MIB)] {
            let first = try_load(id, 6, size);
            assert_eq!(first, id == 1003);
            if !first {
                age(id, LATE);
                assert!(!try_load(id, 6, size), "a menu's bound");
            }
        }
        super::super::tests::T_MENU.store(false, Relaxed);
    }

    /// In the streaming pause the pause's own loan decides, however long a load was refused.
    #[test]
    fn a_late_load_is_held_to_the_pauses_ceiling() {
        let _serial = full();
        super::super::tests::T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(50 * MIB));
        assert!(!try_load(1001, 6, 51 * MIB));
        age(1001, LATE);
        assert!(!try_load(1001, 6, 51 * MIB));
        assert!(try_load(1002, 6, 50 * MIB));
        super::super::tests::T_PAUSE.store(0, Relaxed);
    }

    #[test]
    fn a_retry_without_the_lock_is_not_refused_what_may_be_lent() {
        let _serial = full();
        assert!(stays_refused(title(), MIB));
        LOADING.set(Some(Who::Script));
        assert!(!stays_refused(title(), MIB));
        assert!(stays_refused(title(), 1978 * MIB), "past the title's own it stays refused");
        LOADING.set(None);
        assert!(stays_refused(title(), MIB));
    }

    #[test]
    fn a_menus_loan_goes_first_and_ends_at_its_own_bound() {
        let _serial = full();
        super::super::tests::T_MENU.store(true, Relaxed);
        assert!(try_load(1, 1, 4 * MIB), "a menu lends to any load");
        assert!(!try_load(2, 1, 400 * MIB));
        assert!(try_load(3, 40, 400 * MIB));
        super::super::tests::T_MENU.store(false, Relaxed);
        give_back(0);
        assert_eq!(title().budget(), LOWER + 404 * MIB);
    }

    #[test]
    fn a_scripts_load_refused_for_long_is_said_once() {
        let _serial = full();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let refused = |id: u32, script: Option<u16>, s: u64, size: fn() -> u64| waited(id, script, false, None, at(s), size);
        let said = |id: u32| known().waits.get(&id).map(|w| w.said);
        refused(1, Some(40), 0, || MIB);
        refused(1, Some(40), 4, || MIB);
        assert_eq!(said(1), Some(false));
        refused(1, Some(40), 6, || MIB);
        assert_eq!(said(1), Some(true));
        refused(1, Some(40), 7, || panic!("said twice"));
        waited(1, Some(40), true, None, at(8), || MIB);
        assert_eq!(said(1), None);
        // One not tried for long is another load.
        refused(2, Some(40), 10, || MIB);
        refused(2, Some(40), 30, || panic!("not a wait of 20 s"));
        // Any other's is counted and not said.
        refused(3, None, 0, || MIB);
        refused(3, None, 9, || panic!("not a script's"));
        assert_eq!(said(3), Some(false));
    }

    /// The card's room alone lets a load past the lowered budget, less the reserve; the bound
    /// moves with a new look only, not with what the pool takes meanwhile.
    #[test]
    fn any_load_is_lent_for_up_to_the_cards_room() {
        let _serial = full();
        crate::cardmem::set_room(Some(RESERVE + 100 * MIB));
        assert!(try_load(1, 10, 60 * MIB));
        assert_eq!((title().budget(), title().used()), (LOWER + 60 * MIB, LOWER + 60 * MIB), "nothing for textures");
        assert!(!try_load(2, 10, 60 * MIB), "past what the look gave");
        assert!(try_load(3, 10, 40 * MIB));
        assert!(!try_load(4, 10, PAGE as u64));
        // The card shows what was taken: no more room than before. Then others give some back.
        crate::cardmem::set_room(Some(RESERVE));
        assert!(!try_load(4, 10, PAGE as u64));
        crate::cardmem::set_room(Some(RESERVE + MIB));
        assert!(try_load(4, 10, MIB));
        // Never past the title's own, whatever the card has.
        crate::cardmem::set_room(Some(16 << 30));
        assert!(try_load(5, 10, 3977 * MIB - title().used()));
        assert!(!try_load(6, 10, PAGE as u64));
        // No figures: as no room.
        give_back(1977 * MIB);
        crate::cardmem::set_room(None);
        assert!(!try_load(7, 10, PAGE as u64));
    }

    /// With no room on the card the textures give way, down to half their share, and a load
    /// passes the lowered budget by a bounded part of that.
    #[test]
    fn without_room_the_textures_give_way_to_half_their_share() {
        let _serial = full();
        set_detail((369 + 50) * MIB);
        assert!(try_load(1, 10, 50 * MIB));
        assert!(!try_load(2, 10, PAGE as u64));
        // As they are thinned the pool comes back to the lowered budget and the next load goes in.
        set_detail((369 + 20) * MIB);
        give_back(30 * MIB);
        assert_eq!(title().budget(), LOWER + 20 * MIB);
        assert!(!try_load(2, 10, MIB), "20 MB are lent and 20 MB are left to give");
        give_back(10 * MIB);
        assert!(try_load(3, 10, 10 * MIB));
        // However much they hold, no more than this past it.
        set_detail(1500 * MIB);
        assert!(try_load(4, 10, GIVE_WAY - 20 * MIB));
        assert!(!try_load(5, 10, PAGE as u64));
    }

    /// The title is told of a full pool by a loan only while there is texture detail to take back.
    #[test]
    fn a_loan_starts_the_thinning_only_while_textures_hold_more_than_they_keep() {
        let _serial = full();
        let told = || Locked::take().starved();
        crate::cardmem::set_room(Some(1024 * MIB));
        set_detail(738 * MIB);
        assert!(try_load(1, 10, MIB));
        assert!(!told(), "at their share");
        set_detail(739 * MIB);
        assert!(try_load(2, 10, MIB));
        assert!(told());
        Locked::take().unstarve();
        // Without room they go lower.
        crate::cardmem::set_room(Some(0));
        set_detail(500 * MIB);
        assert!(try_load(3, 10, MIB));
        assert!(told());
        Locked::take().unstarve();
        // A load that is refused tells it as ever.
        set_detail(0);
        assert!(!try_load(4, 10, MIB));
        assert!(told());
    }

    /// What is lent never lets a texture gain detail: the budget the title reads is the use, and
    /// never under it, as the title could then not even lower a texture.
    #[test]
    fn the_budget_the_title_reads_is_never_under_the_use() {
        let _serial = full();
        for n in 0..200u32 {
            if n % 50 == 0 {
                crate::cardmem::set_room(Some(u64::from(200 - n) * 10 * MIB));
            }
            try_load(n, [10, 40][n as usize % 2], u64::from(n % 7 + 1) * 3 * MIB);
            if n % 3 == 0 {
                give_back(u64::from(n % 5) * 5 * MIB);
            }
            let t = title();
            assert!(t.budget() >= t.used());
            assert!(t.budget() == LOWER || t.budget() - t.used() < PAGE as u64);
        }
        assert!(title().used() > LOWER);
    }

    #[test]
    fn the_switch_says_whose_loads_are_lent_for() {
        let _serial = full();
        for (v, to) in [
            (None, Lent::All),
            (Some("1"), Lent::All),
            (Some(" Scripts "), Lent::Scripts),
            (Some("0"), Lent::Nobody),
            (Some("off"), Lent::Nobody),
        ] {
            assert_eq!(lent(v), to);
        }
        crate::cardmem::set_room(Some(2048 * MIB));
        WHOSE.set(Lent::Scripts);
        assert!(!try_load(1, 10, MIB));
        assert!(try_load(2, 40, MIB));
        WHOSE.set(Lent::All);
        assert!(try_load(1, 10, MIB));
    }

    /// A refused load runs again only once the use, the budget, the card's look, the pause or the
    /// menu is another; one refused by something else than the pool's budget always does.
    #[test]
    fn a_refused_load_is_left_out_until_something_changed() {
        let _serial = full();
        let ran = std::cell::Cell::new(0);
        let once = |pool: bool| {
            let mut map = map_of(&[MIB]);
            let run = || {
                ran.set(ran.get() + 1);
                if pool {
                    refused_here();
                }
                0
            };
            // SAFETY: a map of the title's shape, the test's own for the call.
            assert_eq!(unsafe { load(1, 10, map.as_mut_ptr(), run) }, 0);
            ran.replace(0)
        };
        assert_eq!((once(true), once(true), once(true)), (1, 0, 0));
        assert!(Locked::take().starved());
        give_back(PAGE as u64);
        assert_eq!((once(true), once(true)), (1, 0));
        crate::cardmem::set_room(Some(0));
        assert_eq!((once(true), once(true)), (1, 0));
        super::super::tests::T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        assert_eq!((once(true), once(true)), (1, 0));
        super::super::tests::T_PAUSE.store(0, Relaxed);
        // Refused by the small pieces' own memory.
        assert_eq!((once(false), once(false)), (1, 1));
        WHOSE.set(Lent::Nobody);
        assert_eq!((once(true), once(true)), (1, 1), "switched off");
        assert_eq!(refused_by_source(), "10:13", "all are tries");
    }

    #[test]
    fn a_pass_with_nothing_to_try_waits_for_a_release() {
        let _serial = full();
        NAPS.store(0, Relaxed);
        let naps = |sources: &[(u32, u16)]| {
            pass(|| {
                for &(id, source) in sources {
                    try_load(id, source, MIB);
                }
                1
            });
            NAPS.swap(0, Relaxed)
        };
        assert_eq!(naps(&[]), 0);
        assert_eq!(naps(&[(1, 10), (2, 10)]), 0, "both were tried");
        assert_eq!(naps(&[(1, 10), (2, 10)]), 1);
        assert_eq!(naps(&[(1, 10), (3, 10)]), 0, "one is new");
        assert_eq!(pass(|| 0), 0);
        wake();
    }

    #[test]
    fn waits_are_told_by_the_kind_of_load() {
        let _serial = full();
        for (id, tries) in [(5, 3), (7, 1), (150, 2), (0xF000_0000 | 2000, 1)] {
            for _ in 0..tries {
                assert!(!try_load(id, 10, MIB));
            }
        }
        give_back(MIB);
        assert!(try_load(7, 10, MIB));
        assert_eq!(waited_by_kind(), "TxdStore 2/0.0/1, ExternalAllocationsStore 1/0.0/1, ClipStore 1/0.0/1");
        // The ones still waiting are told again, no new ones.
        assert_eq!(waited_by_kind(), "ExternalAllocationsStore 0/0.0/1, TxdStore 0/0.0/1, ClipStore 0/0.0/1");
        assert_eq!(peek::<8>(8), None, "what is not mapped is not read");
    }

    #[test]
    fn refused_tries_are_counted_by_source() {
        let _serial = full();
        for (source, n) in [(1, 3), (16, 5), (900, 1)] {
            for _ in 0..n {
                assert!(!try_load(1, source, MIB));
            }
        }
        assert_eq!(refused_by_source(), "16:5 1:3 47:1");
        assert_eq!(refused_by_source(), "");
    }

    /// A request manager with a list a thread, each of the requests' sources.
    struct Manager {
        at: Vec<u8>,
        lists: Vec<u8>,
        requests: Vec<Vec<u8>>,
    }

    impl Manager {
        fn new(mode: u32, loads: u32, lists: &[&[u16]]) -> Manager {
            let mut m = Manager { at: vec![0; LIST_AT + 8], lists: vec![0; LIST_SIZE * lists.len()], requests: Vec::new() };
            for (i, sources) in lists.iter().enumerate() {
                let mut r = Vec::new();
                for (n, source) in sources.iter().enumerate() {
                    r.extend_from_slice(&(n as u32).to_le_bytes());
                    r.extend_from_slice(&1.0f32.to_le_bytes());
                    r.extend_from_slice(&u32::from(*source).to_le_bytes());
                }
                let list = &mut m.lists[i * LIST_SIZE..];
                list[LIST_COUNT..LIST_COUNT + 4].copy_from_slice(&(sources.len() as u32).to_le_bytes());
                list[LIST_REQUESTS..LIST_REQUESTS + 8].copy_from_slice(&(r.as_mut_ptr() as usize).to_le_bytes());
                m.requests.push(r);
            }
            let at = m.lists.as_mut_ptr() as usize;
            m.at[MODE..MODE + 4].copy_from_slice(&mode.to_le_bytes());
            m.at[LOADS..LOADS + 4].copy_from_slice(&loads.to_le_bytes());
            m.at[LISTS..LISTS + 4].copy_from_slice(&(lists.len() as u32).to_le_bytes());
            m.at[LIST_AT..LIST_AT + 8].copy_from_slice(&at.to_le_bytes());
            m
        }
        fn loads(&self) -> u32 {
            u32::from_le_bytes(self.at[LOADS..LOADS + 4].try_into().unwrap())
        }
        /// The numbers of the requests in list `i`.
        fn numbers(&self, i: usize) -> Vec<u32> {
            let n = u32::from_le_bytes(self.lists[i * LIST_SIZE + LIST_COUNT..][..4].try_into().unwrap());
            (0..n as usize).map(|r| u32::from_le_bytes(self.requests[i][r * REQUEST..][..4].try_into().unwrap())).collect()
        }
        /// An issue after a refusal, the count as the title sees it in it.
        fn issue(&mut self) -> u32 {
            TRIES.fetch_add(1, Relaxed);
            // SAFETY: a manager of the title's shape, the test's own.
            unsafe {
                let was = before_issue(self.at.as_mut_ptr());
                let seen = self.loads();
                after_issue(self.at.as_mut_ptr(), was);
                seen
            }
        }
    }

    #[test]
    fn needed_requests_alone_go_past_a_loader_full_of_refused_loads() {
        let _serial = full();
        let mut m = Manager::new(0, 512, &[&[1, 40, 16, 41], &[], &[2, 3], &[43]]);
        assert_eq!(m.issue(), 512 - 3);
        assert_eq!(m.loads(), 512, "put back");
        assert_eq!([0, 1, 2, 3].map(|i| m.numbers(i)), [vec![1, 3], vec![], vec![], vec![0]]);
        // At most so many at once, and so many past the bound in all.
        let many = [40u16; 100];
        assert_eq!(Manager::new(0, 512, &[&many]).issue(), 512 - 32);
        assert_eq!(Manager::new(0, 630, &[&many]).issue(), 512 - 10);
        assert_eq!(Manager::new(0, 640, &[&many]).issue(), 640);
        // Up to the loader's records there is no room past the higher bound.
        assert_eq!(Manager::new(1, 1024, &[&many]).issue(), 1024);
    }

    #[test]
    fn an_issue_the_title_can_make_itself_is_left_alone() {
        let _serial = full();
        let mixed: &[&[u16]] = &[&[1, 40]];
        // Room in the loader, by its mode.
        for (mode, loads) in [(0, 511), (1, 700), (2, 1023)] {
            let mut m = Manager::new(mode, loads, mixed);
            assert_eq!(m.issue(), loads);
            assert_eq!(m.numbers(0).len(), 2);
        }
        // Nothing refused since the last issue.
        let mut m = Manager::new(0, 512, mixed);
        TRIES_SEEN.store(TRIES.load(Relaxed), Relaxed);
        // SAFETY: a manager of the title's shape, the test's own.
        assert_eq!(unsafe { before_issue(m.at.as_mut_ptr()) }, None);
        // None needed, the switch off, or the title's own budget.
        assert_eq!(Manager::new(0, 512, &[&[1, 2]]).issue(), 512);
        WHOSE.set(Lent::Nobody);
        assert_eq!(m.issue(), 512);
        WHOSE.set(Lent::All);
        LOWERED.store(0, Relaxed);
        assert_eq!(m.issue(), 512);
        assert_eq!(m.numbers(0).len(), 2);
    }
}
