//! Calls into upscaler libraries that can throw.
//!
//! NGX's core and XeSS are C functions, but what is behind them is C++, often
//! not theirs: HelixSR in NGX's place, OptiScaler in the place of either. When
//! the PC has no memory left it throws out of the call, nothing above catches
//! it, and the game ends. Here such a call is a refused one, and the next
//! frame asks again.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

unsafe extern "C" {
    /// `d3d12ma/thrown.cpp`.
    fn larp_guarded_call(
        call: usize,
        a: *const c_void,
        b: *const c_void,
        c: *const c_void,
        d: *const c_void,
        error: u32,
        thrown: *mut u32,
    ) -> u32;
}

/// Times it happened; the first [`SAID`] are said.
static THROWN: AtomicU32 = AtomicU32::new(0);
const SAID: u32 = 8;

/// `call(arguments)`, a C++ exception out of it given back as `error`.
///
/// # Safety
/// `call` is a C function of at most four arguments, each an integer or a
/// pointer (one not used is ignored), giving back 32 bits.
pub(crate) unsafe fn guarded(what: &str, call: usize, arguments: [*const c_void; 4], error: u32) -> u32 {
    let mut thrown = 0;
    let [a, b, c, d] = arguments;
    // SAFETY: the caller's.
    let result = unsafe { larp_guarded_call(call, a, b, c, d, error, &mut thrown) };
    if thrown != 0 && THROWN.fetch_add(1, Relaxed) < SAID {
        tracing::warn!(
            exception = format_args!("{thrown:#010x}"),
            "upscaler: {what} failed with an exception of the library's own (most often no memory left); taken as a \
             refusal, the picture keeps what it had (the first {SAID} are said)"
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn larp_guarded_throws(code: *mut c_void, _: *mut c_void, _: *mut c_void, _: *mut c_void) -> u32;
    }

    unsafe extern "C" fn sum(a: usize, b: i32, c: usize, d: usize) -> u32 {
        (a + b as usize + c + d) as u32
    }

    #[test]
    fn an_exception_out_of_an_upscaler_is_a_refusal() {
        let n = |v: usize| v as *const c_void;
        let gcc = 0x2047_4343u32;
        // SAFETY: functions of four such arguments.
        unsafe {
            assert_eq!(guarded("a sum", sum as *const () as usize, [n(1), n(2), n(3), n(4)], 99), 10);
            let throws = larp_guarded_throws as *const () as usize;
            assert_eq!(guarded("MSVC's", throws, [n(0); 4], 99), 99);
            assert_eq!(guarded("GCC's", throws, [(&raw const gcc).cast(), n(0), n(0), n(0)], 98), 98);
        }
    }
}
