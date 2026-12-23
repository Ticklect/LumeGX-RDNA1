//! What is done for a title that has stopped making frames before its own watchdog ends it.
//!
//! The thread that watches for stalls (`larp_gpu::stall`) calls [`look`] while no frame begins.
//! From three seconds on, once a second:
//! - title threads that turn in a table lookup without an end are let out of it
//!   (`larp_loader::spin`; `LARP_PROBE_FREE=0` only tells of them);
//! - the title's two pools of job workers are read: jobs ready while workers sleep get their
//!   workers woken, by the title's own events (`LARP_JOB_WAKE=0` only tells), and what the pools
//!   hold is said once, so that a stall with every worker asleep names itself.
//!
//! A lookup left once is likely to be met again in the next frames (the object is still in the
//! list), so for a minute after one the look comes after a tenth of a second.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use larp_game::hooks::JobPools;
use larp_loader::spin::Spin;

struct Title {
    image: std::ops::Range<usize>,
    pools: Option<(usize, JobPools)>,
}

static TITLE: OnceLock<Title> = OnceLock::new();

fn on(name: &str) -> bool {
    !std::env::var(name).is_ok_and(|v| v.trim() == "0")
}

/// Has the stall watcher call [`look`] for the title at `base`. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    // SAFETY: a mapped image: `e_lfanew` at 0x3C, `SizeOfImage` at 0x50 of the headers it names.
    let size = unsafe {
        let headers = base + ((base + 0x3C) as *const u32).read_unaligned() as usize;
        ((headers + 0x50) as *const u32).read_unaligned() as usize
    };
    let pools = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.job_pools).map(|p| (base, p));
    let _ = TITLE.set(Title { image: base..base + size, pools });
    larp_hle::modules::d3d12x::look_at_stall(look);
}

/// When (in ms since the first look) and how a look is due.
#[derive(Default)]
struct When {
    last_ms: u64,
    freed_ms: Option<u64>,
}

impl When {
    /// Whether to look `quiet_ms` into a stall.
    fn due(&mut self, now_ms: u64, quiet_ms: u64) -> bool {
        let hot = self.freed_ms.is_some_and(|at| now_ms.saturating_sub(at) < 60_000);
        let due = hot && quiet_ms >= 100 || quiet_ms >= 3_000 && now_ms.saturating_sub(self.last_ms) >= 1_000;
        if due {
            self.last_ms = now_ms;
        }
        due
    }
}

/// `quiet_ms` have passed since the last frame began.
fn look(quiet_ms: u64) {
    static BEGAN: OnceLock<std::time::Instant> = OnceLock::new();
    static WHEN: Mutex<When> = Mutex::new(When { last_ms: 0, freed_ms: None });
    // The stall (by its begin, in ms) whose threads and pools were said.
    static SAID: AtomicU64 = AtomicU64::new(u64::MAX);
    static FREED: AtomicU32 = AtomicU32::new(0);
    let Some(title) = TITLE.get() else { return };
    let now = BEGAN.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let mut when = WHEN.lock().unwrap_or_else(|e| e.into_inner());
    if !when.due(now, quiet_ms) {
        return;
    }
    // (Two looks into one stall differ by the look's own time only.)
    let began = now.saturating_sub(quiet_ms) / 1_000;
    let first = quiet_ms >= 3_000 && SAID.swap(began, Ordering::Relaxed).abs_diff(began) > 2;
    static FREE: OnceLock<bool> = OnceLock::new();
    let free = *FREE.get_or_init(|| on("LARP_PROBE_FREE"));
    for (thread, name, spin) in larp_loader::spin::free_probes(&[title.image.clone(), test_code()], free) {
        let at = |a: u64| (a as usize).wrapping_sub(title.image.start);
        match spin {
            Spin::Freed(from, to) => {
                when.freed_ms = Some(now);
                let nth = FREED.fetch_add(1, Ordering::Relaxed) + 1;
                if nth <= 50 || nth.is_power_of_two() {
                    tracing::warn!(
                        quiet_ms,
                        nth,
                        "stall: thread {thread} \"{name}\" looked for ever for something not in a table of the title's at \
                         title+{:#x}; it goes on at title+{:#x} with another entry",
                        at(from),
                        at(to)
                    );
                }
            }
            Spin::Endless(a) if first => tracing::warn!(
                "stall: thread {thread} \"{name}\" is in a lookup without an end at title+{:#x}, and is left there",
                at(a)
            ),
            Spin::Turns(a) if first => {
                tracing::warn!("stall: thread {thread} \"{name}\" uses a whole processor at title+{:#x}", at(a))
            }
            _ => {}
        }
    }
    if quiet_ms >= 3_000
        && let Some((base, p)) = &title.pools
    {
        look_at_pools(*base, p, first);
    }
}

/// A pool of the title's job workers as read at one moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Pool {
    workers: u32,
    busy: u32,
    /// Jobs ready to be taken.
    ready: u32,
}

/// The title's memory word at `at`.
///
/// # Safety
/// A mapped, aligned word.
unsafe fn word(at: usize) -> u32 {
    // SAFETY: the caller's contract; the title's threads write it.
    unsafe { AtomicU32::from_ptr(at as *mut u32) }.load(Ordering::Acquire)
}

/// Pool `number` at `at`, where its words are those of one the title made.
///
/// # Safety
/// `at` is the pool's words; once made, its workers and queues stay mapped.
unsafe fn pool(at: usize, number: u32) -> Option<Pool> {
    // The workers' records (0x40 bytes: busy at 0x10), the queues (one a level, 0x6008 bytes: put,
    // taken, then 2048 slots each a word one past its number while a job is ready in it).
    // SAFETY: the caller's contract.
    unsafe {
        let (records, queues) = ((at as *const usize).read_volatile(), ((at + 8) as *const usize).read_volatile());
        let (workers, last) = (word(at + 0x14), word(at + 0x18));
        let made = word(at + 0x20) == 1 && word(at + 0x10) == number && (1..=64).contains(&workers) && last <= 6;
        if !made || records == 0 || queues == 0 || records % 8 != 0 || queues % 8 != 0 {
            return None;
        }
        let busy = (0..workers as usize).filter(|w| word(records + w * 0x40 + 0x10) != 0).count() as u32;
        let ready = (0..=last as usize)
            .map(|level| {
                let queue = queues + level * 0x6008;
                let taken = word(queue + 4);
                let count = word(queue).wrapping_sub(taken);
                if count > 2048 {
                    return 0;
                }
                (0..count)
                    .map(|n| taken.wrapping_add(n))
                    .take_while(|&n| word(queue + 8 + (n & 0x7FF) as usize * 4) == n.wrapping_add(1))
                    .count() as u32
            })
            .sum();
        Some(Pool { workers, busy, ready })
    }
}

impl Pool {
    /// The workers to have busy where jobs are ready and workers asleep.
    fn wanted(self) -> Option<u32> {
        (self.ready != 0 && self.busy < self.workers).then(|| self.busy.saturating_add(self.ready).min(self.workers))
    }
}

fn look_at_pools(base: usize, p: &JobPools, first: bool) {
    static WAKE: OnceLock<bool> = OnceLock::new();
    static WOKEN: AtomicU32 = AtomicU32::new(0);
    let mut said = Vec::new();
    for number in 0..2u32 {
        let at = base + p.pools + number as usize * 0x40;
        // SAFETY: the table is for this exact image; the pools are words of its data.
        let Some(pool) = (unsafe { pool(at, number) }) else { continue };
        said.push(format!("{} of {} workers busy, {} jobs ready", pool.busy, pool.workers, pool.ready));
        let Some(wanted) = pool.wanted() else { continue };
        // SAFETY: the title's own code, checked before the call.
        let entry = unsafe { std::slice::from_raw_parts((base + p.wake.rva) as *const u8, p.wake.entry.len()) };
        if entry != p.wake.entry || !*WAKE.get_or_init(|| on("LARP_JOB_WAKE")) {
            continue;
        }
        // SAFETY: `job_wake(pool, busy)`: marks sleeping workers busy and sets their events until
        // so many are; the title's threads call it for any pool at any time.
        unsafe { std::mem::transmute::<usize, extern "system" fn(usize, u32)>(base + p.wake.rva)(at, wanted) };
        let nth = WOKEN.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 20 || nth.is_power_of_two() {
            tracing::warn!(
                nth,
                "stall: the title's job pool {number} has {} jobs ready with {} of {} workers asleep; they are woken",
                pool.ready,
                pool.workers - pool.busy,
                pool.workers
            );
        }
    }
    if first && !said.is_empty() {
        tracing::warn!("stall: the title's job pools: {}", said.join("; "));
    }
}

/// The code of [`test_endless`], once made.
static TEST_CODE: OnceLock<std::ops::Range<usize>> = OnceLock::new();

fn test_code() -> std::ops::Range<usize> {
    TEST_CODE.get().cloned().unwrap_or(0..0)
}

/// For tests: `LARP_TEST_PROBE_S=<seconds>` has the title's render thread, whose frame begins, look
/// once for something that is not in a table, that many seconds after its first frame: a freeze as
/// players have it, which [`look`] must end after some three seconds.
pub fn test_endless() {
    static AFTER: OnceLock<Option<(std::time::Instant, u64)>> = OnceLock::new();
    let after = AFTER.get_or_init(|| {
        let s = std::env::var("LARP_TEST_PROBE_S").ok()?.trim().parse().ok()?;
        Some((std::time::Instant::now(), s))
    });
    let Some((began, s)) = after else { return };
    if TEST_CODE.get().is_none() && began.elapsed().as_secs() >= *s {
        tracing::warn!("stall: a lookup without an end begins now (LARP_TEST_PROBE_S)");
        larp_loader::spin::test_lookup(|code| {
            let _ = TEST_CODE.set(code);
        });
        tracing::warn!("stall: the lookup without an end has ended (LARP_TEST_PROBE_S)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_comes_after_three_seconds_and_soon_after_one_that_freed() {
        let mut w = When::default();
        assert!(!w.due(10_000, 2_900));
        assert!(w.due(10_100, 3_000));
        assert!(!w.due(10_200, 3_100), "once a second");
        assert!(w.due(11_100, 4_000));
        assert!(!w.due(20_000, 200));
        w.freed_ms = Some(20_000);
        assert!(!w.due(20_100, 50));
        assert!(w.due(20_200, 100));
        assert!(w.due(20_300, 200));
        assert!(!w.due(80_000, 200), "a minute later as before");
    }

    /// A pool as the title makes it: 4 workers, 1 busy, 3 jobs put, 2 of them ready.
    #[test]
    fn a_pool_with_jobs_ready_and_workers_asleep_wants_them_awake() {
        let mut records = vec![0u64; 4 * 8];
        records[8 * 2 + 2] = 1;
        let mut queue = vec![0u32; 0x6008 / 4];
        (queue[0], queue[1]) = (13, 10);
        (queue[2 + 10], queue[2 + 11]) = (11, 12);
        let mut words = [0u64; 8];
        words[0] = records.as_ptr() as u64;
        words[1] = queue.as_ptr() as u64;
        words[2] = 1 | 4 << 32;
        words[4] = 1;
        let at = words.as_ptr() as usize;
        // SAFETY: the pool made above.
        let read = unsafe { pool(at, 1) };
        assert_eq!(read, Some(Pool { workers: 4, busy: 1, ready: 2 }));
        assert_eq!(read.and_then(Pool::wanted), Some(3));
        // SAFETY: as above.
        assert_eq!(unsafe { pool(at, 0) }, None, "another's number");
        assert_eq!(Pool { workers: 4, busy: 4, ready: 9 }.wanted(), None);
        assert_eq!(Pool { workers: 4, busy: 0, ready: 0 }.wanted(), None);
    }
}
