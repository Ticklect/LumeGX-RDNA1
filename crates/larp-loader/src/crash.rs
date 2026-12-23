//! Names the faulting code when title code crashes.
//!
//! A vectored handler sees every exception first, so it only prints the
//! kinds that end a process (access violations and the like, and
//! breakpoints: titles assert with `int3`, fatal without a debugger) as
//! first-chance, since a handler may still take them (ntdll's loader does
//! with its own probes). What nobody handles, of any kind (an uncaught C++
//! exception too), is reported from the unhandled-exception filter
//! (`report_unhandled`, which the runtime calls ahead of the title's own)
//! and appended to the crash log, with the title's last debug output, which
//! often states the reason. Panics of ours go to the crash log too.
//!
//! The reporter itself must survive the crash it is reporting: in the
//! field one system recursed through this handler 248 times into a stack
//! overflow and no unhandled entry was ever written, so the original
//! fault's evidence was destroyed by its own report. Hence, in order:
//! a TLS depth guard turns any fault inside the handler (emulation
//! included) away at the door with no allocation, formatting or logging;
//! [`crate::crash_guard::Guard`] serialises reports across threads, caps
//! full reports, dedupes repeats at one offset, and preserves the first
//! fault's code/address/thread in atomics before anything heavy runs; a
//! fixed-buffer minimal record is written and synced to the pre-opened
//! crash log *before* the full report allocates, formats or unwinds; and
//! appends go through one writer so entries cannot interleave mid-line.
//! A fault inside the full report therefore leaves the minimal record and
//! the preserved first fault behind, and later faults degrade to minimal
//! records instead of recursing.

use crate::crash_guard::{Decision, Guard, Kind as ReportKind, Minimal, Note};
use crate::insn_counts::Kind;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW,
    GetLastError, HMODULE, SetLastError,
};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, M128A, RtlLookupFunctionEntry,
    RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, GetCurrentThreadStackLimits, TLS_OUT_OF_INDEXES, TlsAlloc, TlsGetValue,
    TlsSetValue,
};

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
/// Frames listed per report.
pub(crate) const MAX_FRAMES: usize = 40;

/// Report serialisation, caps, dedupe and the preserved first fault.
static GUARD: Guard = Guard::new();

/// This thread's handler depth: 0 outside, 1 emulating/handling, 2
/// reporting. A fault at depth above 0 is turned away untouched, which is
/// what breaks handler recursion. `TLS_OUT_OF_INDEXES` until allocated
/// (early, before title code, so the slot is a low, allocation-free TEB
/// slot on any thread that later faults); if allocation ever failed, the
/// [`GUARD`] owner slot still bounds report recursion on its own.
static DEPTH_SLOT: AtomicU32 = AtomicU32::new(TLS_OUT_OF_INDEXES);

fn ensure_depth_slot() {
    if DEPTH_SLOT.load(Ordering::Acquire) != TLS_OUT_OF_INDEXES {
        return;
    }
    // SAFETY: allocates a TLS index of the process.
    let slot = unsafe { TlsAlloc() };
    if slot != TLS_OUT_OF_INDEXES
        && DEPTH_SLOT
            .compare_exchange(
                TLS_OUT_OF_INDEXES,
                slot,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
    {
        // Another thread won; ours leaks one slot rather than freeing a
        // slot a faulting thread might already be reading.
    }
}

/// The calling thread's handler depth. Preserves the last error: the
/// handler runs between any two of the title's instructions.
fn depth() -> usize {
    let slot = DEPTH_SLOT.load(Ordering::Acquire);
    if slot == TLS_OUT_OF_INDEXES {
        return 0;
    }
    // SAFETY: reads the calling thread's own TLS value.
    unsafe {
        let error = GetLastError();
        let value = TlsGetValue(slot).addr();
        SetLastError(error);
        value
    }
}

fn set_depth(value: usize) {
    let slot = DEPTH_SLOT.load(Ordering::Acquire);
    if slot == TLS_OUT_OF_INDEXES {
        return;
    }
    // SAFETY: writes the calling thread's own TLS value.
    unsafe {
        let error = GetLastError();
        TlsSetValue(slot, std::ptr::without_provenance_mut(value));
        SetLastError(error);
    }
}

/// The crash log, pre-opened in append mode so the handler never opens a
/// file (path lookup and allocation) while reporting. `writer` serialises
/// whole entries; `minimal` is a second handle to the same file for the
/// single small write a faulting thread makes when it cannot take the
/// writer lock — append mode positions each write at the end, so a
/// minimal record lands whole or not at all instead of interleaving.
struct Log {
    writer: std::sync::Mutex<std::fs::File>,
    minimal: std::fs::File,
}

static LOG: std::sync::OnceLock<Log> = std::sync::OnceLock::new();
/// Kept only so a failed pre-open can be retried from normal context.
static LOG_PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

fn open_log(file: &std::path::Path) -> Option<Log> {
    let writer = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .ok()?;
    let minimal = writer.try_clone().ok()?;
    Some(Log {
        writer: std::sync::Mutex::new(writer),
        minimal,
    })
}

/// Also appends every unhandled-exception report and panic to `file`, so a
/// crash can be read after the console is gone.
pub fn log_crashes_to(file: std::path::PathBuf) {
    ensure_depth_slot();
    if LOG_PATH.set(file.clone()).is_err() {
        return;
    }
    if let Some(log) = open_log(&file) {
        let _ = LOG.set(log);
    }
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if depth() > 0 {
            // A panic inside the reporter: formatting the full panic here
            // is what recursed in the field. One fixed line, then out; the
            // minimal record of the original fault is already on disk.
            write_minimal(&panic_record(Note::HandlerFaulted), true);
            return;
        }
        set_depth(2);
        // Minimal record first, synced, before the previous hook and the
        // formatted report allocate anything.
        write_minimal(&panic_record(Note::FullFollows), true);
        print(info);
        append_to_log(&format!(
            "larp: panic on thread {:?}: {info}\n{}",
            std::thread::current().name().unwrap_or("?"),
            title_output()
        ));
        set_depth(0);
    }));
}

/// A minimal record for a panic of ours, in the same entry shape.
fn panic_record(note: Note) -> crate::crash_guard::Record {
    // SAFETY: plain Win32 call without preconditions.
    let thread = unsafe { GetCurrentThreadId() };
    crate::crash_guard::minimal_record(
        &Minimal {
            kind: ReportKind::Panic,
            code: 0,
            address: 0,
            thread,
            rip: 0,
            rsp: 0,
            access: None,
            first: GUARD.first(),
            note,
        },
        Some((unix_now(), std::process::id())),
    )
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes one minimal record: to stderr in a single `WriteFile` (no std
/// lock, no allocation), and with `to_file` also to the crash log with a
/// sync, so the evidence is on disk before any heavy reporting starts.
fn write_minimal(record: &crate::crash_guard::Record, to_file: bool) {
    let bytes = record.as_bytes();
    // SAFETY: the standard error handle, or an invalid one if there is no
    // console; `WriteFile` on it with a live buffer is the whole call.
    unsafe {
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        if !stderr.is_null() && stderr as isize != -1 {
            let mut written = 0u32;
            WriteFile(
                stderr,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                null_mut(),
            );
        }
    }
    if to_file {
        write_log_bytes(bytes, true);
    }
}

/// Appends `bytes` to the crash log as one entry. Whole-entry writes under
/// the writer lock are the norm; a faulting thread that cannot take the
/// lock (another entry is mid-write, or its writer died holding it) falls
/// back to one append-mode write on the minimal handle rather than
/// blocking in the handler. Never panics, never formats.
fn write_log_bytes(bytes: &[u8], sync: bool) {
    let Some(log) = LOG.get() else {
        // Pre-open failed at startup: retry from normal context only. The
        // handler (depth above 0) never opens files while reporting.
        if depth() == 0
            && let Some(path) = LOG_PATH.get()
            && let Some(opened) = open_log(path)
        {
            let _ = LOG.set(opened);
        }
        let Some(log) = LOG.get() else { return };
        return write_log_bytes_locked(log, bytes, sync);
    };
    write_log_bytes_locked(log, bytes, sync);
}

fn write_log_bytes_locked(log: &Log, bytes: &[u8], sync: bool) {
    use std::io::Write;
    match log.writer.try_lock() {
        Ok(mut writer) => {
            let _ = writer.write_all(bytes);
            let _ = writer.flush();
            if sync {
                let _ = writer.sync_data();
            }
        }
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            // The previous writer panicked mid-entry; its entry may be
            // truncated, but the file and lock are still usable.
            let mut writer = poisoned.into_inner();
            let _ = writer.write_all(bytes);
            let _ = writer.flush();
            if sync {
                let _ = writer.sync_data();
            }
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            // One write call on the append handle: whole or absent.
            let mut minimal = &log.minimal;
            let _ = minimal.write(bytes);
            if sync {
                let _ = minimal.sync_data();
            }
        }
    }
}

/// Appends a failure that is not an exception (the host GPU's) to the crash
/// log, with the title's last debug output, and prints it.
pub fn log_crash(text: &str) {
    use std::io::Write;
    let text = format!("{text}
{}", title_output());
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.flush();
    drop(stderr);
    append_to_log(&text);
}

/// Flushes stdout and stderr, waiting at most `within`: the process is
/// about to end without destructors (`TerminateProcess`), which flushes
/// nothing, and a pipe nobody drains must not hold that exit.
pub fn flush_logs_bounded(within: std::time::Duration) {
    use std::io::Write;
    let (done, wait) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().spawn(move || {
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        let _ = done.send(());
    });
    if spawned.is_ok() {
        let _ = wait.recv_timeout(within);
    }
}

/// Appends one whole entry (`unix time ..., process ...` plus `text`) in a
/// single assembled buffer, so concurrent entries cannot interleave.
fn append_to_log(text: &str) {
    let entry = format!(
        "unix time {}, process {}\n{text}\n",
        unix_now(),
        std::process::id()
    );
    write_log_bytes(entry.as_bytes(), true);
}

/// The title's last lines of debug output, kept for crash reports.
static SAID: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
const SAID_LINES: usize = 8;

/// Keeps a line of the title's debug output for the next crash report.
pub fn note_title_output(line: &str) {
    if line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(line.to_owned());
}

/// The kept lines, one per report line; nothing if another thread holds
/// them (it may be the one that faulted).
fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter().map(|l| format!("  title said: {l}\n")).collect()
}

/// Installs the handlers; call once before running title code. A second
/// call is a no-op: registering the vectored handler twice would report
/// every fault twice.
pub fn report_crashes() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    ensure_depth_slot();
    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        unsafe { report_unhandled(info) };
        EXCEPTION_CONTINUE_SEARCH
    }
    crate::console_insn::configure();
    // SAFETY: registers handlers that only read the exception they are
    // given; the title's own filter, once it sets one, takes the place of
    // ours and calls `report_unhandled` first.
    unsafe {
        AddVectoredExceptionHandler(0, Some(handler));
        SetUnhandledExceptionFilter(Some(filter));
    }
    crate::insn_counts::start();
    #[cfg(feature = "diagnostics")]
    crate::tls_watch::install();
}

/// What the vectored handler reports as it happens.
const FATAL: [i32; 6] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_STACK_OVERFLOW,
    EXCEPTION_BREAKPOINT,
];

/// Console CPUs are Zen 2: titles use AMD-only instructions Intel CPUs
/// lack. Does their job instead: `clzero` (`0f 01 fc`) zeroes the 64-byte
/// line at `rax`; `monitorx`/`mwaitx` (`0f 01 fa`/`fb`) are wait hints, so
/// a spin loop around them works with mwaitx as a yield.
unsafe fn emulate_amd_only(info: *mut EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system passes valid exception pointers; the faulting
    // instruction's bytes are readable, as the CPU just fetched them.
    unsafe {
        let record = &*(*info).ExceptionRecord;
        let context = &mut *(*info).ContextRecord;
        if record.ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
            return false;
        }
        let code = context.Rip as *const u8;
        match code.cast::<[u8; 3]>().read_unaligned() {
            [0x0f, 0x01, 0xfc] => {
                crate::insn_counts::note(Kind::AmdClzero, context.Rip);
                ((context.Rax & !63) as *mut u8).write_bytes(0, 64)
            }
            [0x0f, 0x01, 0xfa] => crate::insn_counts::note(Kind::AmdMonitorx, context.Rip),
            [0x0f, 0x01, 0xfb] => {
                crate::insn_counts::note(Kind::AmdMwaitx, context.Rip);
                std::thread::yield_now()
            }
            _ => {
                // Only bytes inside the faulting instruction's page are read: the next page may
                // not be mapped.
                let room = 0x1000 - (context.Rip as usize & 0xfff);
                let mut bytes = [0u8; 32];
                let n = room.min(bytes.len());
                std::ptr::copy_nonoverlapping(code, bytes.as_mut_ptr(), n);
                if let Some(pass) = clwb_loop(&bytes[..n]) {
                    // A whole write-back loop in one exception (see `clwb_loop`).
                    crate::insn_counts::note(Kind::AmdClwbLoop, context.Rip);
                    let limit = *gpr(context, pass.limit);
                    let base = gpr(context, pass.base);
                    *base = if *base <= limit {
                        base.wrapping_add(((limit - *base) / 64 + 1).wrapping_mul(64))
                    } else {
                        base.wrapping_add(64)
                    };
                    let flags = cmp_flags(*base, limit);
                    context.EFlags = context.EFlags & !CMP_FLAGS | flags;
                    context.Rip += pass.len as u64;
                    return true;
                }
                if n >= 15
                    && let Some(len) = clwb_len(bytes[..15].try_into().unwrap_or([0; 15]))
                {
                    // A write-back hint: the PC's memory is coherent, so it has nothing to do.
                    crate::insn_counts::note(Kind::AmdClwb, context.Rip);
                    context.Rip += len as u64;
                    return true;
                }
                let Some(len) = sse4a(code, &mut context.Anonymous.FltSave.XmmRegisters) else {
                    return false;
                };
                crate::insn_counts::note(Kind::AmdSse4a, context.Rip);
                context.Rip += len as u64;
                return true;
            }
        }
        context.Rip += 3;
    }
    true
}

/// `clwb m8` (`66 [rex] 0f ae /6`, a memory operand), which Intel CPUs before
/// Ice Lake lack: its length, or `None` for any other instruction.
fn clwb_len(code: [u8; 15]) -> Option<usize> {
    let at = if code[1] & 0xf0 == 0x40 { 2 } else { 1 };
    if code[0] != 0x66 || code[at] != 0x0f || code[at + 1] != 0xae {
        return None;
    }
    let modrm = code[at + 2];
    let (mode, rm) = (modrm >> 6, modrm & 7);
    if mode == 3 || (modrm >> 3) & 7 != 6 {
        return None;
    }
    let mut len = at + 3;
    let mut base = rm;
    if rm == 4 {
        base = code[len] & 7;
        len += 1;
    }
    len += match mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    Some(len)
}

/// A `clwb` write-back loop as the title's compilers build it, one cache line a
/// pass (`base` and `limit` any registers):
///
/// ```text
/// top: clwb [base]
///      add  base, 0x40
///      cmp  base, limit
///      jbe  top
/// ```
///
/// An exception costs about a microsecond and the title writes back whole
/// buffers this way while it loads, so the loop is done in one: `clwb` has
/// nothing to do on the PC, `base` ends past `limit` as the last pass leaves it.
struct ClwbLoop {
    base: u8,
    limit: u8,
    /// Bytes from `clwb` to the instruction after `jbe`.
    len: usize,
}

fn clwb_loop(code: &[u8]) -> Option<ClwbLoop> {
    // clwb [base]: 66 [40|41] 0f ae, ModRM mod 00, reg 6, no SIB or displacement.
    let (rex, at) = match code.get(1)? {
        0x40 | 0x41 => (code[1], 2),
        _ => (0, 1),
    };
    if *code.first()? != 0x66 || code.get(at..at + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(at + 2)?;
    let rm = modrm & 7;
    if modrm >> 6 != 0 || (modrm >> 3) & 7 != 6 || rm == 4 || rm == 5 {
        return None;
    }
    let base = rm | (rex & 1) << 3;
    // add base, 0x40: REX.W(+B) 83 /0 ib.
    let add = at + 3;
    if *code.get(add..add + 4)? != [0x48 | base >> 3, 0x83, 0xc0 | (base & 7), 0x40] {
        return None;
    }
    // cmp base, limit: REX.W 39 /r with base in r/m.
    let cmp = add + 4;
    let &[cmp_rex @ 0x48..=0x4f, 0x39, cmp_modrm] = code.get(cmp..cmp + 3)? else {
        return None;
    };
    if cmp_modrm >> 6 != 3 || (cmp_modrm & 7 | (cmp_rex & 1) << 3) != base {
        return None;
    }
    let limit = (cmp_modrm >> 3) & 7 | (cmp_rex & 4) << 1;
    // jbe top.
    let jump = cmp + 3;
    let len = jump + 2;
    if *code.get(jump)? != 0x76 || i64::from(*code.get(jump + 1)? as i8) != -(len as i64) {
        return None;
    }
    (limit != base).then_some(ClwbLoop { base, limit, len })
}

/// The general register numbered `n` as instructions encode it.
fn gpr(context: &mut CONTEXT, n: u8) -> &mut u64 {
    match n & 15 {
        0 => &mut context.Rax,
        1 => &mut context.Rcx,
        2 => &mut context.Rdx,
        3 => &mut context.Rbx,
        4 => &mut context.Rsp,
        5 => &mut context.Rbp,
        6 => &mut context.Rsi,
        7 => &mut context.Rdi,
        8 => &mut context.R8,
        9 => &mut context.R9,
        10 => &mut context.R10,
        11 => &mut context.R11,
        12 => &mut context.R12,
        13 => &mut context.R13,
        14 => &mut context.R14,
        _ => &mut context.R15,
    }
}

/// The status flags `cmp a, b` leaves (CF, PF, AF, ZF, SF, OF) as `EFLAGS` bits.
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    u32::from(a < b)
        | u32::from((r as u8).count_ones().is_multiple_of(2)) << 2
        | (((a ^ b ^ r) >> 4) as u32 & 1) << 4
        | u32::from(r == 0) << 6
        | ((r >> 63) as u32) << 7
        | ((((a ^ b) & (a ^ r)) >> 63) as u32) << 11
}
const CMP_FLAGS: u32 = 0x8d5;

/// SSE4a's `extrq`/`insertq` (register forms, the only ones there are) on
/// the saved XMM registers; returns the instruction's length.
unsafe fn sse4a(code: *const u8, xmm: &mut [M128A; 16]) -> Option<usize> {
    // SAFETY: the caller's code bytes are readable up to the instruction's end.
    let b = |i: usize| unsafe { code.add(i).read() };
    let prefix = b(0);
    let (rex, at) = if b(1) & 0xf0 == 0x40 {
        (b(1), 2)
    } else {
        (0, 1)
    };
    if !matches!(prefix, 0x66 | 0xf2) || b(at) != 0x0f || !matches!(b(at + 1), 0x78 | 0x79) {
        return None;
    }
    let modrm = b(at + 2);
    if modrm >> 6 != 3 {
        return None;
    }
    let dst = usize::from((modrm >> 3) & 7 | (rex & 4) << 1);
    let src = usize::from(modrm & 7 | (rex & 1) << 3);
    let immediate = b(at + 1) == 0x78;
    let (fields, len) = if immediate {
        ((b(at + 3), b(at + 4)), at + 5)
    } else {
        // extrq reads its fields from src's low half, insertq from its high.
        let f = if prefix == 0x66 { xmm[src].Low } else { xmm[src].High as u64 };
        ((f as u8, (f >> 8) as u8), at + 3)
    };
    let (n, at_bit) = (u32::from(fields.0 & 63), u32::from(fields.1 & 63));
    let bits = if n == 0 { 64 } else { n };
    let mask = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    if prefix == 0x66 {
        // extrq: register form takes its fields from src, works on dst.
        if immediate && (modrm >> 3) & 7 != 0 {
            return None;
        }
        let target = if immediate { src } else { dst };
        xmm[target].Low = (xmm[target].Low >> at_bit) & mask;
    } else {
        let value = (xmm[src].Low & mask) << at_bit;
        xmm[dst].Low = xmm[dst].Low & !(mask << at_bit) | value;
    }
    Some(len)
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // A fault inside this handler — emulation writing through a bad
    // register, the reporter formatting on a corrupt heap — re-enters
    // here on the same thread. Turn it away untouched: no allocation, no
    // formatting, no logging, just the count. The original fault keeps
    // propagating to the title's handlers or the unhandled filter, which
    // writes its minimal record there. This is the recursion that
    // destroyed the evidence in the field (248 reports, stack overflow,
    // no unhandled entry).
    if depth() > 0 {
        GUARD.note_suppressed();
        return EXCEPTION_CONTINUE_SEARCH;
    }
    set_depth(1);
    // an instruction of the console's CPU this one lacks: emulated, the title goes on
    // SAFETY: the system passes valid exception pointers.
    if unsafe { (*(*info).ExceptionRecord).ExceptionCode } == EXCEPTION_ILLEGAL_INSTRUCTION {
        // SAFETY: the faulting thread's context, for the exception being dispatched.
        let r = unsafe { crate::console_insn::emulate(&mut *(*info).ContextRecord) };
        if r != 0 {
            set_depth(0);
            return r;
        }
    }
    // SAFETY: the system passes valid exception pointers.
    if unsafe { emulate_amd_only(info) } {
        set_depth(0);
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: as above.
    if FATAL.contains(&unsafe { (*(*info).ExceptionRecord).ExceptionCode }) {
        set_depth(2);
        // SAFETY: as above.
        let decision = unsafe { report(ReportKind::FirstChance, info) };
        // Stack dumps suspend other threads and allocate: only after a
        // full report, never on a minimal/suppressed path (low stack,
        // repeat storm, another thread already reporting).
        // SAFETY: as above.
        if decision == Decision::Full
            && unsafe { writes_zero(&*(*info).ExceptionRecord) }
            && stacks_at_kill()
        {
            crate::stacks::dump_stacks();
        }
    }
    set_depth(0);
    EXCEPTION_CONTINUE_SEARCH
}

/// A write to address 0: how the title kills itself on purpose. Its
/// watchdog (`hooks::HEARTBEAT`) writes there 30 s after the frame loop
/// stops (`+0x23cf683`).
fn writes_zero(record: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> bool {
    record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] == 1
        && record.ExceptionInformation[1] == 0
}

/// `LARP_STACKS_AT_KILL=1`: on the first such write, every other thread's
/// stack, to name what the frame loop was stuck in.
fn stacks_at_kill() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    *ON.get_or_init(|| std::env::var_os("LARP_STACKS_AT_KILL").is_some_and(|v| v == "1"))
        && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// For an unhandled-exception filter: reports the exception that is about
/// to end the process, and appends it to the crash log.
///
/// # Safety
/// `info` comes from the system, for an exception being dispatched.
pub unsafe fn report_unhandled(info: *const EXCEPTION_POINTERS) {
    if depth() > 0 {
        // The reporter (or emulator, or panic hook) faulted and the
        // secondary fault reached the filter. Do not report again: write
        // one minimal record naming this fault and the preserved first
        // crash, synced, and let the title's filter / process exit run.
        if GUARD.claim_minimal() {
            // SAFETY: forwarded from the caller.
            let record =
                unsafe { minimal_from(info, ReportKind::Unhandled, Note::HandlerFaulted, true) };
            write_minimal(&record, true);
        } else {
            GUARD.note_suppressed();
        }
        return;
    }
    set_depth(2);
    // SAFETY: forwarded from the caller.
    unsafe { report(ReportKind::Unhandled, info) };
    set_depth(0);
}

/// Builds the minimal record for `info` from plain scalars copied out of
/// the exception record: no allocation, no module lookup, no unwind, so
/// nothing here can fault on a corrupt heap or exhausted stack.
/// `with_first` attaches the preserved first crash when it is not this
/// fault (the caller that just claimed it as first passes false).
///
/// # Safety
/// `info` comes from the system, for an exception being dispatched.
unsafe fn minimal_from(
    info: *const EXCEPTION_POINTERS,
    kind: ReportKind,
    note: Note,
    with_first: bool,
) -> crate::crash_guard::Record {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let access = (record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2)
        .then(|| {
            (
                record.ExceptionInformation[0],
                record.ExceptionInformation[1],
            )
        });
    // SAFETY: plain Win32 call without preconditions.
    let thread = unsafe { GetCurrentThreadId() };
    let first = with_first.then(|| GUARD.first()).flatten().filter(|first| {
        first.code != record.ExceptionCode
            || first.address != record.ExceptionAddress as usize
            || first.thread != thread
    });
    crate::crash_guard::minimal_record(
        &Minimal {
            kind,
            code: record.ExceptionCode,
            address: record.ExceptionAddress as usize,
            thread,
            rip: context.Rip as usize,
            rsp: context.Rsp as usize,
            access,
            first,
            note,
        },
        (kind == ReportKind::Unhandled).then(|| (unix_now(), std::process::id())),
    )
}

/// The bytes at `at` as hex, as many as the longest x86 instruction (15),
/// but none past the end of `at`'s page: the next page may not be mapped.
/// For an instruction the CPU refused, they name it (`0f 01 fd` is
/// `rdpru`), which the address alone does not.
///
/// # Safety
/// `at`'s page is readable.
unsafe fn instruction_bytes(at: usize) -> String {
    let n = (0x1000 - (at & 0xfff)).min(15);
    // SAFETY: `n` bytes from `at` stay inside its page, which the caller
    // says is readable.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, n) };
    let hex: Vec<_> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    hex.join(" ")
}

/// MSVC's code for a C++ `throw`, and its magic first parameter.
const CPP_EXCEPTION: i32 = 0xE06D_7363_u32 as i32;
const CPP_MAGIC: usize = 0x1993_0520;

/// What a C++ throw threw: the decorated name of its type, then its value
/// where that names the cause (an integer, e.g. an HRESULT; a standard
/// exception's message).
///
/// # Safety
/// `p` are the parameters of a live MSVC throw (`p[0]` the magic).
unsafe fn thrown(p: &[usize]) -> String {
    // SAFETY: the throw's ThrowInfo, its RVAs relative to `p[3]`: catchable
    // type array at +12 (count, then type RVAs), each type's descriptor at
    // +4, whose decorated name starts at +16; the object is at `p[1]`.
    unsafe {
        let rva = |at: usize| (at as *const u32).read_unaligned() as usize;
        let types = p[3] + rva(p[2] + 12);
        let name = |i: usize| {
            let descriptor = p[3] + rva(p[3] + rva(types + 4 + 4 * i) + 4);
            std::ffi::CStr::from_ptr((descriptor + 16) as *const std::ffi::c_char)
                .to_string_lossy()
        };
        let first = name(0);
        let value = match &*first {
            // int, unsigned, long (HRESULT), unsigned long
            ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
                format!(" = {:#010x}", (p[1] as *const u32).read_unaligned())
            }
            // std::exception keeps its message after the table pointer.
            _ if (0..rva(types)).any(|i| name(i) == ".?AVexception@std@@") => {
                let message = (p[1] as *const *const std::ffi::c_char).add(1).read();
                if message.is_null() {
                    String::new()
                } else {
                    format!(": {}", std::ffi::CStr::from_ptr(message).to_string_lossy())
                }
            }
            _ => String::new(),
        };
        format!("{first}{value}")
    }
}

/// Reports one fatal fault under the guard: minimal record first
/// (synced to the crash log for unhandled faults), then — caps, dedupe
/// and stack room permitting — the full allocating/formatting/unwinding
/// report. Returns what was done, so the caller can gate heavier work
/// (stack dumps) on a full report.
///
/// # Safety
/// See [`report_unhandled`].
unsafe fn report(kind: ReportKind, info: *const EXCEPTION_POINTERS) -> Decision {
    // Scalars first: nothing below the claim may be needed to preserve
    // the evidence if the full report faults.
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let code = record.ExceptionCode;
    let at = record.ExceptionAddress as usize;
    let rsp = context.Rsp as usize;
    // SAFETY: plain Win32 call without preconditions.
    let thread = unsafe { GetCurrentThreadId() };
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let stack_room = rsp.saturating_sub(low);
    let Some(claim) = GUARD.try_begin(thread, kind, code, at, stack_room) else {
        // Another thread is reporting (or died reporting): never block,
        // never full-report. One bounded minimal record, then out. The
        // preserved first crash rides along when it is not this fault.
        if GUARD.claim_minimal() {
            let note = if GUARD.owner() == thread {
                Note::HandlerFaulted
            } else {
                Note::Busy
            };
            // SAFETY: forwarded from the caller.
            let record = unsafe { minimal_from(info, kind, note, true) };
            write_minimal(&record, kind == ReportKind::Unhandled);
            return Decision::MinimalOnly;
        }
        GUARD.note_suppressed();
        return Decision::Suppress;
    };
    // Release the slot however the full report ends. If it faults and
    // this drop never runs, the slot stays claimed and later faults
    // degrade to minimal records instead of recursing.
    struct End(u32);
    impl Drop for End {
        fn drop(&mut self) {
            GUARD.end(self.0);
        }
    }
    let _end = End(thread);
    match claim.decision {
        Decision::Suppress => return Decision::Suppress,
        Decision::MinimalOnly => {
            // SAFETY: forwarded from the caller.
            let record = unsafe { minimal_from(info, kind, Note::MinimalOnly, !claim.first) };
            write_minimal(&record, kind == ReportKind::Unhandled);
            return Decision::MinimalOnly;
        }
        Decision::Full => {}
    }
    // Evidence before expense: the minimal record is on disk (unhandled)
    // or on stderr (first-chance, which may still be handled and so never
    // enters `crashes.log`) before `detail`, module lookup or unwind run.
    // SAFETY: forwarded from the caller.
    let record = unsafe { minimal_from(info, kind, Note::FullFollows, !claim.first) };
    write_minimal(&record, kind == ReportKind::Unhandled);
    let what = match kind {
        ReportKind::FirstChance => "first-chance exception",
        ReportKind::Unhandled | ReportKind::Panic => "unhandled exception",
    };
    let to_file = kind == ReportKind::Unhandled;
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let p = record.ExceptionInformation;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION && record.NumberParameters >= 2 {
        let kind = match p[0] {
            0 => "read",
            1 => "write",
            _ => "execute",
        };
        format!(" ({kind} {:#x}: {})", p[1], memory_at(p[1]))
    } else if code == CPP_EXCEPTION && record.NumberParameters >= 4 && p[0] == CPP_MAGIC {
        // SAFETY: a live MSVC throw.
        format!(" (C++ {} thrown)", unsafe { thrown(&p) })
    } else if code == EXCEPTION_ILLEGAL_INSTRUCTION || code == EXCEPTION_PRIV_INSTRUCTION {
        // SAFETY: the CPU refused the instruction at `at`, so it fetched it.
        format!(" (code {})", unsafe { instruction_bytes(at) })
    } else {
        String::new()
    };
    // Printed line by line (a fault while unwinding must not lose the
    // lines before it), and kept for the file.
    let mut text = String::new();
    let mut line = |l: String| {
        eprintln!("{l}");
        text.push_str(&l);
        text.push('\n');
    };
    line(format!(
        "larp: {what} {:#010x} at {}{detail}",
        code as u32,
        locate(at)
    ));
    line(format!(
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.Rsp,
        context.Rbp
    ));
    line(format!(
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15
    ));
    for (i, pc) in unwind(*context).into_iter().enumerate() {
        line(format!("  #{i:<2} {}", locate(pc as usize)));
    }
    // A breakpoint is a title assertion. One of them fires on a pointer
    // read from the thread's static block (the texture-request job's lists
    // at +0x188 to +0x1C8): the words
    // there say how wide the write that spoiled it was.
    if code as u32 == 0x8000_0003 {
        if let Some(index) = crate::tls::title_tls_index() {
            let array: usize;
            // SAFETY: the thread's TLS array pointer, a plain load.
            unsafe {
                std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
            };
            // SAFETY: the array has the title's slot; its block, if the
            // thread has one, is larger than the words read.
            let block = if array == 0 {
                0
            } else {
                unsafe { ((array + index as usize * 8) as *const usize).read() }
            };
            if block != 0 {
                // SAFETY: as above.
                let words: Vec<String> = (0x180..0x1D0)
                    .step_by(8)
                    .map(|at| format!("{:#x}", unsafe { ((block + at) as *const u64).read() }))
                    .collect();
                line(format!(
                    "  the title's thread-local block at {block:#x}, +0x180 to +0x1c8: {}",
                    words.join(" ")
                ));
                #[cfg(feature = "diagnostics")]
                line(crate::tls_watch::at_assertion(block));
            }
        }
    }
    if to_file {
        let said = title_output();
        eprint!("{said}");
        text.push_str(&said);
        append_to_log(&text);
    }
    Decision::Full
}

/// Return addresses of the faulting thread's frames, from the faulting
/// instruction up, by the unwind data of each image (the Windows loader
/// registered it for title images too). Code without unwind data (our
/// thunks, leaf functions) is taken to have its return address at `rsp`.
pub(crate) fn unwind(context: CONTEXT) -> Vec<u64> {
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_into(context, low, high, &mut frames);
    frames
}

/// A `CONTEXT` at the 16-byte alignment the unwind and capture functions need.
#[repr(C, align(16))]
pub(crate) struct Aligned16(pub(crate) CONTEXT);

/// [`unwind`] for any thread of the process, its stack being `low..high`;
/// pushes no more than `MAX_FRAMES`, so it does not allocate when `frames`
/// has that capacity (another thread may be suspended holding the heap).
pub(crate) fn unwind_into(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    // `RtlVirtualUnwind` writes the context with 16-byte aligned stores, and
    // windows-sys declares `CONTEXT` without that alignment: a by-value copy on
    // the stack can land 8 bytes off and fault (seen in a debug build).
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < MAX_FRAMES {
        // Stop where reading the stack would fault inside this handler.
        let rsp = context.Rsp as usize;
        if rsp < low || rsp + 8 > high {
            break;
        }
        let mut image = 0;
        // SAFETY: looks up the function table entry covering `Rip`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
        if entry.is_null() {
            // SAFETY: `rsp` is inside this thread's stack.
            context.Rip = unsafe { (rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            // A function that keeps a frame register is unwound through it:
            // RtlVirtualUnwind reads the stack at that register. Walking a
            // thread that was stopped anywhere (`stacks::dump_stacks`), the
            // register can hold anything, and the read faulted inside ntdll.
            // Stop where it does not point into this thread's stack.
            // SAFETY: `entry` is the table entry the lookup gave for `image`;
            // its unwind information lies in that image, the frame register
            // in the low four bits of its fourth byte.
            let frame_register = unsafe {
                let info = image as usize + (*entry).Anonymous.UnwindInfoAddress as usize;
                (info as *const u8).add(3).read() & 0x0F
            };
            if frame_register != 0 {
                let value = register(context, frame_register) as usize;
                if value < low || value >= high {
                    break;
                }
            }
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// The general register an unwind code numbers `n` (0 rax .. 15 r15).
fn register(context: &CONTEXT, n: u8) -> u64 {
    match n {
        1 => context.Rcx,
        2 => context.Rdx,
        3 => context.Rbx,
        4 => context.Rsp,
        5 => context.Rbp,
        6 => context.Rsi,
        7 => context.Rdi,
        8 => context.R8,
        9 => context.R9,
        10 => context.R10,
        11 => context.R11,
        12 => context.R12,
        13 => context.R13,
        14 => context.R14,
        15 => context.R15,
        _ => context.Rax,
    }
}

/// [`unwind_into`] over a copy of a thread's stack: `copy` holds the bytes
/// from `context.Rsp` up (`len` of them, then zeros), taken while the
/// thread was suspended. Every address the unwind data makes it read is
/// then in the copy, never in a live stack the thread may have grown or
/// left (walking live threads read reserved stack pages and faulted).
/// Registers that point into the copied range are moved into the copy; a
/// frame register that points elsewhere ends the walk.
pub(crate) fn unwind_copy(context: CONTEXT, copy: &[u8], len: usize, frames: &mut Vec<u64>) {
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    let (real_lo, buf_lo) = (context.Rsp as usize, copy.as_ptr() as usize);
    let (real_hi, buf_hi) = (real_lo + len, buf_lo + len);
    let moved = |x: u64| -> u64 {
        let x = x as usize;
        (if x >= real_lo && x < real_hi {
            x - real_lo + buf_lo
        } else {
            x
        }) as u64
    };
    let move_all = |c: &mut CONTEXT| {
        for r in [
            &mut c.Rbx, &mut c.Rbp, &mut c.Rsi, &mut c.Rdi, &mut c.R12, &mut c.R13, &mut c.R14,
            &mut c.R15,
        ] {
            *r = moved(*r);
        }
    };
    context.Rsp = buf_lo as u64;
    move_all(context);
    while frames.len() < MAX_FRAMES {
        let rsp = context.Rsp as usize;
        if rsp < buf_lo || rsp + 8 > buf_hi {
            break;
        }
        let mut image = 0;
        // SAFETY: looks up the function table entry covering `Rip`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
        if entry.is_null() {
            // SAFETY: `rsp` is inside the copy.
            context.Rip = unsafe { (rsp as *const u64).read_unaligned() };
            context.Rsp += 8;
        } else {
            // SAFETY: as in `unwind_into`.
            let frame_register = unsafe {
                let info = image as usize + (*entry).Anonymous.UnwindInfoAddress as usize;
                (info as *const u8).add(3).read() & 0x0F
            };
            if frame_register != 0 {
                let register = match frame_register {
                    1 => &mut context.Rcx,
                    2 => &mut context.Rdx,
                    3 => &mut context.Rbx,
                    5 => &mut context.Rbp,
                    6 => &mut context.Rsi,
                    7 => &mut context.Rdi,
                    8 => &mut context.R8,
                    9 => &mut context.R9,
                    10 => &mut context.R10,
                    11 => &mut context.R11,
                    12 => &mut context.R12,
                    13 => &mut context.R13,
                    14 => &mut context.R14,
                    15 => &mut context.R15,
                    _ => break,
                };
                *register = moved(*register);
                let at = *register as usize;
                if at < buf_lo || at >= buf_hi {
                    break;
                }
            }
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy and
            // its stack registers point into `copy`, whose zeros after `len`
            // take reads past the frames copied.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
            move_all(context);
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// `module+rva`, or the bare address.
pub fn locate(address: usize) -> String {
    module_of(address).unwrap_or_else(|| format!("{address:#x}"))
}

fn module_of(address: usize) -> Option<String> {
    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: looks up the module containing `address`; no reference taken.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `module` is a loaded module; the buffer length is passed.
    let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..len as usize]);
    let name = path.rsplit('\\').next().unwrap_or(&path);
    Some(format!("{name}+{:#x}", address - module as usize))
}

/// What is at `address`, for an access violation there: nothing, memory
/// reserved but never committed, a guard page, or the protection the access
/// broke (with the module, for an image's pages). Each points at a different
/// cause: a wild pointer, an allocation whose commit failed, a stack
/// overrun, a write to code or constants.
fn memory_at(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `address` itself.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
    if n == 0 {
        // Above the process's address space: Windows reports a
        // non-canonical address as all ones.
        return "outside the address space".into();
    }
    let protect = match info.State {
        MEM_FREE => return "nothing mapped there".into(),
        MEM_RESERVE => return "reserved, never committed".into(),
        _ if info.Protect & PAGE_GUARD != 0 => return "a guard page".into(),
        _ => match info.Protect & 0xff {
            PAGE_NOACCESS => "no access".into(),
            PAGE_READONLY => "read-only".into(),
            PAGE_READWRITE => "read-write".into(),
            PAGE_WRITECOPY => "copy-on-write".into(),
            PAGE_EXECUTE => "execute-only".into(),
            PAGE_EXECUTE_READ => "read-execute".into(),
            PAGE_EXECUTE_READWRITE => "read-write-execute".into(),
            PAGE_EXECUTE_WRITECOPY => "copy-on-write, executable".into(),
            _ => format!("protection {:#x}", info.Protect),
        },
    };
    match module_of(address) {
        Some(module) if info.Type == MEM_IMAGE => format!("{protect}, in {module}"),
        _ => protect,
    }
}
