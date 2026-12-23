//! The stacks of our long-lived threads. Windows reserves a thread's stack
//! (2 MB for Rust's threads) but gives it memory page by page as it is first
//! used. With the commit gone it refuses the next page, and that is a stack
//! overflow that ends the game, in whichever thread first calls a little
//! deeper than ever before. So each such thread takes the depth it can be
//! expected to need at its start, once.

/// What a thread takes.
pub const TAKEN: usize = 256 << 10;

/// What stays free below it: the guard pages and the room kept for the report
/// of an overflow.
const MARGIN: usize = 64 << 10;

/// With less commit left than this nothing is taken: the refusal it is against
/// would come here.
const LEAST_LEFT: u64 = 64 << 20;

/// Called first by a thread of ours that lives as long as the game does: its
/// next [`TAKEN`] bytes of stack get their memory now. Not where the stack is
/// too small for that, nor with hardly any commit left. Whether it did.
#[cfg(windows)]
pub fn commit() -> bool {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: two out parameters.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let here = std::ptr::from_ref(&low) as usize;
    if here.saturating_sub(low) < TAKEN + MARGIN {
        return false;
    }
    // SAFETY: the size field is set as documented.
    let left = unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 { m.ullAvailPageFile } else { 0 }
    };
    if left < LEAST_LEFT {
        return false;
    }
    take();
    true
}

#[cfg(not(windows))]
pub fn commit() -> bool {
    false
}

/// A frame of that size: its prologue touches each page of it from the top
/// down, as the guard page asks (the compiler's own stack probe).
#[cfg(windows)]
#[inline(never)]
fn take() {
    let mut room = std::mem::MaybeUninit::<[u8; TAKEN]>::uninit();
    std::hint::black_box(room.as_mut_ptr());
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, VirtualQuery};
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;

    /// Bytes of the calling thread's stack that have memory below this frame, in one piece, and what is reserved.
    #[inline(never)]
    fn depth() -> (usize, usize) {
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: plain queries of this thread's stack.
        unsafe {
            GetCurrentThreadStackLimits(&mut low, &mut high);
            let here = std::ptr::from_ref(&low) as usize;
            let mut page = here & !4095;
            loop {
                let mut m: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                VirtualQuery((page - 4096) as _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>());
                if m.State != MEM_COMMIT || m.Protect & PAGE_GUARD != 0 {
                    break;
                }
                page -= 4096;
            }
            (here - page, high - low)
        }
    }

    #[test]
    fn a_threads_next_pages_have_their_memory() {
        let (before, did, after, reserved) = std::thread::spawn(|| {
            let before = depth().0;
            let did = commit();
            let (after, reserved) = depth();
            (before, did, after, reserved)
        })
        .join()
        .unwrap();
        assert!(did);
        assert!(before < TAKEN / 2, "{before}");
        assert!(after >= TAKEN - (16 << 10), "{after}");
        // What the module's text says of Rust's threads (RUST_MIN_STACK aside).
        assert!(reserved >= 2 << 20 || std::env::var_os("RUST_MIN_STACK").is_some(), "{reserved}");
    }

    #[test]
    fn a_small_stack_is_left_alone() {
        let did = std::thread::Builder::new().stack_size(256 << 10).spawn(commit).unwrap().join().unwrap();
        assert!(!did);
    }
}
