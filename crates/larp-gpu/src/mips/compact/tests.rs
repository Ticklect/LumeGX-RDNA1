use super::*;
use crate::mips::{Content, Kind, Loaded, Range};
use std::sync::atomic::Ordering::Relaxed;

/// The clock, the switch and the pressure of the tests: the frame moves as a
/// test says, and the card is short of memory while one says so.
static FRAME: AtomicU64 = AtomicU64::new(1);
static SHORT: AtomicBool = AtomicBool::new(false);
pub(super) fn clock() -> u64 {
    FRAME.load(Relaxed)
}
pub(super) fn short() -> bool {
    SHORT.load(Relaxed)
}
pub(super) fn on(_: &crate::host::Host) -> bool {
    true
}

const MB: u64 = 1 << 20;

fn heap(id: u64, taken_mb: u64) -> HeapFill {
    HeapFill { id, size: 32 * MB, free: (32 - taken_mb) * MB, pieces: taken_mb.min(1) + taken_mb / 2 }
}

#[test]
fn the_emptiest_heaps_are_chosen_and_the_pool_keeps_its_slack() {
    // The boat intro's pool: 51 heaps, 19 of them hold 50 MB together.
    let mut heaps: Vec<HeapFill> = (0..19).map(|i| heap(i + 1, 2 + u64::from(i % 3 == 0))).collect();
    heaps.extend((0..32).map(|i| heap(i + 20, 26)));
    let mut given_back = 0;
    loop {
        let chosen = choose(&heaps, |_| true);
        if chosen.is_empty() {
            break;
        }
        assert!(chosen.len() <= MOST_HEAPS);
        assert!(chosen.iter().all(|id| *id < 20), "only the sparse ones: {chosen:?}");
        let mut moved: u64 = heaps.iter().filter(|h| chosen.contains(&h.id)).map(|h| h.taken()).sum();
        heaps.retain(|h| !chosen.contains(&h.id));
        for h in &mut heaps {
            let here = moved.min(h.free);
            h.free -= here;
            moved -= here;
        }
        assert_eq!(moved, 0, "what they held fits the others");
        given_back += chosen.len() as u64 * 32;
        assert!(heaps.iter().map(|h| h.free).sum::<u64>() >= slack(&heaps));
    }
    // Of some 720 MB free.
    assert!(given_back >= 480, "{given_back} MB");
}

#[test]
fn nothing_is_chosen_from_a_pool_with_little_free_or_of_full_heaps() {
    assert!(choose(&[], |_| true).is_empty());
    let full: Vec<HeapFill> = (0..40).map(|i| heap(i + 1, 30)).collect();
    assert!(choose(&full, |_| true).is_empty());
    // Free space enough, but every heap is more than half taken.
    let holes: Vec<HeapFill> = (0..40).map(|i| heap(i + 1, 17)).collect();
    assert!(choose(&holes, |_| true).is_empty());
    // Sparse heaps, and nowhere to put what they hold.
    let sparse: Vec<HeapFill> = (0..6).map(|i| heap(i + 1, 16)).collect();
    assert!(choose(&sparse, |_| true).len() <= 2);
}

#[test]
fn a_heap_that_may_not_go_is_passed_over() {
    let mut heaps: Vec<HeapFill> = (0..6).map(|i| heap(i + 1, 1 + i)).collect();
    heaps.extend((0..20).map(|i| heap(i + 10, 20)));
    let chosen = choose(&heaps, |id| id != 1);
    assert!(!chosen.is_empty() && !chosen.contains(&1));
}

#[test]
fn a_heap_being_filled_is_not_quiet() {
    let mut q = Quiet::default();
    q.note(0, &[heap(1, 4), heap(2, 4)], 100);
    assert!(!q.quiet(heap_key(0, 1), 100), "seen for the first time");
    assert!(q.quiet(heap_key(0, 1), 100 + QUIET_FRAMES));
    // It fills: a little at each look, no step of a sixteenth by itself.
    for (i, taken) in [5, 6, 7].into_iter().enumerate() {
        q.note(0, &[heap(1, taken), heap(2, 4)], 200 + i as u64 * 30);
    }
    assert!(!q.quiet(heap_key(0, 1), 261));
    assert!(q.quiet(heap_key(0, 2), 261));
    assert!(q.quiet(heap_key(0, 1), 260 + QUIET_FRAMES));
    // It empties and stays; the other pool's heap of the same number is its own.
    q.note(2, &[heap(1, 4)], 400);
    q.note(0, &[heap(1, 2)], 400);
    assert!(q.quiet(heap_key(0, 1), 400) && !q.quiet(heap_key(2, 1), 400));
    assert!(!q.quiet(heap_key(0, 2), 400), "gone");
}

#[test]
fn a_batch_keeps_its_bounds_and_takes_one_large_texture_alone() {
    let mut f = Filling::default();
    assert!(f.takes(40 * MB, 500), "alone");
    f.add(40 * MB, 500);
    assert!(!f.takes(1, 0));
    let mut f = Filling::default();
    let mut n = 0;
    while f.takes(4096, 1) {
        f.add(4096, 1);
        n += 1;
    }
    assert_eq!(n, MOST_TEXTURES);
    let mut f = Filling::default();
    f.add(10 * MB, 100);
    assert!(f.takes(6 * MB, 28) && !f.takes(6 * MB + 1, 1) && !f.takes(1, 29));
}

#[test]
fn a_heap_that_could_not_go_is_left_alone_longer_each_time() {
    let mut r = Refused::default();
    assert!(r.may(1, 0));
    let mut waits = Vec::new();
    for _ in 0..7 {
        r.add(1, 1000);
        assert!(!r.may(1, 1000));
        waits.push(r.0[&1].1 - 1000);
    }
    assert_eq!(waits, [120, 240, 480, 960, 1920, 1920, 1920]);
    assert!(r.may(1, 1000 + REFUSED_MOST) && r.may(2, 1000));
}

#[test]
fn a_heap_is_emptied_only_if_every_piece_is_known() {
    let f = Found { textures: Vec::new(), kept: vec![4, 9], fixed: false };
    assert!(f.covers(2) && !f.covers(3) && !f.covers(1));
    assert!(!Found { fixed: true, ..f }.covers(2));
}

// ---------------------------------------------------------------------------
// On the card, with no title.

/// A frame: the submission's drain, and the card behind it.
fn frame(host: &crate::host::Host) {
    FRAME.fetch_add(1, Relaxed);
    host.execute(&[]);
}

/// The description of a texture: dimension, size, depth or slices, levels,
/// format.
fn desc(dimension: u32, width: u32, height: u32, depth: u32, mips: u32, format: u32) -> [u32; 14] {
    [dimension, 0, 0, 0, width, 0, height, mips << 16 | depth, format, 1, 0, 0, 0, 0]
}

fn size_of(desc: &[u32; 14]) -> u64 {
    crate::texevents::handle_shape(&crate::resource::placed_desc_key(desc), 0).expect("a layout").layout().size
}

/// Bytes that differ from texture to texture and from place to place.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

fn image(handle: u64, mips: u32) -> Vec<Vec<u8>> {
    (0..mips).map(|l| crate::mips::level_image(handle, l).expect("a level").bytes.to_vec()).collect()
}

fn place_of(handle: u64) -> (*const Hosted, Option<u64>) {
    let hosted = with_mips(|m| record_in(&mut m.slots, handle).unwrap().shown.as_ref().unwrap().2.clone());
    (Arc::as_ptr(&hosted), hosted.heap())
}

/// Heaps are filled with textures of every kind, most are let go, and what is
/// left is compacted: every texture reads as before, and the heaps go back.
#[test]
#[ignore = "requires a hardware D3D12 adapter, no title"]
fn the_textures_left_in_sparse_heaps_are_moved_whole_and_the_heaps_go_back() {
    // SAFETY: before the device and the heaps are made; this test is run alone.
    unsafe { std::env::set_var("LARP_SMALL_HEAPS", "1") };
    let host = crate::host::host().expect("a device");
    println!("debug layer: {}", if host.checked().0 { "on" } else { "not asked for" });
    SHORT.store(false, Relaxed);
    // Block-compressed, plain, array, cube-sized array, volume, one level
    // of an odd size, and those small enough for 4 KiB places.
    let kinds = [
        desc(3, 1024, 1024, 1, 11, 98),
        desc(3, 2048, 1024, 1, 12, 71),
        desc(3, 512, 512, 6, 10, 98),
        desc(3, 256, 256, 1, 9, 28),
        desc(4, 64, 64, 32, 7, 28),
        desc(3, 300, 200, 1, 1, 28),
        desc(3, 64, 64, 1, 7, 98),
        desc(3, 32, 32, 1, 6, 71),
    ];
    let mut all = Vec::new();
    let fill = |n: u64, kind: usize| {
        let d = kinds[kind];
        let bytes = noise(n, size_of(&d) as usize);
        let handle = crate::mips::hand_out_loaded(&Loaded {
            texture: n as usize,
            desc: d,
            memory: bytes.as_ptr() as usize,
            size: bytes.len() as u64,
        });
        crate::mips::field_names(handle, true);
        (handle, d[7] >> 16)
    };
    let mut n = 0;
    // As many as a scene of the title's has, most of them small.
    let heaps_of = |p: u32| crate::texheap::heaps(p).len();
    while heaps_of(0) < 24 || heaps_of(2) < 9 {
        n += 1;
        if heaps_of(0) < 24 {
            all.push(fill(n, (n % 6) as usize));
        }
        for i in 0..100 {
            all.push(fill(n * 1000 + i, 6 + (i % 2) as usize));
        }
        if n % 8 == 0 {
            frame(host);
        }
    }
    let handles = all.len();
    for _ in 0..4 {
        frame(host);
    }
    // Every seventh stays: too few to fill the heaps, and some in each.
    let (mut left, mut gone) = (Vec::new(), Vec::new());
    for (i, t) in all.into_iter().enumerate() {
        if i % 7 == 0 { left.push(t) } else { gone.push(t) }
    }
    for (handle, _) in gone {
        crate::mips::field_names(handle, false);
    }
    // One with an object at it stays at its place, and its heap with it.
    let pinned = left[left.len() / 2].0;
    let words = with_mips(|m| record_in(&mut m.slots, pinned).unwrap().range.desc);
    assert!(matches!(crate::mips::object_asked(pinned, &words, 0), crate::mips::AtHandle::Loaded(..)));
    crate::mips::object_gone(pinned);
    for _ in 0..8 {
        frame(host);
    }
    let before = pools();
    let images: Vec<_> = left.iter().map(|&(h, mips)| image(h, mips)).collect();
    let places: Vec<_> = left.iter().map(|&(h, _)| place_of(h)).collect();
    let began = Instant::now();
    for _ in 0..300 {
        frame(host);
    }
    let idle = began.elapsed() / 300;
    assert_eq!(pools(), before, "nothing moves while the card has room");
    // (The layer's own work, not the wait for the card.)
    let pooled = [heaps_of(0), heaps_of(2)];

    SHORT.store(true, Relaxed);
    let (mut most, mut sum, mut frames) = (Duration::ZERO, Duration::ZERO, 0u32);
    let began = Instant::now();
    for i in 0..3000 {
        let at = Instant::now();
        let busy = WAITING.load(Relaxed) > 0;
        frame(host);
        if busy {
            (most, sum, frames) = (most.max(at.elapsed()), sum + at.elapsed(), frames + 1);
        }
        std::thread::sleep(Duration::from_micros(500));
        // A read while textures are on their way is the texture too.
        if i % 40 == 0 {
            let t = (i / 40 * 7) % left.len();
            assert_eq!(image(left[t].0, left[t].1), images[t], "texture {t} read in frame {i}");
        }
    }
    let took = began.elapsed();
    println!("{}", Compactor::default().said_as(before, pools()));
    SHORT.store(false, Relaxed);
    while BUSY.load(Relaxed) {
        frame(host);
        std::thread::sleep(Duration::from_millis(1));
    }
    for _ in 0..8 {
        frame(host);
    }
    let after = pools();
    for (i, &(h, mips)) in left.iter().enumerate() {
        assert_eq!(image(h, mips), images[i], "texture {i} after");
    }
    let moved = left.iter().zip(&places).filter(|((h, _), old)| place_of(*h).0 != old.0).count();
    for (kind, d) in kinds.iter().enumerate() {
        let of_kind = left.iter().zip(&places).filter(|((h, _), old)| {
            place_of(*h).0 != old.0 && with_mips(|m| record_in(&mut m.slots, *h).unwrap().range.desc) == *d
        });
        println!("kind {kind}: {} moved", of_kind.count());
    }
    let step = |i: usize| STEPS[i].load(Relaxed);
    println!(
        "{handles} handles made; heaps {pooled:?} to {:?}: {} ({} MB, {} free) before, {} ({} MB, {} free) after; {moved} of {} moved, {} KB; {:?} in all; a step {} us, \
         at most {} us; a frame with one (submission and wait) {:?}, at most {most:?}, one without {idle:?}",
        [heaps_of(0), heaps_of(2)],
        before[0],
        before[1] / MB,
        before[2] / MB,
        after[0],
        after[1] / MB,
        after[2] / MB,
        left.len(),
        MOVED[1].load(Relaxed) >> 10,
        took,
        step(1) / step(0).max(1),
        step(2),
        sum / frames.max(1),
    );
    assert!(moved > 0 && after[0] < before[0] && after[1] + 4 * crate::texheap::block() <= before[1]);
    let pin = left.iter().position(|t| t.0 == pinned).unwrap();
    assert_eq!(place_of(pinned), places[pin], "one the title had an object at stays");
    assert_eq!(WAITING.load(Relaxed), 0);
    assert!(!host.checked().1, "device removed");
    assert_eq!(host.log_messages(), None);
    for (h, _) in left {
        crate::mips::field_names(h, false);
    }
}

/// A streamed texture that two handles show, as the title's streaming makes
/// them, moved by hand: the store, both handles and their slots go to the
/// twin, and one taken by a third handle meanwhile stays.
#[test]
#[ignore = "requires a hardware D3D12 adapter, no title"]
fn a_texture_of_two_handles_moves_for_both_and_stays_when_a_third_comes() {
    use crate::descriptor::View;
    use crate::texevents::{Hold, hold};
    let host = crate::host::host().expect("a device");
    let d = desc(3, 256, 256, 1, 9, 98);
    let range = Range {
        kind: Kind::Whole,
        texinfo: 0x1000,
        class: 1,
        desc: d,
        first: 0,
        size: size_of(&d),
        cpu_read: false,
        shifted: false,
        content: Some(Content { path: 0xC0_4AC7, index: 1 }),
    };
    let one = crate::mips::hand_out(&range);
    let bytes = noise(77, range.size as usize);
    let into = crate::mips::read_into(one, 0, range.size);
    let landing = crate::mips::destination(into as usize, bytes.len());
    // SAFETY: the read's memory, of that many bytes.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), into, bytes.len()) };
    crate::mips::issued(one);
    crate::mips::landed(landing, true);
    let two = crate::mips::hand_out(&range);
    crate::mips::issued(two);
    for _ in 0..3 {
        host.execute(&[]);
    }
    let shown = |h: u64| with_mips(|m| record_in(&mut m.slots, h).unwrap().shown.as_ref().unwrap().2.clone());
    let old = shown(one);
    assert!(Arc::ptr_eq(&old, &shown(two)) && old.copied_before_any_reader());
    // A slot of the title's that shows the first handle.
    let mut view = [0u32; 16];
    view[..10].copy_from_slice(&[98, 4, 0x1688, 0, 9, 0, 0, 0, 0, 0]);
    (view[10], view[11]) = (one as u32, (one >> 32) as u32);
    let view = View::Placed(false, d, view);
    assert!(matches!(hold(0xAB00, 5, &view, false), Hold::Make(Some(_), _)));
    let slots = crate::texevents::slots_showing(one);
    assert_eq!(slots, [0xAB00]);

    let name = with_mips(|m| record_in(&mut m.slots, one).unwrap().shown_name);
    assert!(name.is_some());
    let twin = || {
        // (Made where the allocator has room: this test is of the exchange.)
        let (texture, bytes) = crate::resource::placed_host_texture(&crate::resource::placed_desc_key(&d)).unwrap();
        old.moved_to(texture, bytes, 1)
    };
    let batch = |t: &Arc<Hosted>| {
        vec![Move { texture: Texture { old: old.clone(), handles: vec![one, two], name }, twin: t.clone() }]
    };
    // Only one of the two handles is known: it stays.
    let t = twin();
    let mut half = batch(&t);
    half[0].texture.handles.pop();
    assert_eq!(copy(&mut half, 10).len(), 1);
    assert!(half.is_empty());
    // A third handle takes it between the copy and the exchange: it stays.
    let mut moves = batch(&t);
    assert!(copy(&mut moves, 10).is_empty());
    host.execute(&[]);
    host.execute(&[]);
    assert!(t.copied_before_any_reader() && Arc::ptr_eq(&shown(one), &old));
    let three = crate::mips::hand_out(&range);
    crate::mips::issued(three);
    assert!(Arc::ptr_eq(&shown(three), &old));
    assert_eq!(show(&moves, 12), (0, 0));
    assert!(Arc::ptr_eq(&shown(one), &old));
    crate::mips::release(three);
    // Both move.
    let t = twin();
    let mut moves = batch(&t);
    assert!(copy(&mut moves, 20).is_empty());
    host.execute(&[]);
    host.execute(&[]);
    assert_eq!(show(&moves, 22).0, 1);
    assert!(Arc::ptr_eq(&shown(one), &t) && Arc::ptr_eq(&shown(two), &t));
    assert!(with_mips(|m| Arc::ptr_eq(&m.store.by_name[&name.unwrap()].hosted, &t)));
    // Its slot made again is made of the twin at once, held for nothing.
    let Hold::Make(Some(_), found) = hold(0xAB00, 5, &view, false) else { panic!("held") };
    assert!(Arc::ptr_eq(&found.take().ok().unwrap().0, &t));
    // It does not move again soon, and does later.
    let again = |f| with_mips(|m| movable(record_in(&mut m.slots, one).unwrap(), &t, f));
    assert!(!again(100) && again(1 + STAY_FRAMES));
    // The content is the old one's, level by level.
    let shape = crate::texevents::handle_shape(&crate::resource::placed_desc_key(&d), 0).unwrap();
    let probe = |from: &Arc<Hosted>| {
        let into = Hosted::for_loaded(&shape).unwrap();
        let n = subresources(from.desc());
        super::super::queue([
            Op::Copy { from: from.clone(), into: into.clone(), subresources: (0..n).map(|i| (i, i)).collect() },
            Op::Shows { handle: HANDLE, hosted: into.clone() },
        ]);
        host.execute(&[]);
        (0..n)
            .map(|l| {
                let plan = super::super::plan(&shape, &into, l).unwrap();
                let bytes = host.read_now(into.made().unwrap(), &plan.parts, plan.total).unwrap();
                // SAFETY: the read-back bytes hold each footprint.
                unsafe { super::super::tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) }
            })
            .collect::<Vec<_>>()
    };
    let levels = probe(&old);
    assert!(levels[0].iter().any(|b| *b != 0));
    assert_eq!(levels, probe(&t));
    // Kept with no handle left, it is found in its heap as kept, and dropped
    // there; one taken again meanwhile stays.
    crate::mips::release(one);
    crate::mips::release(two);
    let since = with_mips(|m| m.store.by_name[&name.unwrap()].since);
    let heap = t.heap().unwrap();
    let found = find(&HashSet::from([heap]), 5000);
    assert_eq!(found[&heap].kept, [since]);
    let mut c = Compactor::default();
    let again = crate::mips::hand_out(&range);
    crate::mips::issued(again);
    c.drop_kept(&[since], 1);
    assert!(Arc::ptr_eq(&shown(again), &t) && c.since.kept == 0);
    let found = find(&HashSet::from([heap]), 5000);
    assert!(found[&heap].kept.is_empty() && found[&heap].textures.iter().any(|x| Arc::ptr_eq(&x.old, &t)));
    crate::mips::release(again);
    let since = with_mips(|m| m.store.by_name[&name.unwrap()].since);
    c.drop_kept(&[since], 1);
    assert_eq!((c.since.kept, c.since.kept_bytes), (1, t.bytes().unwrap()));
    assert!(with_mips(|m| !m.store.by_name.contains_key(&name.unwrap()) && m.store.kept.is_empty()));
}
