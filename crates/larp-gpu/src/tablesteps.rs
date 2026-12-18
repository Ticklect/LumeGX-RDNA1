//! `LARP_TABLE_STEPS=1` (a diagnostic switch, nothing changes in what the layer does): where a
//! stage's table-list bind (`crate::draw`'s `State::table_lists`) spends its time, step by step,
//! and how often the bind could have been told from the one before it by a cheap key.
//!
//! The clock is the time-stamp counter (`rdtsc`, read at both ends of a step, no serialising),
//! summed in thread-local counters and handed to the totals every [`FLUSH`] binds, calibrated once
//! against the system clock when the report runs. The timer's own cost is measured at the start
//! (an empty step, and a whole begin and end of one, which an enclosing step also holds) and taken
//! off: each step's time has its own interval's cost and its inner steps' costs removed; the
//! report says how much was removed.
//!
//! A bind is classed at its end as identical (the root table argument is the one the list had:
//! `State::sent`'s `same` after the chunk's view is set, the "table lists" row of `crate::drawcalls`)
//! or not; its steps' times go to that class. The key levels are cumulative, each the one before
//! and one more input, for the identical binds and the rest, each against the last bind of the same
//! stage on the same list:
//! 1. same host list and stage;
//! 2. and the same root tables (handles and what described them);
//! 3. and every table's list stood (nothing noted a new fill, nothing moved it) in the same view
//!    heap and live serial;
//! 4. and the same entries selected by root constants;
//! 5. and the same counts (`stage::moved` and the three emptied counts);
//! 6. and the bind before found nothing owed.
//! The time of the binds that reach a level is what an early-out on that key could skip at most.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Binds between a thread's hand-overs of its counters.
const FLUSH: u32 = 256;

pub(crate) const TOTAL: usize = 0;
pub(crate) const HEAP: usize = 1;
pub(crate) const LIVE: usize = 2;
pub(crate) const COUNTS: usize = 3;
pub(crate) const SETUP: usize = 4;
pub(crate) const STAND: usize = 5;
pub(crate) const LENTRY: usize = 6;
pub(crate) const RENTRY: usize = 7;
pub(crate) const SPUT: usize = 8;
pub(crate) const POST: usize = 9;
pub(crate) const POWN: usize = 10;
pub(crate) const CHUNKS: usize = 11;
pub(crate) const VIEW: usize = 12;
pub(crate) const ENTRIES: usize = 13;
pub(crate) const SAMPLERS: usize = 14;
/// A step the calibration uses.
const SCRATCH: usize = 15;
const NS: usize = 16;
const NAMES: [&str; NS] = [
    "table_lists, whole",
    "heap lookup, host heap, region_in (stage_lists start)",
    "live.begin + seen.begin",
    "counts: stage::moved, refreshes_now, textures_now, objects_now",
    "per table before stand: roots, heap.index, described, picks, Reads, Built/shelf taken",
    "stand, whole (all classes)",
    "  in stand: list_entry",
    "  in stand: read_entry (owed work)",
    "  in stand: put (words written)",
    "per table after stand: Built put back, reach, twins, viewed, Placed",
    "own lists put (stage_lists end)",
    "chunk unification (place + copies)",
    "list_views lookup + made",
    "  in stand: tablefill::entries",
    "sampler_tables (stages without lists)",
    "(calibration)",
];

/// The classes of a `stand` outcome, as `crate::draw`'s `Stood`.
pub(crate) const CLASSES: [&str; 6] = ["anew", "carried", "shelf", "standing, entries made readable", "nothing owed", "retaken"];

/// 0 not asked, 1 off, 2 on.
static STATE: AtomicU8 = AtomicU8::new(0);

struct Consts {
    /// The ticks inside an empty step's interval.
    own: u64,
    /// The ticks a whole empty step adds to an enclosing step's interval.
    full: u64,
    start_tsc: u64,
    start: Instant,
}

static CONSTS: OnceLock<Consts> = OnceLock::new();

#[inline(always)]
fn tsc() -> u64 {
    // SAFETY: reads the time-stamp counter.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[inline(always)]
pub(crate) fn on() -> bool {
    // (Asked several times an entry: a build without the feature has no such question.)
    if !cfg!(any(feature = "steps", feature = "diagnostics", test)) {
        return false;
    }
    match STATE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => init(),
    }
}

#[cold]
fn init() -> bool {
    let asked = std::env::var("LARP_TABLE_STEPS").is_ok_and(|v| v.trim() == "1");
    if asked {
        let start = Instant::now();
        let start_tsc = tsc();
        // Calibrate the timer's own cost with it already on.
        STATE.store(2, Relaxed);
        let mut own: Vec<u64> = (0..20_000)
            .map(|_| {
                let a = tsc();
                let b = tsc();
                b - a
            })
            .collect();
        own.sort_unstable();
        let own = own[own.len() / 2];
        // The consts for the calibration of `full` itself: nothing removed.
        let _ = CONSTS.set(Consts { own: 0, full: 0, start_tsc, start });
        let n = 200_000u64;
        let a = tsc();
        for _ in 0..n {
            let s = begin();
            end(s, SCRATCH);
        }
        let full = (tsc() - a) / n;
        TLS.with(|t| *t.borrow_mut() = Thr::default());
        // `CONSTS` was set once for the calibration; the real ones live beside it.
        let _ = REAL.set(Consts { own, full, start_tsc, start });
        tracing::info!(own_ticks = own, full_ticks = full, "table steps (LARP_TABLE_STEPS): rdtsc timer calibrated");
    } else {
        STATE.store(1, Relaxed);
    }
    asked
}

static REAL: OnceLock<Consts> = OnceLock::new();

#[inline(always)]
fn consts() -> &'static Consts {
    REAL.get().or_else(|| CONSTS.get()).expect("table steps: calibrated")
}

/// What a bind knows of its inputs, for the key levels.
#[derive(Clone, Copy, Default)]
struct Snap {
    list: u64,
    stage: usize,
    compute: bool,
    n: usize,
    tables: [(u64, u64); 6],
    stands: bool,
    heap: usize,
    live: u64,
    picks: u64,
    counts: [u64; 4],
    /// Every table's stand found nothing owed and changed no word.
    clean: bool,
    valid: bool,
}

#[derive(Clone, Copy, Default)]
struct Cls {
    binds: u64,
    ticks: u64,
    entries: u64,
    extra: u64,
}

/// The sums of the binds of one class (identical, or not).
#[derive(Clone, Default)]
struct Side {
    binds: u64,
    t: [u64; NS],
    n: [u64; NS],
    removed: [u64; NS],
    cls: [Cls; 6],
    lvl_n: [u64; 7],
    lvl_t: [u64; 7],
    /// Of the binds reaching the level, those whose own outcome was clean.
    lvl_clean: [u64; 7],
    /// Of the binds reaching the level, ticks of the stand step alone.
    lvl_stand: [u64; 7],
}

#[derive(Clone, Default)]
struct Totals {
    side: [Side; 2],
    candidates: u64,
    skipped: u64,
    compared_pairs: u64,
    skipped_pairs: u64,
    shelf_copy_bytes: u64,
    samp_t: u64,
    samp_n: u64,
    samp_removed: u64,
}

impl Totals {
    fn add(&mut self, other: &Totals) {
        for b in 0..2 {
            let (a, o) = (&mut self.side[b], &other.side[b]);
            a.binds += o.binds;
            for i in 0..NS {
                a.t[i] += o.t[i];
                a.n[i] += o.n[i];
                a.removed[i] += o.removed[i];
            }
            for c in 0..6 {
                a.cls[c].binds += o.cls[c].binds;
                a.cls[c].ticks += o.cls[c].ticks;
                a.cls[c].entries += o.cls[c].entries;
                a.cls[c].extra += o.cls[c].extra;
            }
            for l in 0..7 {
                a.lvl_n[l] += o.lvl_n[l];
                a.lvl_t[l] += o.lvl_t[l];
                a.lvl_clean[l] += o.lvl_clean[l];
                a.lvl_stand[l] += o.lvl_stand[l];
            }
        }
        self.samp_t += other.samp_t;
        self.samp_n += other.samp_n;
        self.samp_removed += other.samp_removed;
        self.candidates += other.candidates;
        self.skipped += other.skipped;
        self.compared_pairs += other.compared_pairs;
        self.skipped_pairs += other.skipped_pairs;
        self.shelf_copy_bytes += other.shelf_copy_bytes;
    }
}

static GLOBAL: Mutex<Option<Totals>> = Mutex::new(None);

/// The bind in progress.
#[derive(Default)]
struct Cur {
    t: [u64; NS],
    n: [u64; NS],
    removed: [u64; NS],
    cls: [Cls; 6],
    snap: Snap,
}

struct Thr {
    /// The ticks of the steps that ended inside the open step, to take off it.
    child: u64,
    cur: Cur,
    acc: Totals,
    since: u32,
    prev: Vec<Snap>,
}

impl Default for Thr {
    fn default() -> Self {
        Thr { child: 0, cur: Cur::default(), acc: Totals::default(), since: 0, prev: vec![Snap::default(); 256] }
    }
}

thread_local! {
    static TLS: RefCell<Thr> = RefCell::new(Thr::default());
}

pub(crate) fn shelf_candidate(pairs: usize, skipped: bool) {
    TLS.with(|t| {
        let acc = &mut t.borrow_mut().acc;
        acc.candidates += 1;
        if skipped {
            acc.skipped += 1;
            acc.skipped_pairs += pairs as u64;
        } else {
            acc.compared_pairs += pairs as u64;
        }
    });
}

pub(crate) fn shelf_copy(bytes: usize) {
    TLS.with(|t| t.borrow_mut().acc.shelf_copy_bytes += bytes as u64);
}

/// An open step.
#[derive(Clone, Copy)]
pub(crate) struct Sec {
    t0: u64,
    saved: u64,
}

/// Opens a step (nothing when off).
#[inline(always)]
pub(crate) fn begin() -> Sec {
    if !on() {
        return Sec { t0: 0, saved: 0 };
    }
    TLS.with(|t| {
        let mut t = t.borrow_mut();
        let saved = std::mem::take(&mut t.child);
        drop(t);
        Sec { t0: tsc(), saved }
    })
}

/// Ends step `id`; its time with the timer's cost off, in ticks.
#[inline(always)]
pub(crate) fn end(s: Sec, id: usize) -> u64 {
    if s.t0 == 0 {
        return 0;
    }
    let t1 = tsc();
    TLS.with(|t| {
        let mut t = t.borrow_mut();
        let c = consts();
        let raw = t1.wrapping_sub(s.t0);
        let corrected = raw.saturating_sub(c.own).saturating_sub(t.child);
        t.cur.t[id] += corrected;
        t.cur.n[id] += 1;
        t.cur.removed[id] += raw - corrected;
        t.child = s.saved + t.child + c.full;
        corrected
    })
}

/// Ends the `stand` step, of outcome class `class` (the order of [`CLASSES`]), with the list's
/// `entries` and the work it did (`extra`: entries carried, or worked).
#[inline(always)]
pub(crate) fn end_stand(s: Sec, class: usize, entries: u64, extra: u64) {
    let ticks = end(s, STAND);
    if s.t0 == 0 {
        return;
    }
    TLS.with(|t| {
        let c = &mut t.borrow_mut().cur.cls[class];
        c.binds += 1;
        c.ticks += ticks;
        c.entries += entries;
        c.extra += extra;
    });
}

/// A bind of table lists begins: what it notes is its own.
#[inline(always)]
pub(crate) fn bind_begin() {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let mut t = t.borrow_mut();
        t.cur = Cur::default();
        t.child = 0;
    });
}

/// A stage that reads tables without lists ended its `sampler_tables`.
pub(crate) fn end_sampler(s: Sec) {
    if s.t0 == 0 {
        return;
    }
    end(s, SAMPLERS);
    TLS.with(|t| {
        let mut t = t.borrow_mut();
        let (ticks, removed) = (t.cur.t[SAMPLERS], t.cur.removed[SAMPLERS]);
        t.cur = Cur::default();
        t.acc.samp_t += ticks;
        t.acc.samp_n += 1;
        t.acc.samp_removed += removed;
    });
}

/// What the stage's table inputs are, noted as `stage_lists` reads them: the table `handle` of a
/// plan table with what described it (`tag`), whether its list stood, the entries selected by
/// root constants (a hash), the outcome clean or not.
#[inline(always)]
pub(crate) fn note_table(handle: u64, tag: u64, stands: bool, picks: u64, clean: bool) {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let s = &mut t.borrow_mut().cur.snap;
        if s.n < s.tables.len() {
            s.tables[s.n] = (handle, tag);
        }
        s.n += 1;
        s.stands = if s.valid { s.stands && stands } else { stands };
        s.picks = if s.valid { s.picks.wrapping_mul(1_099_511_628_211) ^ picks } else { picks };
        s.clean = if s.valid { s.clean && clean } else { clean };
        s.valid = true;
    });
}

/// The state the bind's lists stood under: the view heap, the live serial, the counts.
#[inline(always)]
pub(crate) fn note_under(heap: usize, live: u64, counts: [u64; 4]) {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let s = &mut t.borrow_mut().cur.snap;
        (s.heap, s.live, s.counts) = (heap, live, counts);
    });
}

/// The bind ended at its root table argument: `same` says it was the list's. Adds its steps to the
/// class's, and the levels it reaches against the last bind of the same stage on the same list.
pub(crate) fn classify(same: bool, list: u64, stage: usize, compute: bool) {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let t = &mut *t.borrow_mut();
        let mut s = t.cur.snap;
        if !s.valid {
            return;
        }
        (s.list, s.stage, s.compute) = (list, stage, compute);
        let at = ((list ^ (stage as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15)) as usize ^ usize::from(compute)) % t.prev.len();
        let p = t.prev[at];
        let mut level = 0;
        if p.valid && (p.list, p.stage, p.compute) == (s.list, s.stage, s.compute) {
            level = 1;
            let tables = s.n.min(6);
            if p.n == s.n && p.tables[..tables] == s.tables[..tables] {
                level = 2;
                if s.stands && (p.heap, p.live) == (s.heap, s.live) {
                    level = 3;
                    if p.picks == s.picks {
                        level = 4;
                        if p.counts == s.counts {
                            level = 5;
                            if p.clean {
                                level = 6;
                            }
                        }
                    }
                }
            }
        }
        t.prev[at] = s;
        let b = usize::from(!same);
        let side = &mut t.acc.side[b];
        side.binds += 1;
        for i in 0..NS {
            side.t[i] += t.cur.t[i];
            side.n[i] += t.cur.n[i];
            side.removed[i] += t.cur.removed[i];
        }
        let mut stand_ticks = 0;
        for c in 0..6 {
            let k = t.cur.cls[c];
            side.cls[c].binds += k.binds;
            side.cls[c].ticks += k.ticks;
            side.cls[c].entries += k.entries;
            side.cls[c].extra += k.extra;
            stand_ticks += k.ticks;
        }
        for l in 0..=level {
            side.lvl_n[l] += 1;
            side.lvl_t[l] += t.cur.t[TOTAL];
            side.lvl_clean[l] += u64::from(s.clean);
            side.lvl_stand[l] += stand_ticks;
        }
        t.cur = Cur::default();
        t.since += 1;
        if t.since >= FLUSH {
            t.since = 0;
            let acc = std::mem::take(&mut t.acc);
            GLOBAL.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Totals::default).add(&acc);
        }
    });
}

/// The report of the window of `frames` frames.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let Some(totals) = GLOBAL.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let c = consts();
    let ns_per_tick = c.start.elapsed().as_nanos() as f64 / tsc().wrapping_sub(c.start_tsc).max(1) as f64;
    let ms = |ticks: u64| ticks as f64 * ns_per_tick / 1e6 / frames;
    let each = |ticks: u64, n: u64| if n > 0 { ticks as f64 * ns_per_tick / n as f64 } else { 0.0 };
    let per = |n: u64| n as f64 / frames;
    let [yes, no] = &totals.side;
    tracing::info!(
        "table shelf per frame: {:.0} eligible, {:.0} skipped, {:.0} record pairs compared, {:.0} skipped, {:.0} payload bytes copied",
        per(totals.candidates),
        per(totals.skipped),
        per(totals.compared_pairs),
        per(totals.skipped_pairs),
        per(totals.shelf_copy_bytes)
    );
    tracing::info!(
        "table steps (LARP_TABLE_STEPS): binds a frame: identical {:.0}, not identical {:.0}; timer: {:.2} ns an empty step's interval, {:.2} ns a whole step; {:.3} ns a tick",
        per(yes.binds),
        per(no.binds),
        c.own as f64 * ns_per_tick,
        c.full as f64 * ns_per_tick,
        ns_per_tick
    );
    for i in 0..SAMPLERS + 1 {
        let (n_y, n_n) = (yes.n[i], no.n[i]);
        if i == SAMPLERS {
            if totals.samp_n > 0 {
                tracing::info!(
                    "table step {}: calls {:.0} a frame, {:.3} ms a frame, {:.0} ns each, timer removed {:.3} ms a frame",
                    NAMES[i],
                    per(totals.samp_n),
                    ms(totals.samp_t),
                    each(totals.samp_t, totals.samp_n),
                    ms(totals.samp_removed)
                );
            }
            continue;
        }
        if n_y + n_n == 0 {
            continue;
        }
        tracing::info!(
            "table step {}: calls a frame identical {:.0} not {:.0}; ms a frame identical {:.3} not {:.3}; ns each identical {:.0} not {:.0}; timer removed ms a frame identical {:.3} not {:.3}",
            NAMES[i],
            per(n_y),
            per(n_n),
            ms(yes.t[i]),
            ms(no.t[i]),
            each(yes.t[i], n_y),
            each(no.t[i], n_n),
            ms(yes.removed[i]),
            ms(no.removed[i])
        );
    }
    for (b, side) in [("identical", yes), ("not identical", no)] {
        let parts = side.t[HEAP] + side.t[LIVE] + side.t[COUNTS] + side.t[SETUP] + side.t[STAND] + side.t[POST] + side.t[POWN] + side.t[CHUNKS] + side.t[VIEW];
        tracing::info!(
            "table step other (whole minus the steps), {b}: {:.3} ms a frame, {:.0} ns each",
            ms(side.t[TOTAL].saturating_sub(parts)),
            each(side.t[TOTAL].saturating_sub(parts), side.binds)
        );
        let text: Vec<String> = (0..6)
            .filter(|&k| side.cls[k].binds > 0)
            .map(|k| {
                let c = side.cls[k];
                format!(
                    "{}: {:.0} a frame, {:.3} ms a frame, {:.0} ns each, {:.1} entries a list, {:.1} {} each",
                    CLASSES[k],
                    per(c.binds),
                    ms(c.ticks),
                    each(c.ticks, c.binds),
                    c.entries as f64 / c.binds as f64,
                    c.extra as f64 / c.binds as f64,
                    "owed after"
                )
            })
            .collect();
        tracing::info!("table stand by outcome, {b} binds: {}", text.join("; "));
        let levels: Vec<String> = (1..7)
            .map(|l| {
                format!(
                    "L{l}: {:.1}% of binds, {:.3} ms a frame whole ({:.3} in stand), {:.1}% clean",
                    side.lvl_n[l] as f64 * 100.0 / side.binds.max(1) as f64,
                    ms(side.lvl_t[l]),
                    ms(side.lvl_stand[l]),
                    side.lvl_clean[l] as f64 * 100.0 / side.lvl_n[l].max(1) as f64
                )
            })
            .collect();
        tracing::info!("table key levels, {b} binds ({:.0} a frame, {:.3} ms a frame whole): {}", per(side.binds), ms(side.t[TOTAL]), levels.join("; "));
    }
}
