//! The title's graphics records go back to their pools only when no list in
//! flight can read them.
//!
//! What a surface's shaders read of its material by index is in 25 pools of
//! the graphics heap: 24 of parts (constants and texture slots, a pool for
//! each kind and size of part) and one of 48-byte records, each naming a
//! part of every kind by its index. A part that changes (a texture's levels
//! arrive) is not written where it lies: the title takes another from the
//! pool, writes it, takes another record that names it, and gives the old
//! ones back. The pools are last in, first out, so the next change of any
//! material gets what was given back last.
//!
//! The title gives back by adding the index to a list, and once an update
//! swaps two such lists and frees what is on the one it swaps to, so an
//! index is free after one swap to two, by no fence. A list of the frame
//! before the give-back is certain to have finished at the second swap (the
//! render thread waits for the card's end of the present before the last),
//! not at the first: what is given back before an update's own swap may
//! be written again while that frame's lists still run. (Of a like pool of
//! 1,280-byte blocks the title keeps three lists.) A list that reads it then
//! draws with another material's constants and textures.
//!
//! So a give-back waits here first ([`give_back`], from the detours of the
//! title's two) on `crate::slotfree`'s clock: three frames of the submit
//! thread begun since, and every submission started by then finished. What
//! is due goes onto the title's list as it did, at the start of the swap
//! ([`due`]) on the swap's own thread: the title's give-back reads which list
//! is current after it has taken its place, so it may not run beside the
//! swap from a thread of ours.
//!
//! **Bound.** While an index waits its record stays taken. A pool keeps a
//! quarter of its records free or on their way ([`Room`]): with less, the
//! oldest go back before their time, counted ([`Counts::early`]), as they
//! did without the wait.
//!
//! **Count.** Each record written ([`taken`]) is looked up by its last
//! give-back: whether a submission started by then still ran, and whether
//! fewer than three frames had begun since. One line a minute ([`due`]).
//!
//! Cost: one lock at a give-back and one at a rebuild, both per change of a
//! material, and one at the swap, once an update, which looks at the waiting
//! that are due and at 25 pool heads. Nothing is done per draw.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::slotfree::{FRAMES, Queue, Waiting, pass};

/// Pools of parts; the pool of 48-byte records is numbered after them.
pub const PARTS: usize = 24;
pub const RECORDS: usize = PARTS;
const POOLS: usize = PARTS + 1;

/// The most handed to one of the title's two lists at a swap: it has 40,000
/// places and no check.
const MOST_AT_ONCE: usize = 32_768;

/// `LARP_RECORD_HOLD=0`: records go back to the title's pools as the title
/// gives them back; they are only counted.
fn hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_RECORD_HOLD").map_or(true, |v| v.trim() != "0");
        if !on {
            tracing::info!("graphics records: given back to the title's pools at once (LARP_RECORD_HOLD=0)");
        }
        on
    })
}

/// A pool as it is at a swap: where its descriptor lies (0: not made), its
/// records, and how many of them are taken.
#[derive(Clone, Copy, Default, Debug)]
pub struct Room {
    pub pool: usize,
    pub count: u32,
    pub taken: u32,
}

/// The clock: frames begun, and the last submission started and finished.
#[derive(Clone, Copy, Debug)]
struct Now {
    frame: u64,
    started: u64,
    finished: u64,
}

fn now() -> Now {
    Now { frame: crate::frame::current(), started: crate::host::started(), finished: crate::host::finished() }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Counts {
    given: u64,
    /// Given back before their time to keep a pool from running dry.
    early: u64,
    /// Written again while a submission started before the give-back ran.
    running: u64,
    /// Written again before three frames had begun since the give-back.
    soon: u64,
    /// The most waiting at a swap.
    most: usize,
}

struct Pool {
    waiting: Queue,
    /// The descriptor the waiting indices are of.
    of: usize,
    /// Handed to the title's list at the last swap, which frees them at this
    /// one.
    on_their_way: usize,
    /// Per record: 1 + the frame of its last give-back, and the last
    /// submission started then; 0: none since it was last written.
    given: Vec<(u64, u64)>,
}

struct Hold {
    pools: [Pool; POOLS],
    counts: Counts,
}

impl Hold {
    const fn new() -> Self {
        const POOL: Pool = Pool { waiting: Queue { q: VecDeque::new(), stamped: 0 }, of: 0, on_their_way: 0, given: Vec::new() };
        Hold { pools: [POOL; POOLS], counts: Counts { given: 0, early: 0, running: 0, soon: 0, most: 0 } }
    }

    /// Record `index` of `pool` is given back; with `keep` it waits here.
    fn give_back(&mut self, pool: usize, index: u32, keep: bool, now: Now) {
        self.counts.given += 1;
        let p = &mut self.pools[pool];
        let at = index as usize;
        if at >= p.given.len() {
            p.given.resize(at + 1, (0, 0));
        }
        p.given[at] = (now.frame + 1, now.started);
        if keep {
            p.waiting.q.push_back(Waiting { slot: u64::from(index), frame: now.frame, stamp: 0 });
        }
    }

    /// Record `index` of `pool` was taken and written.
    fn taken(&mut self, pool: usize, index: u32, now: Now) {
        let Some(given) = self.pools[pool].given.get_mut(index as usize) else { return };
        let (frame, started) = std::mem::take(given);
        if frame == 0 {
            return;
        }
        self.counts.running += u64::from(now.finished < started);
        self.counts.soon += u64::from(now.frame < frame - 1 + FRAMES);
    }

    /// At a swap: the records whose wait is over, and those that go early
    /// for their pool's room, as (pool, index), oldest first in each pool.
    fn due(&mut self, rooms: &[Room; POOLS], now: Now) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        let mut waiting = 0;
        // How many the parts' list and the records' list take yet.
        let mut places = [MOST_AT_ONCE; 2];
        for (n, (p, room)) in self.pools.iter_mut().zip(rooms).enumerate() {
            if p.of != room.pool {
                // The pool is another one (or made just now): what waits is
                // no index of it.
                if p.of != 0 {
                    p.waiting = Queue { q: VecDeque::new(), stamped: 0 };
                    p.given.clear();
                    p.on_their_way = 0;
                }
                p.of = room.pool;
            }
            if p.waiting.q.is_empty() {
                p.on_their_way = 0;
                continue;
            }
            let places = &mut places[usize::from(n == RECORDS)];
            let before = out.len();
            // What is due leaves the front; what finds no place on the
            // title's list goes back there, for the next swap.
            let over = pass(&mut p.waiting, now.frame, now.started, now.finished, true);
            self.counts.early += over.early;
            let fits = over.ready.len().min(*places);
            for &slot in over.ready[fits..].iter().rev() {
                p.waiting.q.push_front(Waiting { slot, frame: 0, stamp: 1 });
                p.waiting.stamped += 1;
            }
            out.extend(over.ready[..fits].iter().map(|&slot| (n, slot as u32)));
            *places -= fits;
            // The oldest of the rest, where the pool would be left with
            // less than a quarter.
            let free = room.count.saturating_sub(room.taken) as usize;
            let short = (room.count as usize / 4).saturating_sub(free + p.on_their_way + fits).min(p.waiting.q.len()).min(*places);
            for w in p.waiting.q.drain(..short) {
                out.push((n, w.slot as u32));
            }
            p.waiting.stamped = p.waiting.stamped.saturating_sub(short);
            *places -= short;
            self.counts.early += short as u64;
            p.on_their_way = out.len() - before;
            waiting += p.waiting.q.len();
        }
        self.counts.most = self.counts.most.max(waiting);
        out
    }
}

static HOLD: Mutex<Hold> = Mutex::new(Hold::new());
/// The title's give-backs, its swap and its rebuild are all detoured.
static PLACED: AtomicBool = AtomicBool::new(false);

fn lock() -> std::sync::MutexGuard<'static, Hold> {
    HOLD.lock().unwrap_or_else(|e| e.into_inner())
}

/// The detours are all in: from now on give-backs are counted and wait.
pub fn placed() {
    PLACED.store(true, Relaxed);
    hold();
}

/// The title gives record `index` of `pool` back ([`RECORDS`], or a pool of
/// parts): whether it waits here. If not, the caller gives it back.
pub fn give_back(pool: usize, index: u32) -> bool {
    // An index no pool has (the free-list link has 17 bits) is the title's.
    if !PLACED.load(Relaxed) || pool >= POOLS || index >= 0x1_FFFF {
        return false;
    }
    let keep = hold();
    lock().give_back(pool, index, keep, now());
    keep
}

/// The title took these records, as (pool, index), and wrote them.
pub fn taken(records: &[(usize, u32)]) {
    if !PLACED.load(Relaxed) || records.is_empty() {
        return;
    }
    let now = now();
    let mut hold = lock();
    for &(pool, index) in records {
        if pool < POOLS {
            hold.taken(pool, index, now);
        }
    }
}

/// The title is about to swap its lists of given-back records: those to give
/// back first, as (pool, index), with the title's functions, on this thread.
/// Says the counts once a minute.
pub fn due(rooms: &[Room; PARTS + 1]) -> Vec<(usize, u32)> {
    static SAID: Mutex<Option<Instant>> = Mutex::new(None);
    if !PLACED.load(Relaxed) {
        return Vec::new();
    }
    let (out, counts) = {
        let mut hold = lock();
        let out = hold.due(rooms, now());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        let minute = said.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(60);
        let counts = (minute && hold.counts.given > 0).then(|| std::mem::take(&mut hold.counts));
        if minute {
            *said = Some(Instant::now());
        }
        (out, counts)
    };
    if let Some(c) = counts {
        tracing::info!(
            "graphics records: in the last minute {} given back; written again while a submission from before still ran: \
             {} (expected 0), before three frames had begun: {}{}; given back early for room: {} \
             (expected 0); at most {} waited",
            c.given,
            c.running,
            c.soon,
            if hold() { " (expected 0)" } else { " (LARP_RECORD_HOLD=0)" },
            c.early,
            c.most
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's pool as its code has it: a free list, last in, first
    /// out, and two lists of records given back, swapped once an update.
    struct Title {
        free: Vec<u32>,
        count: u32,
        lists: [Vec<u32>; 2],
        current: usize,
        /// Which material wrote each record last.
        holds: Vec<u32>,
    }

    impl Title {
        fn new(count: u32) -> Self {
            Title { free: (0..count).rev().collect(), count, lists: Default::default(), current: 0, holds: vec![0; count as usize] }
        }
        fn take(&mut self, material: u32) -> Option<u32> {
            let index = self.free.pop()?;
            self.holds[index as usize] = material;
            Some(index)
        }
        fn give_back(&mut self, index: u32) {
            self.lists[self.current].push(index);
        }
        fn swap(&mut self) {
            self.current ^= 1;
            let due = std::mem::take(&mut self.lists[self.current]);
            self.free.extend(due);
        }
        fn rooms(&self) -> [Room; POOLS] {
            let mut rooms = [Room::default(); POOLS];
            rooms[RECORDS] = Room { pool: 1, count: self.count, taken: self.count - self.free.len() as u32 };
            rooms
        }
    }

    struct Ran {
        /// Reads by a list of a record another material had written since.
        wrong: u32,
        /// Rebuilds the pool had no record for.
        dry: u32,
        counts: Counts,
    }

    /// `materials` materials, `rebuilt` of them rebuilt in each of 400
    /// updates, some before the update's swap and some after; each frame's
    /// one submission reads every material's record and finishes `behind`
    /// frames later.
    fn play(count: u32, materials: u32, rebuilt: u32, behind: u64, keep: bool) -> Ran {
        let mut title = Title::new(count);
        let mut hold = Hold::new();
        let mut index: Vec<u32> = (0..materials).map(|m| title.take(m).unwrap()).collect();
        let mut flights: VecDeque<(u64, Vec<u32>)> = VecDeque::new();
        let (mut wrong, mut dry, mut next) = (0, 0, 0);
        for frame in 10..410u64 {
            let now = Now { frame, started: frame - 1, finished: frame - 1 - behind };
            let mut rebuild = |title: &mut Title, hold: &mut Hold, n: u32| {
                for _ in 0..n {
                    let m = next % materials;
                    next += 1;
                    let Some(new) = title.take(m) else {
                        dry += 1;
                        continue;
                    };
                    let old = std::mem::replace(&mut index[m as usize], new);
                    hold.taken(RECORDS, new, now);
                    hold.give_back(RECORDS, old, keep, now);
                    if !keep {
                        title.give_back(old);
                    }
                }
            };
            rebuild(&mut title, &mut hold, rebuilt / 2);
            for (pool, index) in hold.due(&title.rooms(), now) {
                assert_eq!(pool, RECORDS);
                title.give_back(index);
            }
            title.swap();
            rebuild(&mut title, &mut hold, rebuilt - rebuilt / 2);
            flights.push_back((frame, index.clone()));
            // The card reads until its submission is finished.
            for (_, reads) in &flights {
                wrong += reads.iter().enumerate().filter(|&(m, &r)| title.holds[r as usize] != m as u32).count() as u32;
            }
            while flights.front().is_some_and(|f| f.0 + behind <= frame) {
                flights.pop_front();
            }
        }
        Ran { wrong, dry, counts: hold.counts }
    }

    /// As the title gives them back, records are written again while a frame
    /// before reads them, and the count says so; with the wait never.
    #[test]
    fn a_record_is_not_written_again_while_a_list_in_flight_reads_it() {
        let old = play(4000, 1000, 40, 2, false);
        assert!(old.wrong > 0 && old.counts.running > 0 && old.counts.soon > 0, "{} {:?}", old.wrong, old.counts);
        for behind in [0, 1, 2, 3, 6] {
            let new = play(4000, 1000, 40, behind, true);
            assert_eq!((new.wrong, new.dry), (0, 0), "{behind} behind");
            assert_eq!((new.counts.running, new.counts.soon, new.counts.early), (0, 0, 0), "{behind} behind");
            assert!(new.counts.most > 0);
        }
    }

    /// The wait does not run a pool dry that the title's own form does not,
    /// also when the card stands still: the oldest go early, and are counted.
    #[test]
    fn the_wait_never_runs_a_pool_dry() {
        assert_eq!(play(1000, 600, 60, 9, false).dry, 0);
        let new = play(1000, 600, 60, 9, true);
        assert_eq!(new.dry, 0);
        assert!(new.counts.early > 0);
        // A pool that is nearly full of records in use: as the title's form.
        assert_eq!(play(1000, 900, 30, 9, false).dry, 0);
        assert_eq!(play(1000, 900, 30, 9, true).dry, 0);
    }

    /// No more go to one of the title's lists at a swap than it has places;
    /// the rest go at the next, once each and in order.
    #[test]
    fn a_swap_takes_no_more_than_the_titles_list_holds() {
        let mut hold = Hold::new();
        let mut rooms = [Room::default(); POOLS];
        rooms[3] = Room { pool: 1, count: 100_000, taken: 50_000 };
        let mut now = Now { frame: 1, started: 1, finished: 1 };
        hold.due(&rooms, now);
        for i in 0..50_000 {
            hold.give_back(3, i, true, now);
        }
        now.frame += FRAMES;
        let first = hold.due(&rooms, now);
        assert_eq!(first.len(), MOST_AT_ONCE);
        let second = hold.due(&rooms, now);
        let all: Vec<u32> = first.iter().chain(&second).map(|r| r.1).collect();
        assert_eq!(all, (0..50_000).collect::<Vec<_>>());
        assert!(hold.due(&rooms, now).is_empty());
    }

    /// What waits for a pool that is made anew is dropped: its indices are
    /// free in the new one.
    #[test]
    fn a_pool_made_anew_gets_no_index_of_the_old_one() {
        let mut hold = Hold::new();
        let mut rooms = [Room::default(); POOLS];
        rooms[RECORDS] = Room { pool: 1, count: 100, taken: 10 };
        let mut now = Now { frame: 1, started: 1, finished: 1 };
        hold.due(&rooms, now);
        hold.give_back(RECORDS, 5, true, now);
        rooms[RECORDS].pool = 2;
        now.frame += FRAMES;
        assert!(hold.due(&rooms, now).is_empty());
        assert!(hold.due(&rooms, now).is_empty());
    }
}
