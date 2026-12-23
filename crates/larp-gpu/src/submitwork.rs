//! What the submission path does per submission, counted: the calls to the
//! queues (`ExecuteCommandLists`, fence signals, queue waits), the layer's
//! lists sent ahead of a submission's lists, the copies the copy path
//! records, and the items the per-submission passes look at against those
//! they change (the freed view slots' queue, `crate::slotfree`; the
//! lingering slots, `crate::texevents`; the objects waiting for a
//! submission to finish, `crate::host`'s `bury`). One line a frame-rate
//! window ([`report`]), so that a play run shows the work a switch removes
//! without timing the card.
//!
//! And the `LARP_SUBMIT_*` switches of that path, each off unless `1`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Host submissions prepared (`Host::submit`).
pub(crate) const SUBMISSIONS: usize = 0;
/// `ExecuteCommandLists` calls on the graphics, compute and copy queues.
pub(crate) const EXEC: usize = 1;
/// Command lists those calls carried, by queue.
pub(crate) const LISTS: usize = 4;
/// Fence signals the path put on a queue.
pub(crate) const SIGNALS: usize = 7;
/// Queue waits the path put on a queue.
pub(crate) const WAITS: usize = 8;
/// The layer's own lists sent ahead of a submission's lists (the sends
/// ahead, the mip handles', readback objects').
pub(crate) const AHEAD_LISTS: usize = 9;
/// Copies recorded by the copy path (`CopyBufferRegion` calls) and bytes.
pub(crate) const COPY_CALLS: usize = 10;
pub(crate) const COPY_BYTES: usize = 11;
/// Runs of those copies (each behind a barrier or its own list).
pub(crate) const COPY_RUNS: usize = 12;
/// Freed view slots: queue entries looked at, stamped, pushed.
pub(crate) const SLOTS_VISITED: usize = 13;
pub(crate) const SLOTS_STAMPED: usize = 14;
pub(crate) const SLOTS_PUSHED: usize = 15;
/// Lingering slots looked at, and let go.
pub(crate) const LINGER_VISITED: usize = 16;
pub(crate) const LINGER_OVER: usize = 17;
/// Objects waiting for a submission's end looked at, and dropped.
pub(crate) const BURY_VISITED: usize = 18;
pub(crate) const BURY_DONE: usize = 19;
/// Mip-handle op batches sent in their own list, and in the sends ahead.
pub(crate) const MIPS_OWN: usize = 20;
pub(crate) const MIPS_AHEAD: usize = 21;
/// The fed heap's scatter (`crate::feedscatter`): sends made so, their
/// runs, bytes and dispatches; sends that fell back to the copies.
pub(crate) const SCATTER_SENDS: usize = 22;
pub(crate) const SCATTER_RUNS: usize = 23;
pub(crate) const SCATTER_BYTES: usize = 24;
pub(crate) const SCATTER_DISPATCHES: usize = 25;
pub(crate) const SCATTER_FALLBACKS: usize = 26;
/// Whole submissions' buckets of waiting objects taken
/// (`LARP_SUBMIT_BURY_INPLACE`).
pub(crate) const BURY_BUCKETS: usize = 27;
/// At a present, waits a queue still stood at that were passed unmet
/// (fence waits and memory-value waits), and submissions run forced
/// behind them (`crate::queue`'s present drain). Expected 0 in a run
/// whose queues keep up; a steady count is gated work landing as a
/// burst right before the flip.
pub(crate) const FORCED_WAITS: usize = 28;
pub(crate) const FORCED_RUNS: usize = 29;
const COUNTS: usize = 30;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Adds `n` to counter `at`.
#[inline]
pub(crate) fn add(at: usize, n: u64) {
    if n != 0 {
        COUNT[at].fetch_add(n, Relaxed);
    }
}

/// One `ExecuteCommandLists` call of `lists` lists on host queue `queue`
/// (`crate::queues`: graphics 0, compute 1), or on the copy queue (2).
#[inline]
pub(crate) fn executed(queue: usize, lists: usize) {
    add(EXEC + queue.min(2), 1);
    add(LISTS + queue.min(2), lists as u64);
}

/// The copy queue's place in [`executed`].
pub(crate) const COPY_QUEUE: usize = 2;

/// The frame-rate window's line: per submission, then per frame.
pub(crate) fn report(frames: f64) {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let n = c[SUBMISSIONS];
    if n == 0 || frames <= 0.0 {
        return;
    }
    let per = |v: u64| v as f64 / n as f64;
    let frame = |v: u64| v as f64 / frames;
    tracing::info!(
        "submission work per submission ({:.1} a frame): executes graphics {:.2} compute {:.2} copy {:.2} (lists {:.1}/{:.1}/{:.1}), \
         signals {:.2}, waits {:.2}, lists sent ahead {:.2}; copies {:.1} in {:.2} runs, {:.1} KB; per frame: freed-slot \
         entries visited {:.0} stamped {:.0} pushed {:.0}, lingering slots visited {:.1} let go {:.1}, waiting objects \
         visited {:.0} dropped {:.0} buckets retired {:.1}, mip batches in a list of their own {:.2} in the sends ahead {:.2}, fed heap scatter per submission: \
         sends {:.2} runs {:.1} {:.1} KB dispatches {:.2} fallbacks {:.2}; \
         held at a present and forced per frame: waits {:.2} passed unmet (expected 0), submissions {:.2}; \
         (LARP_SUBMIT_SLOTFREE_CURSOR {}, LARP_SUBMIT_LINGER_ORDERED {}, LARP_SUBMIT_MIPS_AHEAD {}, LARP_SUBMIT_BURY_INPLACE {}, \
         LARP_FEED_SCATTER {})",
        frame(n),
        per(c[EXEC]),
        per(c[EXEC + 1]),
        per(c[EXEC + 2]),
        per(c[LISTS]),
        per(c[LISTS + 1]),
        per(c[LISTS + 2]),
        per(c[SIGNALS]),
        per(c[WAITS]),
        per(c[AHEAD_LISTS]),
        per(c[COPY_CALLS]),
        per(c[COPY_RUNS]),
        per(c[COPY_BYTES]) / 1e3,
        frame(c[SLOTS_VISITED]),
        frame(c[SLOTS_STAMPED]),
        frame(c[SLOTS_PUSHED]),
        frame(c[LINGER_VISITED]),
        frame(c[LINGER_OVER]),
        frame(c[BURY_VISITED]),
        frame(c[BURY_DONE]),
        frame(c[BURY_BUCKETS]),
        frame(c[MIPS_OWN]),
        frame(c[MIPS_AHEAD]),
        per(c[SCATTER_SENDS]),
        per(c[SCATTER_RUNS]),
        per(c[SCATTER_BYTES]) / 1e3,
        per(c[SCATTER_DISPATCHES]),
        per(c[SCATTER_FALLBACKS]),
        frame(c[FORCED_WAITS]),
        frame(c[FORCED_RUNS]),
        u8::from(slotfree_cursor()),
        u8::from(linger_ordered()),
        u8::from(mips_ahead()),
        u8::from(bury_inplace()),
        u8::from(crate::feedscatter::on()),
    );
}

fn switch(cell: &'static OnceLock<bool>, name: &'static str, what: &'static str) -> bool {
    *cell.get_or_init(|| {
        let on = crate::perf_flags::speed_on(name);
        if on {
            tracing::info!("submissions: {what} ({name})");
        }
        on
    })
}

/// `LARP_SUBMIT_SLOTFREE_CURSOR`, on unless `0`: the freed view slots' queue keeps the
/// count of its stamped entries, a prefix, and each pass stamps on from
/// there instead of walking them again (`crate::slotfree::send`).
pub(crate) fn slotfree_cursor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(&ON, "LARP_SUBMIT_SLOTFREE_CURSOR", "freed view slots stamped on from the last stamped one")
}

/// `LARP_SUBMIT_LINGER_ORDERED`, on unless `0`: the lingering slots stay in the order
/// they began, and a submission looks only at those whose time is over
/// (`crate::texevents::lingered`).
pub(crate) fn linger_ordered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(&ON, "LARP_SUBMIT_LINGER_ORDERED", "lingering slots looked at only once their time is over")
}

/// `LARP_SUBMIT_MIPS_AHEAD`, on unless `0`: the mip handles' copies go into the list of
/// the sends ahead of the submission (`Host::ahead_list`), not a list and an
/// `ExecuteCommandLists` call of their own.
pub(crate) fn mips_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(&ON, "LARP_SUBMIT_MIPS_AHEAD", "the mip handles' copies go with the other sends ahead of a submission")
}

/// `LARP_SUBMIT_BURY_INPLACE`, on unless `0`: the objects waiting for submissions are
/// kept in one bucket per submission, and what waited for submissions that
/// have finished is taken as whole buckets from the front, the rest never
/// looked at (`crate::host`'s `bury`), instead of both waiting lists walked
/// and made anew.
pub(crate) fn bury_inplace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(&ON, "LARP_SUBMIT_BURY_INPLACE", "waiting objects kept by submission, finished submissions' taken whole")
}
