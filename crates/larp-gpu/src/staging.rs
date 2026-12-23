//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare.
//!
//! A burst (a load) makes arenas the frames after it never cut from again.
//! An arena that nothing waits in, whose submissions have finished and that
//! was not cut from for [`IDLE_FRAMES`] frames is let go ([`Staging::trim`],
//! asked by the user where a submission takes its pieces), but for the one
//! freed last; with the card past its target, after [`IDLE_PRESSED`] frames
//! (that one still stays warm: upload memory is system memory, and
//! re-making an arena inside the next burst costs more than holding one);
//! with Windows' commit left low (`crate::commitmem`), that one too.
//! Card pressure is latched with hysteresis ([`PressureLatch`]): a moment
//! at the target does not release the pool, and pressure ending does not
//! instantly make it precious again, so a reading hovering at the target
//! cannot free arenas one burst and re-make them the next. A trim lets go
//! of at most [`TRIM_MOST`] arenas, oldest first, so an age-synchronised
//! cohort spreads over trims instead of landing in one submission.
//! Only such arenas: what a submission still reads, what waits and the
//! arena cut from now are never among them, and a cut that
//! then lacks an arena has one made, as the first cut has.
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// The frames a free arena is kept with no cut from it ([`Staging::trim`]).
const IDLE_FRAMES: u64 = 600;
/// The same with the card past its target.
const IDLE_PRESSED: u64 = 8;
/// Arenas one trim lets go at most (32 MiB of upload memory): a cohort
/// that went idle together spreads over successive trims, oldest first,
/// and each trim still makes progress, so all of it goes eventually.
const TRIM_MOST: usize = 2;
/// Frames the card must stay past its target before arenas are treated
/// as pressed, and frames it must stay clear before they stop being:
/// the hysteresis band around a target reading that hovers.
const PRESSURE_SUSTAIN_FRAMES: u64 = 30;
const PRESSURE_CLEAR_FRAMES: u64 = 120;

/// Card pressure with hysteresis, by frame: `pressed` follows the raw
/// signal only once it has held the other way for
/// [`PRESSURE_SUSTAIN_FRAMES`] (entering) or [`PRESSURE_CLEAR_FRAMES`]
/// (leaving); a signal that flips back sooner resets the wait, so
/// hovering at the target never flaps the pool between releasing and
/// keeping. Commit pressure (`crate::commitmem`) already has its own
/// hysteresis and is not latched again here.
#[derive(Clone, Copy, Default)]
struct PressureLatch {
    pressed: bool,
    /// The frame the signal first disagreed with `pressed`, if it does.
    since: Option<u64>,
    /// The last frame the latch was sampled at (never goes back).
    last: Option<u64>,
}

impl PressureLatch {
    fn update(&mut self, signal: bool, now: u64) -> bool {
        // A sampling gap longer than the clear window (a menu/idle
        // stretch with no trim or large upload to sample on) re-seeds
        // the latch from the current signal: the pre-gap state says
        // nothing about now, and holding it would release arenas
        // mid-burst or miss sustained pressure for a whole hold time.
        if self.last.is_some_and(|last| now < last) {
            return self.pressed;
        }
        if let Some(last) = self.last
            && now > last
            && now - last > PRESSURE_CLEAR_FRAMES
        {
            self.pressed = signal;
            self.since = None;
        }
        if self.last.is_none_or(|last| now > last) {
            self.last = Some(now);
        }
        if signal == self.pressed {
            self.since = None;
            return self.pressed;
        }
        let since = *self.since.get_or_insert(now);
        let held = if signal {
            PRESSURE_SUSTAIN_FRAMES
        } else {
            PRESSURE_CLEAR_FRAMES
        };
        if now.saturating_sub(since) >= held {
            self.pressed = signal;
            self.since = None;
        }
        self.pressed
    }
}

/// Whether upload pools are pressed now: Windows' commit left low (at
/// once; already hysteresis-latched there), or the card past its target
/// sustained through [`PressureLatch`]. One latch for every user, since
/// the pressure is the card's, not a pool's.
fn pressed_now(commit_tight: bool) -> bool {
    static LATCH: std::sync::Mutex<PressureLatch> = std::sync::Mutex::new(PressureLatch {
        pressed: false,
        since: None,
        last: None,
    });
    let card = crate::cardmem::room().1 == Some(0);
    let latched = LATCH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update(card, crate::frame::current());
    latched || commit_tight
}

/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena {
    /// None: let go ([`Staging::trim`]); its place is the next arena's (a
    /// piece names its arena by its place).
    buffer: Option<ID3D12Resource>,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    /// The frame a trim first found it free, since it was last cut from.
    free_since: Option<u64>,
}

/// Of arenas free since the frames `free_since` (None: in use, or gone),
/// those let go at frame `now`: free for `idle` frames or more, but for
/// the `keep` freed last of all the free ones.
fn idle_arenas(free_since: &[Option<u64>], now: u64, idle: u64, keep: usize) -> Vec<usize> {
    let mut free: Vec<(u64, usize)> = free_since.iter().enumerate().filter_map(|(i, s)| s.map(|s| (s, i))).collect();
    if free.len() <= keep {
        return Vec::new();
    }
    // The longest free first; the last `keep` stay.
    free.sort_unstable();
    free.truncate(free.len() - keep);
    free.into_iter().filter(|&(since, _)| now.saturating_sub(since) >= idle).map(|(_, i)| i).collect()
}

/// A user's arenas.
pub(crate) struct Staging {
    arenas: Vec<Arena>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging { arenas: Vec::new(), current: None, name, made }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if self.current.is_none_or(|i| self.arenas[i].used + piece > ARENA) {
            let finished = crate::host::finished();
            let current = self.current;
            let free = self
                .arenas
                .iter()
                .enumerate()
                .position(|(i, a)| a.buffer.is_some() && Some(i) != current && a.waiting == 0 && a.sent_in <= finished);
            let Some(i) = free else {
                return Err(want(false));
            };
            (self.arenas[i].used, self.arenas[i].free_since) = (0, None);
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Arena { buffer: Some(made.buffer), data: made.data, used: 0, waiting: 0, sent_in: 0, free_since: None };
        // (In the place of one let go, if there is one.)
        let at = match self.arenas.iter().position(|a| a.buffer.is_none()) {
            Some(at) => {
                self.arenas[at] = arena;
                at
            }
            None => {
                self.arenas.push(arena);
                self.arenas.len() - 1
            }
        };
        let piece = len.max(1).next_multiple_of(16);
        if self.current.is_none_or(|i| self.arenas[i].used + piece > ARENA) {
            self.current = Some(at);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = &mut self.arenas[i];
        let at = a.used;
        a.used += piece;
        a.waiting += 1;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        let buffer = a.buffer.clone().expect("the current arena is not let go");
        Piece { buffer, offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        if let Some(i) = arena {
            let a = &mut self.arenas[i];
            a.waiting = a.waiting.saturating_sub(1);
            a.sent_in = a.sent_in.max(number);
        }
    }

    /// The arenas let go now (module comment), `finished` being the last
    /// submission finished, `now` the frame, `pressed` whether the pools
    /// are pressed ([`pressed_now`]) and `keep` how many of the free
    /// arenas stay warm regardless (none only under commit pressure):
    /// their buffers, at most [`TRIM_MOST`], oldest first, for the
    /// caller to hand to [`let_go`] with its lock let go. Called where
    /// the user's submission takes its pieces, after [`Staging::taken`].
    pub(crate) fn trim(
        &mut self,
        finished: u64,
        now: u64,
        pressed: bool,
        keep: usize,
    ) -> Vec<ID3D12Resource> {
        let current = self.current;
        let mut any = false;
        for (i, a) in self.arenas.iter_mut().enumerate() {
            let free =
                a.buffer.is_some() && Some(i) != current && a.waiting == 0 && a.sent_in <= finished;
            a.free_since = match free {
                true => Some(a.free_since.unwrap_or(now)),
                false => None,
            };
            any |= free;
        }
        if !any {
            return Vec::new();
        }
        let since: Vec<Option<u64>> = self.arenas.iter().map(|a| a.free_since).collect();
        let idle = if pressed { IDLE_PRESSED } else { IDLE_FRAMES };
        idle_arenas(&since, now, idle, keep)
            .into_iter()
            .take(TRIM_MOST)
            .filter_map(|i| {
                let a = &mut self.arenas[i];
                (a.data, a.used, a.free_since) = (std::ptr::null_mut(), 0, None);
                a.buffer.take()
            })
            .collect()
    }

    /// [`Staging::trim`] by the host's own counts: the last submission
    /// finished, the frame, and the card-pressure stage (read with no
    /// lock, `crate::cardmem::stage`: sustained over target, with grace,
    /// where the room alone flapped at the target).
    pub(crate) fn trim_now(&mut self) -> Vec<ID3D12Resource> {
        if self.arenas.len() < 2 {
            return Vec::new();
        }
        // One commit read, one decision: `keep` and `pressed` must not
        // be taken from two different readings of the same signal. The
        // card-pressure stage (pr4) presses too, beside the latch.
        let commit_tight = crate::commitmem::tight();
        let keep = if commit_tight { 0 } else { 1 };
        let pressed = pressed_now(commit_tight)
            || crate::cardmem::stage() >= crate::cardmem::Stage::HeldFree;
        self.trim(crate::host::finished(), crate::frame::current(), pressed, keep)
    }
}

/// Arenas a [`Staging::trim`] let go, released once the submissions running
/// now have finished. Called with the user's lock let go.
pub(crate) fn let_go(arenas: Vec<ID3D12Resource>) {
    if arenas.is_empty() {
        return;
    }
    tracing::debug!(arenas = arenas.len(), "upload memory: idle arenas of {} MB let go", ARENA >> 20);
    for arena in arenas {
        crate::host::retire_release(ARENA as usize, arena);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PRESSURE_CLEAR_FRAMES, PRESSURE_SUSTAIN_FRAMES, PressureLatch, TRIM_MOST, idle_arenas,
    };

    #[test]
    fn card_pressure_must_be_sustained_to_press_and_clear_to_release() {
        let mut latch = PressureLatch::default();
        // A moment past the target does not press the pool.
        assert!(!latch.update(true, 100));
        assert!(!latch.update(true, 100 + PRESSURE_SUSTAIN_FRAMES - 1));
        assert!(latch.update(true, 100 + PRESSURE_SUSTAIN_FRAMES));
        // A moment clear does not un-press it either.
        let clear_at = 200 + PRESSURE_SUSTAIN_FRAMES;
        assert!(latch.update(false, clear_at));
        assert!(latch.update(false, clear_at + PRESSURE_CLEAR_FRAMES - 1));
        assert!(!latch.update(false, clear_at + PRESSURE_CLEAR_FRAMES));
    }

    #[test]
    fn a_hovering_target_reading_never_flaps_the_pool() {
        let mut latch = PressureLatch::default();
        // Alternating every few frames for far longer than either hold:
        // each flip back resets the wait, so it never presses.
        for frame in (0..10_000).step_by(5) {
            assert!(!latch.update(frame % 10 == 0, frame));
        }
        // Once pressed, the same hovering never clears it.
        assert!(!latch.update(true, 10_000));
        assert!(latch.update(true, 10_000 + PRESSURE_SUSTAIN_FRAMES));
        for frame in (10_040..20_000).step_by(5) {
            assert!(latch.update(frame % 10 == 0, frame));
        }
    }

    #[test]
    fn an_arena_in_use_or_gone_is_never_let_go() {
        assert!(idle_arenas(&[None, None, None], 10_000, 0, 0).is_empty());
        assert!(idle_arenas(&[], 10_000, 0, 0).is_empty());
        // The free one among them goes alone.
        assert_eq!(idle_arenas(&[None, Some(5), None], 10_000, 600, 0), vec![1]);
    }

    #[test]
    fn free_arenas_go_after_their_idle_frames_but_for_the_last_freed() {
        let since = [Some(100), None, Some(400), Some(250)];
        // Not idle long enough yet: none.
        assert!(idle_arenas(&since, 699, 600, 1).is_empty());
        // The longest free first; the one freed last (400) stays whatever its age.
        assert_eq!(idle_arenas(&since, 700, 600, 1), vec![0]);
        assert_eq!(idle_arenas(&since, 850, 600, 1), vec![0, 3]);
        assert_eq!(idle_arenas(&since, 100_000, 600, 1), vec![0, 3]);
        // One free arena alone stays.
        assert!(idle_arenas(&[Some(0), None], 100_000, 600, 1).is_empty());
    }

    #[test]
    fn with_the_card_past_its_target_every_idle_one_goes() {
        let since = [Some(100), None, Some(400), Some(250)];
        assert_eq!(idle_arenas(&since, 408, 8, 0), vec![0, 3, 2]);
        assert_eq!(idle_arenas(&since, 407, 8, 0), vec![0, 3]);
        // A frame count that went back lets nothing go early.
        assert!(idle_arenas(&since, 50, 8, 0).is_empty());
    }
    #[test]
    fn latch_partial_progress_resets_when_the_signal_flips_back() {
        let mut latch = PressureLatch::default();
        // 29 of 30 sustained frames, one clear frame: the wait restarts.
        assert!(!latch.update(true, 0));
        assert!(!latch.update(true, PRESSURE_SUSTAIN_FRAMES - 1));
        assert!(!latch.update(false, PRESSURE_SUSTAIN_FRAMES));
        assert!(!latch.update(true, PRESSURE_SUSTAIN_FRAMES + 1));
        assert!(!latch.update(
            true,
            PRESSURE_SUSTAIN_FRAMES + 1 + PRESSURE_SUSTAIN_FRAMES - 1
        ));
        assert!(latch.update(true, PRESSURE_SUSTAIN_FRAMES + 1 + PRESSURE_SUSTAIN_FRAMES));
        // Same on the way out: 119 clear, one pressed, full 120 again.
        // (Within the clear window of the last sample: a longer gap
        // re-seeds the latch instead, tested separately.)
        let t = 100;
        assert!(latch.update(false, t));
        assert!(latch.update(false, t + PRESSURE_CLEAR_FRAMES - 1));
        assert!(latch.update(true, t + PRESSURE_CLEAR_FRAMES));
        assert!(latch.update(false, t + PRESSURE_CLEAR_FRAMES + 1));
        assert!(latch.update(
            false,
            t + PRESSURE_CLEAR_FRAMES + 1 + PRESSURE_CLEAR_FRAMES - 1
        ));
        assert!(!latch.update(false, t + PRESSURE_CLEAR_FRAMES + 1 + PRESSURE_CLEAR_FRAMES));
    }

    #[test]
    fn latch_sparse_updates_and_a_backwards_frame() {
        // No update for a long stretch: the next disagreeing update flips.
        let mut latch = PressureLatch::default();
        assert!(!latch.update(true, 10));
        assert!(latch.update(true, 10_000));
        // A frame count that went back never flips early (saturating_sub);
        // the original `since` is kept, so it flips on schedule after.
        let mut latch = PressureLatch::default();
        assert!(!latch.update(true, 1_000));
        assert!(!latch.update(true, 500));
        assert!(!latch.update(true, 1_000 + PRESSURE_SUSTAIN_FRAMES - 1));
        assert!(latch.update(true, 1_000 + PRESSURE_SUSTAIN_FRAMES));
    }

    #[test]
    fn trim_cap_spreads_a_cohort_oldest_first_and_eventually_empties() {
        // Models trim()'s `.take(TRIM_MOST)` over idle_arenas(keep=1):
        // at most 2 per trim, oldest first, one warm arena survives.
        let mut since: Vec<Option<u64>> = (0..7).map(|i| Some(i * 10)).collect();
        let mut gone = Vec::new();
        loop {
            let batch: Vec<usize> = idle_arenas(&since, 100_000, 8, 1)
                .into_iter()
                .take(TRIM_MOST)
                .collect();
            if batch.is_empty() {
                break;
            }
            assert!(batch.len() <= TRIM_MOST);
            for i in batch {
                since[i] = None;
                gone.push(i);
            }
        }
        assert_eq!(
            gone,
            [0, 1, 2, 3, 4, 5],
            "oldest first; arena 6 (freed last) stays warm"
        );
        // keep=0 (commit pressure): everything goes, still 2 at a time.
        let mut since: Vec<Option<u64>> = (0..5).map(|i| Some(i * 10)).collect();
        let mut gone = Vec::new();
        loop {
            let batch: Vec<usize> = idle_arenas(&since, 100_000, 8, 0)
                .into_iter()
                .take(TRIM_MOST)
                .collect();
            if batch.is_empty() {
                break;
            }
            for i in batch {
                since[i] = None;
                gone.push(i);
            }
        }
        assert_eq!(gone, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn idle_arenas_ties_and_keep_beyond_free() {
        // Equal free_since: lower index first (sort on (since, index)).
        assert_eq!(
            idle_arenas(&[Some(5), Some(5), Some(5)], 1_000, 8, 0),
            vec![0, 1, 2]
        );
        assert_eq!(
            idle_arenas(&[Some(5), Some(5), Some(5)], 1_000, 8, 1),
            vec![0, 1]
        );
        // keep >= free count: nothing goes, however old.
        assert!(idle_arenas(&[Some(0), Some(0)], 1_000_000, 0, 2).is_empty());
        assert!(idle_arenas(&[Some(0)], 1_000_000, 0, 5).is_empty());
    }

    #[test]
    fn a_sampling_gap_reseeds_the_latch() {
        // Pressed, then nobody samples for longer than the clear
        // window (menu/idle): the first sample after the gap follows
        // the current signal at once, not 120 frames later.
        let mut latch = PressureLatch::default();
        assert!(!latch.update(true, 0));
        assert!(latch.update(true, PRESSURE_SUSTAIN_FRAMES));
        let after_gap = PRESSURE_SUSTAIN_FRAMES + PRESSURE_CLEAR_FRAMES + 1;
        assert!(!latch.update(false, after_gap), "gap re-seeds to clear");
        // And the other way: clear before the gap, pressed after it.
        assert!(latch.update(true, after_gap + PRESSURE_CLEAR_FRAMES + 1));
        // A gap of exactly the clear window is not a re-seed: the
        // normal hold still applies.
        let mut latch = PressureLatch::default();
        assert!(!latch.update(true, 0));
        assert!(latch.update(true, PRESSURE_SUSTAIN_FRAMES));
        assert!(latch.update(false, PRESSURE_SUSTAIN_FRAMES + PRESSURE_CLEAR_FRAMES));
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        if self.own && big_ring_on() {
            return big::made(self.len, self.made);
        }
        let host = host()?;
        let bytes = if self.own { self.len } else { ARENA };
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, own: self.own, len: bytes })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

/// `LARP_FEED_BIG_RING`, on unless `0`: uploads over [`ARENA_PIECE_MOST`] take an upload
/// buffer from a kept set ([`big`]) once nothing else holds it, instead of
/// a buffer made for each upload and let go after one submission.
fn big_ring_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::speed_on("LARP_FEED_BIG_RING");
        if on {
            tracing::info!("upload memory: uploads over {} MB reuse kept buffers (LARP_FEED_BIG_RING=1)", ARENA_PIECE_MOST >> 20);
        }
        on
    })
}

/// The kept upload buffers for uploads over [`ARENA_PIECE_MOST`]. Each is
/// held here by one reference; the piece cut from it is a clone, which its
/// user retires once its copy is on a queue (`crate::host::retire`), and
/// which the retirement drops once the submissions running then have
/// finished. So a buffer whose only reference is this set's is read by no
/// list that may still run, and is cut from again. Sizes are powers of two;
/// one is used for an upload of at least half its size. One free for
/// [`IDLE_FRAMES`] frames (with the card past its target, at once) is let
/// go, and no more than [`BIG_KEPT`] bytes are kept.
mod big {
    use super::{IDLE_FRAMES, Made, pressed_now};
    use std::sync::Mutex;
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

    /// Bytes kept at most on a large card; scaled by the card budget
    /// ([`big_kept_cap`], G3-03).
    pub(super) const BIG_KEPT: u64 = 256 << 20;

    /// The kept cap for a card `budget`: a thirty-second of it, between
    /// 64 MB and [`BIG_KEPT`]. Upload memory is PC RAM, not VRAM, but
    /// on the 16 GB PCs small cards live in, commit is the same cliff.
    fn big_kept_cap(budget: Option<u64>) -> u64 {
        budget.map_or(BIG_KEPT, |b| (b / 32).clamp(64 << 20, BIG_KEPT))
    }

    /// Bytes of big buffers being made and not yet kept: concurrent
    /// uploads reserve against the cap while in flight (G3-03), where
    /// before each saw the same total and all were kept past it.
    static RESERVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct Big {
        buffer: ID3D12Resource,
        data: *mut u8,
        len: u64,
        /// The frame it was last cut from.
        used: u64,
    }
    // SAFETY: a mapped upload buffer, written only by the holder of its
    // piece; D3D12 objects are free-threaded.
    unsafe impl Send for Big {}

    static KEPT: Mutex<Vec<Big>> = Mutex::new(Vec::new());

    /// Of kept buffers (bytes, free), the one for an upload of `len`
    /// bytes: free, at least `len` and at most twice it, the smallest
    /// such (G3-03: twice the power of two above `len` accepted a
    /// buffer near four times the upload, held against the cap).
    pub(super) fn pick(kept: &[(u64, bool)], len: u64) -> Option<usize> {
        let most = len.saturating_mul(2);
        kept.iter()
            .enumerate()
            .filter(|&(_, &(n, free))| free && n >= len && n <= most)
            .min_by_key(|&(_, &(n, _))| n)
            .map(|(i, _)| i)
    }

    /// Whether a free kept buffer last cut from at frame `used` goes at frame `now`.
    pub(super) fn goes(used: u64, now: u64, pressed: bool) -> bool {
        pressed || now.saturating_sub(used) >= IDLE_FRAMES
    }

    /// Upload memory of `len` bytes at least, a buffer of its own: a kept
    /// one nothing else holds, or one made (and kept, within
    /// [`BIG_KEPT`]). `made_note` is told of a buffer made.
    pub(super) fn made(len: u64, made_note: fn(bool, u64)) -> Option<Made> {
        let host = crate::host::host()?;
        let now = crate::frame::current();
        let commit_tight = crate::commitmem::tight();
        let pressed = pressed_now(commit_tight)
            || crate::cardmem::stage() >= crate::cardmem::Stage::HeldFree;
        let mut gone: Vec<(u64, ID3D12Resource)> = Vec::new();
        {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            let free: Vec<(u64, bool)> = kept
                .iter()
                .map(|b| (b.len, crate::host::references(&b.buffer) == 1))
                .collect();
            if let Some(i) = pick(&free, len) {
                let b = &mut kept[i];
                b.used = now;
                return Some(Made {
                    buffer: b.buffer.clone(),
                    data: b.data,
                    own: true,
                    len: b.len,
                });
            }
            // The free ones idle long enough go (retired below,
            // unlocked), at most two a call so a cohort spreads over
            // the calls that follow instead of landing in one
            // allocation; from the back, so that `free` still names
            // the places before. Under card pressure alone one stays
            // warm, as with arenas: alternating large-upload sizes
            // must not recreate a buffer every call. Commit pressure
            // releases that one too. The rest stay kept (bounded by
            // `BIG_KEPT`) for the next call.
            let eligible = (0..kept.len())
                .filter(|&i| free[i].1 && goes(kept[i].used, now, pressed))
                .count();
            let keep_warm = usize::from(pressed && !commit_tight);
            for i in (0..kept.len()).rev() {
                if gone.len() >= 2 || gone.len() + keep_warm >= eligible {
                    break;
                }
                if free[i].1 && goes(kept[i].used, now, pressed) {
                    let b = kept.swap_remove(i);
                    gone.push((b.len, b.buffer));
                }
            }
        }
        // Through the reaper's budgeted queue, not an inline drop of up
        // to two huge buffers on the allocation thread: the refcount-1
        // check above already proves nothing reads them, and deferring
        // a release-only drop is later-only, never earlier.
        for (len, buffer) in gone {
            crate::host::retire_release(len as usize, buffer);
        }
        let bytes = len.next_power_of_two();
        RESERVED.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        let made = host.upload_buffer(crate::hostmem::Pool::Upload, bytes);
        let Some((buffer, data)) = made else {
            RESERVED.fetch_sub(bytes, std::sync::atomic::Ordering::Relaxed);
            return None;
        };
        crate::host::name(&buffer, || "upload memory kept for large uploads".into());
        made_note(false, bytes);
        let cap = big_kept_cap(crate::cardmem::figures().map(|f| f.budget));
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let total: u64 = kept.iter().map(|b| b.len).sum::<u64>()
            + RESERVED.load(std::sync::atomic::Ordering::Relaxed);
        // This buffer's own reservation is in `total`; it is kept only
        // if the cap holds with it, then the reservation is given back
        // (the kept set counts it from there).
        if total <= cap {
            kept.push(Big {
                buffer: buffer.clone(),
                data,
                len: bytes,
                used: now,
            });
        }
        RESERVED.fetch_sub(bytes, std::sync::atomic::Ordering::Relaxed);
        Some(Made {
            buffer,
            data,
            own: true,
            len: bytes,
        })
    }
}

#[cfg(test)]
mod big_tests {
    use super::IDLE_FRAMES;
    use super::big::{goes, pick};

    #[test]
    fn a_kept_buffer_is_cut_only_free_and_of_a_fitting_size() {
        let mb = 1u64 << 20;
        // Held by a piece still (not free): never.
        assert_eq!(pick(&[(8 * mb, false)], 5 * mb), None);
        // Too small, or more than twice the upload: no. A 16 MB buffer
        // for 5 MB (over 3x) is not taken; one is made instead.
        assert_eq!(pick(&[(4 * mb, true), (32 * mb, true)], 5 * mb), None);
        assert_eq!(pick(&[(16 * mb, true)], 5 * mb), None);
        assert_eq!(pick(&[(16 * mb, true)], 8 * mb), Some(0));
        // The smallest that fits.
        assert_eq!(pick(&[(16 * mb, true), (8 * mb, true), (8 * mb, false)], 5 * mb), Some(1));
        assert_eq!(pick(&[(8 * mb, true)], 8 * mb), Some(0));
    }

    #[test]
    fn a_free_one_goes_after_its_idle_frames_or_at_once_under_pressure() {
        assert!(!goes(100, 100 + IDLE_FRAMES - 1, false));
        assert!(goes(100, 100 + IDLE_FRAMES, false));
        assert!(goes(100, 100, true));
    }
}
