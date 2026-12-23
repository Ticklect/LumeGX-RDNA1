//! The crash reporter's re-entrancy guard, caps and minimal record.
//!
//! Field evidence (anonymised log review, 22 Dec 2026): one system logged
//! 248 first-chance access violations recursing through the handler, with a
//! stack overflow in the middle and no unhandled entry ever written — the
//! reporter died and took the original fault's evidence with it. Two
//! writers also interleaved mid-line in `crashes.log`. Overall the review
//! counted 129 fatal signatures in 119 incidents (null-write AV 23,
//! device-removed 15, OOM 14), so the reporter has to survive exactly the
//! states — corrupt heap, exhausted stack, allocation failure — that make
//! formatting, allocating and unwinding dangerous.
//!
//! This module is the platform-free half of that defence, so it can be
//! unit-tested anywhere: [`Guard`] decides, with atomics only, whether a
//! fault gets a full report, a minimal record or silence, and
//! [`minimal_record`] renders that record into a fixed stack buffer with
//! no allocation and no formatting machinery. `crash.rs` owns the Win32
//! half (TLS depth, pre-opened log file, single writes).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

/// Full first-chance reports per run. Normal sessions show 0–2; the field
/// failure showed 248. A handled first-chance fault past this cap still
/// gets its unhandled report if it later ends the process.
pub(crate) const MAX_FIRST_CHANCE_FULL: u32 = 8;
/// Full unhandled reports per run: the crash, plus one cascade after it
/// (e.g. `bad_alloc` then a Rust panic). Later ones are minimal-only, so a
/// cascade can never bury the first report.
pub(crate) const MAX_UNHANDLED_FULL: u32 = 2;
/// Minimal records written outside a full report (busy, re-entered,
/// over-cap, low-stack). Bounds log spam from a fault storm while keeping
/// the first several distinct signatures.
pub(crate) const MAX_MINIMAL: u32 = 16;
/// Stack room a full report (formatting, module lookup, unwind) needs.
/// Below this — stack overflow above all — only the minimal record runs.
pub(crate) const MIN_STACK_FOR_FULL: usize = 64 * 1024;
/// `EXCEPTION_STACK_OVERFLOW`; never full-reported on the faulting stack.
pub(crate) const STACK_OVERFLOW: i32 = 0xC000_00FD_u32 as i32;

/// Which dispatch a fault arrived through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    FirstChance,
    Unhandled,
    /// A panic of ours; `code`/`address` are unused and not rendered.
    Panic,
}

/// What a claimed fault may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Minimal record first (flushed), then the full report.
    Full,
    /// The minimal record only.
    MinimalOnly,
    /// Counted, nothing written (a repeat, or every cap spent).
    Suppress,
}

/// The first fatal fault of the run. Written once, never overwritten, so a
/// fault inside the reporter still leaves the original code/address/thread
/// for the minimal record that follows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct First {
    pub(crate) code: i32,
    pub(crate) address: usize,
    pub(crate) thread: u32,
}

/// A claimed report slot. The caller must [`Guard::end`] it; if the
/// reporter faults and never does, the slot stays claimed and every later
/// fault degrades to a minimal record instead of recursing — the safe
/// failure mode, at the price of full reports for the rest of the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Claim {
    pub(crate) decision: Decision,
    /// This fault is the run's first; its record is the preserved one.
    pub(crate) first: bool,
}

/// Atomics-only report state. The owner slot serialises full reports: one
/// thread reports, every other faulting thread gets a minimal record or
/// silence and never blocks (blocking in a vectored handler can deadlock
/// against the thread being reported on).
#[derive(Debug)]
pub(crate) struct Guard {
    owner: AtomicU32,
    first_claimed: AtomicBool,
    first_ready: AtomicBool,
    first_code: AtomicI32,
    first_address: AtomicUsize,
    first_thread: AtomicU32,
    full_first_chance: AtomicU32,
    full_unhandled: AtomicU32,
    minimal: AtomicU32,
    suppressed: AtomicU32,
    last_code: AtomicI32,
    last_address: AtomicUsize,
    last_set: AtomicBool,
}

impl Guard {
    pub(crate) const fn new() -> Self {
        Self {
            owner: AtomicU32::new(0),
            first_claimed: AtomicBool::new(false),
            first_ready: AtomicBool::new(false),
            first_code: AtomicI32::new(0),
            first_address: AtomicUsize::new(0),
            first_thread: AtomicU32::new(0),
            full_first_chance: AtomicU32::new(0),
            full_unhandled: AtomicU32::new(0),
            minimal: AtomicU32::new(0),
            suppressed: AtomicU32::new(0),
            last_code: AtomicI32::new(0),
            last_address: AtomicUsize::new(0),
            last_set: AtomicBool::new(false),
        }
    }

    /// Claims the report slot for `thread` (never 0 on Windows) and decides
    /// what this fault may write. `None` means another report is in flight
    /// (or died in flight): the caller writes a minimal record if
    /// [`Guard::claim_minimal`] allows, and never a full report.
    /// `stack_room` is the faulting stack's remaining bytes, 0 if unknown.
    pub(crate) fn try_begin(
        &self,
        thread: u32,
        kind: Kind,
        code: i32,
        address: usize,
        stack_room: usize,
    ) -> Option<Claim> {
        let thread = if thread == 0 { u32::MAX } else { thread };
        if self
            .owner
            .compare_exchange(0, thread, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        // Preserve the first fault before any allocation or formatting: if
        // the full report faults, these fields are already final.
        let first = self
            .first_claimed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if first {
            self.first_code.store(code, Ordering::Relaxed);
            self.first_address.store(address, Ordering::Relaxed);
            self.first_thread.store(thread, Ordering::Relaxed);
            self.first_ready.store(true, Ordering::Release);
        }
        let decision = if code == STACK_OVERFLOW || stack_room < MIN_STACK_FOR_FULL {
            self.minimal_or_suppress()
        } else if kind == Kind::FirstChance
            && self.last_set.load(Ordering::Relaxed)
            && self.last_code.load(Ordering::Relaxed) == code
            && self.last_address.load(Ordering::Relaxed) == address
        {
            // The same fault again (the 248-report storm was one offset):
            // already full-reported once, count the rest.
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            Decision::Suppress
        } else {
            let (count, cap) = match kind {
                Kind::FirstChance => (&self.full_first_chance, MAX_FIRST_CHANCE_FULL),
                // Panics never claim through here (the hook only borrows
                // the minimal record); counted with unhandled if one did.
                Kind::Unhandled | Kind::Panic => (&self.full_unhandled, MAX_UNHANDLED_FULL),
            };
            if count.load(Ordering::Relaxed) >= cap {
                self.minimal_or_suppress()
            } else {
                count.fetch_add(1, Ordering::Relaxed);
                if kind == Kind::FirstChance {
                    self.last_code.store(code, Ordering::Relaxed);
                    self.last_address.store(address, Ordering::Relaxed);
                    self.last_set.store(true, Ordering::Relaxed);
                }
                Decision::Full
            }
        };
        Some(Claim { decision, first })
    }

    /// Releases the report slot, but only for its owner: a secondary fault
    /// must not free the slot of the report it interrupted.
    pub(crate) fn end(&self, thread: u32) {
        let thread = if thread == 0 { u32::MAX } else { thread };
        let _ = self
            .owner
            .compare_exchange(thread, 0, Ordering::AcqRel, Ordering::Relaxed);
    }

    /// The thread currently reporting, 0 if none. A stuck non-zero owner
    /// after a handler fault is itself evidence the reporter died.
    pub(crate) fn owner(&self) -> u32 {
        self.owner.load(Ordering::Acquire)
    }

    /// The preserved first fault, once its fields are final.
    pub(crate) fn first(&self) -> Option<First> {
        if !self.first_ready.load(Ordering::Acquire) {
            return None;
        }
        Some(First {
            code: self.first_code.load(Ordering::Relaxed),
            address: self.first_address.load(Ordering::Relaxed),
            thread: self.first_thread.load(Ordering::Relaxed),
        })
    }

    /// Takes one minimal-record slot, for faults that could not claim the
    /// report slot. False once [`MAX_MINIMAL`] are spent.
    pub(crate) fn claim_minimal(&self) -> bool {
        self.minimal
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                (n < MAX_MINIMAL).then_some(n + 1)
            })
            .is_ok()
    }

    fn minimal_or_suppress(&self) -> Decision {
        if self.claim_minimal() {
            Decision::MinimalOnly
        } else {
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            Decision::Suppress
        }
    }

    /// Counts a fault turned away before it could even claim (re-entry on
    /// the reporting thread). Returns the running total.
    pub(crate) fn note_suppressed(&self) -> u32 {
        self.suppressed.fetch_add(1, Ordering::Relaxed) + 1
    }

    #[cfg(test)]
    pub(crate) fn suppressed(&self) -> u32 {
        self.suppressed.load(Ordering::Relaxed)
    }
}

/// Why a minimal record is being written; rendered as its tail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// A full report follows in the same entry stream.
    FullFollows,
    /// No full report (cap, low stack, or stack overflow).
    MinimalOnly,
    /// Another thread is reporting; this fault could not claim the slot.
    Busy,
    /// The reporter itself faulted; this is the original fault, preserved.
    HandlerFaulted,
}

impl Note {
    fn text(self) -> &'static str {
        match self {
            Note::FullFollows => "minimal record; full report follows",
            Note::MinimalOnly => "minimal record only",
            Note::Busy => "minimal record; another thread is reporting",
            Note::HandlerFaulted => "minimal record; the crash reporter itself faulted",
        }
    }
}

/// Everything a minimal record states. Plain integers copied out of the
/// exception record before anything can fault.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Minimal {
    pub(crate) kind: Kind,
    pub(crate) code: i32,
    pub(crate) address: usize,
    pub(crate) thread: u32,
    pub(crate) rip: usize,
    pub(crate) rsp: usize,
    /// Access-violation detail: (0 read / 1 write / 8 execute, target).
    pub(crate) access: Option<(usize, usize)>,
    /// The run's first fault, when it is not this one.
    pub(crate) first: Option<First>,
    pub(crate) note: Note,
}

/// A rendered minimal record in a fixed buffer: one `write` syscall, no
/// allocation, no locks, no formatting machinery to fault inside.
pub(crate) struct Record {
    buf: [u8; 384],
    len: usize,
}

impl Record {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Renders `m`. With `header`, the entry starts `unix time <t>, process
/// <pid>` exactly as existing `crashes.log` entries do, so the launcher
/// and runner parsers read a minimal-only entry unchanged; without it, the
/// record is the single `larp: ...` line for stderr (first-chance faults
/// may still be handled, so they never enter `crashes.log`).
pub(crate) fn minimal_record(m: &Minimal, header: Option<(u64, u32)>) -> Record {
    let mut w = Writer {
        buf: [0; 384],
        len: 0,
    };
    if let Some((unix_time, pid)) = header {
        w.text("unix time ");
        w.dec(unix_time);
        w.text(", process ");
        w.dec(u64::from(pid));
        w.text("\n");
    }
    match m.kind {
        Kind::Panic => w.text("larp: panic"),
        Kind::FirstChance | Kind::Unhandled => {
            w.text(match m.kind {
                Kind::FirstChance => "larp: first-chance exception ",
                _ => "larp: unhandled exception ",
            });
            w.hex(u64::from(m.code as u32), 8);
            w.text(" at ");
            w.hex(m.address as u64, 0);
        }
    }
    w.text(" thread ");
    w.dec(u64::from(m.thread));
    if m.kind != Kind::Panic {
        w.text(" rip ");
        w.hex(m.rip as u64, 0);
        w.text(" rsp ");
        w.hex(m.rsp as u64, 0);
    }
    if let Some((access, target)) = m.access {
        w.text(match access {
            0 => " (read ",
            1 => " (write ",
            _ => " (execute ",
        });
        w.hex(target as u64, 0);
        w.text(")");
    }
    w.text(" (");
    w.text(m.note.text());
    w.text(")\n");
    if let Some(first) = m.first {
        w.text("  first crash this run: exception ");
        w.hex(u64::from(first.code as u32), 8);
        w.text(" at ");
        w.hex(first.address as u64, 0);
        w.text(" thread ");
        w.dec(u64::from(first.thread));
        w.text("\n");
    }
    if header.is_some() {
        w.text("\n");
    }
    Record {
        buf: w.buf,
        len: w.len,
    }
}

/// Bounds-checked byte writer; overflow truncates, never panics.
struct Writer {
    buf: [u8; 384],
    len: usize,
}

impl Writer {
    fn byte(&mut self, b: u8) {
        if self.len < self.buf.len() {
            self.buf[self.len] = b;
            self.len += 1;
        }
    }

    fn text(&mut self, s: &str) {
        for &b in s.as_bytes() {
            self.byte(b);
        }
    }

    fn dec(&mut self, mut n: u64) {
        let mut digits = [0u8; 20];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        for &b in &digits[i..] {
            self.byte(b);
        }
    }

    /// `0x` plus lowercase hex, zero-padded to `width` digits.
    fn hex(&mut self, n: u64, width: usize) {
        self.text("0x");
        let mut digits = [b'0'; 16];
        let mut i = digits.len();
        let mut v = n;
        loop {
            i -= 1;
            digits[i] = match (v & 0xf) as u8 {
                d @ 0..=9 => b'0' + d,
                d => b'a' + (d - 10),
            };
            v >>= 4;
            if v == 0 {
                break;
            }
        }
        let natural = digits.len() - i;
        for _ in natural..width {
            self.byte(b'0');
        }
        for &b in &digits[i..] {
            self.byte(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AV: i32 = 0xC000_0005_u32 as i32;
    const ROOM: usize = 1024 * 1024;

    #[test]
    fn first_fault_is_preserved_and_never_overwritten() {
        let g = Guard::new();
        let claim = g.try_begin(7, Kind::FirstChance, AV, 0x1000, ROOM).unwrap();
        assert!(claim.first);
        assert_eq!(claim.decision, Decision::Full);
        g.end(7);
        // A later, different fault — even unhandled — must not replace it.
        let claim = g.try_begin(9, Kind::Unhandled, AV, 0x2000, ROOM).unwrap();
        assert!(!claim.first);
        g.end(9);
        assert_eq!(
            g.first(),
            Some(First {
                code: AV,
                address: 0x1000,
                thread: 7
            })
        );
    }

    #[test]
    fn a_second_thread_cannot_claim_while_one_reports() {
        let g = Guard::new();
        assert!(
            g.try_begin(7, Kind::FirstChance, AV, 0x1000, ROOM)
                .is_some()
        );
        // Busy: no claim, and ending as the wrong thread frees nothing.
        assert!(g.try_begin(9, Kind::Unhandled, AV, 0x2000, ROOM).is_none());
        g.end(9);
        assert_eq!(g.owner(), 7);
        assert!(g.try_begin(9, Kind::Unhandled, AV, 0x2000, ROOM).is_none());
        g.end(7);
        assert_eq!(g.owner(), 0);
        assert!(g.try_begin(9, Kind::Unhandled, AV, 0x2000, ROOM).is_some());
    }

    #[test]
    fn a_reporter_that_dies_holding_the_slot_degrades_to_minimal() {
        let g = Guard::new();
        let _claim = g.try_begin(7, Kind::FirstChance, AV, 0x1000, ROOM).unwrap();
        // The reporter faulted: `end` never runs. Later faults — including
        // the secondary fault reaching the unhandled filter — cannot claim,
        // but the first fault is already preserved for their minimal record.
        assert!(g.try_begin(7, Kind::Unhandled, AV, 0x3000, ROOM).is_none());
        assert!(g.claim_minimal());
        assert_eq!(g.first().map(|f| f.address), Some(0x1000));
    }

    #[test]
    fn repeated_first_chance_at_one_offset_is_reported_once() {
        let g = Guard::new();
        for i in 0..248 {
            let claim = g.try_begin(7, Kind::FirstChance, AV, 0x1000, ROOM).unwrap();
            assert_eq!(
                claim.decision,
                if i == 0 {
                    Decision::Full
                } else {
                    Decision::Suppress
                },
                "report {i}"
            );
            g.end(7);
        }
        assert_eq!(g.suppressed(), 247);
        // A different offset still reports, and the unhandled report of the
        // repeated fault is never deduped away.
        let claim = g.try_begin(7, Kind::FirstChance, AV, 0x2000, ROOM).unwrap();
        assert_eq!(claim.decision, Decision::Full);
        g.end(7);
        let claim = g.try_begin(7, Kind::Unhandled, AV, 0x1000, ROOM).unwrap();
        assert_eq!(claim.decision, Decision::Full);
        g.end(7);
    }

    #[test]
    fn full_reports_are_capped_per_kind_then_minimal_then_silent() {
        let g = Guard::new();
        for i in 0..MAX_FIRST_CHANCE_FULL {
            let at = 0x1000 + i as usize * 0x10;
            let claim = g.try_begin(7, Kind::FirstChance, AV, at, ROOM).unwrap();
            assert_eq!(claim.decision, Decision::Full, "first-chance {i}");
            g.end(7);
        }
        for i in 0..MAX_UNHANDLED_FULL {
            let claim = g.try_begin(7, Kind::Unhandled, AV, 0x9000, ROOM).unwrap();
            assert_eq!(claim.decision, Decision::Full, "unhandled {i}");
            g.end(7);
        }
        // Over both caps: minimal records until that budget is spent too.
        for i in 0..MAX_MINIMAL {
            let at = 0x5000 + i as usize * 0x10;
            let claim = g.try_begin(7, Kind::Unhandled, AV, at, ROOM).unwrap();
            assert_eq!(claim.decision, Decision::MinimalOnly, "minimal {i}");
            g.end(7);
        }
        let claim = g.try_begin(7, Kind::Unhandled, AV, 0x6000, ROOM).unwrap();
        assert_eq!(claim.decision, Decision::Suppress);
        g.end(7);
        assert!(!g.claim_minimal());
    }

    #[test]
    fn stack_overflow_and_low_stack_never_full_report() {
        let g = Guard::new();
        let claim = g
            .try_begin(7, Kind::Unhandled, STACK_OVERFLOW, 0x1000, ROOM)
            .unwrap();
        assert_eq!(claim.decision, Decision::MinimalOnly);
        g.end(7);
        let claim = g.try_begin(7, Kind::Unhandled, AV, 0x1000, 4096).unwrap();
        assert_eq!(claim.decision, Decision::MinimalOnly);
        g.end(7);
        // Neither consumed the full-report budget.
        let claim = g.try_begin(7, Kind::Unhandled, AV, 0x1000, ROOM).unwrap();
        assert_eq!(claim.decision, Decision::Full);
        g.end(7);
    }

    #[test]
    fn minimal_record_matches_the_existing_entry_shape() {
        let m = Minimal {
            kind: Kind::Unhandled,
            code: AV,
            address: 0x7ff6_1234,
            thread: 42,
            rip: 0x7ff6_1234,
            rsp: 0x14_f000,
            access: Some((1, 0)),
            first: None,
            note: Note::FullFollows,
        };
        let record = minimal_record(&m, Some((1_796_682_035, 12996)));
        assert_eq!(
            std::str::from_utf8(record.as_bytes()).unwrap(),
            "unix time 1796682035, process 12996\n\
             larp: unhandled exception 0xc0000005 at 0x7ff61234 thread 42 \
             rip 0x7ff61234 rsp 0x14f000 (write 0x0) \
             (minimal record; full report follows)\n\n"
        );
    }

    #[test]
    fn minimal_record_carries_the_first_crash_and_needs_no_header() {
        let m = Minimal {
            kind: Kind::Unhandled,
            code: AV,
            address: 0x3000,
            thread: 7,
            rip: 0x3000,
            rsp: 0x14_f000,
            access: None,
            first: Some(First {
                code: AV,
                address: 0x1000,
                thread: 7,
            }),
            note: Note::HandlerFaulted,
        };
        let record = minimal_record(&m, None);
        let text = std::str::from_utf8(record.as_bytes()).unwrap();
        assert!(text.starts_with("larp: unhandled exception 0xc0000005 at 0x3000"));
        assert!(text.contains("the crash reporter itself faulted"));
        assert!(text.contains("first crash this run: exception 0xc0000005 at 0x1000 thread 7"));
        assert!(!text.contains("unix time"));
    }

    #[test]
    fn minimal_record_never_panics_on_extreme_values() {
        let m = Minimal {
            kind: Kind::FirstChance,
            code: -1,
            address: usize::MAX,
            thread: u32::MAX,
            rip: usize::MAX,
            rsp: usize::MAX,
            access: Some((8, usize::MAX)),
            first: Some(First {
                code: -1,
                address: usize::MAX,
                thread: u32::MAX,
            }),
            note: Note::Busy,
        };
        let record = minimal_record(&m, Some((u64::MAX, u32::MAX)));
        assert!(record.as_bytes().len() <= 384);
        assert!(std::str::from_utf8(record.as_bytes()).is_ok());
    }
}
