//! The title's view slots go back to its pool only when no list in flight
//! can name them, and their host slots keep what they showed until then.
//!
//! The title gives a view slot back with `desc_view_pool_free`, a lock-free
//! push onto a list that is last in, first out, with no frame count and no
//! fence: the slot freed last is the next one handed out.
//! Two of its paths free a slot
//! while frames in flight still pick it by the index in their data (a
//! material's parameter change, the mip record's release): lists recorded
//! before the free, and for the mip record's release lists of the frame
//! being recorded at the free, recorded after it, carry the index (the same
//! section). On the console that shows nothing: at most one frame is in
//! flight, and a slot handed out again names nothing until its texture's
//! reads are complete, then complete memory. Here the slot's next view is of
//! a host texture whose bytes are copied in at the next submission, and a
//! list sent before reads the texture's piece of the heap as it was left.
//!
//! So the push waits: [`defer`] (from the detour of `desc_view_pool_free`,
//! on the title's thread) queues the slot, and it is pushed ([`send`], and
//! at each later free) when [`FRAMES`] frames have begun since and every
//! submission started by then has finished. The frames counted are the
//! title's submit thread's (`crate::frame::current`: the frame-begin items it
//! has processed), not its render thread's, and a frame's lists are all
//! submitted once the submit thread begins the next frame. While the render
//! thread records frame M, the last frame whose lists can name the slot is
//! M, and the count is M-2 at least: the render thread waits for the present
//! before the last, no more.
//! Once it has recorded M, that last frame is M+1, which the update thread
//! builds then and whose draw data may name the slot, and the count is M-1
//! at least. Either way the count rises by three before every such list is
//! submitted. Until the
//! push no view can be written in the slot: the pool does not have it. The
//! layer's own state is as before: the detour tells it at the title's call
//! that the slot is freed (`crate::descriptor` `view_slot_freeing`,
//! `view_slot_freed`), and its record reads as no view from then
//! ([`defer`] clears the word the push will overwrite with the list's link;
//! no title code reads a freed slot's record).
//!
//! The same wait keeps the host slot: a slot freed while it showed a texture
//! of `crate::texevents`' registry keeps showing it while the slot waits here
//! (`crate::texevents::freed_held`), for the lists above, which may run up to
//! the push, and one that held a buffer view keeps that
//! (`crate::descriptor::view_slot_freeing`). Just before the push [`send`] ends
//! that hold, and the host slot is made from its record, null
//! (`crate::texevents::slot_returning`, `crate::descriptor::view_slot_returning`): after
//! the push the pool may give the slot to a view on any thread at once, and
//! that view's making must find the hold over. So no record is ever written
//! in a slot whose hold stands, and one clock, this module's, ends both.
//!
//! The pool has no count of its own and `desc_view_pool_alloc` returns 0
//! from an empty list, untested by its callers. More than [`LIMIT`] slots
//! waiting is taken as a fault of this module's: the oldest are pushed
//! early, their holds ended first all the same, counted and said once.
//!
//! What the push calls is the title's function as it was, which is a
//! compare-and-exchange loop on the pool's globals and may run on any
//! thread.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Frames the submit thread must have begun since a free before its stamp
/// is taken (module comment).
pub(crate) const FRAMES: u64 = 3;

/// Slots waiting at most. The pool holds 327,680; a driven run frees up to
/// some 2,800 a frame.
const LIMIT: usize = 65_536;

pub(crate) struct Waiting {
    pub(crate) slot: u64,
    /// The frame of the free.
    pub(crate) frame: u64,
    /// The last submission started when [`FRAMES`] frames had begun since
    /// the free; 0 until then.
    pub(crate) stamp: u64,
}

/// The slots waiting, oldest first, and how many at its front are stamped
/// (with `LARP_SUBMIT_SLOTFREE_CURSOR`): stamping goes from the front and
/// stops at the first too young, and pushes go from the front, so the
/// stamped entries are always a prefix.
pub(crate) struct Queue {
    pub(crate) q: VecDeque<Waiting>,
    pub(crate) stamped: usize,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { q: VecDeque::new(), stamped: 0 });

/// What one pass over the queue did: the slots to push, those of them
/// pushed early for the limit, and the entries looked at and stamped.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct Pass {
    pub(crate) ready: Vec<u64>,
    pub(crate) early: u64,
    visited: u64,
    stamped: u64,
    waited_frames: u64,
}

/// One pass at frame `frame`, with `started` and `finished` the host's last
/// submission started and finished: the entries [`FRAMES`] frames old are
/// stamped, and those whose stamp has finished (or over [`LIMIT`]) leave
/// the front. With `cursor`, stamping begins after the stamped prefix;
/// without, at the front, passing over the stamped ones.
pub(crate) fn pass(queue: &mut Queue, frame: u64, started: u64, finished: u64, cursor: bool) -> Pass {
    let mut out = Pass::default();
    let Queue { q, stamped } = queue;
    if cursor {
        let mut at = (*stamped).min(q.len());
        while let Some(w) = q.get_mut(at) {
            out.visited += 1;
            if frame < w.frame + FRAMES {
                break;
            }
            w.stamp = started.max(1);
            out.stamped += 1;
            at += 1;
        }
        *stamped = at;
    } else {
        // Oldest first, so the frames and the stamps rise along the queue.
        for w in q.iter_mut() {
            out.visited += 1;
            if w.stamp != 0 {
                continue;
            }
            if frame < w.frame + FRAMES {
                break;
            }
            w.stamp = started.max(1);
            out.stamped += 1;
        }
    }
    while let Some(w) = q.front() {
        let over = q.len() > LIMIT;
        if !over && (w.stamp == 0 || finished < w.stamp) {
            break;
        }
        out.early += u64::from(over && (w.stamp == 0 || finished < w.stamp));
        out.waited_frames += frame.saturating_sub(w.frame);
        out.ready.push(w.slot);
        q.pop_front();
        *stamped = stamped.saturating_sub(1);
    }
    out
}

/// `desc_view_pool_free` as it was (`apps/larp` `hooks`), as an address;
/// 0 until the detour is placed.
static PUSH: AtomicUsize = AtomicUsize::new(0);

const DEFERRED: usize = 0;
const PUSHED: usize = 1;
const EARLY: usize = 2;
const WAITED_FRAMES: usize = 3;
/// Host slots made null while their slot waits here: of texture and other
/// views (must be 0: `crate::texevents::freed_held` keeps a registry
/// texture's), of buffer views (must be 0:
/// `crate::descriptor::host::HostHeap::buffer_slot_freeing` keeps them).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const NULLED_WAITING: usize = 4;
const COUNTS: usize = 6;
static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static MOST: AtomicU64 = AtomicU64::new(0);
static EARLY_SAID: AtomicU64 = AtomicU64::new(0);
/// Diagnostics: the slots in [`QUEUE`], by their record's address, for
/// [`nulled`].
#[cfg(feature = "diagnostics")]
static WAITING: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);

/// Diagnostics: whether the slot at `slot` (its record's address) waits
/// here for its push.
#[cfg(feature = "diagnostics")]
pub(crate) fn waits(slot: u64) -> bool {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|w| w.contains(&slot))
}

/// The detour is placed: `push` is `desc_view_pool_free` as it was.
pub fn placed(push: usize) {
    PUSH.store(push, Relaxed);
}

/// Whether frees are kept back from the title's pool: the detour is placed.
pub(crate) fn active() -> bool {
    PUSH.load(Relaxed) != 0
}

/// The title freed the view slot at `slot` (its record's address), and the
/// layer has been told: the record reads as no view from here on, and the
/// slot goes back to the title's pool when no list in flight can name it
/// (module comment). The slots that can go back now do.
pub fn defer(slot: u64) {
    // A write of the record, counted as the layer's writes are
    // (`crate::descriptor::writing`).
    {
        let _writing = crate::descriptor::writing(slot);
        // SAFETY: the slot's record, which the title gave up with this call
        // and which no thread writes until the pool hands the slot out
        // again; the push writes this word.
        unsafe { (slot as *mut u32).write_unaligned(0) };
    }
    FRAME[DEFERRED].fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(slot);
    let frame = crate::frame::current();
    {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.q.push_back(Waiting { slot, frame, stamp: 0 });
        MOST.fetch_max(q.q.len() as u64, Relaxed);
    }
    send();
}

/// Pushes the slots whose wait is over (module comment), each after the
/// layer's hold on its host slot is ended; from [`defer`] and once a
/// submission (`Host::submit`). The holds are ended outside the queue's
/// lock: ending one takes the registry's lock and makes the host slot.
pub(crate) fn send() {
    let push = PUSH.load(Relaxed);
    if push == 0 {
        return;
    }
    let frame = crate::frame::current();
    let (started, finished) = (crate::host::started(), crate::host::finished());
    let Pass { ready, early, visited, stamped, waited_frames } = {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if q.q.is_empty() {
            return;
        }
        pass(&mut q, frame, started, finished, crate::submitwork::slotfree_cursor())
    };
    FRAME[WAITED_FRAMES].fetch_add(waited_frames, Relaxed);
    crate::submitwork::add(crate::submitwork::SLOTS_VISITED, visited);
    crate::submitwork::add(crate::submitwork::SLOTS_STAMPED, stamped);
    crate::submitwork::add(crate::submitwork::SLOTS_PUSHED, ready.len() as u64);
    if early > 0 {
        FRAME[EARLY].fetch_add(early, Relaxed);
        if EARLY_SAID.swap(1, Relaxed) == 0 {
            tracing::warn!(
                "freed view slots: more than {LIMIT} wait to go back to the title's pool; the oldest go back before \
                 their lists have finished (said once; counted in the periodic line)"
            );
        }
    }
    if ready.is_empty() {
        return;
    }
    FRAME[PUSHED].fetch_add(ready.len() as u64, Relaxed);
    // SAFETY: `desc_view_pool_free(slot)` as it was, for a slot the title
    // freed and nothing has taken since; a compare-and-exchange loop on the
    // pool's list, on any thread.
    let push: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(push) };
    for slot in ready {
        #[cfg(feature = "diagnostics")]
        if let Some(w) = WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            w.remove(&slot);
        }
        // Before the push: once the pool has the slot, a view written there
        // on another thread is made at once and must find no hold.
        crate::texevents::slot_returning(slot);
        crate::descriptor::view_slot_returning(slot);
        push(slot);
    }
}

/// Diagnostics: the host slot of the title slot at `handle` was made null;
/// `buffer`: it held a buffer view. Counted if the slot waits here; of
/// texture and other views, counted by `what` it showed (the texture's
/// description) for the periodic line, and the first [`SAID`] since the
/// start or the title's last frame reset ([`frame_reset`]) said with `how`
/// (who made it null). What it showed, if it was so counted.
#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
pub(crate) fn nulled(handle: u64, buffer: bool, what: impl FnOnce() -> String, how: impl FnOnce() -> String) -> Option<String> {
    #[cfg(feature = "diagnostics")]
    if PUSH.load(Relaxed) != 0
        && WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|w| w.contains(&handle))
    {
        FRAME[NULLED_WAITING + usize::from(buffer)].fetch_add(1, Relaxed);
        if !buffer {
            let what = what();
            if NULLED_SAID.fetch_add(1, Relaxed) < SAID {
                tracing::trace!(
                    "freed view slots: the host slot of {handle:#x} made null while the slot is held back: it showed \
                     {what}; {} (frame {})",
                    how(),
                    crate::frame::current()
                );
            }
            *NULLED_BY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).entry(what.clone()).or_insert(0) += 1;
            return Some(what);
        }
    }
    None
}

/// The title's frame reset begins (`crate::dlss::resetting`): diagnostics
/// builds say the next [`SAID`] nulls of [`nulled`] again, those of what the
/// reset releases.
pub(crate) fn frame_reset() {
    #[cfg(feature = "diagnostics")]
    {
        NULLED_SAID.store(0, Relaxed);
        tracing::debug!("freed view slots: the title's frame reset begins (frame {})", crate::frame::current());
    }
}

/// The nulls [`nulled`] says at most, from the start and from each frame
/// reset.
#[cfg(feature = "diagnostics")]
const SAID: u64 = 200;
#[cfg(feature = "diagnostics")]
static NULLED_SAID: AtomicU64 = AtomicU64::new(0);
/// Since the last line: the nulls [`nulled`] counted of texture and other
/// views, by what the slot showed.
#[cfg(feature = "diagnostics")]
static NULLED_BY: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

/// The periodic line (diagnostics builds): per frame, the frees held back
/// and the slots pushed, how long they waited, those pushed early for the
/// limit (must be 0), and the host slots made null while they waited
/// ([`nulled`]), then those of texture and other views by what they showed.
pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64);
        let waiting = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).q.len();
        if c[DEFERRED] > 0.0 || waiting > 0 {
            tracing::debug!(
                "freed view slots per frame: {:.1} held back from the title's pool, {:.1} given back (after {:.1} frames \
                 on average), {:.2} given back early for the limit of {LIMIT} waiting (expected 0); host slots made \
                 null while their slot was held back: of texture and other views {:.2} (expected 0), of buffer views \
                 {:.2} (expected 0); now {waiting} wait, the most since the start {}",
                c[DEFERRED] / frames,
                c[PUSHED] / frames,
                if c[PUSHED] > 0.0 { c[WAITED_FRAMES] / c[PUSHED] } else { 0.0 },
                c[EARLY] / frames,
                c[NULLED_WAITING] / frames,
                c[NULLED_WAITING + 1] / frames,
                MOST.load(Relaxed),
            );
        }
        let by = NULLED_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        if !by.is_empty() {
            let mut by: Vec<(String, u64)> = by.into_iter().collect();
            by.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let kinds = by.len();
            let most: Vec<String> = by.iter().take(16).map(|(what, n)| format!("{n} of {what}")).collect();
            tracing::debug!(
                "freed view slots: host slots of texture and other views made null while held back since the last \
                 line, by what they showed ({kinds} kinds, the 16 most): {}",
                most.join("; ")
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
}

#[cfg(test)]
mod tests {
    use super::{FRAMES, LIMIT, Pass, Queue, Waiting, pass};
    use std::collections::VecDeque;

    fn state(q: &Queue) -> Vec<(u64, u64, u64)> {
        q.q.iter().map(|w| (w.slot, w.frame, w.stamp)).collect()
    }

    /// The cursor's pass gives what the walk from the front gives: the same
    /// slots pushed in the same order, the same stamps, the same queue left,
    /// over frees whose frames are a little out of order (threads that read
    /// the frame and push in another order), finishes that lag, and the limit.
    #[test]
    fn the_cursor_stamps_and_pushes_as_the_walk_from_the_front() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..40 {
            let mut walk = Queue { q: VecDeque::new(), stamped: 0 };
            let mut cursor = Queue { q: VecDeque::new(), stamped: 0 };
            let (mut frame, mut started, mut finished, mut slot) = (10u64, 1u64, 0u64, 0u64);
            let (mut visits_walk, mut visits_cursor) = (0, 0);
            for _ in 0..4000 {
                match next() % 8 {
                    0 => frame += 1,
                    1 | 2 => started += 1,
                    3 => finished = (finished + 1 + next() % 2).min(started),
                    _ => {
                        let n = if round % 10 == 0 { 40 } else { 1 + next() % 4 };
                        for _ in 0..n {
                            slot += 1;
                            let f = frame.saturating_sub(next() % 2);
                            for q in [&mut walk, &mut cursor] {
                                q.q.push_back(Waiting { slot, frame: f, stamp: 0 });
                            }
                        }
                    }
                }
                let a = pass(&mut walk, frame, started, finished, false);
                let b = pass(&mut cursor, frame, started, finished, true);
                visits_walk += a.visited;
                visits_cursor += b.visited;
                assert_eq!((&a.ready, a.early, a.stamped, a.waited_frames), (&b.ready, b.early, b.stamped, b.waited_frames));
                assert_eq!(state(&walk), state(&cursor));
                let prefix = cursor.q.iter().take_while(|w| w.stamp != 0).count();
                assert_eq!(cursor.stamped, prefix, "the count is the stamped prefix");
                assert!(cursor.q.iter().skip(prefix).all(|w| w.stamp == 0), "nothing stamped past the prefix");
            }
            assert!(visits_cursor <= visits_walk);
        }
    }

    /// A slot leaves only once FRAMES frames have begun since its free and the
    /// submission started by then has finished; the cursor's pass looks at a
    /// stamped entry no more after it was stamped.
    #[test]
    fn a_slot_waits_its_frames_and_its_submission_and_is_looked_at_once() {
        let mut q = Queue { q: VecDeque::new(), stamped: 0 };
        for slot in 1..=1000 {
            q.q.push_back(Waiting { slot, frame: 5, stamp: 0 });
        }
        // Too young: one look, nothing stamped.
        let p = pass(&mut q, 5 + FRAMES - 1, 7, 6, true);
        assert_eq!((p.visited, p.stamped, p.ready.len()), (1, 0, 0));
        // Old enough: all stamped with the last started, none pushed (7 not finished).
        let p = pass(&mut q, 5 + FRAMES, 7, 6, true);
        assert_eq!((p.stamped, p.ready.len()), (1000, 0));
        // Further passes look at nothing stamped again, while 7 runs.
        for _ in 0..100 {
            assert_eq!(pass(&mut q, 5 + FRAMES, 8, 6, true), Pass::default());
        }
        // 7 finished: all go, oldest first.
        let p = pass(&mut q, 5 + FRAMES, 8, 7, true);
        assert_eq!(p.ready, (1..=1000).collect::<Vec<_>>());
        assert_eq!((q.q.len(), q.stamped), (0, 0));
    }

    /// Over the limit the oldest go early, stamped or not, and the count follows.
    #[test]
    fn over_the_limit_the_oldest_go_early_and_the_count_stays_the_prefix() {
        let mut q = Queue { q: VecDeque::new(), stamped: 0 };
        for slot in 0..(LIMIT as u64 + 10) {
            q.q.push_back(Waiting { slot, frame: if slot < 4 { 0 } else { 100 }, stamp: 0 });
        }
        let p = pass(&mut q, FRAMES, 3, 0, true);
        assert_eq!(p.ready, (0..10).collect::<Vec<_>>());
        assert_eq!(p.early, 10);
        assert_eq!(q.stamped, 0);
        assert_eq!(q.q.len(), LIMIT);
    }
}
