//! `LARP_ENTRY_STEPS=1` (a diagnostic switch, nothing changes in what the layer does): where one
//! entry of a table's list (`crate::draw`'s `State::list_entry`, and what `State::stand` does
//! around it) spends its time, by step and by kind of entry; how often the same entry is resolved
//! again, by candidate key.
//!
//! The clock and the way the timer's own cost is taken off are those of [`crate::tablesteps`]
//! (`rdtsc`, summed in thread-local counters, handed over every [`FLUSH`] entries). Events that are
//! no step (lock takes, hash lookups, view makes, bytes of title memory read) are counted with the
//! entry kind they happened under.
//!
//! Repetition: each resolved entry has three keys, each the one before and more:
//! 1. K1: the 32 bytes of the title's record at the entry's handle (what view it names);
//! 2. K2: K1, the class the layout names the entry as, and whether the stage reads it;
//! 3. K3: K2 and the epochs that decide whether its memory is made readable (`stage::moved`, the
//!    three emptied counts, the host list's refresh epoch and texture writes).
//!
//! For each: the entries resolved again within one host list, within one thread's frame, and by any
//! thread in the frame, and the fraction of a frame's distinct keys the frame before had. Within a
//! list a repeat also says whether it came to the same word and owed state as the first
//! resolution (a weaker key that does not would hand out a stale word).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const FLUSH: u32 = 512;

pub(crate) const TOTAL: usize = 0;
pub(crate) const RECORD: usize = 1;
pub(crate) const QUICK: usize = 2;
pub(crate) const TAKE: usize = 3;
pub(crate) const SEEN: usize = 4;
pub(crate) const READABLE: usize = 5;
pub(crate) const VIEWFN: usize = 6;
pub(crate) const CONSTANTS: usize = 7;
pub(crate) const SINGLE: usize = 8;
pub(crate) const MAKE: usize = 9;
pub(crate) const RD_PLACED: usize = 10;
pub(crate) const RD_COPY: usize = 11;
pub(crate) const RD_USE: usize = 12;
pub(crate) const RD_TEXTURE: usize = 13;
pub(crate) const SEEN_NAMED: usize = 14;
pub(crate) const SEEN_TEXTURE: usize = 15;
pub(crate) const SEEN_MADE: usize = 16;
pub(crate) const SEEN_READY: usize = 17;
pub(crate) const C_RECORD: usize = 18;
pub(crate) const C_BEFORE: usize = 19;
pub(crate) const C_BYTES: usize = 20;
pub(crate) const C_STORE: usize = 21;
pub(crate) const C_SETUP: usize = 22;
pub(crate) const C_OWE: usize = 23;
pub(crate) const C_PUT: usize = 24;
const SCRATCH: usize = 25;
const NS: usize = 26;
const NAMES: [&str; NS] = [
    "list_entry, whole",
    "staged_record (32 bytes of title memory)",
    "quick path (quick, numbered, named, ready)",
    "stage::take",
    "staged bookkeeping (named, is_texture_view, ready, made_ready)",
    "readable (whole, as called here)",
    "descriptor::view(handle)",
    "table_constants",
    "single (a slot of the list's own)",
    "make_held / make_null_for / raw_at (host view made)",
    "  in readable: placed_texture",
    "  in readable: buffer copy (resolved or buffer_copy)",
    "  in readable: shadow use, refresh, gpu_writes",
    "  in readable: texture side, alias, uses",
    "  in staged bookkeeping: named test/set, count_view, numbered",
    "  in staged bookkeeping: is_texture_view",
    "  in staged bookkeeping: ready (first) and made_ready",
    "  in staged bookkeeping: ready (last)",
    "construction, per entry: the 32-byte record read",
    "construction, per entry: before/carries/kept",
    "construction, per entry: bytes_word",
    "construction, per entry: stores (changed, word, at, records, entries)",
    "construction, per list: setup (shelf, entries, census, resizes)",
    "construction, per list: owe",
    "construction, per list: put",
    "(calibration)",
];

pub(crate) const K_NULL: usize = 0;
pub(crate) const K_QUICK: usize = 1;
pub(crate) const K_FOUND: usize = 2;
pub(crate) const K_MADE: usize = 3;
pub(crate) const K_REFUSED: usize = 4;
pub(crate) const K_CONST: usize = 5;
pub(crate) const K_VIEW: usize = 6;
const NK: usize = 7;
const KINDS: [&str; NK] = [
    "null (no record or no view)",
    "staged, named already (quick)",
    "staged, found (kept view of the table)",
    "staged, made now",
    "refused (null view of its kind)",
    "constant buffer view",
    "single slot view (other, direct)",
];

pub(crate) const EV_BYTES: usize = 0;
pub(crate) const EV_LOCK_KEPT: usize = 1;
pub(crate) const EV_LOCK_SHARD: usize = 2;
pub(crate) const EV_LOCK_RANGED: usize = 3;
pub(crate) const EV_MADE_KEPT: usize = 4;
pub(crate) const EV_HASH_FALLBACK: usize = 5;
pub(crate) const EV_HASH_SHARD: usize = 6;
pub(crate) const EV_D3D_SRV: usize = 7;
pub(crate) const EV_D3D_UAV: usize = 8;
pub(crate) const EV_D3D_CBV: usize = 9;
pub(crate) const EV_HELD_PUSH: usize = 10;
pub(crate) const EV_LOCK_MINE: usize = 11;
pub(crate) const EV_LOCK_SLOT: usize = 12;
const NE: usize = 13;
const EVENTS: [&str; NE] = [
    "title bytes read",
    "lock: kept entry",
    "lock: placed shard",
    "lock: ranged index",
    "views made (make_kept)",
    "hash lookup: fallback",
    "hash lookup: placed shard map",
    "D3D12 CreateShaderResourceView",
    "D3D12 CreateUnorderedAccessView",
    "D3D12 CreateConstantBufferView",
    "allocation: held resource pushed",
    "lock: this thread's staging set",
    "lock: a slot's kept resource",
];

pub(crate) const CLASSES: [&str; 6] = ["anew", "carried", "shelf", "standing, entries made readable", "nothing owed", "retaken"];

static STATE: AtomicU8 = AtomicU8::new(0);

struct Consts {
    own: u64,
    full: u64,
    start_tsc: u64,
    start: Instant,
}

static CONSTS: OnceLock<Consts> = OnceLock::new();
static REAL: OnceLock<Consts> = OnceLock::new();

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
    let asked = std::env::var("LARP_ENTRY_STEPS").is_ok_and(|v| v.trim() == "1");
    if asked {
        let start = Instant::now();
        let start_tsc = tsc();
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
        let _ = CONSTS.set(Consts { own: 0, full: 0, start_tsc, start });
        let n = 200_000u64;
        let a = tsc();
        for _ in 0..n {
            let s = begin();
            end(s, SCRATCH);
        }
        let full = (tsc() - a) / n;
        TLS.with(|t| *t.borrow_mut() = Thr::default());
        let _ = REAL.set(Consts { own, full, start_tsc, start });
        tracing::info!(own_ticks = own, full_ticks = full, "entry steps (LARP_ENTRY_STEPS): rdtsc timer calibrated");
    } else {
        STATE.store(1, Relaxed);
    }
    asked
}

#[inline(always)]
fn consts() -> &'static Consts {
    REAL.get().or_else(|| CONSTS.get()).expect("entry steps: calibrated")
}

#[derive(Clone, Default)]
struct Acc {
    n: [u64; NK],
    t: [[u64; NS]; NK],
    c: [[u64; NS]; NK],
    ev: [[u64; NE]; NK],
    ev_out: [u64; NE],
    /// Construction steps by the class of the stand that did them.
    ct: [[u64; NS]; 6],
    cc: [[u64; NS]; 6],
    cls_n: [u64; 6],
}

impl Acc {
    fn add(&mut self, o: &Acc) {
        for k in 0..NK {
            self.n[k] += o.n[k];
            for i in 0..NS {
                self.t[k][i] += o.t[k][i];
                self.c[k][i] += o.c[k][i];
            }
            for e in 0..NE {
                self.ev[k][e] += o.ev[k][e];
            }
        }
        for e in 0..NE {
            self.ev_out[e] += o.ev_out[e];
        }
        for k in 0..6 {
            self.cls_n[k] += o.cls_n[k];
            for i in 0..NS {
                self.ct[k][i] += o.ct[k][i];
                self.cc[k][i] += o.cc[k][i];
            }
        }
    }
}

/// What a frame's entries did, by thread, summed.
#[derive(Clone, Default)]
struct FrameAgg {
    n: u64,
    list_hit: [u64; 3],
    list_mismatch: [u64; 3],
    list_word_differs: [u64; 3],
    thread_hit: [u64; 3],
}

#[derive(Default)]
struct Global {
    acc: Acc,
    aggs: BTreeMap<u64, FrameAgg>,
    sets: BTreeMap<u64, [HashSet<u64>; 3]>,
    max_frame: u64,
}

static GLOBAL: Mutex<Option<Global>> = Mutex::new(None);

struct Thr {
    child: u64,
    cur_t: [u64; NS],
    cur_c: [u64; NS],
    cur_n: [u64; NS],
    kind: usize,
    cur_ev: [u64; NE],
    acc: Acc,
    since: u32,
    frame: u64,
    agg: FrameAgg,
    per_list: [HashMap<u64, (u32, bool)>; 3],
    per_thread: [HashSet<u64>; 3],
}

impl Default for Thr {
    fn default() -> Self {
        Thr {
            child: 0,
            cur_t: [0; NS],
            cur_c: [0; NS],
            cur_n: [0; NS],
            kind: 0,
            cur_ev: [0; NE],
            acc: Acc::default(),
            since: 0,
            frame: 0,
            agg: FrameAgg::default(),
            per_list: Default::default(),
            per_thread: Default::default(),
        }
    }
}

thread_local! {
    static TLS: RefCell<Thr> = RefCell::new(Thr::default());
}

#[derive(Clone, Copy)]
pub(crate) struct Sec {
    t0: u64,
    saved: u64,
}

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

/// Ends step `id`; the steps of a construction (`C_*`) are counted apart from an entry's.
#[inline(always)]
pub(crate) fn end(s: Sec, id: usize) {
    if s.t0 == 0 {
        return;
    }
    let t1 = tsc();
    TLS.with(|t| {
        let mut t = t.borrow_mut();
        let c = consts();
        let raw = t1.wrapping_sub(s.t0);
        let corrected = raw.saturating_sub(c.own).saturating_sub(t.child);
        t.cur_n[id] += 1;
        if id >= C_RECORD && id != SCRATCH {
            t.cur_c[id] += corrected;
        } else {
            t.cur_t[id] += corrected;
        }
        t.child = s.saved + t.child + c.full;
    });
}

/// Counts an event.
#[inline(always)]
pub(crate) fn ev(e: usize) {
    if on() {
        TLS.with(|t| t.borrow_mut().cur_ev[e] += 1);
    }
}

/// Counts `n` events.
#[inline(always)]
pub(crate) fn ev_n(e: usize, n: u64) {
    if on() {
        TLS.with(|t| t.borrow_mut().cur_ev[e] += n);
    }
}

/// An entry begins: the steps noted are its own.
#[inline(always)]
pub(crate) fn entry_begin() {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let t = &mut *t.borrow_mut();
        t.cur_t = [0; NS];
        for i in 0..C_RECORD {
            t.cur_n[i] = 0;
        }
        // What ran since the last entry (construction, reads) is not this entry's.
        for e in 0..NE {
            t.acc.ev_out[e] += t.cur_ev[e];
            t.cur_ev[e] = 0;
        }
        t.child = 0;
    });
}

/// The entry resolved as kind `kind` (the last noted counts).
#[inline(always)]
pub(crate) fn set_kind(kind: usize) {
    if on() {
        TLS.with(|t| t.borrow_mut().kind = kind);
    }
}

/// The kind the entry just resolved was noted as.
pub(crate) fn kind() -> usize {
    TLS.with(|t| t.borrow().kind)
}

/// The entry ended as kind `kind`, to be told apart from the steps of a construction (`C_*`),
/// which are taken at [`stand_done`].
///
/// The entry ended as kind `kind`: its steps and events go to that kind.
pub(crate) fn entry_end(kind: usize) {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let t = &mut *t.borrow_mut();
        t.acc.n[kind] += 1;
        for i in 0..C_RECORD {
            t.acc.t[kind][i] += t.cur_t[i];
            t.acc.c[kind][i] += t.cur_n[i];
            t.cur_n[i] = 0;
        }
        for e in 0..NE {
            t.acc.ev[kind][e] += t.cur_ev[e];
            t.cur_ev[e] = 0;
        }
        t.cur_t = [0; NS];
        t.since += 1;
        flush_if(t);
    });
}

/// The stand of a table ended in class `class`: the construction steps (and the events outside
/// entries) since the last one are its.
pub(crate) fn stand_done(class: usize) {
    if !on() {
        return;
    }
    TLS.with(|t| {
        let t = &mut *t.borrow_mut();
        t.acc.cls_n[class] += 1;
        for i in C_RECORD..SCRATCH {
            t.acc.ct[class][i] += t.cur_c[i];
            t.acc.cc[class][i] += t.cur_n[i];
            t.cur_n[i] = 0;
        }
        for e in 0..NE {
            t.acc.ev_out[e] += t.cur_ev[e];
            t.cur_ev[e] = 0;
        }
        t.cur_c = [0; NS];
    });
}

fn flush_if(t: &mut Thr) {
    if t.since < FLUSH {
        return;
    }
    t.since = 0;
    let acc = std::mem::take(&mut t.acc);
    GLOBAL.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Global::default).acc.add(&acc);
}

fn mix(a: u64, b: u64) -> u64 {
    (a ^ b.wrapping_add(0x9E37_79B9_7F4A_7C15).wrapping_add(a << 6).wrapping_add(a >> 2)).wrapping_mul(0xff51_afd7_ed55_8ccd)
}

/// A resolved entry's keys (see the module) and what it came to, noted for the repetition counts.
pub(crate) fn repeat(list: u64, record: [u64; 4], class: u8, read: bool, epochs: [u64; 6], word: u32, owed: bool) {
    if !on() {
        return;
    }
    let frame = crate::frame::current();
    let k1 = record.iter().fold(0x1234_5678_9abc_def1u64, |h, &w| mix(h, w));
    let k2 = mix(k1, u64::from(class) << 1 | u64::from(read));
    let k3 = epochs.iter().fold(k2, |h, &w| mix(h, w));
    let keys = [k1, k2, k3];
    TLS.with(|t| {
        let t = &mut *t.borrow_mut();
        if t.frame != frame {
            submit(t);
            t.frame = frame;
        }
        t.agg.n += 1;
        for (l, &key) in keys.iter().enumerate() {
            let in_list = mix(key, list);
            match t.per_list[l].get(&in_list) {
                Some(&(w, o)) => {
                    t.agg.list_hit[l] += 1;
                    if (w, o) != (word, owed) {
                        t.agg.list_mismatch[l] += 1;
                    }
                    if w != word {
                        t.agg.list_word_differs[l] += 1;
                    }
                }
                None => {
                    t.per_list[l].insert(in_list, (word, owed));
                }
            }
            if !t.per_thread[l].insert(key) {
                t.agg.thread_hit[l] += 1;
            }
        }
    });
}

/// The thread's frame ends: its distinct keys and counts go to the frame's.
fn submit(t: &mut Thr) {
    if t.frame == 0 && t.agg.n == 0 {
        return;
    }
    let agg = std::mem::take(&mut t.agg);
    let keys: [Vec<u64>; 3] = std::array::from_fn(|l| std::mem::take(&mut t.per_thread[l]).into_iter().collect());
    for m in &mut t.per_list {
        m.clear();
    }
    let mut g = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let g = g.get_or_insert_with(Global::default);
    let f = g.aggs.entry(t.frame).or_default();
    f.n += agg.n;
    for l in 0..3 {
        f.list_hit[l] += agg.list_hit[l];
        f.list_mismatch[l] += agg.list_mismatch[l];
        f.list_word_differs[l] += agg.list_word_differs[l];
        f.thread_hit[l] += agg.thread_hit[l];
    }
    let sets = g.sets.entry(t.frame).or_default();
    for l in 0..3 {
        sets[l].extend(keys[l].iter().copied());
    }
    g.max_frame = g.max_frame.max(t.frame);
}

pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let c = consts();
    let ns_per_tick = c.start.elapsed().as_nanos() as f64 / tsc().wrapping_sub(c.start_tsc).max(1) as f64;
    let (acc, done) = {
        let mut g = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(g) = g.as_mut() else { return };
        let acc = std::mem::take(&mut g.acc);
        // Frames two or more behind the newest are complete.
        let limit = g.max_frame.saturating_sub(2);
        let old: Vec<u64> = g.aggs.keys().copied().filter(|&f| f <= limit).collect();
        let mut done = Vec::new();
        for f in old {
            let agg = g.aggs.remove(&f).unwrap_or_default();
            let sets = g.sets.get(&f).cloned();
            let before = g.sets.get(&(f.wrapping_sub(1))).cloned();
            if let Some(sets) = sets {
                let distinct = [sets[0].len() as u64, sets[1].len() as u64, sets[2].len() as u64];
                let present: [u64; 3] = std::array::from_fn(|l| before.as_ref().map_or(0, |b| sets[l].iter().filter(|k| b[l].contains(k)).count() as u64));
                done.push((agg, distinct, present, before.is_some()));
            }
            g.sets.retain(|&k, _| k + 1 >= f);
        }
        (acc, done)
    };
    let ms = |ticks: u64| ticks as f64 * ns_per_tick / 1e6 / frames;
    let each = |ticks: u64, n: u64| if n > 0 { ticks as f64 * ns_per_tick / n as f64 } else { 0.0 };
    let per = |n: u64| n as f64 / frames;
    let total: u64 = acc.n.iter().sum();
    tracing::info!(
        "entry steps (LARP_ENTRY_STEPS): {:.0} entries a frame; timer: {:.2} ns an empty step's interval, {:.2} ns a whole step",
        per(total),
        c.own as f64 * ns_per_tick,
        c.full as f64 * ns_per_tick
    );
    for k in 0..NK {
        if acc.n[k] == 0 {
            continue;
        }
        let parts: u64 = (1..C_RECORD).filter(|&i| !matches!(i, RD_PLACED | RD_COPY | RD_USE | RD_TEXTURE | SEEN_NAMED | SEEN_TEXTURE | SEEN_MADE | SEEN_READY)).map(|i| acc.t[k][i]).sum();
        tracing::info!(
            "entry kind {}: {:.0} a frame, {:.3} ms a frame, {:.0} ns each; steps: {}; other (whole minus steps): {:.0} ns each",
            KINDS[k],
            per(acc.n[k]),
            ms(acc.t[k][TOTAL]),
            each(acc.t[k][TOTAL], acc.n[k]),
            (1..C_RECORD)
                .filter(|&i| acc.t[k][i] > 0)
                .map(|i| format!("[{}: {:.0} calls a frame, {:.3} ms a frame, {:.0} ns each]", NAMES[i].trim(), per(acc.c[k][i]), ms(acc.t[k][i]), each(acc.t[k][i], acc.c[k][i])))
                .collect::<Vec<_>>()
                .join(" "),
            each(acc.t[k][TOTAL].saturating_sub(parts), acc.n[k])
        );
        let ev: Vec<String> = (0..NE).filter(|&e| acc.ev[k][e] > 0).map(|e| format!("{}: {:.2} an entry", EVENTS[e], acc.ev[k][e] as f64 / acc.n[k] as f64)).collect();
        if !ev.is_empty() {
            tracing::info!("entry kind {} events: {}", KINDS[k], ev.join("; "));
        }
    }
    for k in 0..6 {
        if acc.cls_n[k] == 0 {
            continue;
        }
        tracing::info!(
            "construction around entries, stand class {}: {:.0} stands a frame; {}",
            CLASSES[k],
            per(acc.cls_n[k]),
            (C_RECORD..SCRATCH)
                .filter(|&i| acc.ct[k][i] > 0)
                .map(|i| format!("[{}: {:.0} calls a frame, {:.3} ms a frame, {:.0} ns each call, {:.0} ns a stand]", NAMES[i].trim(), per(acc.cc[k][i]), ms(acc.ct[k][i]), each(acc.ct[k][i], acc.cc[k][i]), each(acc.ct[k][i], acc.cls_n[k])))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    let out: Vec<String> = (0..NE).filter(|&e| acc.ev_out[e] > 0).map(|e| format!("{}: {:.0} a frame", EVENTS[e], per(acc.ev_out[e]))).collect();
    if !out.is_empty() {
        tracing::info!("entry events outside list_entry (construction): {}", out.join("; "));
    }
    if !done.is_empty() {
        let n = done.len() as f64;
        let sum = |f: &dyn Fn(&(FrameAgg, [u64; 3], [u64; 3], bool)) -> f64| done.iter().map(f).sum::<f64>() / n;
        let with_before: Vec<_> = done.iter().filter(|d| d.3).collect();
        let nb = with_before.len().max(1) as f64;
        let mut lines = Vec::new();
        for (l, name) in ["K1 record", "K2 +class+read", "K3 +epochs"].iter().enumerate() {
            let total = sum(&|d| d.0.n as f64);
            let in_list = total - sum(&|d| d.0.list_hit[l] as f64);
            let in_thread = total - sum(&|d| d.0.thread_hit[l] as f64);
            let in_frame = sum(&|d| d.1[l] as f64);
            let mism = sum(&|d| d.0.list_mismatch[l] as f64);
            let wdiff = sum(&|d| d.0.list_word_differs[l] as f64);
            let hits = sum(&|d| d.0.list_hit[l] as f64);
            let across = with_before.iter().map(|d| d.2[l] as f64 / d.1[l].max(1) as f64).sum::<f64>() / nb * 100.0;
            lines.push(format!(
                "{name}: of {total:.0} resolved a frame, distinct per list {in_list:.0} ({:.1}% repeats), per thread (frame) {in_thread:.0} ({:.1}%), per frame all threads {in_frame:.0} ({:.1}%); repeats in a list with another word or owed state: {mism:.0} of {hits:.0} ({:.2}%), of those another word: {wdiff:.0} ({:.2}% of repeats); {across:.1}% of the frame's distinct keys were in the frame before",
                (total - in_list) * 100.0 / total.max(1.0),
                (total - in_thread) * 100.0 / total.max(1.0),
                (total - in_frame) * 100.0 / total.max(1.0),
                mism * 100.0 / hits.max(1.0),
                wdiff * 100.0 / hits.max(1.0)
            ));
        }
        tracing::info!("entry repetition over {} frames: {}", done.len(), lines.join(" | "));
    }
}
