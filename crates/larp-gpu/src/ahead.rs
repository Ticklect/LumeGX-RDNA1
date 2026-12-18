//! Memory asked for ahead of its use.
//!
//! In play a bind waits for memory more than it computes: what it reads of the pipeline, the
//! title's tables and the staged views lies apart and was pushed out of the caches since. Each is
//! known some steps before it is read, so it is asked for there, and the waits overlap. A hint to
//! the processor: nothing is read by it, and no address can fault.
//!
//! `LARP_READ_AHEAD=0|1` (default 1). With it go a few savings of the same paths that change
//! nothing they answer: a record read once for a build's look-ups, a pipeline's first-bind mark
//! written once, a table's slot-alone entries looked for only where a program has some.

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

static ON: AtomicU8 = AtomicU8::new(2);

#[inline]
pub(crate) fn on() -> bool {
    match ON.load(Relaxed) {
        2 => {
            let on = crate::perf_flags::speed_on("LARP_READ_AHEAD");
            ON.store(u8::from(on), Relaxed);
            on
        }
        on => on == 1,
    }
}

/// Asks for the line of memory at `at`.
#[inline(always)]
pub(crate) fn line(at: usize) {
    // SAFETY: a hint, whatever the address.
    unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(at as *const i8) };
}

/// Asks for the first `bytes` at `at`.
#[inline(always)]
pub(crate) fn lines(at: usize, bytes: usize) {
    for k in 0..bytes.div_ceil(64) {
        line(at + k * 64);
    }
}
