//! The thread that reads how busy the processor ([`super::cpu`]) and the
//! card ([`super::gpu`]) are for the performance panel and the compact
//! meter, so that a slow reading holds up no frame: started the first time
//! a readout shows ([`show`]), reading each [`EVERY`] while one does and
//! parked while none does. The present takes the last figures it made, and
//! keeps those it has where that would mean waiting ([`latest`]).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use super::{Row, cpu, gpu};

/// How often the figures are read.
const EVERY: Duration = Duration::from_secs(1);

/// The card's use as the system gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Card {
    /// In percent; `None` before the first figure.
    Use(Option<u8>),
    /// The system does not give it.
    NotGiven,
}

/// What a reading makes.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Figures {
    /// The processor's row; `None` where the system does not give its use.
    pub(super) cpu: Option<Row>,
    pub(super) card: Card,
}

impl Figures {
    /// Before the first reading.
    pub(super) fn pending() -> Figures {
        Figures { cpu: Some(cpu::pending()), card: Card::Use(None) }
    }

    /// Where the thread could not be started.
    pub(super) fn none() -> Figures {
        Figures { cpu: None, card: Card::NotGiven }
    }
}

/// Between the readouts and the thread.
struct Link {
    /// One more each time a readout comes up and each time it goes: odd
    /// while one shows.
    showing: AtomicU32,
    /// The [`Link::showing`] the last figures were made for, and they.
    made: Mutex<(u32, Figures)>,
}

impl Link {
    const fn new() -> Link {
        Link { showing: AtomicU32::new(0), made: Mutex::new((0, Figures { cpu: None, card: Card::NotGiven })) }
    }

    /// A readout shows or not from now on; whether that is a change.
    /// (Callers hold the sampler's lock, so there is one at a time.)
    fn set(&self, shown: bool) -> bool {
        let n = self.showing.load(Ordering::Relaxed);
        let change = (n % 2 == 1) != shown;
        if change {
            self.showing.store(n.wrapping_add(1), Ordering::Release);
        }
        change
    }

    /// Puts the last figures made for this showing into `kept`. Never
    /// waits: while the thread is handing some over, `kept` stays as it is.
    fn latest(&self, kept: &mut Figures) {
        if let Ok(made) = self.made.try_lock()
            && made.0 == self.showing.load(Ordering::Acquire)
        {
            kept.clone_from(&made.1);
        }
    }

    /// The thread's work: while a readout shows, figures from `read` each
    /// `every` (told whether it is the first of this showing, so that no
    /// figure is over the time none showed); parked while none shows, or
    /// once the system gave neither.
    fn serve(&self, every: Duration, mut read: impl FnMut(bool) -> Figures) -> ! {
        let mut of = 0;
        loop {
            let showing = self.showing.load(Ordering::Acquire);
            if showing % 2 == 0 {
                std::thread::park();
                continue;
            }
            let first = showing != of;
            of = showing;
            let next = Instant::now() + every;
            let figures = read(first);
            let given = figures != Figures::none();
            *self.made.lock().unwrap_or_else(|e| e.into_inner()) = (of, figures);
            while self.showing.load(Ordering::Acquire) == of {
                match next.checked_duration_since(Instant::now()) {
                    _ if !given => std::thread::park(),
                    Some(left) if !left.is_zero() => std::thread::park_timeout(left),
                    _ => break,
                }
            }
        }
    }
}

/// What the thread keeps from one reading to the next. What the system
/// did not give is asked for again at the next showing.
#[derive(Default)]
struct Held {
    cpu: Option<cpu::Use>,
    card: Option<gpu::Use>,
    card_asked: bool,
}

impl Held {
    fn read(&mut self, first: bool) -> Figures {
        if first {
            match &mut self.cpu {
                Some(u) => u.restart(),
                none => *none = cpu::Use::new(),
            }
            match &mut self.card {
                Some(u) => u.restart(),
                None => self.card_asked = false,
            }
        }
        // (F9 may be pressed before the host's device is made.)
        if !self.card_asked && self.card.is_none()
            && let Some(luid) = gpu::of_host()
        {
            self.card_asked = true;
            self.card = gpu::Use::new(luid);
        }
        self.cpu = self.cpu.take().and_then(|mut u| u.read().then_some(u));
        self.card = self.card.take().and_then(|mut u| u.read().then_some(u));
        Figures {
            cpu: self.cpu.as_ref().map(cpu::Use::row),
            card: match &self.card {
                Some(u) => Card::Use(u.busy()),
                None if !self.card_asked => Card::Use(None),
                None => Card::NotGiven,
            },
        }
    }
}

static LINK: Link = Link::new();

/// A readout shows: the thread reads from now on. `false` if it could not
/// be started. Nothing waits for the thread, at the end neither.
pub(super) fn show() -> bool {
    static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
    let change = LINK.set(true);
    let thread = THREAD.get_or_init(|| {
        let work = || {
            larp_core::stack::commit();
            // SAFETY: the calling thread's own handle.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let mut held = Held::default();
            LINK.serve(EVERY, |first| held.read(first))
        };
        let made = std::thread::Builder::new().name("larp-meter-use".to_owned()).spawn(work);
        made.ok().map(|t| t.thread().clone())
    });
    if change && let Some(thread) = thread {
        thread.unpark();
    }
    thread.is_some()
}

/// No readout shows any more: the thread parks when it next wakes.
pub(super) fn hide() {
    LINK.set(false);
}

/// [`Link::latest`] of the thread's.
pub(super) fn latest(kept: &mut Figures) {
    LINK.latest(kept);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn figures(cpu: Option<u8>, card: Option<u8>) -> Figures {
        Figures { cpu: Some(cpu::row(cpu, &[1], 1)), card: Card::Use(card) }
    }

    #[test]
    fn the_present_never_waits_for_figures() {
        let link = Link::new();
        link.set(true);
        let (old, new) = (figures(Some(1), Some(3)), figures(Some(2), Some(4)));
        let mut kept = old.clone();
        {
            // (A wait here would never end: this thread holds the lock.)
            let mut made = link.made.lock().unwrap();
            *made = (1, new.clone());
            link.latest(&mut kept);
            assert_eq!(kept, old);
        }
        link.latest(&mut kept);
        assert_eq!(kept, new);
        // Those of an earlier showing are not shown in the next.
        assert!(link.set(false) && link.set(true) && !link.set(true));
        kept = Figures::pending();
        link.latest(&mut kept);
        assert_eq!(kept, Figures::pending());
        // Where the system gives none they go.
        *link.made.lock().unwrap() = (3, Figures::none());
        link.latest(&mut kept);
        assert_eq!(kept, Figures::none());
    }

    #[test]
    fn nothing_is_read_while_hidden_and_a_new_showing_begins_anew() {
        fn wait(what: impl Fn() -> bool) {
            let start = Instant::now();
            while !what() {
                assert!(start.elapsed() < Duration::from_secs(20), "it never came");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let link: &'static Link = Box::leak(Box::new(Link::new()));
        let reads: &'static Mutex<Vec<bool>> = Box::leak(Box::default());
        let count = || reads.lock().unwrap().len();
        let thread = std::thread::spawn(move || {
            link.serve(Duration::from_millis(5), |first| {
                reads.lock().unwrap().push(first);
                figures((!first).then_some(50), None)
            })
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(count(), 0, "hidden from the start");
        link.set(true);
        thread.thread().unpark();
        wait(|| count() >= 3);
        link.set(false);
        // One under way may still end.
        std::thread::sleep(Duration::from_millis(100));
        let before = count();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(count(), before, "read while hidden");
        link.set(true);
        thread.thread().unpark();
        wait(|| count() >= before + 2);
        let reads = reads.lock().unwrap();
        assert!(reads[0] && !reads[1..before].contains(&true));
        assert!(reads[before] && !reads[before + 1], "the first of a showing begins anew");
    }

    /// Without the host's device the card has a dash, not a figure and not nothing.
    #[test]
    fn a_first_reading_has_dashes() {
        let made = Held::default().read(true);
        assert!(made.cpu.is_some_and(|r| r.spans[1].text == "-"));
        assert!(!matches!(made.card, Card::Use(Some(_))));
    }
}
