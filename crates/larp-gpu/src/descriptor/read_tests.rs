use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Step {
    Slept { spins: u32, duration: Duration },
    Copied,
}

thread_local! {
    static SPINS: Cell<u32> = const { Cell::new(0) };
    static STEPS: RefCell<Option<Sender<(Step, Sender<()>)>>> = const { RefCell::new(None) };
}

// Only the instrumented reader pauses. Dropping the reply lets it continue.
fn pause_at(step: Step) {
    STEPS.with_borrow(|steps| {
        if let Some(steps) = steps {
            let (resume, wait) = channel();
            if steps.send((step, resume)).is_ok() {
                let _ = wait.recv();
            }
        }
    });
}

pub(super) fn spin_loop() {
    std::hint::spin_loop();
    SPINS.set(SPINS.get().saturating_add(1));
}

pub(super) fn sleep(duration: Duration) {
    std::thread::sleep(duration);
    pause_at(Step::Slept {
        spins: SPINS.replace(0),
        duration,
    });
}

pub(super) fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    let words = super::read_words(handle);
    pause_at(Step::Copied);
    words
}

#[test]
fn contended_reader_retries_until_the_record_is_published() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let first = [1; 8];
    let last = [2; 8];

    std::thread::scope(|scope| {
        let (steps, events) = channel();
        let next = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("reader did not reach checkpoint")
        };
        let writer = super::writing(handle);
        // SAFETY: this aligned slot outlives the reader; it has not started yet.
        unsafe { (*record)[0] = first[0] };
        let reader = scope.spawn(move || {
            STEPS.set(Some(steps));
            super::read_record_by::<8>(handle, || false)
        });

        let (step, resume) = next();
        assert_eq!(
            step,
            Step::Slept {
                spins: 32,
                duration: Duration::from_millis(1)
            }
        );
        // SAFETY: the reader is paused after sleeping. Finish the partial record.
        unsafe { record.write(first) };
        drop(writer);
        drop(resume);

        // Other tests may briefly write a different slot in the same stripe.
        let resume = loop {
            let (step, resume) = next();
            if step == Step::Copied {
                break resume;
            }
        };
        let writer = super::writing(handle);
        // SAFETY: the reader copied the first record and is paused before validation.
        unsafe { record.write(last) };
        drop(writer);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), last);
    });
}

#[test]
fn a_wait_asked_for_after_the_write_ended_marks_nothing() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let word = AtomicU64::new(super::STRIPE_DONE);
    // Seen with a write under way that has ended since.
    assert!(!super::wait_for_write(&word, 1));
    assert_eq!(word.load(Relaxed), super::STRIPE_DONE);
    // Seen with none under way.
    assert!(!super::wait_for_write(&word, super::STRIPE_DONE));
    assert_eq!(word.load(Relaxed), super::STRIPE_DONE);
}

#[test]
fn the_last_write_to_end_takes_the_mark_of_a_waiting_reader() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static WORD: AtomicU64 = AtomicU64::new(2 | super::STRIPE_WAITED);
    drop(super::Writing(&WORD));
    assert_eq!(WORD.load(Relaxed), super::STRIPE_DONE + (1 | super::STRIPE_WAITED));
    drop(super::Writing(&WORD));
    assert_eq!(WORD.load(Relaxed), 2 * super::STRIPE_DONE);
}

#[test]
fn a_waiting_reader_is_woken_when_the_write_ends() {
    use std::sync::atomic::Ordering::Acquire;
    use std::time::Instant;
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let whole = [3; 8];

    std::thread::scope(|scope| {
        let writer = super::writing(handle);
        // SAFETY: this aligned slot outlives the reader, which keeps none of a record half written.
        unsafe { (*record)[0] = whole[0] };
        let reader = scope.spawn(move || super::read_record_by::<8>(handle, || true));

        let word = super::stripe(handle);
        let until = Instant::now() + Duration::from_secs(10);
        while word.load(Acquire) & super::STRIPE_WAITED == 0 {
            assert!(Instant::now() < until, "the reader did not wait for the write");
            std::thread::yield_now();
        }
        // Longer than a sleep lasts by itself: the reader sleeps again for the same write.
        std::thread::sleep(Duration::from_millis(20));
        assert!(!reader.is_finished());
        // SAFETY: the reader reads the record only once the write counts done.
        unsafe { record.write(whole) };
        drop(writer);
        assert_eq!(reader.join().unwrap(), whole);
    });
}
