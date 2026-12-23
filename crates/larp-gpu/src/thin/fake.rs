//! Tests of written-down lists through their real producer and consumer: the hooks the title
//! calls, the pool's threads, the settles of a submission and of a look at the host side. A test
//! list stands in for a title list ([`Fake`]) and a sink stands in for the host list: each
//! method a recording records is written down as the method would see it ([`Rec`]), with the
//! thread-carried state its call takes (the fill note, the root view size, the view slots).

use super::*;
use std::sync::mpsc;
use std::thread::ThreadId;

static FAKES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A test list: its part of a title list first, as `on_of` finds it.
#[repr(C)]
pub(super) struct Fake {
    on: OnList,
    recs: Mutex<Vec<Rec>>,
    by: Mutex<Vec<ThreadId>>,
    /// Four view slots of 128 bytes; a record's resource at +8.
    slots: *mut [[u64; 16]; 4],
}

// SAFETY: `slots` is written by the list's producer alone, between its calls.
unsafe impl Sync for Fake {}
// SAFETY: as above.
unsafe impl Send for Fake {}

/// A method as the sink saw it recorded.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Rec {
    /// Its slot, its words with pointers to copies left 0, what those pointed to, the fill note
    /// and the root view size it found on its thread, the view slots kept for it.
    Call {
        slot: usize,
        args: [u64; 7],
        payload: (usize, u64),
        note: (u64, u64),
        size: (u64, u64),
        views: Vec<(u64, usize)>,
    },
    ClearDepth {
        words: [u64; 6],
        rects: (usize, u64),
        views: Vec<(u64, usize)>,
    },
    DepthBounds(u32, u32),
    Reset(u64, u64),
    Upload(u64, u64),
    /// A test's own mark, by the producer, at a look at the host side.
    Mark(u64),
}

pub(super) fn of(this: This) -> Option<&'static OnList> {
    let fakes = FAKES.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: a test list's address, leaked: its first field is its `OnList`.
    fakes
        .contains(&(this as usize))
        .then(|| unsafe { &*(this as *const OnList) })
}

/// A test list whose calls point into pages of its own (`paged`), or blocks.
fn fake(paged: bool) -> &'static Fake {
    let f: &'static Fake = Box::leak(Box::new(Fake {
        on: OnList::default(),
        recs: Mutex::new(Vec::new()),
        by: Mutex::new(Vec::new()),
        slots: Box::into_raw(Box::new([[0u64; 16]; 4])),
    }));
    *f.on.test_mode.lock().unwrap() = Some(paged);
    FAKES.lock().unwrap().push(f as *const Fake as usize);
    f
}

impl Fake {
    fn this(&self) -> This {
        self as *const Fake as This
    }

    fn handle(&self, k: usize) -> u64 {
        // SAFETY: the slots live as long as the test list.
        unsafe { (*self.slots)[k].as_ptr() as u64 }
    }

    /// Slot `k`'s record names `resource` from now.
    fn set_slot(&self, k: usize, resource: u64) {
        // SAFETY: as above; the producer alone writes the slots.
        unsafe { (*self.slots)[k][1] = resource };
    }

    /// The index of the slot at `handle` (or `handle`, not one of them).
    fn slot_of(&self, handle: u64) -> u64 {
        (0..4)
            .find(|&k| self.handle(k) == handle)
            .map_or(handle, |k| k as u64)
    }

    /// The view slots kept for the call recorded now, by index.
    fn views(&self) -> Vec<(u64, usize)> {
        crate::descriptor::kept_handles()
            .into_iter()
            .map(|(h, r)| (self.slot_of(h), r))
            .collect()
    }

    fn recs(&self) -> Vec<Rec> {
        self.recs.lock().unwrap().clone()
    }

    fn mark(&self, n: u64) {
        self.recs.lock().unwrap().push(Rec::Mark(n));
        self.by.lock().unwrap().push(std::thread::current().id());
    }
}

/// `n` bytes at `at` (0: none).
fn read(at: u64, n: usize) -> Vec<u8> {
    if at == 0 || n == 0 {
        return Vec::new();
    }
    // SAFETY: a copy the operation points to, which lives as long as it.
    unsafe { std::slice::from_raw_parts(at as *const u8, n) }.to_vec()
}

/// Bytes as their count and a digest.
fn digest(bytes: &[u8]) -> (usize, u64) {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    (bytes.len(), h)
}

/// `got` is `want`, or the first place they part.
#[track_caller]
fn same(got: &[Rec], want: &[Rec], what: &str) {
    if got == want {
        return;
    }
    let at = got
        .iter()
        .zip(want)
        .position(|(a, b)| a != b)
        .unwrap_or(got.len().min(want.len()));
    panic!(
        "{what}: {} records against {}; first difference at {at}:\n got  {:?}\n want {:?}",
        got.len(),
        want.len(),
        got.get(at),
        want.get(at)
    );
}

/// The test list's host list: `op` recorded as its method would take it.
pub(super) fn sink(this: This, op: &Op, ops: &Ops) {
    // SAFETY: a test list (`testing`).
    let f = unsafe { &*(this as *const Fake) };
    let rec = match *op {
        Op::Fill { table, layout } => return crate::tablefill::note(table, layout),
        Op::Sized {
            compute,
            address,
            size,
        } => return crate::rootsize::learned(compute, address, size),
        Op::Views { .. } => return,
        Op::Reset {
            allocator,
            pipeline,
        } => Rec::Reset(allocator, pipeline),
        Op::Upload { at, size } => Rec::Upload(at, size),
        Op::DepthBounds(min, max) => Rec::DepthBounds(min.to_bits(), max.to_bits()),
        Op::ClearDepth { at } => {
            let mut words = ops.clear_depth(at);
            let rects = read(words[5], words[4] as usize * 16);
            words[5] = 0;
            words[0] = f.slot_of(words[0]);
            Rec::ClearDepth {
                words,
                rects: digest(&rects),
                views: f.views(),
            }
        }
        _ => {
            let (slot, mut args) = ops.call_of(op).expect("a method's call");
            let mut payload = Vec::new();
            match slot {
                39 | 40 => {
                    payload = read(args[2], args[1] as usize * 4);
                    args[2] = 0;
                }
                50 => {
                    // (Handles as the test list's slot indices: lists differ in addresses.)
                    let count = if args[2] as u32 != 0 {
                        1
                    } else {
                        args[0] as u32 as usize
                    };
                    let handles = read(args[1], count * 8).into_iter().chain(read(args[3], 8));
                    let handles: Vec<u8> = handles.collect();
                    payload = handles
                        .chunks(8)
                        .map(|h| f.slot_of(u64::from_le_bytes(h.try_into().unwrap())) as u8)
                        .collect();
                    (args[1], args[3]) = (0, 0);
                }
                _ => {}
            }
            // The note and the size as a bind takes them: used up when its address matches.
            let mut note = (0, 0);
            if matches!(slot, 35 | 36) {
                note = crate::tablefill::note_now();
                if note.0 == args[1] {
                    crate::tablefill::note(0, 0);
                }
            }
            let mut size = (0, 0);
            if (43..=46).contains(&slot) {
                let mut pending = crate::rootsize::pending_now();
                let k = usize::from(slot % 2 == 1);
                size = (pending[k].0, pending[k].1);
                if pending[k].0 == args[1] {
                    pending[k] = (0, 0, 0);
                    crate::rootsize::put_pending(pending);
                }
            }
            let views = if matches!(slot, 50 | 52) {
                f.views()
            } else {
                Vec::new()
            };
            Rec::Call {
                slot,
                args,
                payload: digest(&payload),
                note,
                size,
                views,
            }
        }
    };
    f.recs.lock().unwrap().push(rec);
    f.by.lock().unwrap().push(std::thread::current().id());
}

const JUNK: u64 = 0xABCD_0000_0000_0000;

/// The title's call `i` on `f`: tables with their fills (a fill taken by a later bind, a draw
/// between), constants whose memory the caller writes again after the call (some larger than a
/// page), a root view with its size, draws, a method of no typed form, targets and a depth clear
/// whose view slots are written again after the call, depth bounds, a pipeline.
fn call(f: &Fake, i: usize) {
    let this = f.this();
    let n = i as u64;
    match i % 9 {
        0 => {
            note_fill(0x1000 + n, 0x2000 + n);
            written::<12>(this, JUNK | 3, 1, n, 0, JUNK, JUNK, JUNK);
            written::<36>(this, 2, 0x1000 + n, JUNK, JUNK, JUNK, JUNK, JUNK);
        }
        1 => {
            let count = if i % 50 == 1 { 3000 } else { 4 };
            let mut values: Vec<u32> = (0..count as u32).map(|k| k ^ i as u32).collect();
            written::<39>(
                this,
                1,
                count as u64,
                values.as_ptr() as u64,
                0,
                JUNK,
                JUNK,
                JUNK,
            );
            values.iter_mut().for_each(|v| *v = 0xDEAD);
            drop(values);
        }
        2 => {
            note_size(false, 0x5000 + n, 256);
            written::<44>(this, 5, 0x5000 + n, JUNK, JUNK, JUNK, JUNK, JUNK);
        }
        3 => {
            written::<13>(this, 36, 1, n, JUNK | 7, 0, JUNK, JUNK);
        }
        4 => {
            written::<61>(this, 0x7000, 4, 0x8000 + n, 16, 0, 0, JUNK);
        }
        5 => {
            for k in 0..3 {
                f.set_slot(k, 0x9000 + n * 4 + k as u64);
            }
            let handles = [f.handle(0), f.handle(1)];
            let depth = f.handle(2);
            written_targets(
                this,
                2,
                handles.as_ptr() as u64,
                0,
                &depth as *const u64 as u64,
                JUNK,
                JUNK,
                JUNK,
            );
            for k in 0..3 {
                f.set_slot(k, 0xBAD);
            }
        }
        6 => {
            f.set_slot(3, 0xA000 + n);
            let rects = [i as u32, 1, 2, 3];
            written_clear_depth(this, f.handle(3), 1, 0.5, 7, 1, rects.as_ptr() as u64);
            f.set_slot(3, 0xBAD);
        }
        7 => {
            written_depth_bounds(this, 0.25, 0.75);
            written::<25>(this, 0xC000 + n, JUNK, JUNK, JUNK, JUNK, JUNK, JUNK);
        }
        _ => {
            written::<37>(this, 3, n, 7, JUNK, JUNK, JUNK, JUNK);
        }
    }
}

fn begin(f: &Fake, pipeline: u64) {
    written_reset(f.this(), 1 as This, pipeline as This, 0);
}

fn calls(f: &Fake, range: std::ops::Range<usize>) {
    for i in range {
        call(f, i);
    }
}

fn close(f: &Fake) {
    written_close(f.this());
}

fn submit(f: &Fake) {
    settle_lists(&[f.this()], 0, 0);
}

/// What `script` records on a list whose calls go whole at the close (pages as `paged`).
fn whole(paged: bool, script: impl Fn(&Fake)) -> Vec<Rec> {
    let f = fake(paged);
    script(f);
    f.recs()
}

fn one_list(n: usize) -> impl Fn(&Fake) {
    move |f: &Fake| {
        begin(f, 0x77);
        calls(f, 0..n);
        close(f);
        submit(f);
    }
}

#[test]
fn a_list_closed_with_the_pool_busy_is_recorded_by_its_own_thread() {
    let want = whole(false, one_list(600));
    let f = fake(true);
    // Every thread of the pool has a list, and more stand behind.
    for _ in 0..1000 {
        ROOM.add();
    }
    for generation in 0..3 {
        begin(f, 0x77);
        calls(f, 0..600);
        super::close(f.this(), true);
        assert!(!f.on.pending(), "recorded at its close, generation {generation}");
        submit(f);
    }
    for _ in 0..1000 {
        ROOM.leave();
    }
    let got = f.recs();
    assert_eq!(got.len(), 3 * want.len());
    same(&got[..want.len()], &want, "closed with the pool busy");
}

#[test]
fn a_long_list_is_recorded_in_chunks_in_its_order() {
    // Past the chunk size twice over: sealed and recorded beside the
    // writing, in chunks no submission waits whole for, and every call
    // still recorded once, in order, paged or not.
    let script = |f: &Fake| {
        begin(f, 0x77);
        calls(f, 0..1300);
        settle(f.this(), &f.on);
        f.mark(1);
        calls(f, 1300..1500);
        close(f);
        submit(f);
    };
    let want = whole(false, script);
    let mark = want.iter().position(|r| matches!(r, Rec::Mark(1))).unwrap();
    assert!(
        want[..mark]
            .iter()
            .filter(|r| !matches!(r, Rec::Reset(..)))
            .count()
            >= 1300,
        "the calls before the look at the host side"
    );
    same(&whole(true, script), &want, "paged, in chunks");
    let f = fake(true);
    one_list(1500)(f);
    let chain = f.on.chain.lock().unwrap();
    assert!(chain.jobs.len() >= 3, "{} chunks", chain.jobs.len());
    assert!(
        chain.jobs.iter().all(|job| job.calls <= 600),
        "no chunk is the whole list: {:?}",
        chain.jobs.iter().map(|job| job.calls).collect::<Vec<_>>()
    );
    assert!(chain.jobs.iter().all(|job| job.state_now() == DONE));
    assert!(!f.on.pending());
}

#[test]
fn paged_lists_record_what_unpaged_lists_record() {
    let want = whole(false, one_list(600));
    assert!(want.len() > 600);
    let f = fake(true);
    one_list(600)(f);
    same(&f.recs(), &want, "paged");
    assert!(!f.on.pending());
}

#[test]
fn a_look_at_the_host_side_mid_recording_keeps_the_order() {
    // A call not written down looks at the host side: what was written so far is recorded first,
    // and the calls after it come after.
    let script = |f: &Fake| {
        begin(f, 0x77);
        calls(f, 0..250);
        settle(f.this(), &f.on);
        f.mark(1);
        calls(f, 250..260);
        settle(f.this(), &f.on);
        f.mark(2);
        calls(f, 260..500);
        close(f);
        submit(f);
    };
    let want = whole(false, script);
    let marks: Vec<usize> = want.iter().enumerate().filter(|(_, r)| matches!(r, Rec::Mark(_))).map(|(i, _)| i).collect();
    assert_eq!(marks.len(), 2);
    assert!(want[..marks[0]].iter().filter(|r| !matches!(r, Rec::Reset(..))).count() >= 250, "the calls before the first look");
    same(&whole(true, script), &want, "paged");
}

#[test]
fn a_reset_without_a_close_a_second_submission_and_a_release() {
    let script = |f: &Fake| {
        // Given up: reset again without a close.
        begin(f, 0x77);
        calls(f, 0..150);
        begin(f, 0x78);
        calls(f, 150..400);
        close(f);
        submit(f);
        // Submitted again, and released: nothing more.
        submit(f);
        settle(f.this(), &f.on);
        f.mark(9);
    };
    let want = whole(false, script);
    same(&whole(true, script), &want, "paged");
}

#[test]
fn lists_recorded_beside_each_other_and_submitted_on_another_thread() {
    const LISTS: usize = 4;
    const GENERATIONS: usize = 3;
    let generation = |f: &Fake, g: usize| {
        begin(f, 0x70 + g as u64);
        calls(f, g * 1000..g * 1000 + 400);
        close(f);
    };
    let want: Vec<Rec> = whole(true, |f| {
        for g in 0..GENERATIONS {
            generation(f, g);
            submit(f);
        }
    });
    let (to_submit, submissions) = mpsc::channel::<(usize, mpsc::Sender<()>)>();
    let submitter = std::thread::spawn(move || {
        for (this, back) in submissions {
            settle_lists(&[this as This], 0, 0);
            back.send(()).unwrap();
        }
    });
    let producers: Vec<_> = (0..LISTS)
        .map(|k| {
            let to_submit = to_submit.clone();
            std::thread::spawn(move || {
                let f = fake(k % 2 == 0);
                for g in 0..GENERATIONS {
                    generation(f, g);
                    // The title waits for its submission before it resets the list.
                    let (back, done) = mpsc::channel();
                    to_submit.send((f.this() as usize, back)).unwrap();
                    done.recv().unwrap();
                }
                f.recs()
            })
        })
        .collect();
    drop(to_submit);
    for p in producers {
        same(&p.join().unwrap(), &want, "every call once, in order");
    }
    submitter.join().unwrap();
}

#[test]
fn retention_stays_bounded_over_many_recordings() {
    let f = fake(true);
    for g in 0..20 {
        begin(f, g);
        calls(f, 0..500);
        close(f);
        submit(f);
    }
    begin(f, 99);
    assert!(f.on.ops().capacity_bytes() <= 64 * 1024, "{}", f.on.ops().capacity_bytes());
    // SAFETY: the producer's own pages.
    let (pages, large) = unsafe { &*f.on.pages.get() }.held();
    assert!(pages <= crate::argpages::KEEP && large == 0);
    close(f);
    submit(f);
}

#[test]
fn typed_forms_match_the_methods_the_title_calls() {
    use ops::{Shape, shape};
    // The golden shapes, from the signatures of the methods at those slots (`crate::list`).
    let golden: [(usize, Shape); 22] = [
        (12, Shape::Small(4)),
        (13, Shape::Small(5)),
        (14, Shape::Small(3)),
        (20, Shape::One),
        (23, Shape::One),
        (24, Shape::One),
        (25, Shape::One),
        (35, Shape::Bind),
        (36, Shape::Bind),
        (37, Shape::Small(3)),
        (38, Shape::Small(3)),
        (39, Shape::Constants),
        (40, Shape::Constants),
        (41, Shape::Bind),
        (42, Shape::Bind),
        (43, Shape::Bind),
        (44, Shape::Bind),
        (45, Shape::Bind),
        (46, Shape::Bind),
        (47, Shape::One),
        (129, Shape::Small(3)),
        (142, Shape::One),
    ];
    let methods = crate::list::typed_methods();
    let table = crate::list::newer_functions();
    for ((slot, want), (at, method)) in golden.iter().zip(methods.iter()) {
        assert_eq!(slot, at);
        assert_eq!(
            table[*slot], *method,
            "slot {slot} is that method in the title's table"
        );
        assert_eq!(shape(*slot), *want, "slot {slot}");
    }
    for slot in 0..160 {
        if shape(slot) != Shape::Generic {
            assert!(
                golden.iter().any(|(s, _)| *s == slot),
                "slot {slot} has a typed form and no golden case"
            );
        }
    }
}

#[test]
fn a_list_of_the_layer_is_written_down_through_its_real_methods() {
    // A list of ours, with its real methods (no host list: they run as without a host GPU):
    // reset, pipeline syncs, memory handed out, tables, constants, draws, a look at the host
    // side in the middle, the close, the submission, and the next reset.
    type Method = extern "system" fn(This, u64, u64, u64, u64, u64, u64, u64) -> u64;
    type Upload = extern "system" fn(This, u32, u32) -> *mut u8;
    type Reset = extern "system" fn(This, This, This, u32) -> i32;
    type Close = extern "system" fn(This) -> i32;
    let this = crate::list::test_list();
    let on = on_of(this);
    *on.test_mode.lock().unwrap() = Some(true);
    let table = crate::list::thin_functions();
    // SAFETY: the methods of those slots, called as the title calls them.
    let (reset, close, upload): (Reset, Close, Upload) = unsafe {
        (
            std::mem::transmute::<*const (), Reset>(table[RESET]),
            std::mem::transmute::<*const (), Close>(table[CLOSE]),
            std::mem::transmute::<*const (), Upload>(table[UPLOAD]),
        )
    };
    let slot = |n: usize| -> Method {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<*const (), Method>(table[n]) }
    };
    let values = [1u32, 2, 3, 4];
    let mut handed = Vec::new();
    reset(this, 1 as This, std::ptr::null(), 0);
    for i in 0..300u64 {
        match i % 5 {
            0 => {
                slot(132)(this, 0, 0, 0, 0, 0, 0, 0);
            }
            1 => {
                let at = upload(this, 64, 16);
                assert!(!at.is_null() && (at as usize).is_multiple_of(16));
                // SAFETY: 64 bytes handed out to the caller.
                unsafe { std::ptr::write_bytes(at, i as u8, 64) };
                handed.push((at, i as u8));
            }
            2 => {
                slot(36)(this, 1, 0x1000 + i, 0, 0, 0, 0, 0);
            }
            3 => {
                slot(39)(this, 0, 4, values.as_ptr() as u64, 0, 0, 0, 0);
            }
            _ => {
                slot(12)(this, 3, 1, 0, 0, 0, 0, 0);
            }
        }
        if i == 150 {
            // A call not written down looks at the host side: what was written so far is
            // recorded first.
            assert!(crate::list::host_list(this).is_none());
            assert!(on.ops().is_empty());
            assert_eq!(
                crate::list::test_counts(this).0,
                31,
                "the syncs so far, recorded"
            );
        }
    }
    // Still open: closing is the first point at which this list can finish.
    assert!(on.pending());
    assert_eq!(close(this), 0);
    // A short tail can be recorded inline, or a pool worker can finish it
    // before we get here. Completed must mean the real methods already ran.
    if !on.pending() {
        assert_eq!(crate::list::test_counts(this), (60, 60));
    }
    settle_lists(&[this], 0, 0);
    assert!(!on.pending());
    assert_eq!(crate::list::test_counts(this), (60, 60));
    for (at, v) in &handed {
        // SAFETY: memory handed out, kept until the next reset.
        assert!(
            unsafe { std::slice::from_raw_parts(*at, 64) }
                .iter()
                .all(|b| b == v)
        );
    }
    // The next reset lets the memory go; its recording resets the syncs.
    reset(this, 1 as This, std::ptr::null(), 0);
    assert_eq!(crate::list::test_counts(this).1, 0);
    close(this);
    settle_lists(&[this], 0, 0);
    assert_eq!(crate::list::test_counts(this), (0, 0));
}

/// One generation of [`a_list_of_the_layer_is_written_down_through_its_real_methods`]'s calls on `this`,
/// `n` of them, then its close; the memory handed out, with the byte written to it.
fn real_generation(this: This, n: u64) -> Vec<(*mut u8, u8)> {
    type Method = extern "system" fn(This, u64, u64, u64, u64, u64, u64, u64) -> u64;
    type Upload = extern "system" fn(This, u32, u32) -> *mut u8;
    type Reset = extern "system" fn(This, This, This, u32) -> i32;
    type Close = extern "system" fn(This) -> i32;
    let table = crate::list::thin_functions();
    // SAFETY: the methods of those slots, called as the title calls them.
    let (reset, close, upload): (Reset, Close, Upload) = unsafe {
        (
            std::mem::transmute::<*const (), Reset>(table[RESET]),
            std::mem::transmute::<*const (), Close>(table[CLOSE]),
            std::mem::transmute::<*const (), Upload>(table[UPLOAD]),
        )
    };
    let slot = |k: usize| -> Method {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<*const (), Method>(table[k]) }
    };
    let values = [1u32, 2, 3, 4];
    let mut handed = Vec::new();
    reset(this, 1 as This, std::ptr::null(), 0);
    for i in 0..n {
        match i % 5 {
            0 => {
                slot(132)(this, 0, 0, 0, 0, 0, 0, 0);
            }
            1 => {
                let at = upload(this, 64, 16);
                assert!(!at.is_null());
                // SAFETY: 64 bytes handed out to the caller.
                unsafe { std::ptr::write_bytes(at, i as u8, 64) };
                handed.push((at, i as u8));
            }
            2 => {
                slot(36)(this, 1, 0x1000 + i, 0, 0, 0, 0, 0);
            }
            3 => {
                slot(39)(this, 0, 4, values.as_ptr() as u64, 0, 0, 0, 0);
            }
            _ => {
                slot(12)(this, 3, 1, 0, 0, 0, 0, 0);
            }
        }
    }
    close(this);
    handed
}

#[test]
#[ignore = "needs the card: cargo test --release -p larp-gpu --lib -- --ignored thin::fake::lists_record_into"]
fn lists_record_into_host_lists_on_the_card_beside_their_producers() {
    // The real host device, with its debug layer where it can be had: lists of ours with host lists, each written by
    // its own producer thread and recorded into its host list by the pool, then sent to the card
    // and waited for. The debug layer reports a host list used by two threads at once or a call
    // out of place.
    // SAFETY: before the device is made, and no other thread of this test reads it.
    unsafe {
        std::env::set_var("LARP_D3D12_DEBUG", "1");
    }
    crate::host::on_failure(|text, _code| {
        eprintln!("host failure: {text}");
        std::process::exit(3)
    });
    let host = crate::host::host().expect("a host device on the card");
    // (Where the debug layer cannot be had, the device's removal and the counts are checked.)
    println!("debug layer: {}", if host.checked().0 { "on" } else { "not available" });
    const LISTS: usize = 4;
    const GENERATIONS: u64 = 25;
    const CALLS: u64 = 2_000;
    for paged in [false, true] {
        let lists: Vec<usize> = (0..LISTS).map(|_| crate::list::test_list_on_card() as usize).collect();
        type Close = extern "system" fn(This) -> i32;
        // SAFETY: the method of that slot.
        let close = unsafe { std::mem::transmute::<*const (), Close>(crate::list::thin_functions()[CLOSE]) };
        for &l in &lists {
            *on_of(l as This).test_mode.lock().unwrap() = Some(paged);
            // Made open, as the title's are: closed before its first reset.
            close(l as This);
            settle_lists(&[l as This], 0, 0);
        }
        // A producer resets its list only once the submitter has sent its last recording and
        // the card has run it, as the title does by its fences.
        let (tx, rx) = mpsc::channel::<(usize, Vec<(usize, u8)>, mpsc::Sender<()>)>();
        let producers: Vec<_> = lists
            .iter()
            .map(|&l| {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let (ack, acked) = mpsc::channel();
                    for _ in 0..GENERATIONS {
                        let handed = real_generation(l as This, CALLS);
                        let handed = handed.into_iter().map(|(a, v)| (a as usize, v)).collect();
                        tx.send((l, handed, ack.clone())).unwrap();
                        acked.recv().unwrap();
                    }
                })
            })
            .collect();
        drop(tx);
        // The submitter: each closed list is settled, its memory checked, and sent.
        let mut sent = 0;
        for (l, handed, ack) in rx {
            let this = l as This;
            settle_lists(&[this], 0, 0);
            assert!(!on_of(this).pending());
            assert_eq!(crate::list::test_counts(this).0, (CALLS / 5) as u32, "paged {paged}: syncs");
            for &(at, v) in &handed {
                // SAFETY: memory handed out, kept until the list's next reset.
                assert!(unsafe { std::slice::from_raw_parts(at as *const u8, 64) }.iter().all(|&b| b == v));
            }
            let hl = crate::list::host_list(this).expect("a host list");
            host.execute(&[hl]);
            crate::list::tables_done(&[this]);
            sent += 1;
            ack.send(()).unwrap();
        }
        for p in producers {
            p.join().unwrap();
        }
        assert_eq!(sent, LISTS as u64 * GENERATIONS);
        assert!(!host.checked().1, "paged {paged}: device removed");
        assert_eq!(host.log_messages(), None, "paged {paged}: debug layer error");
    }
}
