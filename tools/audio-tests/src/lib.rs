//! Native tests of the actual HLE audio module, including its XMA decoder.
//! Only export registration, HRESULT constants, the diagnostic sleep, the
//! DSP/Opus count sources behind `health()`, and thread-policy tagging are
//! stand-ins. Audio scheduling, context memory, locks and codecs are unchanged.
#![allow(dead_code)]

#[cfg(windows)]
compile_error!("On Windows, run cargo test -p larp-hle modules::audio instead");

#[derive(Debug)]
pub struct HleExport {
    pub name: &'static str,
    pub address: usize,
}

#[derive(Debug)]
pub struct HleModule {
    pub name: &'static str,
    pub dlls: &'static [&'static str],
    pub exports: Vec<HleExport>,
}

mod export_shim {
    macro_rules! hle_export {
        ($f:ident) => {
            $crate::HleExport {
                name: stringify!($f),
                address: $f as *const () as usize,
            }
        };
    }
    pub(crate) use hle_export;
}
pub(crate) use export_shim::hle_export;

#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size);
        $(assert_eq!(::core::mem::offset_of!($t, $field), $offset);)*
    }};
}

pub mod xasync {
    pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
    pub const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
}

pub mod xgameruntime {
    pub type HRESULT = i32;
    pub const S_OK: i32 = 0;
}

// The optional timing probe is the only Windows API in this module on a
// non-Windows target. It does not participate in the audio tests.
#[cfg(feature = "diagnostics")]
extern crate self as windows_sys;
#[cfg(feature = "diagnostics")]
#[allow(non_snake_case)]
pub mod Win32 {
    pub mod System {
        pub mod Threading {
            pub unsafe fn Sleep(milliseconds: u32) {
                std::thread::sleep(std::time::Duration::from_millis(milliseconds.into()));
            }
        }
    }
}

// `audio::health()` drains the DSP and Opus counters; here they are zero.
// (Without these stand-ins the harness did not compile at all once
// `health()` and thread-policy tagging landed in the audio module.)
pub mod dsp {
    pub fn take_counts() -> (u64, f64, f64, u64) {
        (0, 0.0, 0.0, 0)
    }
}

pub mod apu {
    pub fn take_counts() -> (u64, f64, f64, u64) {
        (0, 0.0, 0.0, 0)
    }

    pub fn take_thread_counts() -> Vec<(u64, f64)> {
        Vec::new()
    }
}

// Thread-policy tagging is a Windows scheduling call in the real build.
extern crate self as larp_gpu;
pub mod threadpol {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Role {
        Xma,
        Opus,
    }

    pub fn tag(_role: Role) {}
}

#[path = "../../../crates/larp-hle/src/modules/audio.rs"]
mod audio;

// One existing ABI test references the main workspace module path.
pub mod modules {
    pub use crate::xasync;
}
