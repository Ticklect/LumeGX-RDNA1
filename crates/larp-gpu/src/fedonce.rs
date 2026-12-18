//! The fed graphics heap's host copy, asked for by a list once and named with no count taken.
//!
//! A table's constant view whose bytes lie in the title's graphics heap fed in the card's memory
//! (`crate::heapfeed`) is read there, in the heap view, and so is a buffer view read by its bytes'
//! place. All their list needs for it is to hold the heap's one host copy, which it does from the
//! first such entry until its reset. Each later entry asked again all the same: the copy was taken
//! by count out of the draw state's memo and given back, its fields were read to find that it is
//! only held, and the view was counted for a line that only a debug log prints. The copy's count,
//! its fields and that counter are one line of memory each for every recording thread, and the
//! threads wait for them of each other.
//!
//! With this a draw state remembers the list that holds the copy (`crate::draw`'s `hold_fed`):
//! the further entries of that list ask nothing, and the views are counted only where their line
//! is printed. And the copy a root view, a view's bias or a table's constants find by address is
//! named where the memo or the feed keeps it, with no count taken, by the uses that end before
//! the memo is asked again (`crate::draw`'s `Named`). A diagnostics build asks every time, for its
//! checks of each read.
//!
//! `LARP_FED_ONCE=0|1` (default 1).

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

static ON: AtomicU8 = AtomicU8::new(2);

#[inline]
pub(crate) fn on() -> bool {
    if cfg!(feature = "diagnostics") {
        return false;
    }
    match ON.load(Relaxed) {
        2 => {
            let on = crate::perf_flags::speed_on("LARP_FED_ONCE");
            ON.store(u8::from(on), Relaxed);
            on
        }
        on => on == 1,
    }
}
