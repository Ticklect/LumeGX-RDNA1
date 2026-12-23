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
//! Two kinds never reach that filter and are recorded as the vectored handler
//! sees them: a stack overflow (what is left of the stack holds no report: a
//! thread kept for it writes that one) and a damaged heap (Windows ends the
//! process itself). The filter is one for the whole process, and a mod or an
//! overlay may have put its own in place of ours: it is ours again before it
//! is asked ([`own_filter`]). What ends the process with no exception at all
//! (`__fastfail`, an abort) the launcher takes from Windows' event log.

use crate::insn_counts::Kind;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW, HMODULE,
};

use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, M128A, RtlLookupFunctionEntry,
    RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
/// Frames listed per report.
pub(crate) const MAX_FRAMES: usize = 40;

/// The file crash reports are appended to, besides being printed.
static LOG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// What every record's first line says after the process id: what LumeGX this
/// is and the run ([`crash_records_name`]), then the card and its driver
/// ([`crash_records_card`]). Made ahead, so that a crash handler only writes
/// them. The file is shared by every build run from its folder.
static NAMED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static CARD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Every crash record from now on names `build` and the run, with its play
/// log where the launcher keeps one.
pub fn crash_records_name(build: &str) {
    let (run, launcher) = larp_core::runlog::this_run();
    let log = if *launcher { larp_core::runlog::kept_name(run) } else { "not kept".to_owned() };
    let _ = NAMED.set(format!(", {build}, run {run}, play log {log}"));
}

/// Every crash record from now on names the card and its driver, `card`.
pub fn crash_records_card(card: &str) {
    let _ = CARD.set(format!(", {card}"));
}

/// A record as the crash log keeps it. The first line starts with the time and
/// the process, and the second says what ended the run: the launcher and
/// `larp run` read both, other builds' too.
///
/// It goes out whole in one write: threads often fail together, each with the
/// file open at its end, and in pieces their records mixed. No lock instead,
/// since the thread that has it may be the one that failed.
fn write_record(to: &mut impl std::io::Write, now: u64, named: &str, card: &str, text: &str) -> std::io::Result<()> {
    let record = format!("unix time {now}, process {}{named}{card}\n{text}\n", std::process::id());
    to.write_all(record.as_bytes())
}

/// Also appends every unhandled-exception report and panic to `file`, so a
/// crash can be read after the console is gone.
pub fn log_crashes_to(file: std::path::PathBuf) {
    if LOG.set(file).is_ok() {
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            print(info);
            append_to_log(&format!(
                "larp: panic on thread {:?}: {info}\n{}",
                std::thread::current().name().unwrap_or("?"),
                title_output()
            ));
        }));
    }
}

/// Appends a failure that is not an exception (the host GPU's) to the crash
/// log, with the title's last debug output, and prints it.
pub fn log_crash(text: &str) {
    let text = format!("{text}
{}{}", damaged_files(), title_output());
    eprint!("{text}");
    append_to_log(&text);
}

fn append_to_log(text: &str) {
    larp_core::logqueue::settle();
    let Some(file) = LOG.get() else { return };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let opened = std::fs::OpenOptions::new().create(true).append(true).open(file);
    if let Ok(mut f) = opened {
        let named = NAMED.get().map_or("", String::as_str);
        let card = CARD.get().map_or(", no card opened yet", String::as_str);
        if write_record(&mut f, now, named, card, text).is_ok() {
            larp_core::runlog::record_written();
        }
    }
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

/// The places of the game's files found damaged in this run, for crash
/// records: the title stops at what it built from them, soon after or much
/// later, at an address that says nothing of the file.
static DAMAGED: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(Vec::new());
const DAMAGED_KEPT: usize = 4;

/// What a record's line about a damaged game file starts with: the launcher
/// tells the player by it (`services::newest_in`).
const DAMAGED_LINE: &str = "  damaged game file: ";

/// `file` of the game (the title's path) is damaged at `offset`: every crash
/// record from now on says so.
pub fn note_damaged_file(file: &str, offset: u64) {
    let name = file.split_once(':').map_or(file, |(_, rest)| rest).replace('/', "\\").replace("\\.\\", "\\");
    let name = name.trim_start_matches('\\').to_owned();
    let mut damaged = DAMAGED.lock().unwrap_or_else(|e| e.into_inner());
    if damaged.len() < DAMAGED_KEPT && !damaged.iter().any(|(f, _)| *f == name) {
        damaged.push((name, offset));
    }
}

/// Those files, a line each; nothing if another thread holds them.
fn damaged_files() -> String {
    let Ok(damaged) = DAMAGED.try_lock() else {
        return String::new();
    };
    damaged.iter().map(|(f, at)| format!("{DAMAGED_LINE}{f} (at {at})\n")).collect()
}

/// What a record's line about another program's file starts with: the
/// launcher tells the player by it, as by [`DAMAGED_LINE`].
const FOREIGN_LINE: &str = "  another program's file: ";

/// The files LumeGX brings or fetches, by their names' starts, and the title.
const OURS: &[&str] = &[
    "larp",
    "d3d12core",
    "d3d12sdklayers",
    "amd_fidelityfx",
    "nvngx",
    "_nvngx",
    "libxe",
    "helixsr",
    "dxcompiler",
    "dxil",
    "sdl3",
    "msvcp140",
    "vcruntime140",
    "gfsdk_aftermath",
];

/// The file the fault was in, or that called Windows into it, where it is
/// neither Windows' (its drivers are), LumeGX's nor the title's: a mod or an
/// overlay. Frames further out only say that it was there.
fn foreign(frames: &[u64]) -> Option<String> {
    let own = std::env::current_exe().ok();
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase() + "\\";
    for &pc in frames {
        // (A hook's own code is in no file: who called it is.)
        let Some((path, _)) = module_path(pc as usize) else { continue };
        if path.to_lowercase().starts_with(&windows) {
            continue;
        }
        let name = path.rsplit('\\').next().unwrap_or(&path);
        let lower = name.to_lowercase();
        // A program's own runtime: who called it is the next frame.
        if lower.starts_with("msvcp140") || lower.starts_with("vcruntime140") {
            continue;
        }
        let ours = OURS.iter().any(|o| lower.starts_with(o)) || own.is_some_and(|o| o.as_os_str().eq_ignore_ascii_case(&path));
        return (!ours).then(|| name.to_owned());
    }
    None
}

/// What the registers of a crash point to, eight words each: the title's
/// objects say what they were by their first words, and a freed or
/// overwritten one looks like what is in its place.
fn pointed_to(context: &CONTEXT) -> String {
    const NAMES: [&str; 16] =
        ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
    let mut said: Vec<u64> = Vec::new();
    let mut out = String::new();
    for (n, name) in NAMES.iter().enumerate() {
        let at = register(context, n as u8) & !7;
        // Below 64 KiB is no memory.
        if at < 0x1_0000 || said.contains(&at) || !crate::nullread::readable(at as usize, 64) {
            continue;
        }
        said.push(at);
        // SAFETY: 64 bytes just found readable.
        let words = unsafe { std::ptr::read_volatile(at as *const [u64; 8]) };
        let words: Vec<String> = words.iter().map(|w| format!("{w:#x}")).collect();
        out.push_str(&format!("  at {name}: {}\n", words.join(" ")));
    }
    out
}

/// Installs the handlers; call once before running title code.
pub fn report_crashes() {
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
    FILTER.store(filter as *const () as usize, Ordering::Release);
    start_reporter();
    crate::insn_counts::start();
    #[cfg(feature = "diagnostics")]
    crate::tls_watch::install();
}

/// The unhandled-exception filter this process is to have: ours, or the one
/// the runtime puts before the title's ([`set_filter`]).
static FILTER: AtomicUsize = AtomicUsize::new(0);
/// Another module's, found in its place; it is asked after ours.
static THEIRS: AtomicUsize = AtomicUsize::new(0);

type Filter = unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32;

/// The runtime's filter in place of ours; it calls [`report_unhandled`].
///
/// # Safety
/// `filter` is a filter for the process's life.
pub unsafe fn set_filter(filter: Filter) {
    FILTER.store(filter as *const () as usize, Ordering::Release);
    // SAFETY: the caller's.
    unsafe { SetUnhandledExceptionFilter(Some(filter)) };
}

/// Ours, then the other module's that stood in its place.
unsafe extern "system" fn both(info: *const EXCEPTION_POINTERS) -> i32 {
    let call = |filter: &AtomicUsize| match filter.load(Ordering::Acquire) {
        0 => EXCEPTION_CONTINUE_SEARCH,
        // SAFETY: only filters are stored; the system's exception.
        f => unsafe { std::mem::transmute::<usize, Filter>(f)(info) },
    };
    let ours = call(&FILTER);
    match call(&THEIRS) {
        EXCEPTION_CONTINUE_SEARCH => ours,
        theirs => theirs,
    }
}

/// Before an exception that may end the process goes on: the filter is ours,
/// whatever a mod or an overlay did since ([`both`]). A filter that was
/// replaced is a crash with no record.
fn own_filter() {
    let ours = FILTER.load(Ordering::Acquire);
    if ours == 0 {
        return;
    }
    let both = both as *const () as usize;
    // SAFETY: a filter of ours for the process's life.
    let before = unsafe { SetUnhandledExceptionFilter(Some(self::both)) }.map_or(0, |f| f as *const () as usize);
    if before != 0 && before != ours && before != both && THEIRS.swap(before, Ordering::AcqRel) != before {
        eprintln!("larp: the filter for unhandled exceptions was another's ({}): ours is asked first again", locate(before));
    }
}

/// A failure for the thread kept for it ([`start_reporter`]).
struct Handed {
    /// Signalled to it, and back.
    ask: usize,
    done: usize,
}
static REPORTER: std::sync::OnceLock<Handed> = std::sync::OnceLock::new();
static HANDED: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// A thread's overflow is under way there: another's is not recorded.
static HANDING: AtomicBool = AtomicBool::new(false);
/// A stack overflow was recorded there.
static OVERFLOWED: AtomicBool = AtomicBool::new(false);
/// How long an overflowing thread waits for its record.
const HANDED_MS: u32 = 10_000;

/// A thread that writes the record of a stack overflow, ready ahead: the
/// thread that overflowed has a few KB left, and starting one takes more.
fn start_reporter() {
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
    REPORTER.get_or_init(|| {
        // SAFETY: plain events of our own, never closed.
        let (ask, done) = unsafe {
            (CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize, CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize)
        };
        let started = std::thread::Builder::new().name("larp-crash-report".into()).spawn(move || {
            larp_core::stack::commit();
            loop {
                // SAFETY: our events; the pointers are of an exception whose
                // thread waits in its handler until `done`.
                unsafe {
                    WaitForSingleObject(ask as _, INFINITE);
                    let [info, low, high] = HANDED.each_ref().map(|v| v.load(Ordering::Acquire));
                    report("unhandled exception", info as *const EXCEPTION_POINTERS, true, Some((low, high)));
                    SetEvent(done as _);
                }
            }
        });
        Handed { ask: if started.is_ok() { ask } else { 0 }, done }
    });
}

/// The record of a stack overflow, written by the thread kept for it while
/// this one waits. Little of the stack is used.
unsafe fn hand_over(info: *const EXCEPTION_POINTERS) {
    use windows_sys::Win32::System::Threading::{SetEvent, WaitForSingleObject};
    let Some(reporter) = REPORTER.get().filter(|r| r.ask != 0) else { return };
    if HANDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let (mut low, mut high) = (0, 0);
    // SAFETY: this thread's stack bounds; our events.
    unsafe {
        GetCurrentThreadStackLimits(&mut low, &mut high);
        for (to, value) in HANDED.iter().zip([info as usize, low, high]) {
            to.store(value, Ordering::Release);
        }
        SetEvent(reporter.ask as _);
        if WaitForSingleObject(reporter.done as _, HANDED_MS) == 0 {
            OVERFLOWED.store(true, Ordering::Release);
        }
    }
    HANDING.store(false, Ordering::Release);
}

/// The stack a thread keeps for its handlers once it overflowed: they run at
/// all then (with the system's page alone, the frame of the exception does
/// not fit and the process is gone with no word).
const OVERFLOW_ROOM: u32 = 16 << 10;

/// For this thread: [`OVERFLOW_ROOM`].
pub(crate) fn keep_overflow_room() {
    let mut room = OVERFLOW_ROOM;
    // SAFETY: a number in and out; a stack too small for it stays as it is.
    unsafe { windows_sys::Win32::System::Threading::SetThreadStackGuarantee(&mut room) };
}

/// Windows found its heap damaged: it ends the process after the vectored
/// handlers, without the filter.
const HEAP_CORRUPTION: i32 = 0xC000_0374_u32 as i32;

/// What the vectored handler reports as it happens.
const FATAL: [i32; 5] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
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
    // an instruction of the console's CPU this one lacks: emulated, the title goes on
    // SAFETY: the system passes valid exception pointers.
    if unsafe { (*(*info).ExceptionRecord).ExceptionCode } == EXCEPTION_ILLEGAL_INSTRUCTION {
        // SAFETY: the faulting thread's context, for the exception being dispatched.
        let r = unsafe { crate::console_insn::emulate(&mut *(*info).ContextRecord) };
        if r != 0 {
            return r;
        }
    }
    // SAFETY: the system passes valid exception pointers.
    if unsafe { emulate_amd_only(info) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: as above.
    let code = unsafe { (*(*info).ExceptionRecord).ExceptionCode };
    if code == EXCEPTION_STACK_OVERFLOW {
        // SAFETY: as above.
        unsafe { hand_over(info) };
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if code == HEAP_CORRUPTION {
        // Once: the report asks for memory of that heap itself.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::AcqRel) {
            // SAFETY: as above.
            unsafe { report("unhandled exception", info, true, None) };
        }
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: as above; the context is this thread's to change.
    if unsafe { crate::nullread::recover(&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    if code < 0 {
        own_filter();
    }
    if FATAL.contains(&code) {
        // SAFETY: as above.
        unsafe { report("first-chance exception", info, false, None) };
        // SAFETY: as above.
        if unsafe { writes_zero(&*(*info).ExceptionRecord) } && stacks_at_kill() {
            crate::stacks::dump_stacks();
        }
    }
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
    // SAFETY: forwarded from the caller.
    if OVERFLOWED.load(Ordering::Acquire) && unsafe { (*(*info).ExceptionRecord).ExceptionCode } == EXCEPTION_STACK_OVERFLOW {
        return; // recorded as it happened
    }
    // SAFETY: as above.
    unsafe { report("unhandled exception", info, true, None) };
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

/// `stack`: the bounds of the failing thread's, where it is not this one.
///
/// # Safety
/// See [`report_unhandled`].
unsafe fn report(what: &str, info: *const EXCEPTION_POINTERS, to_file: bool, stack: Option<(usize, usize)>) {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let code = record.ExceptionCode;
    let at = record.ExceptionAddress as usize;
    let p = record.ExceptionInformation;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION {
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
    } else if code == HEAP_CORRUPTION {
        " (memory of the heap was written over: by whom, the frames below need not say)".to_owned()
    } else if code == EXCEPTION_STACK_OVERFLOW {
        " (stack overflow)".to_owned()
    } else {
        String::new()
    };
    larp_core::logqueue::settle();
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
    let frames = match stack {
        None => unwind(*context),
        Some((low, high)) => {
            let mut frames = Vec::with_capacity(MAX_FRAMES);
            unwind_into(*context, low, high, &mut frames);
            frames
        }
    };
    for (i, &pc) in frames.iter().enumerate() {
        line(format!("  #{i:<2} {}", locate(pc as usize)));
    }
    if to_file {
        if let Some(file) = foreign(&frames) {
            line(format!("{FOREIGN_LINE}{file}"));
        }
        if let Some((file, offset)) = crate::nullread::file_of(at, context) {
            note_damaged_file(&file, offset);
        }
    }
    if let Some(file) = crate::nullread::file_at(at) {
        note_damaged_file(file, 0);
    }
    // A breakpoint is a title assertion. One of them fires on a pointer
    // read from the thread's static block (the texture-request job's lists
    // at +0x188 to +0x1C8): the words
    // there say how wide the write that spoiled it was.
    if code as u32 == 0x8000_0003 {
        if let Some(index) = crate::tls::title_tls_index() {
            let array: usize;
            // SAFETY: the thread's TLS array pointer, a plain load.
            unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
            // SAFETY: the array has the title's slot; its block, if the
            // thread has one, is larger than the words read.
            let block = if array == 0 { 0 } else { unsafe { ((array + index as usize * 8) as *const usize).read() } };
            if block != 0 {
                // SAFETY: as above.
                let words: Vec<String> =
                    (0x180..0x1D0).step_by(8).map(|at| format!("{:#x}", unsafe { ((block + at) as *const u64).read() })).collect();
                line(format!("  the title's thread-local block at {block:#x}, +0x180 to +0x1c8: {}", words.join(" ")));
                #[cfg(feature = "diagnostics")]
                line(crate::tls_watch::at_assertion(block));
            }
        }
    }
    if to_file {
        let said = pointed_to(context) + &damaged_files() + &title_output();
        eprint!("{said}");
        text.push_str(&said);
        append_to_log(&text);
    }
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
        (if x >= real_lo && x < real_hi { x - real_lo + buf_lo } else { x }) as u64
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
    let (path, base) = module_path(address)?;
    let name = path.rsplit('\\').next().unwrap_or(&path);
    Some(format!("{name}+{:#x}", address - base))
}

/// The file of the module with `address`, and where it is loaded.
fn module_path(address: usize) -> Option<(String, usize)> {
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
    Some((String::from_utf16_lossy(&path[..len as usize]), module as usize))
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

/// Ends that left no record, each made in a process of its own (this test
/// program started again for that one test).
#[cfg(test)]
mod end_tests {
    use super::*;

    const CHILD: &str = "LARP_TEST_ENDS";

    /// Runs `how` in a child that writes its records to a file: what it wrote.
    fn record_of(test: &str, how: impl FnOnce()) -> Option<String> {
        if let Some(file) = std::env::var_os(CHILD) {
            log_crashes_to(file.into());
            report_crashes();
            how();
            return None;
        }
        let file = std::env::temp_dir().join(format!("larp-end-{}-{}.log", std::process::id(), test.len()));
        let _ = std::fs::remove_file(&file);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("crash::end_tests::{test}"), "--nocapture", "--test-threads=1"])
            .env(CHILD, &file)
            .output()
            .unwrap();
        assert!(!out.status.success(), "it was to end badly");
        let text = std::fs::read_to_string(&file)
            .unwrap_or_else(|_| panic!("no record: {:?}\n{}", out.status, String::from_utf8_lossy(&out.stderr)));
        let _ = std::fs::remove_file(&file);
        Some(text)
    }

    #[inline(never)]
    fn deeper(n: u64) -> u64 {
        let here = std::hint::black_box([n; 64]);
        if n == u64::MAX { 0 } else { deeper(n + 1) + std::hint::black_box(here[(n % 64) as usize]) }
    }

    /// On a thread as the title makes its own, with no room of its own kept.
    #[test]
    fn a_stack_overflow_leaves_a_record() {
        unsafe extern "system" fn run(_: *mut std::ffi::c_void) -> u32 {
            keep_overflow_room();
            deeper(0) as u32
        }
        let text = record_of("a_stack_overflow_leaves_a_record", || {
            use windows_sys::Win32::System::Threading::{CreateThread, WaitForSingleObject};
            // SAFETY: a plain thread, waited for.
            unsafe {
                let t = CreateThread(std::ptr::null(), 256 << 10, Some(run), std::ptr::null(), 0, null_mut());
                WaitForSingleObject(t, 30_000);
            }
        });
        if let Some(text) = text {
            assert!(text.contains("0xc00000fd") && text.contains("stack overflow"), "{text}");
            assert_eq!(text.matches("unix time ").count(), 1, "{text}");
        }
    }

    #[test]
    fn a_damaged_heap_leaves_a_record() {
        let text = record_of("a_damaged_heap_leaves_a_record", || {
            use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapAlloc, HeapFree};
            // SAFETY: none: the same memory is given back twice, on purpose.
            unsafe {
                let at = HeapAlloc(GetProcessHeap(), 0, 4000);
                HeapFree(GetProcessHeap(), 0, at);
                HeapFree(GetProcessHeap(), 0, at);
            }
        });
        if let Some(text) = text {
            assert!(text.contains("0xc0000374"), "{text}");
            assert_eq!(text.matches("unix time ").count(), 1, "{text}");
        }
    }

    #[test]
    fn a_crash_is_recorded_though_a_mod_took_the_filter() {
        unsafe extern "system" fn quiet(_: *const EXCEPTION_POINTERS) -> i32 {
            std::process::exit(7)
        }
        let text = record_of("a_crash_is_recorded_though_a_mod_took_the_filter", || {
            // SAFETY: a filter that ends the process with no word, as some
            // mods' and overlays' do; then a read of nothing.
            unsafe {
                SetUnhandledExceptionFilter(Some(quiet));
                std::ptr::without_provenance::<u8>(8).read_volatile();
            }
        });
        if let Some(text) = text {
            assert!(text.contains("unhandled exception 0xc0000005"), "{text}");
        }
    }

    #[test]
    fn a_record_names_another_programs_file() {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let mod_file = std::env::temp_dir().join(format!("a-mod-{}.dll", std::process::id()));
        std::fs::copy(r"C:\Windows\System32\version.dll", &mod_file).unwrap();
        // SAFETY: a Windows DLL under another name, and one always loaded.
        let (other, windows) = unsafe { (LoadLibraryW(wide(mod_file.to_str().unwrap()).as_ptr()), GetModuleHandleW(wide("kernel32.dll").as_ptr())) };
        assert!(!other.is_null());
        let (other, windows) = (other as u64 + 0x1000, windows as u64 + 0x1000);
        let ours = foreign as *const () as u64;
        let name = mod_file.file_name().unwrap().to_str().unwrap();
        assert_eq!(foreign(&[windows, other, ours]).as_deref(), Some(name));
        assert_eq!(foreign(&[windows, ours, other]), None);
        assert_eq!(foreign(&[windows]), None);
    }

    #[test]
    fn a_record_shows_what_the_registers_point_to() {
        let words = [1u64, 2, 3, 4, 5, 6, 7, 0xABC];
        // SAFETY: a zeroed context is valid.
        let mut context: CONTEXT = unsafe { std::mem::zeroed() };
        context.Rcx = words.as_ptr() as u64;
        context.R12 = 0x300;
        assert_eq!(pointed_to(&context), "  at rcx: 0x1 0x2 0x3 0x4 0x5 0x6 0x7 0xabc\n");
    }

    #[test]
    fn a_record_names_the_damaged_game_files() {
        note_damaged_file(r"g:\.\data\ttdb\x.ttpf", 342_048);
        note_damaged_file(r"g:\levels.rpf", 5);
        note_damaged_file(r"g:\levels.rpf", 9);
        assert_eq!(damaged_files(), "  damaged game file: data\\ttdb\\x.ttpf (at 342048)\n  damaged game file: levels.rpf (at 5)\n");
    }
}

#[cfg(test)]
mod record_tests {
    /// The launcher and `larp run` (other builds' too) find a record by its first
    /// line's start and take what ended the run from the line after it.
    #[test]
    fn a_record_names_its_run_on_the_line_the_readers_know() {
        let mut out = Vec::new();
        super::write_record(&mut out, 100, ", LumeGX 1.0.12 (commit 0123456789ab), run r", ", card, driver 1.2", "larp: x\n  #0 y").unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let process = std::process::id();
        assert_eq!(lines[0], format!("unix time 100, process {process}, LumeGX 1.0.12 (commit 0123456789ab), run r, card, driver 1.2"));
        assert_eq!(lines[1..], ["larp: x", "  #0 y"]);
    }

    /// Threads that fail together each open the file and append their record.
    #[test]
    fn records_written_at_once_stay_whole() {
        const THREADS: usize = 8;
        const EACH: usize = 40;
        let file = std::env::temp_dir().join(format!("larp-records-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let text = |thread: usize| format!("larp: thread {thread}{}", format!("\n  #0 frame of {thread}").repeat(40));
        let start = std::sync::Barrier::new(THREADS);
        std::thread::scope(|s| {
            for thread in 0..THREADS {
                let (file, start) = (&file, &start);
                s.spawn(move || {
                    let text = text(thread);
                    start.wait();
                    for _ in 0..EACH {
                        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
                        super::write_record(&mut f, 100, ", LumeGX", ", card", &text).unwrap();
                    }
                });
            }
        });
        let all = std::fs::read_to_string(&file).unwrap();
        let _ = std::fs::remove_file(&file);
        let first = format!("unix time 100, process {}, LumeGX, card\n", std::process::id());
        let mut count = [0; THREADS];
        for record in all.split_inclusive(&first).skip(1) {
            let body = record.strip_suffix(&first).unwrap_or(record);
            let thread = (0..THREADS).find(|&t| body == format!("{}\n", text(t)));
            count[thread.unwrap_or_else(|| panic!("a mixed record: {body}"))] += 1;
        }
        assert_eq!(count, [EACH; THREADS]);
    }
}
