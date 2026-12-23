//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out,
//! and its sample-rate converter (Opus decoded then converted, or float PCM
//! converted), driven by a pitch that ramps toward a target.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. The commands run on threads of ours ([`decoders`]), as the console's
//! decoder works beside the title's processor; a result is "pending" until its
//! command has run, and results come out in the order of the commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds (`XApuProcessType`).
const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options: signal the connection's event when the result is ready;
/// give out converted frames without waiting for a whole output; (with a
/// reset) reset the decoder only.
const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
/// Connect options.
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    /// `XApuProcessType`, and the frames of each converted output.
    process: u32,
    chunk: usize,
    /// The streams, each behind a lock of its own: held while one of its commands runs, so that
    /// the title's calls, which take only the queue's, never wait for a packet to be decoded.
    streams: Vec<Mutex<Option<Stream>>>,
    /// Commands handed to a decoder thread and not finished: the connection outlives them.
    running: AtomicU32,
    state: Mutex<State>,
}

struct State {
    /// Commands whose results are not yet dequeued, per stream.
    queued: Vec<u32>,
    /// The decoder thread each stream's commands go to, chosen when its
    /// first command is queued and kept for the connection's life: a
    /// stream's commands must run in order on one thread, and choosing
    /// again after a deactivate could let a later activate overtake it
    /// on another thread. `None` until first queued (or with no threads).
    thread: Vec<Option<usize>>,
    /// Streams assigned to each decoder thread, for choosing the next.
    assigned: Vec<usize>,
    /// One per command not yet dequeued, in the order of the commands.
    results: VecDeque<Slot>,
    /// How many at the front of `results` are there to be taken.
    ready: usize,
    commands: u32,
    dequeued: u32,
}

/// The place of a command's result.
struct Slot {
    result: Option<ApuResult>,
    /// The title asked for the connection's event with it.
    signal: bool,
}

impl State {
    /// Command number `n`'s result is there. True if the title is to be woken: a command it asked
    /// the event for can now be taken, with all before it. (A later command that finishes first
    /// wakes nobody: the title would find the ones before it pending and might not wait again.)
    fn done(&mut self, n: u32, result: ApuResult) -> bool {
        let at = n.wrapping_sub(self.dequeued) as usize;
        if let Some(slot) = self.results.get_mut(at) {
            slot.result = Some(result);
        }
        let mut wake = false;
        while let Some(slot) = self.results.get(self.ready)
            && slot.result.is_some()
        {
            wake |= slot.signal;
            self.ready += 1;
        }
        wake
    }
}

/// A command as it was queued.
enum Command {
    Activate { channels: u32, start_pitch: f32 },
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

/// A command on its way to a decoder thread, and its number.
struct Job {
    connection: *const Connection,
    id: CommandId,
    command: Command,
    n: u32,
}

// SAFETY: `XApuDisconnect` frees the connection only once none of its commands runs, and a
// command's pointers are into the connection's memory.
unsafe impl Send for Job {}

/// The decoder threads: 2 to 4 by the processor, at the priority of the title's audio, which
/// waits for them. None with `LARP_OPUS_THREADS=0`: a command then runs in the title's call.
///
/// The title queues packets from its one mixer thread, which has the sound of the next few
/// milliseconds to finish: decoded there they take a large part of it (up to 415 ms of a second
/// on a Xeon E5-2680 v4, clancy-larp's measurement; the idea of the threads is ReVIctory's).
/// Below the highest priority they were kept from a small processor by the frame's own threads,
/// and the sound crackled (vodka 0.5.1). That history is why this change does not demote them
/// or cut their count: the count comes from the audio budget
/// (`larp_gpu::threadpol::audio_budget`, the same 2-4 by usable processors as before, now
/// counted in the recorder room beside the XMA decoder) and their priority stays highest.
/// Any demotion is an A/B with underrun counting, never a blind change.
fn decoders() -> &'static [Sender<Job>] {
    static THREADS: OnceLock<Vec<Sender<Job>>> = OnceLock::new();
    THREADS.get_or_init(|| {
        if std::env::var("LARP_OPUS_THREADS").is_ok_and(|v| v.trim() == "0") {
            tracing::info!(
                "audio decoder: packets are decoded in the title's calls (LARP_OPUS_THREADS=0)"
            );
            return Vec::new();
        }
        let count = larp_gpu::threadpol::audio_budget().opus_threads;
        let threads: Vec<_> = (0..count).filter_map(decoder).collect();
        tracing::info!(
            threads = threads.len(),
            "audio decoder: packets are decoded on threads of ours"
        );
        threads
    })
}

fn decoder(i: usize) -> Option<Sender<Job>> {
    let (send, jobs) = channel::<Job>();
    let started = std::thread::Builder::new()
        .name(format!("larp-opus-{i}"))
        .spawn(move || {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
            };
            // SAFETY: this thread's own pseudo handle.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            larp_gpu::threadpol::tag(larp_gpu::threadpol::Role::Opus);
            let _flushed = super::audio::Flushed::new();
            for job in jobs {
                finish(&job, Some(i));
            }
        });
    match started {
        Ok(_) => Some(send),
        Err(e) => {
            tracing::warn!(error = %e, "audio decoder: a decoder thread could not be started");
            None
        }
    }
}

/// Runs a command, gives out its result and wakes the title if it is to be. Ends with the
/// command counted off: nothing of the connection is touched after.
fn finish(job: &Job, thread: Option<usize>) {
    // SAFETY: see `Job`.
    let connection = unsafe { &*job.connection };
    let result = execute(connection, &job.id, &job.command, thread);
    let wake = lock(connection).done(job.n, result);
    // Not under the lock: the thread woken takes it at once.
    if wake && !connection.event.is_null() {
        // SAFETY: the connection's event, closed only once nothing runs.
        unsafe { SetEvent(connection.event) };
    }
    connection.running.fetch_sub(1, Ordering::Release);
}

/// The decoder thread with the fewest streams assigned to it; the first
/// such thread, so streams queued in order spread round-robin as the old
/// modulo spread them, and only clustered stream numbers differ.
fn choose_thread(assigned: &[usize]) -> usize {
    assigned
        .iter()
        .enumerate()
        .min_by_key(|&(_, &count)| count)
        .map_or(0, |(thread, _)| thread)
}

/// Packets decoded, the microseconds they took, the longest, and the times the title asked for a
/// result still being made, since the last [`take_counts`].
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The same first three counts per decoder thread (at most four, the
/// budget's cap), so an imbalance between threads is visible in the
/// health line instead of hidden in the total.
static THREAD_COUNTS: [[AtomicU64; 3]; 4] = [const { [const { AtomicU64::new(0) }; 3] }; 4];

/// The decoder's counts since the last call: packets, milliseconds in them, the longest in
/// milliseconds, and the times the title came too early for a result.
pub(super) fn take_counts() -> (u64, f64, f64, u64) {
    let [packets, micros, longest, early] =
        std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    (packets, micros as f64 / 1e3, longest as f64 / 1e3, early)
}

/// Per-thread packet counts and decode milliseconds since the last call,
/// for the health line: `(packets, ms)` per thread that decoded any.
pub(super) fn take_thread_counts() -> Vec<(u64, f64)> {
    THREAD_COUNTS
        .iter()
        .map(|counts| {
            let packets = counts[0].swap(0, Ordering::Relaxed);
            let micros = counts[1].swap(0, Ordering::Relaxed);
            counts[2].swap(0, Ordering::Relaxed);
            (packets, micros as f64 / 1e3)
        })
        .filter(|&(packets, _)| packets > 0)
        .collect()
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // Converted outputs come in one of these sizes; decoding alone has none.
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        process: input.process,
        chunk: input.frames_per_output as usize,
        streams: (0..streams).map(|_| Mutex::new(None)).collect(),
        running: AtomicU32::new(0),
        state: Mutex::new(State {
            queued: vec![0; streams],
            thread: vec![None; streams],
            assigned: Vec::new(),
            results: VecDeque::new(),
            ready: 0,
            commands: 0,
            dequeued: 0,
        }),
    });
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // Commands still on a decoder thread use the connection: waited for, and if they never end it
    // is kept rather than freed under them.
    // SAFETY: made by `XApuConnect`, not disconnected yet.
    let running = unsafe { &(*handle).running };
    let waited = std::time::Instant::now();
    while running.load(Ordering::Acquire) != 0 {
        if waited.elapsed().as_secs() >= 5 {
            tracing::warn!("audio decoder: disconnected with commands still running; its memory is kept");
            return S_OK;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let connection = unsafe { Box::from_raw(handle) };
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let stream = id.stream as usize;
    if stream >= connection.streams.len() {
        return INVALID_STREAM;
    }
    let command = match id.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            Command::Activate { channels: activate.channels, start_pitch: activate.start_pitch }
        }
        DEACTIVATE => Command::Deactivate,
        RESET => Command::Reset,
        NOTIFY => Command::Notify,
        // SAFETY: a process command is this struct.
        PROCESS => Command::Process(unsafe { command.cast::<Process>().read_unaligned() }),
        _ => return INVALID_COMMAND,
    };
    let threads = decoders();
    let mut state = lock(connection);
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let n = state.commands;
    state.queued[stream] += 1;
    state.commands = n.wrapping_add(1);
    state.results.push_back(Slot {
        result: None,
        signal: id.options & SIGNAL != 0,
    });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    connection.running.fetch_add(1, Ordering::Relaxed);
    let job = Job {
        connection: std::ptr::from_ref(connection),
        id,
        command,
        n,
    };
    // All of a stream's commands go to one thread, sent under the queue's lock: they run in the
    // order they were queued. Which thread is the least loaded when the
    // stream is first queued, not `stream % threads`: streams 0, 2, 4 on
    // two threads all landed on thread 0 under the modulo, leaving one
    // highest-priority thread with a long queue while the other idled,
    // and results must still come out in command order.
    let assigned = if threads.is_empty() {
        None
    } else {
        if state.assigned.len() != threads.len() {
            state.assigned.resize(threads.len(), 0);
        }
        Some(match state.thread[stream] {
            Some(thread) => thread,
            None => {
                let chosen = choose_thread(&state.assigned);
                state.assigned[chosen] += 1;
                state.thread[stream] = Some(chosen);
                chosen
            }
        })
    };
    let left = match assigned.and_then(|t| threads.get(t)) {
        Some(thread) => thread.send(job).err().map(|e| e.0),
        None => Some(job),
    };
    drop(state);
    if let Some(job) = left {
        finish(&job, assigned);
    }
    S_OK
}

/// Runs one command on its stream; its result.
fn execute(
    connection: &Connection,
    id: &CommandId,
    command: &Command,
    thread: Option<usize>,
) -> ApuResult {
    thread_local! {
        /// Room for a packet's frames, kept from one to the next.
        static PCM: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mut result = ApuResult {
        id: *id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    };
    let stream = id.stream as usize;
    let mut slot = connection.streams[stream].lock().unwrap_or_else(|e| e.into_inner());
    match command {
        &Command::Activate { channels, start_pitch } => {
            tracing::debug!(stream, channels, process = connection.process, "audio stream activated");
            result.error = if slot.is_some() {
                ALREADY_ACTIVE
            } else {
                match Stream::new(connection.process, channels, start_pitch) {
                    Some(s) => {
                        *slot = Some(s);
                        S_OK
                    }
                    None => {
                        tracing::warn!(stream, channels, process = connection.process, "audio decoder: a stream of these channels is not taken");
                        E_INVALIDARG
                    }
                }
            };
        }
        Command::Deactivate => {
            *slot = None;
            #[cfg(feature = "diagnostics")]
            opus_log(connection, stream, None);
        }
        Command::Reset => {
            if let Some(s) = slot.as_mut() {
                s.reset(id.options & RESET_DECODER != 0);
            }
        }
        Command::Notify => {}
        Command::Process(command) => {
            let started = std::time::Instant::now();
            PCM.with_borrow_mut(|pcm| match slot.as_mut() {
                Some(Stream { decoder: Some(d), converter: None }) => process(d, connection.options, command, &mut result, pcm),
                Some(s) => s.convert(connection, command, &mut result, pcm),
                None => result.error = INVALID_STREAM,
            });
            let micros = started.elapsed().as_micros() as u64;
            COUNTS[0].fetch_add(1, Ordering::Relaxed);
            COUNTS[1].fetch_add(micros, Ordering::Relaxed);
            COUNTS[2].fetch_max(micros, Ordering::Relaxed);
            if let Some(thread) = thread.filter(|&t| t < THREAD_COUNTS.len()) {
                THREAD_COUNTS[thread][0].fetch_add(1, Ordering::Relaxed);
                THREAD_COUNTS[thread][1].fetch_add(micros, Ordering::Relaxed);
                THREAD_COUNTS[thread][2].fetch_max(micros, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            opus_log(connection, stream, Some(result.frames));
        }
    }
    report(id, connection.process, &result);
    result
}

/// The first commands of each outcome are logged (CodeFloe #243: music silent while voices and
/// effects play, with nothing in the log): the first packet decoded, and the first 16 refused
/// with what they were.
fn report(id: &CommandId, process: u32, result: &ApuResult) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let (kind, stream, error) = (id.kind, id.stream, result.error);
    let (frames, bytes, input) = (result.frames, result.input_length, result.input);
    if error == S_OK {
        if kind == PROCESS && frames > 0 && !DECODED.swap(true, Ordering::Relaxed) {
            tracing::info!(process, frames, bytes, "audio decoder: first packet decoded");
        }
        return;
    }
    if REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
        return;
    }
    let head: Vec<u8> = if input.is_null() || bytes == 0 {
        Vec::new()
    } else {
        // SAFETY: the title's input in its connection memory, as decoded above.
        unsafe { std::slice::from_raw_parts(input, (bytes as usize).min(8)) }.to_vec()
    };
    tracing::warn!(
        kind,
        stream,
        process,
        error = format_args!("{error:#x}"),
        bytes,
        head = format_args!("{head:02x?}"),
        "audio decoder: command refused (the first 16 are logged)"
    );
}

/// An active stream: its Opus decoder (decoding kinds) and its converter
/// (converting kinds).
struct Stream {
    decoder: Option<OpusDecoder>,
    converter: Option<Converter>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(OpusDecoder::new(48_000, channels).ok()?),
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream { decoder, converter })
    }

    /// Back to as activated: the decoder and the converter, or with
    /// `XApuCommandOptions::Decoder` the decoder only.
    fn reset(&mut self, decoder_only: bool) {
        if let Some(d) = &mut self.decoder {
            let _ = d.reset_state();
        }
        if let Some(c) = &mut self.converter
            && !decoder_only
        {
            c.reset();
        }
    }

    /// One command of a converting kind: its frames (an Opus packet decoded,
    /// from `first_frame` on and at most `frame_count`, or the title's float
    /// PCM) go into the converter, and a whole output of converted frames
    /// comes out once there is one (all there is, with `Flush`).
    /// With no input there is nothing to decode (an empty packet would be taken for a lost one and
    /// made up): only what was converted before comes out.
    fn convert(&mut self, connection: &Connection, command: &Process, result: &mut ApuResult, pcm: &mut Vec<f32>) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if output.is_null() || (input.is_null() && input_length > 0) {
            result.error = E_INVALIDARG;
            return;
        }
        let bytes = if input_length == 0 {
            &[]
        } else {
            // SAFETY: the title's input in its connection memory, not null.
            unsafe { std::slice::from_raw_parts(input, input_length as usize) }
        };
        let unconverted_before = converter.input.len() / channels;
        match &mut self.decoder {
            Some(_) if bytes.is_empty() => {}
            Some(decoder) => {
                pcm.resize(MAX_FRAMES * channels, 0.0);
                let Ok(decoded) = decoder.decode(bytes, MAX_FRAMES, pcm) else {
                    result.error = BAD_PACKET;
                    return;
                };
                let first = (command.first_frame as usize).min(decoded);
                let count = (decoded - first).min(command.frame_count as usize);
                converter.input.extend_from_slice(&pcm[first * channels..(first + count) * channels]);
            }
            None => {
                let samples = bytes.as_chunks::<4>().0;
                let count = samples.len() / channels;
                let at = |i: usize| f32::from_le_bytes(samples[i]);
                if connection.options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                    converter.input.extend((0..count).flat_map(|i| [at(i), at(count + i)]));
                } else {
                    converter.input.extend((0..count * channels).map(at));
                }
            }
        }
        let frames = converter.input.len() / channels - unconverted_before;
        let used = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = used.min(unconverted_before + frames);

        let chunk = connection.chunk;
        let deinterleaved = connection.options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let ready = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if ready >= chunk {
            chunk
        } else if flush {
            ready
        } else {
            0
        };
        // Room: a deinterleaved output has its second channel at `chunk`.
        let room = output_length as usize / 4;
        give = give.min(if deinterleaved {
            room.saturating_sub(chunk).min(chunk)
        } else {
            room / channels
        });
        // SAFETY: inside the title's output buffer of `output_length` bytes
        // (checked against `room` above), written as bytes: it need not be
        // aligned.
        let write = |at: usize, v: f32| unsafe {
            output
                .add(at * 4)
                .cast::<[u8; 4]>()
                .write_unaligned(v.to_le_bytes())
        };
        if deinterleaved {
            // Stereo frames split into two channel planes of `chunk`.
            let mut frame = 0;
            let mut samples = converter.output.drain(..give * channels);
            while let (Some(left), Some(right)) = (samples.next(), samples.next()) {
                write(frame, left);
                write(frame + chunk, right);
                frame += 1;
            }
        } else {
            for (i, v) in converter.output.drain(..give * channels).enumerate() {
                write(i, v);
            }
        }
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
        // As u16s: converted frames kept, input frames converted by this
        // command, an internal value, input frames kept unconverted.
        let kept = (converter.input.len() / channels) as u64;
        result.state_data = (left as u64).min(0xffff) | (used_here as u64).min(0xffff) << 16 | kept.min(0xffff) << 48;
    }
}

/// `XApuStateOptions`.
const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

/// The pitches the converter takes (1/8 to 8/1).
const PITCHES: std::ops::RangeInclusive<f32> = 0.125..=8.0;

/// A stream's sample-rate converter: `pitch` input frames per output frame,
/// read between neighbouring input frames (linear), the pitch moving toward
/// each command's target by its ramp rate per output frame.
struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    /// Input frames not used up yet (interleaved), and where in them the
    /// next output frame is read.
    input: Vec<f32>,
    pos: f64,
    /// Converted frames not given out yet (interleaved).
    output: VecDeque<f32>,
}

impl Converter {
    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = if start_pitch.is_finite() { start_pitch.clamp(*PITCHES.start(), *PITCHES.end()) } else { 1.0 };
        Converter { channels, start_pitch, pitch: start_pitch, input: Vec::new(), pos: 0.0, output: VecDeque::new() }
    }

    fn reset(&mut self) {
        *self = Converter::new(self.channels, self.start_pitch);
    }

    /// Converts as far as the input reaches (an output frame needs the
    /// input frame after its position); the input frames used up.
    // shortcut: linear interpolation, not the hardware's filter.
    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let frames = self.input.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { self.pitch };
        let ramp = ramp.abs();
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (self.input[i * channels + c], self.input[(i + 1) * channels + c]);
                self.output.push_back(a + (b - a) * t);
            }
            self.pos += f64::from(self.pitch);
            // No ramp: straight to the target.
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let used = (self.pos as usize).min(frames);
        self.input.drain(..used * channels);
        self.pos -= used as f64;
        used
    }
}

/// `LARP_VOICE_LOG=<ms>`: every `ms`, a line per active stream with the
/// frames decoded for it since it was activated (`None`: deactivated).
#[cfg(feature = "diagnostics")]
fn opus_log(connection: *const Connection, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(ms) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let key = (connection as usize, stream);
    let Some(frames) = frames else {
        log.1.remove(&key);
        return;
    };
    *log.1.entry(key).or_default() += u64::from(frames);
    if log.0.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(decoder: &mut OpusDecoder, options: u32, command: &Process, result: &mut ApuResult, pcm: &mut Vec<f32>) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    pcm.resize(MAX_FRAMES * channels, 0.0);
    let decoded = match decoder.decode(packet, MAX_FRAMES, pcm) {
        Ok(n) => n,
        Err(_) => {
            result.error = BAD_PACKET;
            return;
        }
    };
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &pcm[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let mut state = lock(unsafe { &*handle });
    if state.ready == 0 {
        if !state.results.is_empty() {
            COUNTS[3].fetch_add(1, Ordering::Relaxed);
        }
        return PENDING_RESULTS;
    }
    state.ready -= 1;
    let Some(result) = state.results.pop_front().and_then(|s| s.result) else {
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    state.ready as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn streams_go_to_the_least_loaded_decoder_thread() {
        // Streams queued in order spread round-robin, as the modulo did.
        let mut assigned = vec![0; 2];
        let spread: Vec<usize> = (0..6)
            .map(|_| {
                let chosen = choose_thread(&assigned);
                assigned[chosen] += 1;
                chosen
            })
            .collect();
        assert_eq!(spread, [0, 1, 0, 1, 0, 1]);
        // Clustered stream numbers (0, 2, 4 -- all thread 0 under the
        // modulo on two threads) balance instead.
        assert_eq!(choose_thread(&[1, 0]), 1);
        assert_eq!(choose_thread(&[2, 1]), 1);
        assert_eq!(choose_thread(&[0, 0, 0, 0]), 0);
        assert_eq!(choose_thread(&[3, 3, 2, 3]), 2);
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        // Pitch 1: the input as it is (behind by the one frame it needs).
        let mut c = Converter::new(1, 1.0);
        c.input.extend((0..100).map(|i| i as f32));
        assert_eq!(c.run(1.0, 0.0), 99);
        assert_eq!(
            c.output.iter().copied().collect::<Vec<_>>(),
            (0..99).map(|i| i as f32).collect::<Vec<_>>()
        );
        // Pitch 2: every other frame; half as many.
        let mut c = Converter::new(2, 2.0);
        c.input
            .extend((0..200).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(2.0, 0.0);
        assert_eq!(c.output.len() / 2, 100);
        assert_eq!((c.output[2], c.output[3]), (2.0, -2.0));
        // Pitch 0.5: between frames, twice as many.
        let mut c = Converter::new(1, 0.5);
        c.input.extend([0.0, 1.0, 2.0]);
        c.run(0.5, 0.0);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5]);
        // A ramp moves the pitch by its rate per output frame, up to the target.
        let mut c = Converter::new(1, 1.0);
        c.input.extend(std::iter::repeat_n(0.0, 50));
        c.run(1.5, 0.01);
        assert!((c.pitch - 1.4).abs() < 0.02 || c.pitch == 1.5, "{}", c.pitch);
        c.input.extend(std::iter::repeat_n(0.0, 500));
        c.run(1.5, 0.01);
        assert_eq!(c.pitch, 1.5);
        // Pitches outside 1/8 to 8 are taken to the nearest.
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: chunk, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        (handle, output.memory.cast())
    }

    /// Waits until every command queued has run.
    fn settle(handle: *mut Connection) {
        let begun = std::time::Instant::now();
        // SAFETY: a connection from `XApuConnect`.
        while unsafe { &*handle }.running.load(Ordering::Acquire) != 0 {
            assert!(begun.elapsed().as_secs() < 20, "the decoder threads do not finish");
            std::thread::yield_now();
        }
    }

    /// The order of results is the order of commands, and the event comes with the last one that
    /// can be taken, not with one that overtook others.
    #[test]
    fn results_wait_for_the_ones_before_them() {
        let of = |n: u32| ApuResult {
            id: id(PROCESS, n),
            ..blank()
        };
        let mut s = State {
            queued: vec![0; 3],
            thread: vec![None; 3],
            assigned: Vec::new(),
            results: VecDeque::new(),
            ready: 0,
            commands: 3,
            dequeued: 0,
        };
        s.results.extend([false, false, true].map(|signal| Slot {
            result: None,
            signal,
        }));
        assert!(!s.done(2, of(2)), "the last one first: nothing to take yet");
        assert_eq!(s.ready, 0);
        assert!(
            !s.done(0, of(0)),
            "the event was not asked for with this one"
        );
        assert_eq!(s.ready, 1);
        assert!(
            s.done(1, of(1)),
            "now the one it was asked for can be taken"
        );
        assert_eq!(s.ready, 3);
        // Numbers go on past where they wrap.
        let mut s = State {
            queued: vec![0; 1],
            thread: vec![None; 1],
            assigned: Vec::new(),
            results: VecDeque::new(),
            ready: 0,
            commands: 1,
            dequeued: u32::MAX,
        };
        s.results.extend([true, true].map(|signal| Slot {
            result: None,
            signal,
        }));
        assert!(!s.done(0, of(0)) && s.done(u32::MAX, of(0)) && s.ready == 2);
    }

    fn blank() -> ApuResult {
        // SAFETY: plain data, null pointers.
        unsafe { std::mem::zeroed() }
    }

    /// Many streams at once, each packet's frames as one decoder alone makes them, in order.
    #[test]
    fn streams_side_by_side_decode_as_one_alone() {
        const STREAMS: usize = 24;
        const PACKETS: usize = 12;
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: STREAMS as u32,
            commands_per_stream: 16,
            memory: 0x100_0000,
            frames_per_output: 0,
            options: RESULT_EVENT,
        };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();
        let packets: Vec<Vec<Vec<u8>>> = (0..STREAMS)
            .map(|s| {
                let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
                (0..PACKETS)
                    .map(|p| {
                        let tone: Vec<f32> = (0..960)
                            .map(|i| {
                                ((p * 960 + i) as f32
                                    * (200.0 + 37.0 * s as f32)
                                    * std::f32::consts::TAU
                                    / 48_000.0)
                                    .sin()
                                    * 0.4
                            })
                            .collect();
                        let mut packet = vec![0u8; 1500];
                        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
                        packet.truncate(n);
                        packet
                    })
                    .collect()
            })
            .collect();
        let place = |s: usize, p: usize| base.wrapping_add((s * PACKETS + p) * 0x2000);
        for s in 0..STREAMS {
            let start = activate(s as u32, 1, 1.0);
            assert_eq!(XApuEnqueueCommand(handle, (&raw const start).cast(), std::ptr::null_mut()), S_OK);
        }
        for p in 0..PACKETS {
            for s in 0..STREAMS {
                let packet = &packets[s][p];
                // SAFETY: inside the connection memory.
                unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), place(s, p), packet.len()) };
                let last = p + 1 == PACKETS && s + 1 == STREAMS;
                let command = Process {
                    id: CommandId { options: if last { SIGNAL } else { 0 }, ..id(PROCESS, s as u32) },
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count: 960,
                    input_length: packet.len() as u32,
                    input: place(s, p),
                    output_length: 960 * 4,
                    output: place(s, p).wrapping_add(0x800),
                };
                assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()), S_OK);
            }
        }
        // As a title may: one wait for the last, then every result is there.
        // SAFETY: the connection's event.
        let waited = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(output.result_event, 20_000) };
        assert_eq!(waited, 0, "the event was set");
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()) as usize, STREAMS * (PACKETS + 1));
        for i in 0..STREAMS * (PACKETS + 1) {
            let mut result = blank();
            assert_eq!(XApuDequeueResult(handle, &mut result), S_OK);
            let (kind, stream, error, frames) = (result.id.kind, result.id.stream as usize, result.error, result.frames);
            assert_eq!((stream, error), (i % STREAMS, S_OK));
            assert_eq!((kind, frames), if i < STREAMS { (ACTIVATE, 0) } else { (PROCESS, 960) });
        }
        for s in 0..STREAMS {
            let mut alone = OpusDecoder::new(48_000, 1).unwrap();
            for p in 0..PACKETS {
                let mut want = vec![0f32; MAX_FRAMES];
                assert_eq!(alone.decode(&packets[s][p], MAX_FRAMES, &mut want).unwrap(), 960);
                // SAFETY: the decoder wrote 960 frames there.
                let got = unsafe { std::slice::from_raw_parts(place(s, p).wrapping_add(0x800).cast::<f32>(), 960) };
                // The threads flush numbers under 1e-38 to 0; nothing else may differ.
                assert!(got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-30), "stream {s} packet {p}");
            }
        }
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// Disconnected with commands on their way: they end first.
    #[test]
    fn a_disconnect_waits_for_what_runs() {
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&[0.1; 960], 960, &mut packet).unwrap();
        for _ in 0..50 {
            let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
            let start = activate(0, 1, 1.0);
            assert_eq!(XApuEnqueueCommand(handle, (&raw const start).cast(), std::ptr::null_mut()), S_OK);
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            for _ in 0..3 {
                let command = Process {
                    id: id(PROCESS, 0),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count: 960,
                    input_length: n as u32,
                    input: base,
                    output_length: 480 * 4,
                    output: base.wrapping_add(0x1_0000),
                };
                assert_eq!(XApuEnqueueCommand(handle, (&raw const command).cast(), std::ptr::null_mut()), S_OK);
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// An empty command gives out what is left and makes up no sound of its own.
    #[test]
    fn an_empty_command_decodes_nothing() {
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&[0.2; 960], 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(0, 1, 1.0);
        run(handle, (&raw const start).cast());
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let mut command = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        assert_eq!({ run(handle, (&raw const command).cast()).frames }, 480);
        // The title's flush at a sound's end: no input, not even a place for one.
        (command.input, command.input_length, command.id.options) = (std::ptr::null(), 0, FLUSH);
        let result = run(handle, (&raw const command).cast());
        assert_eq!(({ result.error }, { result.frames }), (S_OK, 479), "959 of the 960 frames convert, 480 are out");
        let result = run(handle, (&raw const command).cast());
        assert_eq!(({ result.error }, { result.frames }), (S_OK, 0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    fn run(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
        settle(handle);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    /// Float PCM converted at pitch 1 comes out in whole outputs of the
    /// connection's size, the rest kept; `Flush` gives out what there is.
    #[test]
    fn pcm_converts_in_whole_outputs() {
        // A converting kind needs an output size; decoding alone has none.
        let bad = ConnectInput { process: CONVERT_PCM, streams: 1, commands_per_stream: 1, memory: 0x1000, frames_per_output: 300, options: 0 };
        let mut out = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut h = std::ptr::null_mut();
        assert_eq!(XApuConnect(&bad, &mut out, &mut h), E_INVALIDARG);

        for deinterleaved in [false, true] {
            let options = if deinterleaved { DEINTERLEAVED_OUTPUT } else { 0 };
            let (handle, base) = connect(CONVERT_PCM, 256, options);
            let start = activate(0, 2, 1.0);
            let error = run(handle, (&raw const start).cast()).error;
            assert_eq!(error, S_OK);
            // 200 stereo frames: left counts up, right down.
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            // 199 converted: less than an output, kept.
            let first = run(handle, (&raw const command).cast());
            let (error, given, state, data) = (first.error, first.frames, first.state, first.state_data);
            assert_eq!((error, given, state & NEED_MORE_INPUT), (S_OK, 0, NEED_MORE_INPUT));
            assert_eq!(data & 0xffff, 199, "converted and kept");
            // 399 converted: one output of 256 frames, 143 kept.
            let second = run(handle, (&raw const command).cast());
            let (given, state, data) = (second.frames, second.state, second.state_data);
            assert_eq!((given, state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(data & 0xffff, 143);
            // SAFETY: the output just written.
            let pcm = unsafe {
                std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512)
            };
            let frame = |i: usize| {
                if deinterleaved {
                    (pcm[i], pcm[256 + i])
                } else {
                    (pcm[2 * i], pcm[2 * i + 1])
                }
            };
            for i in [0, 1, 199, 200, 255] {
                assert_eq!(
                    frame(i),
                    ((i % 200) as f32, -((i % 200) as f32)),
                    "frame {i}"
                );
            }
            // Flush: the 143 kept (and what this command adds) at once.
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(handle, (&raw const command).cast());
            let given = flushed.frames;
            assert_eq!(given, 143);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// Opus decoded and converted at pitch 2: half the frames, in outputs.
    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(1, 1, 2.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // 960 frames at pitch 2: 480 out, one whole output.
        let result = run(handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );
        settle(handle);

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        settle(handle);
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        settle(handle);
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
        settle(handle);
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
        settle(handle);
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
        settle(handle);
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }
}
