//! `LARP_DRAW_CALLS=1` (a diagnostic switch, nothing changes in what the layer does): what the
//! recording threads call in D3D12 per draw, dispatch and indirect execution, how long each
//! kind of call takes, and how often the state a draw sets is the state the list already had
//! (the layer skips the call) with the time the layer spent making that state before it found
//! it identical.
//!
//! Two tables, said every 10 s with the frame line (`report`):
//! - calls: for each D3D12 call kind, the calls a frame and the nanoseconds in them (two clock
//!   reads around the call: the clock's own cost is in the figure, some 25 ns a call);
//! - pieces: for each piece of draw state, the times it was needed a frame, how many of those
//!   were identical to the state the list already had (nothing was sent to D3D12), and the time
//!   the layer spent finding the value, split by identical and not (the part spent on the
//!   identical ones is work done again for nothing).

use std::sync::atomic::AtomicU64;
use std::time::Instant;

/// Whether `LARP_DRAW_CALLS=1`.
#[inline]
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DRAW_CALLS").is_ok_and(|v| v.trim() == "1"))
}

/// The D3D12 calls counted.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Call {
    Draw,
    DrawIndexed,
    Dispatch,
    ExecuteIndirect,
    SetPipeline,
    SetRootSignature,
    SetHeaps,
    RootTable,
    RootSrv,
    RootCbv,
    RootUav,
    RootConstants,
    VertexBuffers,
    IndexBuffer,
    Topology,
    Barrier,
    CopyDescriptors,
}

const CALLS: usize = Call::CopyDescriptors as usize + 1;
const CALL_NAMES: [&str; CALLS] = [
    "DrawInstanced",
    "DrawIndexedInstanced",
    "Dispatch",
    "ExecuteIndirect",
    "SetPipelineState",
    "Set*RootSignature",
    "SetDescriptorHeaps",
    "Set*RootDescriptorTable",
    "Set*RootShaderResourceView",
    "Set*RootConstantBufferView",
    "Set*RootUnorderedAccessView",
    "Set*Root32BitConstants",
    "IASetVertexBuffers",
    "IASetIndexBuffer",
    "IASetPrimitiveTopology",
    "ResourceBarrier",
    "CopyDescriptorsSimple",
];

/// Per call kind: calls at `2 * kind`, nanoseconds at `2 * kind + 1`; then per piece at
/// [`PIECE_AT`]` + 4 * piece`: needed, identical, nanoseconds finding it when identical, when
/// not. Each thread adds its own part in batches ([`HERE`], `crate::localsums`).
static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
const PIECE_AT: usize = 2 * CALLS;
const COUNTS_N: usize = PIECE_AT + 4 * PIECES;
thread_local! {
    static HERE: std::cell::RefCell<crate::localsums::Sums<COUNTS_N>> =
        const { std::cell::RefCell::new(crate::localsums::Sums::new(&COUNTS)) };
}

#[inline(always)]
fn add(at: usize, values: &[u64]) {
    let _ = HERE.try_with(|h| h.borrow_mut().add(at, values));
}

/// The calling thread's counts to the shared ones (`crate::list::flush_counters`).
pub(crate) fn flush() {
    if on() {
        let _ = HERE.try_with(|h| h.borrow_mut().flush());
    }
}

/// Runs `f`, a D3D12 call, counted and timed when [`on`].
#[inline(always)]
pub(crate) fn timed<R>(call: Call, f: impl FnOnce() -> R) -> R {
    crate::meshsteps::dcall(call as usize);
    if !on() {
        return f();
    }
    let started = Instant::now();
    let r = f();
    let ns = started.elapsed().as_nanos() as u64;
    add(2 * call as usize, &[1, ns]);
    r
}

/// The pieces of draw state.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Piece {
    /// Heaps, root signature and pipeline of a bind: identical when none was set.
    Head,
    /// The vertex and index buffers of a draw (`State::input_buffers`): identical when both stand.
    Inputs,
    /// The targets noted as used (`State::targets_used`): identical when skipped.
    Targets,
    /// A stage's table lists (`State::table_lists`): identical when the root table it set
    /// is the table the list had.
    Tables,
    /// Root views the stage reads (SRV, CBV, UAV): identical when the view set is the list's.
    Views,
    /// A stage's user data (root constants): identical when the block is the list's.
    Constants,
}

const PIECES: usize = Piece::Constants as usize + 1;
const PIECE_NAMES: [&str; PIECES] = [
    "heaps, root signature and pipeline of a bind",
    "vertex and index buffers (input_buffers)",
    "targets noted (targets_used)",
    "table lists (table_lists, then the root table set)",
    "root views (SRV, CBV, UAV)",
    "user data (root constants)",
];


/// The clock for a piece, if [`on`].
#[inline(always)]
pub(crate) fn start() -> Option<Instant> {
    on().then(Instant::now)
}

/// The nanoseconds since `started`, 0 without the clock.
#[inline(always)]
pub(crate) fn elapsed(started: Option<Instant>) -> u64 {
    started.map_or(0, |s| s.elapsed().as_nanos() as u64)
}

/// [`piece`] with the time given (`ns` from [`elapsed`]).
#[inline(always)]
pub(crate) fn piece_ns(piece: Piece, same: bool, ns: u64) {
    if !on() {
        return;
    }
    add_piece(piece, same, ns);
}

#[inline(always)]
fn add_piece(piece: Piece, same: bool, ns: u64) {
    let at = PIECE_AT + 4 * piece as usize;
    if same { add(at, &[1, 1, ns, 0]) } else { add(at, &[1, 0, 0, ns]) }
}

/// A piece was needed; `same` if it was what the list had; `started` from [`start`].
#[inline(always)]
pub(crate) fn piece(piece: Piece, same: bool, started: Option<Instant>) {
    let Some(started) = started else { return };
    let ns = started.elapsed().as_nanos() as u64;
    add_piece(piece, same, ns);
}

/// The two tables, per frame over `frames`.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    flush();
    let all = crate::localsums::take(&COUNTS);
    let calls: Vec<String> = (0..CALLS)
        .filter_map(|i| {
            let (n, ns) = (all[2 * i], all[2 * i + 1]);
            (n > 0).then(|| {
                format!(
                    "{} {:.0} a frame {:.2} ms a frame {:.2} us each",
                    CALL_NAMES[i],
                    n as f64 / frames,
                    ns as f64 / 1e6 / frames,
                    ns as f64 / 1e3 / n as f64
                )
            })
        })
        .collect();
    tracing::info!("D3D12 calls of the recording threads (LARP_DRAW_CALLS), all threads together: {}", calls.join("; "));
    let pieces: Vec<String> = (0..PIECES)
        .filter_map(|i| {
            let [n, same, ns_same, ns_other]: [u64; 4] = std::array::from_fn(|k| all[PIECE_AT + 4 * i + k]);
            (n > 0).then(|| {
                format!(
                    "{}: needed {:.0} a frame, identical {:.1}%, finding it {:.2} ms a frame when identical ({:.2} us each), {:.2} ms a frame when not ({:.2} us each)",
                    PIECE_NAMES[i],
                    n as f64 / frames,
                    same as f64 * 100.0 / n as f64,
                    ns_same as f64 / 1e6 / frames,
                    if same > 0 { ns_same as f64 / 1e3 / same as f64 } else { 0.0 },
                    ns_other as f64 / 1e6 / frames,
                    if n > same { ns_other as f64 / 1e3 / (n - same) as f64 } else { 0.0 },
                )
            })
        })
        .collect();
    tracing::info!("draw state pieces the layer finds again (LARP_DRAW_CALLS): {}", pieces.join("; "));
}
