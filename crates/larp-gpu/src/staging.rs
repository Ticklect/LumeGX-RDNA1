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
//! freed last; with the card past its target for a while
//! ([`PressureLatch`]), after [`IDLE_PRESSED`] frames, and with Windows'
//! commit left low (`crate::commitmem`) that one too: making one again in the
//! next burst costs more than keeping it. At most [`TRIM_MOST`] go at once.
//! Only such arenas: what a submission still reads, what waits and the
//! arena cut from now are never among them, and a cut that
//! then lacks an arena has one made, as the first cut has.
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them. (The buffer objects'
//! closes read theirs with the lock let go, and keep that order for each
//! object themselves: `crate::shadow`'s `close_upload`.)

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// The frames a free arena is kept with no cut from it ([`Staging::trim`]).
const IDLE_FRAMES: u64 = 600;
/// The same with the card past its target.
const IDLE_PRESSED: u64 = 8;
/// Arenas one trim lets go at most, oldest first: those a burst left go over
/// some submissions.
const TRIM_MOST: usize = 2;
/// Frames the card is past its target before that counts, and frames it is
/// not before it counts no more: at a target it hovers about, arenas went in
/// one burst and were made again in the next.
const PRESSURE_SUSTAIN_FRAMES: u64 = 30;
const PRESSURE_CLEAR_FRAMES: u64 = 120;

/// Whether the card counts as past its target, by frame.
#[derive(Clone, Copy, Default)]
struct PressureLatch {
    pressed: bool,
    /// The frame the card's own state first differed from `pressed`.
    since: Option<u64>,
    /// The last frame it was asked in.
    last: u64,
}

impl PressureLatch {
    const fn new() -> PressureLatch {
        PressureLatch { pressed: false, since: None, last: 0 }
    }

    fn update(&mut self, signal: bool, now: u64) -> bool {
        // (Not asked for that long, what it said says nothing of now.)
        if now.saturating_sub(self.last) > PRESSURE_CLEAR_FRAMES {
            (self.pressed, self.since) = (signal, None);
        }
        self.last = self.last.max(now);
        if signal == self.pressed {
            self.since = None;
            return self.pressed;
        }
        let since = *self.since.get_or_insert(now);
        let held = if signal { PRESSURE_SUSTAIN_FRAMES } else { PRESSURE_CLEAR_FRAMES };
        if now.saturating_sub(since) >= held {
            (self.pressed, self.since) = (signal, None);
        }
        self.pressed
    }
}

/// Whether upload memory goes early ([`IDLE_PRESSED`]), and how many free
/// buffers stay all the same.
fn pressed() -> (bool, usize) {
    static LATCH: std::sync::Mutex<PressureLatch> = std::sync::Mutex::new(PressureLatch::new());
    if crate::commitmem::tight() {
        return (true, 0);
    }
    let past = crate::cardmem::room().1 == Some(0);
    let past = LATCH.lock().unwrap_or_else(|e| e.into_inner()).update(past, crate::frame::current());
    (past, 1)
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
    /// submission finished, `now` the frame, and `pressed` and `keep` as
    /// [`pressed`] gives them: their buffers, for the caller to hand to
    /// [`let_go`] with its lock let go. Called where the user's submission
    /// takes its pieces, after [`Staging::taken`].
    fn trim(&mut self, finished: u64, now: u64, (pressed, keep): (bool, usize)) -> Vec<ID3D12Resource> {
        let current = self.current;
        let mut any = false;
        for (i, a) in self.arenas.iter_mut().enumerate() {
            let free = a.buffer.is_some() && Some(i) != current && a.waiting == 0 && a.sent_in <= finished;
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
    /// finished, the frame, and the card's room at the last look (read with
    /// no lock, `crate::cardmem::room`).
    pub(crate) fn trim_now(&mut self) -> Vec<ID3D12Resource> {
        if self.arenas.len() < 2 {
            return Vec::new();
        }
        self.trim(crate::host::finished(), crate::frame::current(), pressed())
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
    use super::{PRESSURE_CLEAR_FRAMES, PRESSURE_SUSTAIN_FRAMES, PressureLatch, TRIM_MOST, idle_arenas};

    #[test]
    fn a_card_that_hovers_about_its_target_changes_nothing() {
        let mut latch = PressureLatch::default();
        latch.update(false, 1_000);
        for frame in (1_000..5_000).step_by(5) {
            assert!(!latch.update(frame % 10 == 0, frame));
        }
        assert!(!latch.update(true, 5_000));
        assert!(latch.update(true, 5_000 + PRESSURE_SUSTAIN_FRAMES));
        for frame in (5_040..8_995).step_by(5) {
            assert!(latch.update(frame % 10 == 0, frame));
        }
        assert!(latch.update(false, 9_000));
        assert!(latch.update(false, 9_000 + PRESSURE_CLEAR_FRAMES - 1));
        assert!(!latch.update(false, 9_000 + PRESSURE_CLEAR_FRAMES));
        // Not asked for long: as the card is now.
        assert!(latch.update(true, 20_000));
    }

    #[test]
    fn arenas_of_one_burst_go_over_some_trims_oldest_first() {
        for (keep, all) in [(1, vec![0, 1, 2, 3, 4, 5]), (0, vec![0, 1, 2, 3, 4, 5, 6])] {
            let mut since: Vec<Option<u64>> = (0..7).map(|i| Some(i * 10)).collect();
            let mut gone = Vec::new();
            loop {
                let now: Vec<usize> = idle_arenas(&since, 100_000, 8, keep).into_iter().take(TRIM_MOST).collect();
                if now.is_empty() {
                    break;
                }
                for i in now {
                    since[i] = None;
                    gone.push(i);
                }
            }
            assert_eq!(gone, all);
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
/// [`IDLE_FRAMES`] frames (with the card past its target, at once, but for
/// the last) is let go, and no more than [`BIG_KEPT`] bytes are kept.
mod big {
    use super::{IDLE_FRAMES, Made, pressed};
    use std::sync::Mutex;
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

    /// Bytes kept at most.
    pub(super) const BIG_KEPT: u64 = 256 << 20;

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
    /// bytes: free, at least `len` and at most twice it, the smallest such.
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
        let (pressed, keep) = pressed();
        let mut gone = Vec::new();
        {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            let free: Vec<(u64, bool)> =
                kept.iter().map(|b| (b.len, crate::host::references(&b.buffer) == 1)).collect();
            if let Some(i) = pick(&free, len) {
                let b = &mut kept[i];
                b.used = now;
                return Some(Made { buffer: b.buffer.clone(), data: b.data, own: true, len: b.len });
            }
            // The free ones idle long enough go (dropped below, unlocked);
            // from the back, so that `free` still names the places before.
            // Under pressure from the card alone one stays: uploads of two
            // sizes in turn made a buffer each time.
            let mut stay = if pressed { keep } else { 0 };
            for i in (0..kept.len()).rev() {
                if free[i].1 && goes(kept[i].used, now, pressed) {
                    if stay > 0 {
                        stay -= 1;
                        continue;
                    }
                    gone.push(kept.swap_remove(i).buffer);
                }
            }
        }
        drop(gone);
        let bytes = len.next_power_of_two();
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
        crate::host::name(&buffer, || "upload memory kept for large uploads".into());
        made_note(false, bytes);
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let total: u64 = kept.iter().map(|b| b.len).sum();
        if total + bytes <= BIG_KEPT {
            kept.push(Big { buffer: buffer.clone(), data, len: bytes, used: now });
        }
        Some(Made { buffer, data, own: true, len: bytes })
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
        // Too small, or more than twice the upload: no.
        assert_eq!(pick(&[(16 * mb, true)], 5 * mb), None);
        assert_eq!(pick(&[(4 * mb, true), (32 * mb, true)], 5 * mb), None);
        // The smallest that fits.
        assert_eq!(pick(&[(16 * mb, true)], 8 * mb), Some(0));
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
