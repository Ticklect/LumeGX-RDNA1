//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU
//! ([`convolver`]), all but a block's own part of them ahead of the block, on
//! the layer's sound threads ([`super::sound`]): the command of the block
//! still completes when submitted.
//! Unsupported stream kinds, channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{Ordering, fence};
use std::sync::{Mutex, OnceLock};

use super::sound::Pool;
use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

mod convolver;
use convolver::{BLOCK, Convolver};
pub(super) use convolver::{Part, take_parts};
#[cfg(test)]
pub(super) use convolver::Echoes;

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

/// Whether mono convolutions are computed (`LARP_DSP_CONVOLVE=0`: their outputs are silence,
/// as before the DSP was computed; the speakers in the world, TVs and phone calls, go quiet).
/// An idea from the Gimzzy build (GPL-3.0), against crackling sound.
fn convolve_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_DSP_CONVOLVE").is_none_or(|v| v != "0"))
}

/// What the computed convolutions are scaled by on top of the title's own gains
/// (`LARP_DSP_GAIN`, 0 to 4; default 1): below 1 for loud TVs and phone calls that clip.
fn dsp_gain() -> f32 {
    static GAIN: OnceLock<f32> = OnceLock::new();
    *GAIN.get_or_init(|| {
        std::env::var("LARP_DSP_GAIN")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|g| g.is_finite())
            .map_or(1.0, |g| g.clamp(0.0, 4.0))
    })
}

/// Where the echoes are computed ahead; `None` with `LARP_ECHO_THREADS=0`: all of an echo is
/// computed in the title's call.
fn ahead() -> Option<&'static Pool> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_ECHO_THREADS").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "audio DSP: echoes are computed ahead on the sound threads (LARP_ECHO_THREADS)");
        on
    });
    on.then(super::sound::pool)
}

/// The reverb of a stream described so; `None` for one that is silence here.
fn convolver_of(desc: &StreamDesc) -> Option<Convolver> {
    let (kind, frames, channels, floats, ir) = (desc.kind, desc.frames, desc.channels, desc.ir_floats, desc.ir);
    if kind != CONVOLUTION || channels != 1 || frames != BLOCK as u32 || ir.is_null() {
        return None;
    }
    // SAFETY: not null, and the title's response has `ir_floats` floats.
    let made = Convolver::new(unsafe { std::slice::from_raw_parts(ir, floats as usize) }, ahead())?;
    tracing::debug!(partitions = made.partitions(), "audio DSP: a reverb stream");
    Some(made)
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    convolution: Option<Convolver>,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        }),
        // A silent response gives +0.0 for ever: such a stream takes the way of one without a
        // convolution, which fills with zeros, and keeps no history and transforms nothing.
        convolution: convolver_of(desc).filter(|c| !c.silent()),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on the CPU; unsupported modes write silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    larp_gpu::threadpol::tag(larp_gpu::threadpol::Role::TitleAudio);
    let started = std::time::Instant::now();
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    if !command.output.is_null() {
        if let Some(conv) = stream.convolution.as_mut()
            && !command.input.is_null()
            && convolve_on()
        {
            // The input is copied first: the title may give one buffer for both.
            // SAFETY: a mono stream of 1,024 frames: the title gives a block of each.
            let (input, output) = unsafe {
                (command.input.cast::<[f32; BLOCK]>().read_unaligned(), &mut *command.output.cast::<[f32; BLOCK]>())
            };
            let _flushed = super::audio::Flushed::new();
            let gain = dsp_gain();
            conv.process(&input, output, command.gains.map(|g| g * gain));
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    let status = &mut *stream.status;
    let next = status.submitted.wrapping_add(1);
    // SAFETY: the status block is read by title code on other threads; the
    // release fence ensures output samples are visible before `completed`.
    unsafe {
        std::ptr::write_volatile(&mut status.submitted, next);
        std::ptr::write_volatile(&mut status.result, S_OK);
        fence(Ordering::Release);
        std::ptr::write_volatile(&mut status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    let nanos = started.elapsed().as_nanos() as u64;
    DSP_CALLS.fetch_add(1, Ordering::Relaxed);
    DSP_NANOS.fetch_add(nanos, Ordering::Relaxed);
    DSP_MAX.fetch_max(nanos, Ordering::Relaxed);
    if nanos > 5_000_000 {
        DSP_LONG.fetch_add(1, Ordering::Relaxed);
    }
    S_OK
}

/// Commands run, the nanoseconds they took, the longest, and those over 5 ms,
/// since the last [`take_counts`] (the title treats a command that completes late as an overrun).
static DSP_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DSP_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DSP_MAX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DSP_LONG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The DSP's counts since the last call: commands, milliseconds in them, the
/// longest in milliseconds, those over 5 ms.
pub(crate) fn take_counts() -> (u64, f64, f64, u64) {
    (
        DSP_CALLS.swap(0, Ordering::Relaxed),
        DSP_NANOS.swap(0, Ordering::Relaxed) as f64 / 1e6,
        DSP_MAX.swap(0, Ordering::Relaxed) as f64 / 1e6,
        DSP_LONG.swap(0, Ordering::Relaxed),
    )
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::convolver::{MARKER, PARTITION};
    use super::*;

    fn make_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
        StreamDesc {
            kind,
            options: 0,
            frames,
            channels,
            ir_floats: ir.len() as u32,
            ir: if ir.is_empty() {
                std::ptr::null()
            } else {
                ir.as_ptr()
            },
        }
    }

    #[test]
    fn convolution_bin_scale_and_gain_ramp() {
        let mut ir = vec![0.0f32; PARTITION];
        ir[2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK as u32, 1, &ir);
        let mut conv = convolver_of(&desc).expect("mono 1024 convolution");

        let mut input = [0.0f32; BLOCK];
        input[0] = 1.0;
        let mut output = [0.0f32; BLOCK];

        conv.process(&input, &mut output, [0.25, 0.75]);

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK as f32);
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / PARTITION as f32).cos()
                    * (1.0 / BLOCK as f32)
                    * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: got {sample}, expected {expected}"
            );
        }
    }

    #[test]
    fn ir_sentinel_skips_final_partition() {
        let mut ir = vec![0.0f32; 2 * PARTITION];
        ir[PARTITION] = f32::from_bits(MARKER);
        ir[PARTITION + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK as u32, 1, &ir);
        let mut conv = convolver_of(&desc).expect("1 valid partition remains");
        assert_eq!(conv.partitions(), 1);

        let mut impulse = [0.0f32; BLOCK];
        impulse[0] = 1.0;
        let zeros = [0.0f32; BLOCK];
        let mut output = [1.0f32; BLOCK];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        let mut only_sentinel = vec![0.0f32; PARTITION];
        only_sentinel[0] = f32::from_bits(MARKER);
        let empty_desc = make_desc(CONVOLUTION, BLOCK as u32, 1, &only_sentinel);
        assert!(convolver_of(&empty_desc).is_none());
    }

    #[test]
    fn spectrum_ring_delays_by_partition() {
        let mut ir = vec![0.0f32; 2 * PARTITION];
        ir[PARTITION + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK as u32, 1, &ir);
        let mut conv = convolver_of(&desc).expect("2-partition convolution");

        let mut impulse = [0.0f32; BLOCK];
        impulse[0] = 1.0;
        let zeros = [0.0f32; BLOCK];
        let mut output = [0.0f32; BLOCK];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK + i) as f32;
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / PARTITION as f32).cos() * (1.0 / BLOCK as f32);
            assert!(
                (sample - expected).abs() < 1e-5,
                "delayed sample {i}: got {sample}, expected {expected}"
            );
        }

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        // A supported stream with a silent response is answered the same way. Negative zero, values
        // too small to hear, ones that are no number and a marker partition with bytes after it
        // are silence.
        let mut silent = vec![0.0; 4 * PARTITION];
        silent[1] = -0.0;
        silent[3] = 1e-30;
        silent[7] = f32::NAN;
        silent[19] = f32::INFINITY;
        silent[3 * PARTITION] = f32::from_bits(MARKER);
        silent[3 * PARTITION + 11] = 1.0;
        let mut late = silent.clone();
        late[2 * PARTITION + 4] = 1.0;
        assert!(!convolver_of(&make_desc(CONVOLUTION, BLOCK as u32, 1, &late)).unwrap().silent());
        for (kind, channels, response) in
            [(CONVOLUTION, 2, &[][..]), (2, 1, &[][..]), (CONVOLUTION, 1, silent.as_slice())]
        {
            let desc = make_desc(kind, BLOCK as u32, channels, response);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &desc, &mut status_ptr, &mut stream),
                S_OK
            );
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = BLOCK * channels as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output.iter().all(|s| s.to_bits() == 0));
            // SAFETY: the stream is live until its deactivation below.
            assert!(unsafe { &*stream }.convolution.is_none());

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}
