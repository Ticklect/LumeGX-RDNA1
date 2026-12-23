//! How often a submission's steps on the processor read title memory that one of its own lists writes before them.
//!
//! Constants filled into upload memory and the title's buffer copies made in title memory are done while the
//! submission is prepared, before any of its lists runs: what an earlier list, or an earlier command of the same
//! list, writes there with a shader is not in title memory yet, and the bytes of before are taken. On the console
//! the card reads them where the list stands. What earlier submissions write is handled (`crate::host`
//! `plan_card_order`). This counts only; one submission in [`EVERY`] is looked at (`LARP_FILL_ORDER=1`: each,
//! `0`: none), and a line of the log says what was found. (The fault was found by the Ravana project.)

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// One submission in this many is looked at.
const EVERY: u64 = 32;
/// The log's lines: the first after this long, then each [`AGAIN`].
const FIRST: Duration = Duration::from_secs(60);
const AGAIN: Duration = Duration::from_secs(300);
/// The most places named in the log.
const NAMED: usize = 12;
/// A write declared for more than this may be a view of a whole buffer of which the program writes a part: a step
/// that meets only such writes is counted apart.
const WIDE: usize = 64 << 10;

/// What a step does with the title's bytes `from..to`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Does {
    /// A shader's write of them, declared.
    Written,
    /// A fill of constants from them.
    Filled,
    /// A title buffer copy's read of them.
    Copied,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Touch {
    pub(crate) list: usize,
    pub(crate) does: Does,
    pub(crate) from: usize,
    pub(crate) to: usize,
}

/// A step that reads what a write before it in the submission writes: the read, and the narrowest such write.
type Met = (Touch, Touch);

/// The reads among `steps`, in the submission's order, that meet a write before them.
fn behind_writes(steps: impl Iterator<Item = Touch>) -> (u64, Vec<Met>) {
    let mut writes: Vec<Touch> = Vec::new();
    let (mut low, mut high) = (usize::MAX, 0);
    let (mut reads, mut met) = (0, Vec::new());
    for step in steps.filter(|s| s.from < s.to) {
        if step.does == Does::Written {
            (low, high) = (low.min(step.from), high.max(step.to));
            writes.push(step);
            continue;
        }
        reads += 1;
        if step.to <= low || high <= step.from {
            continue;
        }
        let narrowest = writes.iter().filter(|w| w.from < step.to && step.from < w.to).min_by_key(|w| w.to - w.from);
        met.extend(narrowest.map(|&w| (step, w)));
    }
    (reads, met)
}

/// Since the start: submissions, those looked at, their reads, and the reads that met a write by [`place`].
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const SUBMISSIONS: usize = 0;
const LOOKED: usize = 1;
const READS: usize = 2;
const PLACES: usize = 3;

/// Of a met read: fills 0, copies 2; and one more where only a wide write was met.
fn place((read, write): &Met) -> usize {
    PLACES + usize::from(read.does == Does::Copied) * 2 + usize::from(write.to - write.from > WIDE)
}

fn every() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| match std::env::var("LARP_FILL_ORDER").as_deref().map(str::trim) {
        Ok("0" | "off") => 0,
        Ok("1") => 1,
        _ => EVERY,
    })
}

struct Said {
    next: Instant,
    named: Vec<(usize, usize)>,
}
static SAID: Mutex<Option<Said>> = Mutex::new(None);

/// A submission is prepared: its steps are looked at if it is one of those that are. `steps` is asked only then.
pub(crate) fn submission<I: Iterator<Item = Touch>>(steps: impl FnOnce() -> I) {
    let every = every();
    if every == 0 || !COUNTS[SUBMISSIONS].fetch_add(1, Relaxed).is_multiple_of(every) {
        return;
    }
    let (reads, met) = behind_writes(steps());
    COUNTS[LOOKED].fetch_add(1, Relaxed);
    COUNTS[READS].fetch_add(reads, Relaxed);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let said = said.get_or_insert_with(|| Said { next: now + FIRST, named: Vec::new() });
    for m in &met {
        COUNTS[place(m)].fetch_add(1, Relaxed);
        let (read, write) = m;
        // (A place by the 64 KiB its bytes begin in and their number.)
        let key = (read.from >> 16, read.to - read.from);
        if said.named.len() < NAMED && !said.named.contains(&key) {
            said.named.push(key);
            tracing::info!(
                "steps behind a write of their own submission: {:?} {:#x}+{:#x}, written {} as {:#x}+{:#x}",
                read.does,
                read.from,
                read.to - read.from,
                if read.list == write.list { "earlier in the same list" } else { "by an earlier list" },
                write.from,
                write.to - write.from,
            );
        }
    }
    if now >= said.next {
        said.next = now + AGAIN;
        let c: [u64; 7] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
        tracing::info!(
            "steps behind a write of their own submission: {} submissions of {} looked at, {} constant fills and buffer \
             copies in them; took the bytes from before the write: fills {} (and {} by a write declared for over 64 KiB), \
             copies {} (and {})",
            c[LOOKED],
            c[SUBMISSIONS],
            c[READS],
            c[PLACES],
            c[PLACES + 1],
            c[PLACES + 2],
            c[PLACES + 3],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(list: usize, does: Does, from: usize, len: usize) -> Touch {
        Touch { list, does, from, to: from + len }
    }

    #[test]
    fn only_a_read_after_a_write_of_its_bytes_is_met() {
        use Does::*;
        let steps = [
            touch(0, Filled, 0x1000, 256),
            touch(0, Written, 0x1000, 256),
            touch(0, Written, 0x0, 0x20000),
            touch(0, Filled, 0x1080, 64),
            touch(1, Copied, 0x10ff, 2),
            touch(1, Copied, 0x5000, 16),
            touch(1, Filled, 0x20000, 256),
            touch(1, Filled, 0x1000, 0),
        ];
        let (reads, met) = behind_writes(steps.into_iter());
        assert_eq!(reads, 5);
        assert_eq!(met, [(steps[3], steps[1]), (steps[4], steps[1]), (steps[5], steps[2])]);
        assert_eq!(met.iter().map(place).collect::<Vec<_>>(), [PLACES, PLACES + 2, PLACES + 3]);
    }
}
