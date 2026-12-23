//! Closes of buffer objects against one another and against the submission
//! that takes their uploads (`close_upload`, `owned_sends`).

use super::*;
use std::sync::Barrier;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The tests that use the uploads' own list, one at a time.
static ALONE: Mutex<()> = Mutex::new(());

/// Whether closes stop for a moment, some longer than others, between their cut and their read.
static STOPS: AtomicBool = AtomicBool::new(false);

/// [`STOPS`], called there.
pub(super) fn between() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if STOPS.load(Ordering::Relaxed) {
        let turn = NEXT.fetch_add(1, Ordering::Relaxed);
        for _ in 0..turn % 7 * 40 {
            std::thread::yield_now();
        }
    }
}

#[test]
fn a_take_waits_for_the_readers_of_its_own_list_alone() {
    let reading = Reading::new();
    let of_first = reading.enter(0);
    // A close queued after take 0 is take 1's: take 0 does not wait for it.
    let of_second = reading.enter(1);
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            reading.wait(0);
            assert!(done.load(Ordering::SeqCst), "it returned before the bytes were read");
        });
        // (Long enough that the wait sleeps.)
        std::thread::sleep(Duration::from_millis(20));
        done.store(true, Ordering::SeqCst);
        drop(of_first);
    });
    drop(of_second);
    reading.wait(1);
    assert_eq!(reading.asleep.load(Ordering::SeqCst), 0);
}

/// A reader that gives up (a panic while it reads) is no reader left behind.
#[test]
fn a_reader_that_unwinds_lets_the_take_go_on() {
    let reading = Reading::new();
    let gone = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _reader = reading.enter(3);
        panic!("expected by this test");
    }));
    assert!(gone.is_err());
    reading.wait(3);
}

/// A buffer object of ours over `memory`, its first use behind it.
fn object_over(memory: &[AtomicU64]) -> Arc<Shadow> {
    let host = crate::host::host().unwrap();
    let len = size_of_val(memory);
    let start = memory.as_ptr() as usize;
    let copy = host.uav_buffer(crate::hostmem::Pool::Bind, len as u64).unwrap();
    let mut shadow = Shadow::for_test(&copy, start as u64, len as u64, true, false);
    shadow.uploaded = Some(crate::bufobj::Object::new(start, len, 0, 0, crate::bufobj::Heap::Coherent, false, false));
    Arc::new(shadow)
}

fn memory(words: usize) -> Vec<AtomicU64> {
    (0..words).map(|_| AtomicU64::new(0)).collect()
}

/// The words of an upload as the card would read them.
fn sent_words(send: &OwnedSend) -> Vec<u64> {
    let mut data = std::ptr::null_mut();
    // SAFETY: a live upload buffer, mapped once more; the piece is inside it.
    unsafe {
        send.upload.Map(0, None, Some(&raw mut data)).unwrap();
        let from = data.cast::<u8>().add(send.offset as usize).cast::<u64>();
        let words = std::slice::from_raw_parts(from, send.len as usize / 8).to_vec();
        send.upload.Unmap(0, None);
        words
    }
}

/// Several threads write words of their own in one object, each closing after each write, while
/// submissions take the uploads: in the order the card gets them no word goes back, a write is
/// in the uploads taken once its close returned, and the last upload holds every last write.
#[test]
#[ignore = "requires D3D12, no title"]
fn no_write_is_missed_with_several_threads_closing() {
    const WRITERS: usize = 4;
    const WRITES: u64 = 300;
    const WORDS: usize = 8 << 10;
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let memory = memory(WORDS);
    let shadow = object_over(&memory);
    let closed: Vec<AtomicU64> = (0..WRITERS).map(|_| AtomicU64::new(0)).collect();
    let left = AtomicUsize::new(WRITERS);
    let mut on_card = vec![0u64; WORDS];
    STOPS.store(true, Ordering::Relaxed);
    std::thread::scope(|s| {
        for w in 0..WRITERS {
            let (memory, shadow, closed, left) = (&memory, &shadow, &closed, &left);
            s.spawn(move || {
                for n in 1..=WRITES {
                    // The first and the last words of the object, and some between.
                    for at in (w..WORDS).step_by(WRITERS * 64).chain([WORDS - 1 - w]) {
                        memory[at].store(n, Ordering::Relaxed);
                    }
                    owned_upload(shadow, Upload::Written);
                    closed[w].store(n, Ordering::Release);
                }
                left.fetch_sub(1, Ordering::Release);
            });
        }
        loop {
            let last = left.load(Ordering::Acquire) == 0;
            let before: Vec<u64> = closed.iter().map(|c| c.load(Ordering::Acquire)).collect();
            // (A submission that never finishes: no arena is cut from again under this read.)
            let mut taken = owned_sends(u64::MAX);
            taken.retain(|send| Arc::ptr_eq(&send.copy, &shadow));
            // The last one cut is read first: the likeliest to be under way still.
            let taken: Vec<_> = taken.iter().rev().map(sent_words).collect();
            for words in taken.into_iter().rev() {
                assert!(words.iter().zip(&on_card).all(|(now, was)| now >= was), "a word went back");
                on_card = words;
            }
            for (w, n) in before.iter().enumerate() {
                assert!(on_card[w] >= *n && on_card[WORDS - 1 - w] >= *n, "a closed write is not on the card");
            }
            if last {
                break;
            }
        }
    });
    STOPS.store(false, Ordering::Relaxed);
    let title: Vec<u64> = memory.iter().map(|m| m.load(Ordering::Relaxed)).collect();
    assert!(on_card == title);
}

/// What closes of different objects on several threads take, and how long the submission's take
/// waits, with the bytes read under the uploads' lock and with it let go.
#[test]
#[ignore = "requires D3D12, no title; prints timings"]
fn benchmark_closes_on_several_threads() {
    const THREADS: usize = 4;
    const CLOSES: usize = 1200;
    const BYTES: usize = 256 << 10;
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let memories: Vec<_> = (0..THREADS).map(|_| memory(BYTES / 8)).collect();
    let objects: Vec<_> = memories.iter().map(|m| object_over(m)).collect();
    // As it was: cut, read and queued in one section.
    let under_lock = |shadow: &Arc<Shadow>| {
        let mut made = None;
        loop {
            let mut sends = OWNED_SENDS.lock().unwrap();
            match sends.staging.cut_from(shadow.len, &mut made) {
                Ok(piece) => return owned_upload_held(sends, piece, shadow, Upload::Written),
                Err(want) => {
                    drop(sends);
                    made = want.make();
                }
            }
        }
    };
    for round in 0..5 {
        for threads in [1, THREADS] {
            for (name, new) in [("under the lock", false), ("lock let go", true)] {
                let gate = Barrier::new(threads + 1);
                let left = AtomicUsize::new(threads);
                let (mut close, mut takes) = (Vec::new(), Vec::new());
                std::thread::scope(|s| {
                    let work: Vec<_> = objects[..threads]
                        .iter()
                        .map(|shadow| {
                            let (gate, left) = (&gate, &left);
                            s.spawn(move || {
                                gate.wait();
                                let from = Instant::now();
                                for _ in 0..CLOSES {
                                    if new { close_upload(shadow) } else { under_lock(shadow) }
                                }
                                left.fetch_sub(1, Ordering::Release);
                                from.elapsed().as_nanos() as f64 / CLOSES as f64 / 1e3
                            })
                        })
                        .collect();
                    gate.wait();
                    while left.load(Ordering::Acquire) != 0 {
                        let from = Instant::now();
                        drop(owned_sends(0));
                        takes.push(from.elapsed().as_nanos() as f64 / 1e3);
                        std::thread::sleep(Duration::from_micros(300));
                    }
                    close.extend(work.into_iter().map(|w| w.join().unwrap()));
                });
                drop(owned_sends(0));
                takes.sort_by(f64::total_cmp);
                println!(
                    "round {round}, {threads} closing, {name}: {:.1} us a close of {} KB, a take waits {:.1} us (median), {:.1} us (p95)",
                    close.iter().sum::<f64>() / threads as f64,
                    BYTES >> 10,
                    takes[takes.len() / 2],
                    takes[takes.len() * 95 / 100],
                );
            }
        }
    }
}

/// Bytes of one frame's closes copied whole to upload memory, against the same looked at first in
/// parts, with none, half and all of them as they went up last.
#[test]
#[ignore = "requires D3D12, no title; prints timings"]
fn benchmark_unchanged_parts() {
    use super::unchanged::{PART, hash};
    const OBJECTS: usize = 66;
    const BYTES: usize = 256 << 10;
    let host = crate::host::host().unwrap();
    let (_buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, (OBJECTS * BYTES) as u64).unwrap();
    // SAFETY: the buffer's mapping, held through the test.
    let into = unsafe { std::slice::from_raw_parts_mut(data, OBJECTS * BYTES) };
    let mut title: Vec<u8> = (0..OBJECTS * BYTES).map(|i| (i * 31 >> 3) as u8).collect();
    let mut last: Vec<u64> = title.chunks(PART).map(hash).collect();
    let mut scratch = vec![0u8; PART];
    // The parts of ten that change before each close.
    for changed in [0, 5, 10] {
        let mut took = [const { Vec::new() }; 4];
        for frame in 0..60usize {
            for (way, took) in took.iter_mut().enumerate() {
                for (i, part) in title.chunks_mut(PART).enumerate() {
                    // (The title writes the whole object, the same bytes or others.)
                    let n = if i % 10 < changed { (frame * 3 + way) as u8 } else { 7 };
                    part.iter_mut().step_by(64).for_each(|b| *b = n);
                }
                let from = Instant::now();
                match way {
                    0 => into.copy_from_slice(&title),
                    1 => {
                        for ((from, to), last) in title.chunks(PART).zip(into.chunks_mut(PART)).zip(&mut last) {
                            scratch[..from.len()].copy_from_slice(from);
                            let now = hash(&scratch);
                            if now != *last {
                                *last = now;
                                to.copy_from_slice(&scratch);
                            }
                        }
                    }
                    2 => {
                        // (No look can cost less: the bytes read, nothing done with them.)
                        for from in title.chunks(PART) {
                            scratch[..from.len()].copy_from_slice(from);
                            std::hint::black_box(&scratch);
                        }
                    }
                    _ => {
                        for from in title.chunks(PART) {
                            scratch[..from.len()].copy_from_slice(from);
                            std::hint::black_box(hash(&scratch));
                        }
                    }
                }
                took.push(from.elapsed().as_nanos() as f64 / 1e3 / OBJECTS as f64);
            }
        }
        for (name, took) in ["whole", "in parts", "read alone", "read and hashed"].iter().zip(&mut took) {
            took.sort_by(f64::total_cmp);
            println!("{changed} of 10 parts change, {name}: {:.1} us a close of {} KB (median)", took[30], BYTES >> 10);
        }
    }
}
