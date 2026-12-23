//! The title's own file reads (`ReadFile`), as against those it gives to its storage queue.
//!
//! The title reads the heads of its packed files and small pieces of them with two functions that
//! try a failed read again without an end: title+0x3142E0 (`while (!ReadFile(..));`) and
//! title+0x314200 (a millisecond between tries; it gives up at an invalid handle, a wrong
//! parameter and the end of the file only). The first of its callers, title+0x313FC0, holds the
//! lock of all packed files meanwhile. So a read that Windows refuses each time stops that thread
//! for good, soon every thread that needs a packed file, and then the frame: a freeze with nothing
//! in the log, ended by the title's watchdog. Windows does refuse the same read each time:
//! - a large one while the PC is short of memory (`ERROR_NO_SYSTEM_RESOURCES`: the pages of the
//!   whole destination are locked at once). The storage queue's reads are split then
//!   (`dstorage.rs` `read_whole`); these were not;
//! - one into a page that is read-only by us or not mapped at the moment (`ERROR_NOACCESS`,
//!   `ERROR_INVALID_USER_BUFFER`): the kernel's write does not fault into our handlers.
//!
//! Such a read is done again here in small pieces into memory of ours, and copied in like the
//! title's own writes. What still fails is said in the log with its error.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{
    ERROR_COMMITMENT_LIMIT, ERROR_HANDLE_EOF, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_INVALID_USER_BUFFER,
    ERROR_IO_PENDING, ERROR_NO_SYSTEM_RESOURCES, ERROR_NOACCESS, ERROR_NOT_ENOUGH_MEMORY, ERROR_NOT_ENOUGH_QUOTA,
    ERROR_WORKING_SET_QUOTA, GetLastError, SetLastError,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_BEGIN, FILE_CURRENT, SetFilePointerEx};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

use super::files::host;

type Read = extern "system" fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32;

/// Windows' own function; for tests, `LARP_TEST_READ_REFUSED=<bytes>` has it refuse every read of
/// more than so many bytes for lack of memory, as a PC at its limit does.
fn windows_read(file: *mut c_void, buffer: *mut u8, len: u32, read: *mut u32, overlapped: *mut c_void) -> i32 {
    static MOST: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("LARP_TEST_READ_REFUSED").ok()?.trim().parse().ok());
    if most.is_some_and(|most| len > most) {
        // SAFETY: plain call.
        unsafe { SetLastError(ERROR_NO_SYSTEM_RESOURCES) };
        return 0;
    }
    host!("kernel32.dll", "ReadFile": Read)(file, buffer, len, read, overlapped)
}

/// Whether a read may do with a smaller piece or another destination.
fn refused(error: u32) -> bool {
    matches!(
        error,
        ERROR_NO_SYSTEM_RESOURCES
            | ERROR_NOACCESS
            | ERROR_INVALID_USER_BUFFER
            | ERROR_NOT_ENOUGH_MEMORY
            | ERROR_NOT_ENOUGH_QUOTA
            | ERROR_WORKING_SET_QUOTA
            | ERROR_COMMITMENT_LIMIT
    )
}

/// What the memory of ours holds, at most: a piece of a read.
const PIECE: usize = 64 << 10;

#[repr(C, align(4096))]
struct Pages([u8; PIECE]);

/// Made before memory is short, and used by one thread at a time: a read that needs it has been
/// refused already and may wait its turn. (Files opened past the cache want whole pages.)
static BESIDE: std::sync::Mutex<Pages> = std::sync::Mutex::new(Pages([0; PIECE]));

/// The title's `ReadFile`.
pub(super) fn read(file: *mut c_void, buffer: *mut u8, len: u32, read: *mut u32, overlapped: *mut c_void) -> i32 {
    let _noted = larp_gpu::title_file_read(len as usize);
    // SAFETY: the title's arguments, as it gives them to Windows.
    let (done, error) = unsafe { read_with(windows_read, file, buffer, len, read, overlapped.cast()) };
    // SAFETY: plain call. (The title reads the read's own error.)
    unsafe { SetLastError(error) };
    done
}

/// # Safety
/// As `ReadFile`'s.
unsafe fn read_with(
    windows: impl Fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32,
    file: *mut c_void,
    buffer: *mut u8,
    len: u32,
    read: *mut u32,
    overlapped: *mut OVERLAPPED,
) -> (i32, u32) {
    // Opened before the read; the consumers of the bytes are told once they are in, whether the
    // read succeeded or failed (part may be written). No mapping is held still meanwhile: a slow
    // disk would hold up every thread that maps memory, and a page that is not there for the
    // moment only sends the read the other way.
    larp_gpu::kernel_write_begins(buffer as usize, len as usize);
    let done = windows(file, buffer, len, read, overlapped.cast());
    // SAFETY: plain call.
    let mut error = unsafe { GetLastError() };
    // An overlapped read still under way gets its bytes later, and nothing here sees it end: its
    // consumers are told now, before the bytes are in. The title's callers read synchronously, so
    // any such read says that premise is wrong (said with their count, at each power of two).
    if done == 0 && error == ERROR_IO_PENDING {
        static PENDING: AtomicU64 = AtomicU64::new(0);
        let n = PENDING.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::warn!(
                n,
                len,
                buffer = format_args!("{:#x}", buffer as usize),
                "ReadFile: an overlapped read into title memory completes later; its consumers are told before its bytes are in"
            );
        }
    }
    larp_gpu::kernel_wrote(buffer as usize, len as usize);
    // (The errors title+0x314200 ends at; title+0x3142E0, which gives no place, ends at none.)
    let ends = matches!(error, ERROR_HANDLE_EOF | ERROR_INVALID_HANDLE | ERROR_INVALID_PARAMETER);
    if done != 0 || error == ERROR_IO_PENDING || ends && !overlapped.is_null() {
        return (done, error);
    }
    if refused(error) {
        // SAFETY: the caller's contract.
        match unsafe { read_beside(&windows, file, buffer, len as usize, overlapped) } {
            Ok(n) => {
                static BESIDES: AtomicU64 = AtomicU64::new(0);
                let nth = BESIDES.fetch_add(1, Ordering::Relaxed) + 1;
                if nth <= 4 || nth.is_power_of_two() {
                    tracing::debug!(nth, len, error, "ReadFile: refused by Windows; read in pieces instead");
                }
                if !read.is_null() {
                    // SAFETY: the title's place for the count.
                    unsafe { read.write(n as u32) };
                }
                return (1, 0);
            }
            Err(e) => error = e,
        }
    }
    static FAILED: AtomicU64 = AtomicU64::new(0);
    let nth = FAILED.fetch_add(1, Ordering::Relaxed) + 1;
    if nth <= 4 || nth.is_power_of_two() {
        // SAFETY: the title's, live for the call.
        let offset = unsafe { overlapped.as_ref().map(place) };
        tracing::error!(
            nth,
            len,
            offset,
            file = name(file),
            error = %std::io::Error::from_raw_os_error(error as i32),
            "ReadFile: a read of the game's files failed; the game tries it again without an end, and stands still if it \
             goes on (check the drive the game is on)"
        );
    }
    if overlapped.is_null() {
        // The title tries again at once; the processor is for whoever can end what stops the read.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    (0, error)
}

/// The offset an overlapped read is for.
fn place(at: &OVERLAPPED) -> u64 {
    // SAFETY: plain numbers either way.
    let at = unsafe { at.Anonymous.Anonymous };
    u64::from(at.OffsetHigh) << 32 | u64::from(at.Offset)
}

/// The name of `file`, without the folders it is in.
fn name(file: *mut c_void) -> String {
    let mut path = [0u16; 1024];
    // SAFETY: room for as many characters as said; a handle that is none gives 0.
    let n = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW(file, path.as_mut_ptr(), path.len() as u32, 0)
    };
    let path = String::from_utf16_lossy(path.get(..n as usize).unwrap_or(&[]));
    path.rsplit('\\').next().unwrap_or("").to_owned()
}

/// Reads `len` bytes of `file` into memory of ours, piece by piece, and copies them to `buffer`:
/// the bytes read, or the error of a piece that is refused at its smallest too.
///
/// # Safety
/// As `ReadFile`'s.
unsafe fn read_beside(
    windows: &impl Fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32,
    file: *mut c_void,
    buffer: *mut u8,
    len: usize,
    overlapped: *mut OVERLAPPED,
) -> Result<usize, u32> {
    // SAFETY: plain call.
    let last = || unsafe { GetLastError() };
    let mut from = 0i64;
    // SAFETY: the title's, live for the call; else a file's own position.
    match unsafe { overlapped.as_ref() } {
        Some(at) => from = place(at) as i64,
        None if unsafe { SetFilePointerEx(file, 0, &mut from, FILE_CURRENT) } == 0 => return Err(last()),
        None => {}
    }
    let mut beside = BESIDE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut done, mut most, mut tries) = (0, PIECE, 0);
    while done < len {
        let want = (len - done).min(most);
        let at = (from as u64).wrapping_add(done as u64);
        let mut place = OVERLAPPED::default();
        place.Anonymous.Anonymous.Offset = at as u32;
        place.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
        let mut n = 0u32;
        let mut ok = windows(file, beside.0.as_mut_ptr(), want as u32, &mut n, (&raw mut place).cast());
        if ok == 0 && last() == ERROR_IO_PENDING {
            // SAFETY: the read just begun, waited for before `place` and the memory go.
            ok = unsafe { GetOverlappedResult(file, &place, &mut n, 1) };
        }
        if ok == 0 {
            match last() {
                ERROR_HANDLE_EOF if done != 0 || overlapped.is_null() => break,
                // Memory may come free in a moment.
                error if refused(error) && tries < 50 => {
                    most = (want / 2).next_multiple_of(4096).min(most).max(4096);
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                error => return Err(error),
            }
        }
        let n = (n as usize).min(want);
        larp_gpu::kernel_write_begins(buffer as usize + done, n);
        // SAFETY: the title's buffer holds `len` bytes, and `done + n` is at most that.
        unsafe { std::ptr::copy_nonoverlapping(beside.0.as_ptr(), buffer.add(done), n) };
        larp_gpu::kernel_wrote(buffer as usize + done, n);
        done += n;
        if n < want {
            break;
        }
    }
    drop(beside);
    // SAFETY: as above.
    unsafe {
        match overlapped.as_mut() {
            Some(at) => (at.Internal, at.InternalHigh) = (0, done),
            // (A read at a place moves the file's own position too.)
            None => _ = SetFilePointerEx(file, from + done as i64, std::ptr::null_mut(), FILE_BEGIN),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;

    fn file(name: &str, bytes: &[u8]) -> (std::path::PathBuf, std::fs::File) {
        let path = std::env::temp_dir().join(format!("larp-titleread-{name}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        (path, file)
    }

    /// title+0x3142E0, with an end after so many tries.
    fn title_loop(read: impl Fn(&mut u32) -> i32) -> Option<u32> {
        let mut n = 0;
        (0..1000).any(|_| read(&mut n) != 0).then_some(n)
    }

    #[test]
    fn a_read_too_large_for_the_memory_there_is_comes_in_pieces() {
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 256) as u8).collect();
        let (path, file) = file("large", &bytes);
        let short = |f, b, len: u32, n, o| {
            if len > 20_000 {
                // SAFETY: plain call.
                unsafe { SetLastError(ERROR_NO_SYSTEM_RESOURCES) };
                return 0;
            }
            windows_read(f, b, len, n, o)
        };
        let h = file.as_raw_handle();
        let mut out = vec![0u8; bytes.len() + 5];
        let to = out.as_mut_ptr();
        // Windows alone: refused for good, as the title's loop met it.
        assert_eq!(title_loop(|n| short(h, to, 200_000, n, std::ptr::null_mut())), None);
        // SAFETY: a live file and room for what is asked.
        let through = |to, len| title_loop(|n| unsafe { read_with(short, h, to, len, n, std::ptr::null_mut()) }.0);
        assert_eq!(through(to, 200_000), Some(200_000));
        // From where the last one ended, to the end of the file.
        // SAFETY: within `out`.
        assert_eq!(through(unsafe { to.add(200_000) }, 100_005), Some(100_000));
        assert_eq!(through(to, 30_000), Some(0), "at the end");
        assert!(out[..bytes.len()] == bytes);
        // At a place (title+0x314200).
        let mut at = OVERLAPPED::default();
        at.Anonymous.Anonymous.Offset = 1000;
        let mut n = 0;
        // SAFETY: as above.
        assert_eq!(unsafe { read_with(short, h, to, 100_000, &mut n, &mut at) }.0, 1);
        assert!(n == 100_000 && out[..100_000] == bytes[1000..101_000]);
        at.Anonymous.Anonymous.Offset = 300_000;
        // SAFETY: as above.
        assert_eq!(unsafe { read_with(short, h, to, 100_000, &mut n, &mut at) }, (0, ERROR_HANDLE_EOF));
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    /// A page made read-only again just before each read, as our guard over a page's other views
    /// does it: the kernel's write fails each time, the copy faults into the handler and goes in.
    #[test]
    fn a_read_into_a_guarded_page_goes_in() {
        use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
        use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
        };
        static PAGE: AtomicU64 = AtomicU64::new(0);
        fn protect(protection: u32) {
            let mut old = 0;
            // SAFETY: the page made below.
            unsafe { VirtualProtect(PAGE.load(Ordering::Relaxed) as *const _, 4096, protection, &mut old) };
        }
        unsafe extern "system" fn guard(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the exception being dispatched.
            let r = unsafe { &*(*info).ExceptionRecord };
            let page = PAGE.load(Ordering::Relaxed) as usize;
            if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                && (page..page + 4096).contains(&r.ExceptionInformation[1])
            {
                protect(PAGE_READWRITE);
                return -1;
            }
            0
        }
        let (path, file) = file("guarded", &[7; 4096]);
        // SAFETY: fresh memory; the handler above.
        let page = unsafe {
            AddVectoredExceptionHandler(0, Some(guard));
            VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>()
        };
        PAGE.store(page as u64, Ordering::Relaxed);
        let guarded = |f, b, len, n, o| {
            protect(PAGE_READONLY);
            windows_read(f, b, len, n, o)
        };
        let h = file.as_raw_handle();
        assert_eq!(title_loop(|n| guarded(h, page, 4096, n, std::ptr::null_mut())), None, "Windows alone");
        // SAFETY: a live file and a page.
        assert_eq!(title_loop(|n| unsafe { read_with(guarded, h, page, 4096, n, std::ptr::null_mut()) }.0), Some(4096));
        // SAFETY: the page made above.
        assert_eq!(unsafe { std::slice::from_raw_parts(page, 4096) }, [7; 4096]);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }
}
