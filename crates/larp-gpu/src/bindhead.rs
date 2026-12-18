//! The bookkeeping a list does at every change of pipeline in `crate::draw`'s bind (the "head"
//! of `bind_timed`): the pipeline's name for the reports of a crash or a slow submission
//! ([`HostList::used_pipeline_by`]) and the hold on the pipeline and its root signature until the
//! list has run ([`HostList::keep`]).
//!
//! Both were a mutex and a hash set per call (the name's text hashed too), some 12,900 times a
//! frame in the street, though a list names the same few pipelines again and again. The fast path
//! puts a small direct-mapped filter ([`Seen`]) of object pointers in front of the same sets: an
//! object already recorded for this list costs one atomic load. The sets stay the truth (a filter
//! entry is written only after the object is in its set, and the filter misses fall through to
//! the set), so either path may run on any call and the two can be switched at run time.
//!
//! `LARP_BIND_HEAD=old|new` picks the path (see [`fast`] for the default).
//! `LARP_BIND_HEAD_ALTERNATE=<n>` switches between them every `n` frame-rate windows (the
//! frame-rate line's), and the line after the frame-rate line says which path the finished window
//! used ([`window`]).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Once, OnceLock};

/// Places of a [`Seen`] (a power of two).
const PLACES: usize = 256;

/// A list's small "seen since the reset" filter over object pointers, direct-mapped: each pointer
/// has one place, which holds the last pointer noted there (0 for none).
///
/// A hit means the pointer was [`noted`](Seen::note) since the last [`clear`](Seen::clear); a
/// miss means nothing (it may be a collision), and the caller goes on to the real set.
///
/// Why a hit is a hit of the same object: the caller notes only objects the list holds (a COM
/// reference taken, `HostList::keep`) until it is reset, and clears the filter at the reset, so
/// within one filling no object noted was released, and a live object's address is nobody
/// else's. Two different objects never share a pointer between clears.
pub(crate) struct Seen {
    places: [AtomicUsize; PLACES],
}

impl Seen {
    pub(crate) fn new() -> Self {
        Seen { places: std::array::from_fn(|_| AtomicUsize::new(0)) }
    }

    #[inline]
    fn place(id: usize) -> usize {
        // Objects are at least 16 bytes apart: the low bits say nothing; a multiplicative mix
        // spreads the rest.
        ((id >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (usize::BITS as usize - PLACES.trailing_zeros() as usize)) & (PLACES - 1)
    }

    /// Whether `id` was noted since the last clear (and not pushed out of its place since).
    #[inline]
    pub(crate) fn contains(&self, id: usize) -> bool {
        id != 0 && self.places[Self::place(id)].load(Relaxed) == id
    }

    /// Notes `id`, which the caller has already put in the real set.
    #[inline]
    pub(crate) fn note(&self, id: usize) {
        self.places[Self::place(id)].store(id, Relaxed);
    }

    /// Forgets everything: at the list's reset, with the sets it stands in front of.
    pub(crate) fn clear(&self) {
        for place in &self.places {
            place.store(0, Relaxed);
        }
    }
}

impl Default for Seen {
    fn default() -> Self {
        Seen::new()
    }
}

/// Whether the fast path is on now.
static FAST: AtomicBool = AtomicBool::new(false);
static STARTED: Once = Once::new();

/// What `LARP_BIND_HEAD` asks for at the start.
fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| match std::env::var("LARP_BIND_HEAD").unwrap_or_default().trim() {
        "old" => false,
        "new" => true,
        "" => DEFAULT_FAST,
        other => {
            tracing::warn!("LARP_BIND_HEAD={other} is neither old nor new; the default is used");
            DEFAULT_FAST
        }
    })
}

/// The path with no `LARP_BIND_HEAD`.
const DEFAULT_FAST: bool = true;

/// `LARP_BIND_HEAD_ALTERNATE=<n>`: the path changes every `n` frame-rate windows.
fn alternate() -> Option<u64> {
    static N: OnceLock<Option<u64>> = OnceLock::new();
    *N.get_or_init(|| std::env::var("LARP_BIND_HEAD_ALTERNATE").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n >= 1))
}

/// Whether the filters in front of the lists' sets are used now.
#[inline]
pub(crate) fn fast() -> bool {
    STARTED.call_once(|| FAST.store(asked(), Relaxed));
    FAST.load(Relaxed)
}

/// Tests: the path, whatever the environment says.
#[cfg(test)]
pub(crate) fn set_fast_for_test(on: bool) {
    STARTED.call_once(|| {});
    FAST.store(on, Relaxed);
}

/// Called by the frame-rate line right after it: says which path the window it ended used, and
/// changes the path when the alternation says so. Says nothing unless the variables are set.
pub(crate) fn window() {
    use std::sync::atomic::AtomicU64;
    static WINDOWS: AtomicU64 = AtomicU64::new(0);
    let set = std::env::var_os("LARP_BIND_HEAD").is_some();
    if !set && alternate().is_none() {
        return;
    }
    let state = fast();
    tracing::info!("bind head window: {} alternate={}", if state { "new" } else { "old" }, alternate().unwrap_or(0));
    let Some(n) = alternate() else { return };
    // The window just ended counts; after `n` of them the path changes for the next.
    if WINDOWS.fetch_add(1, Relaxed) + 1 >= n {
        WINDOWS.store(0, Relaxed);
        FAST.store(!state, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_object_twice_is_seen() {
        let s = Seen::new();
        assert!(!s.contains(0x1000));
        s.note(0x1000);
        assert!(s.contains(0x1000));
    }

    #[test]
    fn different_objects_are_both_kept() {
        let s = Seen::new();
        s.note(0x1000);
        // Another object is not taken for the first, whether or not it shares its place.
        assert!(!s.contains(0x2000));
        s.note(0x2000);
        assert!(s.contains(0x2000));
    }

    #[test]
    fn clear_forgets() {
        let s = Seen::new();
        s.note(0x1000);
        s.clear();
        assert!(!s.contains(0x1000));
    }

    #[test]
    fn null_is_never_seen() {
        let s = Seen::new();
        assert!(!s.contains(0));
    }

    #[test]
    fn collisions_push_out_and_fall_through() {
        let s = Seen::new();
        let a = 0x10_0000usize;
        // Another pointer for the same place.
        let b = (1..100_000usize).map(|i| a + i * 16).find(|&b| Seen::place(b) == Seen::place(a)).unwrap();
        s.note(a);
        s.note(b);
        // `a` was pushed out: a miss, which the caller answers from the real set, and noting it
        // again puts it back.
        assert!(!s.contains(a));
        assert!(s.contains(b));
        s.note(a);
        assert!(s.contains(a));
        assert!(!s.contains(b));
    }

    #[test]
    fn places_spread() {
        let mut used = std::collections::HashSet::new();
        for i in 0..64usize {
            used.insert(Seen::place(0x7ff6_0000_0000 + i * 0x230));
        }
        assert!(used.len() > 40, "{}", used.len());
    }
}
