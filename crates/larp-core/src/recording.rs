//! The thread budget a PC gets where nothing names a number: one rule, for
//! the layer that sets the counts and for the launcher that shows them.
//!
//! The counts are chosen together, by the PC's logical processors, because
//! they compete for the same cores: the title's recording threads, its async
//! compute (which runs only with the title's own five recording threads), the
//! layer's thin-recording pool, its pipeline background workers and its
//! DirectStorage workers, and whether the audio threads are raised with the
//! frame's. Chosen one at a time they oversubscribed a 4-core/8-thread PC:
//! eight recording threads (async compute off) beside eight task workers,
//! four storage workers and a priority policy with room to raise nobody,
//! and the audio decoder starved. On such a PC the budget is the title's own
//! five recording threads with async compute on, no thin pool, one pipeline
//! background worker, and the audio threads raised with the frame's
//! (`larp_gpu::threadpol`'s `small` policy). Every count keeps its own
//! environment override; this is only what nothing asked for comes to, and
//! above twelve processors it is what it was before the table.

/// What a PC of some logical processors gets where nothing names a number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ThreadBudget {
    /// The title's recording threads.
    pub recorders: usize,
    /// The title's async compute on by itself. Only with five recording
    /// threads, and only on a small PC: with more processors the recording
    /// threads are worth more than the overlap.
    pub async_compute: bool,
    /// The layer's thin-recording pool threads; 0: thin recording is off by
    /// itself (it needs processors the title's threads leave free).
    pub thin_workers: usize,
    /// Thin recording shared with the title's threads (a short list, or one
    /// closed while the pool is busy, recorded where it closed) and a pool
    /// thread another sleeps on raised: where the pool is a few threads.
    pub thin_share: bool,
    /// Pipeline workers that make the rest in the background after a drawn
    /// hold, beside the ones that make what the title waits for.
    pub pipeline_background: usize,
    /// DirectStorage workers, and whether they run below normal priority.
    pub dstorage_workers: usize,
    pub dstorage_below_normal: bool,
    /// The audio threads (the title's mixer, the XMA decoder) raised with
    /// the frame's threads by itself, so they are not what a small PC's
    /// frame threads starve.
    pub audio_up: bool,
}

/// A PC of eight or fewer logical processors: the budget above is the small
/// one, and the frame-thread policy that goes with it is `small`
/// (frame up, background down, audio up).
pub fn small_cpu(logical: usize) -> bool {
    logical <= 8
}

/// The budget of a PC of `logical` processors.
pub fn thread_budget(logical: usize) -> ThreadBudget {
    let logical = logical.max(1);
    ThreadBudget {
        recorders: match logical {
            // The title's own five, so async compute can run: a sixth
            // recording thread on four cores splits the same work over
            // colder threads and turns the overlap off.
            ..=8 => 5,
            9..=12 => 6,
            _ => 8,
        },
        async_compute: small_cpu(logical),
        thin_workers: if logical < 16 {
            0
        } else {
            ((logical - 8) / 2).clamp(1, 8)
        },
        thin_share: (16..24).contains(&logical),
        pipeline_background: if small_cpu(logical) { 1 } else { 2 },
        // Four storage workers served the same bytes as eight on an
        // 8-thread PC, in half the workers' time and with fewer slow
        // frames; on more than twelve, twelve below normal leave
        // processors to the frame's threads in a burst of reads.
        dstorage_workers: if logical <= 12 { logical.min(4) } else { 12 },
        dstorage_below_normal: logical > 12,
        audio_up: small_cpu(logical),
    }
}

/// The recording threads a PC of `logical` processors gets by itself
/// ([`thread_budget`]).
pub fn auto_threads(logical: usize) -> usize {
    thread_budget( logical).recorders
}

#[cfg(test)]
mod tests {
    use super::*;
#[test]
fn five_recorders_and_async_compute_on_a_small_pc() {
        // 4 cores / 8 threads (and fewer): never the eight recording
        // threads with async compute off that oversubscribed it.
        for logical in [1, 4, 8] {
            let budget = thread_budget(logical);
            assert_eq!(budget.recorders, 5, "{logical}");
            assert!(budget.async_compute, "{logical}");
            assert_eq!(budget.thin_workers, 0, "{logical}");
            assert_eq!(budget.pipeline_background, 1, "{logical}");
            assert!(budget.audio_up, "{logical}");
            assert!(small_cpu(logical), "{logical}");
}
        assert_eq!(thread_budget(8).dstorage_workers, 4);
        assert!(!thread_budget(8).dstorage_below_normal);
    }

    #[test]
    fn the_counts_above_a_small_pc_are_as_they_were() {
    assert_eq!([9, 12, 13, 16, 32].map(auto_threads), [6, 6, 8, 8, 8]);
        for logical in [9, 12, 16, 32] {
            let budget = thread_budget(logical);
            assert!(!budget.async_compute, "{logical}");
            assert!(!budget.audio_up, "{logical}");
            assert_eq!(budget.pipeline_background, 2, "{logical}");
}
        // Thin recording from 16 processors, half of those past eight,
        // shared while the pool is a few threads.
        assert_eq!(
            [12, 15, 16, 20, 24, 32].map(|n| thread_budget(n).thin_workers),
            [0, 0, 4, 6, 8, 8]
        );
        assert_eq!(
            [16, 20, 23, 24].map(|n| thread_budget(n).thin_share),
            [true, true, true, false]
        );
        assert_eq!(thread_budget(12).dstorage_workers, 4);
        assert_eq!(
            (
                thread_budget(16).dstorage_workers,
                thread_budget(16).dstorage_below_normal
            ),
            (12, true)
        );
    }
}
