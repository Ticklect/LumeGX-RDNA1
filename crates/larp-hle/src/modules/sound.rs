//! The layer's threads for sound work: 2 to 4 by the processor, shared by the packets the title
//! wants decoded ([`super::apu`]) and the parts of its echoes that can be computed ahead
//! ([`super::dsp`]). Both were done inside the title's calls on its one mixer thread, which has
//! the sound of the next few milliseconds to finish.
//!
//! One pool for both kinds is ravana's idea (its audio workers), the threads themselves are
//! ReVIctory's. Here the work due first goes first ([`Queues::take`]), whatever its kind, so
//! neither can keep the other waiting for good: what waits becomes the next due.
//! - An echo's part is due when the title sends the stream's next block, one block (21 ms) later.
//!   Any thread takes it, and the title's thread computes it itself if none has by then.
//! - A packet is given two blocks, which puts the echo's short parts before the packets queued
//!   lately and behind the ones that already waited for a block. A stream's packets stay in
//!   order, so all of them go to one thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::thread::Thread;
use std::time::{Duration, Instant};

use super::apu;
use super::dsp::Part;

/// How long 1,024 samples last at 48 kHz.
const BLOCK_TIME: Duration = Duration::from_micros(21_333);
/// What a packet is given ([module](self)).
const PACKET_TIME: Duration = Duration::from_micros(2 * 21_333);

/// The longest an echo's part and a packet waited for a thread, in microseconds, since the last
/// [`take_waits`].
static WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The longest waits for a thread since the last call, in milliseconds: an echo's part, a packet.
pub(super) fn take_waits() -> [f64; 2] {
    std::array::from_fn(|i| WAITS[i].swap(0, Ordering::Relaxed) as f64 / 1e3)
}

pub(super) enum Work {
    Echo(Arc<Part>),
    Packet(apu::Job),
}

/// Work and when it was queued.
type Queued<T> = VecDeque<(Instant, T)>;

struct Lane {
    /// Asleep, or about to be, with nobody on the way to wake it.
    idle: bool,
    thread: Option<Thread>,
    packets: Queued<apu::Job>,
}

#[derive(Default)]
struct Queues {
    echoes: Queued<Arc<Part>>,
    lanes: Vec<Lane>,
}

impl Queues {
    /// The next work for thread `lane`: the echo's part or the packet that is due first.
    fn take(&mut self, lane: usize) -> Option<Work> {
        let packets = &mut self.lanes.get_mut(lane)?.packets;
        let echo_first = match (self.echoes.front(), packets.front()) {
            (Some((echo, _)), Some((packet, _))) => *echo + BLOCK_TIME <= *packet + PACKET_TIME,
            (echo, _) => echo.is_some(),
        };
        let (kind, queued, work) = if echo_first {
            let (queued, part) = self.echoes.pop_front()?;
            (0, queued, Work::Echo(part))
        } else {
            let (queued, job) = packets.pop_front()?;
            (1, queued, Work::Packet(job))
        };
        WAITS[kind].fetch_max(queued.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(work)
    }

    /// The thread to wake for thread `lane`'s new work, if it sleeps.
    fn wake(&mut self, lane: usize) -> Option<Thread> {
        let lane = self.lanes.get_mut(lane)?;
        std::mem::take(&mut lane.idle).then(|| lane.thread.clone()).flatten()
    }
}

#[derive(Default)]
pub(super) struct Pool(Mutex<Queues>);

/// The pool, started by the first who needs it.
pub(super) fn pool() -> &'static Pool {
    static POOL: OnceLock<&Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let count = (std::thread::available_parallelism().map_or(8, |n| n.get()) / 4).clamp(2, 4);
        let pool = Pool::start(count);
        tracing::info!(threads = pool.lanes(), "sound: threads for packets and echoes");
        pool
    })
}

impl Pool {
    /// A pool that lives as long as the process.
    pub(super) fn start(count: usize) -> &'static Pool {
        let pool: &'static Pool = Box::leak(Box::default());
        for i in 0..count {
            pool.queues().lanes.push(Lane { idle: false, thread: None, packets: VecDeque::new() });
            match std::thread::Builder::new().name(format!("larp-sound-{i}")).spawn(move || pool.serve(i)) {
                Ok(started) => pool.queues().lanes[i].thread = Some(started.thread().clone()),
                Err(e) => {
                    tracing::warn!(error = %e, "sound: a thread could not be started");
                    pool.queues().lanes.pop();
                    break;
                }
            }
        }
        pool
    }

    fn queues(&self) -> MutexGuard<'_, Queues> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn lanes(&self) -> usize {
        self.queues().lanes.len()
    }

    /// Queues a packet for thread `lane`; given back if there is none.
    pub(super) fn packet(&self, lane: usize, job: apu::Job) -> Result<(), apu::Job> {
        let mut queues = self.queues();
        let Some(of) = queues.lanes.get_mut(lane) else {
            return Err(job);
        };
        of.packets.push_back((Instant::now(), job));
        let wake = queues.wake(lane);
        drop(queues);
        if let Some(thread) = wake {
            thread.unpark();
        }
        Ok(())
    }

    /// Queues an echo's part for whichever thread is free first; false if it was not taken: the
    /// title's thread does not wait for the queue. A thread is woken only if all sleep: one that
    /// is up looks here before it sleeps again, and waking costs the title's thread more than
    /// queueing.
    pub(super) fn echo(&self, part: &Arc<Part>) -> bool {
        let mut queues = match self.0.try_lock() {
            Ok(queues) => queues,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        if queues.lanes.is_empty() {
            return false;
        }
        queues.echoes.push_back((Instant::now(), Arc::clone(part)));
        let wake = if queues.lanes.iter().all(|l| l.idle) { queues.wake(0) } else { None };
        drop(queues);
        if let Some(thread) = wake {
            thread.unpark();
        }
        true
    }

    fn serve(&self, lane: usize) {
        larp_core::stack::commit();
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        // SAFETY: this thread's own pseudo handle.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        // (`ranked` puts it at above normal, below the recording threads and above the title's
        // job threads; `record` leaves it at highest, as the title's mixer waits for it.)
        larp_gpu::threadpol::tag(larp_gpu::threadpol::Role::Opus);
        let _flushed = super::audio::Flushed::new();
        loop {
            let mut queues = self.queues();
            let work = queues.take(lane);
            if let Some(of) = queues.lanes.get_mut(lane) {
                of.idle = work.is_none();
            }
            drop(queues);
            match work {
                Some(Work::Echo(part)) => part.work(),
                Some(Work::Packet(job)) => apu::finish(&job),
                None => std::thread::park(),
            }
        }
    }
}

/// Whether a part is in a pool's queue, so that it is there once at most.
#[derive(Default)]
pub(super) struct InQueue(AtomicBool);

impl InQueue {
    /// True for the one who is to queue it.
    pub(super) fn enter(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
    pub(super) fn leave(&self) {
        self.0.swap(false, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An echo's part goes before the packets queued shortly before it and behind those that
    /// have waited; whatever comes in, the oldest of each kind is out in bounded time.
    #[test]
    fn what_is_due_first_goes_first() {
        let now = Instant::now();
        let ago = |ms: u64| now - Duration::from_millis(ms);
        let mut q = Queues::default();
        q.lanes.push(Lane { idle: false, thread: None, packets: VecDeque::new() });
        for ms in [50, 30, 5, 1] {
            q.lanes[0].packets.push_back((ago(ms), apu::Job::none()));
        }
        for ms in [2, 0] {
            q.echoes.push_back((ago(ms), Arc::new(Part::none())));
        }
        let mut order = String::new();
        while let Some(work) = q.take(0) {
            order.push(if matches!(work, Work::Echo(_)) { 'e' } else { 'p' });
        }
        assert_eq!(order, "ppeepp");
        assert!(q.take(1).is_none(), "no such thread");
    }
}
