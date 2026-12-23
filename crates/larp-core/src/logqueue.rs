//! The log's lines on their way to the file: a thread of its own writes them, so that a slow
//! write (a busy disk, a virus scanner looking at the file) holds up no thread of the frame.
//!
//! Nothing is lost while the process lives, and what is written keeps its order: an error's line
//! is written by the thread that says it, after all before it; a crash report and the ends of the
//! run we make ourselves call [`settle`] first. A process ended from outside can lose the lines of
//! its last moment. `LARP_LOG_DIRECT=1` writes every line where it is said, as before.
//!
//! No wait here is without an end: a thread that holds one of the locks can have been stopped
//! for good (a crash, the title's exit), and the report of that must still get out.

use std::io::Write;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

/// Bytes waiting at which the thread that says a line writes them itself.
const FULL: usize = 1 << 20;
const PATIENCE: Duration = Duration::from_millis(200);

pub(crate) struct Queue<W> {
    waiting: Mutex<Vec<u8>>,
    more: Condvar,
    /// Held from before the lines are taken until they are written: this keeps their order.
    out: Mutex<W>,
}

fn within<T>(lock: &Mutex<T>, patience: Duration) -> Option<MutexGuard<'_, T>> {
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(held) => return Some(held),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if start.elapsed() >= patience => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_micros(50)),
        }
    }
}

impl<W: Write> Queue<W> {
    pub(crate) fn new(out: W) -> Self {
        Self { waiting: Mutex::new(Vec::new()), more: Condvar::new(), out: Mutex::new(out) }
    }

    /// Takes a line. Written before this returns if `now`, or if too much waits already.
    pub(crate) fn say(&self, line: &[u8], now: bool) {
        let Some(mut waiting) = within(&self.waiting, PATIENCE) else { return };
        waiting.extend_from_slice(line);
        let full = waiting.len() >= FULL;
        drop(waiting);
        if now || full {
            self.settle();
        } else {
            self.more.notify_one();
        }
    }

    /// Writes all that waits; false if another thread kept a lock for too long.
    pub(crate) fn settle(&self) -> bool {
        let Some(mut out) = within(&self.out, PATIENCE) else { return false };
        let Some(mut waiting) = within(&self.waiting, PATIENCE) else { return false };
        let lines = std::mem::take(&mut *waiting);
        drop(waiting);
        if !lines.is_empty() {
            let _ = out.write_all(&lines);
            let _ = out.flush();
        }
        true
    }

    /// The writing thread: sleeps until there is a line.
    fn run(&self) -> ! {
        loop {
            let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
            while waiting.is_empty() {
                waiting = self.more.wait(waiting).unwrap_or_else(|e| e.into_inner());
            }
            drop(waiting);
            self.settle();
        }
    }
}

static QUEUE: OnceLock<Queue<std::io::Stderr>> = OnceLock::new();

/// Starts the writing thread; without it (asked for, or it did not start) lines are written where
/// they are said.
pub(crate) fn start() {
    if std::env::var("LARP_LOG_DIRECT").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    let (ready, started) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::Builder::new().name("larp-log".to_owned()).spawn(move || {
        crate::stack::commit();
        // Lines go to the queue only once there is a thread to write them.
        if started.recv().is_ok() {
            QUEUE.get_or_init(|| Queue::new(std::io::stderr())).run();
        }
    });
    if thread.is_ok() {
        QUEUE.get_or_init(|| Queue::new(std::io::stderr()));
        let _ = ready.send(());
    }
}

/// Everything said so far is in the log when this returns (or a lock was kept from us for 0.4 s).
/// For the places where the process is about to end.
pub fn settle() {
    if let Some(q) = QUEUE.get() {
        q.settle();
    }
}

/// Held by `main`: [`settle`] on every way out of it.
pub struct Settled;

impl Drop for Settled {
    fn drop(&mut self) {
        settle();
    }
}

/// Where `tracing` puts a line.
pub(crate) struct Lines {
    now: bool,
}

impl Write for Lines {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        match QUEUE.get() {
            Some(q) => q.say(line, self.now),
            None => std::io::stderr().write_all(line)?,
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct MakeLines;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeLines {
    type Writer = Lines;

    fn make_writer(&'a self) -> Lines {
        Lines { now: false }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Lines {
        Lines { now: *meta.level() == tracing::Level::ERROR }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Kept(Arc<Mutex<Vec<u8>>>);
    impl Write for Kept {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_stay_whole_and_in_each_threads_order() {
        let kept = Kept::default();
        let q: &'static Queue<Kept> = Box::leak(Box::new(Queue::new(kept.clone())));
        std::thread::spawn(|| q.run());
        std::thread::scope(|s| {
            for t in 0..4 {
                s.spawn(move || (0..500).for_each(|i| q.say(format!("{t} {i}\n").as_bytes(), i % 97 == 0)));
            }
        });
        assert!(q.settle());
        let text = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
        let mut next = [0; 4];
        for line in text.lines() {
            let (t, i) = line.split_once(' ').unwrap();
            let t: usize = t.parse().unwrap();
            assert_eq!(i.parse::<usize>().unwrap(), next[t]);
            next[t] += 1;
        }
        assert_eq!(next, [500; 4]);
    }

    #[test]
    fn an_error_is_written_after_what_came_before_it() {
        let kept = Kept::default();
        let q = Queue::new(kept.clone());
        q.say(b"before\n", false);
        assert!(kept.0.lock().unwrap().is_empty(), "no thread writes here");
        q.say(b"error\n", true);
        assert_eq!(*kept.0.lock().unwrap(), b"before\nerror\n");
    }

    #[test]
    fn a_lock_kept_for_good_does_not_hold_the_report() {
        let q = Queue::new(Kept::default());
        let _held = q.out.lock().unwrap();
        let start = Instant::now();
        q.say(b"error\n", true);
        assert!(!q.settle());
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
