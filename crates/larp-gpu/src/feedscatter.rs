//! The fed heap's copies of one send as one pass on the card
//! (`LARP_FEED_SCATTER=1`): in place of one `CopyBufferRegion` per
//! announcement (some 4,000 a frame in ~9 sends on the portable path, most
//! of them tens of bytes apart), a table of runs (destination offset,
//! source offset, bytes) goes into upload memory and a compute program
//! writes each run's bytes from the staged upload memory into the fed
//! heap's card buffer: one dispatch per batch and source buffer.
//!
//! What it keeps of the copies' contract (`crate::heapfeed`,
//! `Host::copy_send_refs`):
//! - Only the bytes the copies write are written. A run's edge dword that
//!   it covers in part is written with two atomics over its bytes alone, so
//!   a neighbour's bytes and a gap's (the card's own writes, bytes never
//!   announced) stay as they are.
//! - Order: the copies are cut into batches as the copy queue's runs are
//!   ([`crate::host::plan_copy_runs`]: a copy all of whose bytes later
//!   ones write is left out; a copy that writes a byte an earlier copy of
//!   the batch writes begins the next batch). Within a batch no two runs
//!   share a byte; between batches a UAV barrier. The pass goes into the
//!   list of the sends ahead of the submission (`Host::ahead_list`), which
//!   runs on the graphics queue before every list of the submission, and a
//!   compute submission goes behind it as behind the layer's other sends.
//! - Memory: the table is cut from upload memory of its own
//!   (`crate::staging`), used again once the submission has finished; the
//!   sources are the feed's staged pieces, kept as before.
//! - Where the program or the table's memory cannot be had, the copies go
//!   as before (the caller's fallback).

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::staging::{Made, Staging};

/// One copy of a send: from `offset` of source buffer `source` (an index
/// the caller gives its buffers), `len` bytes to `at` of the card buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Copy {
    pub(crate) source: usize,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

/// One dispatch: table entries `[first, first + groups)`, read from source
/// `source`; `barrier`: a UAV barrier before it (it begins a batch after
/// the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dispatch {
    pub(crate) first: u32,
    pub(crate) groups: u32,
    pub(crate) source: usize,
    pub(crate) barrier: bool,
}

/// A send's table (destination byte, source byte, bytes, 0) and dispatches.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) table: Vec<[u32; 4]>,
    pub(crate) dispatches: Vec<Dispatch>,
    /// Batches (a UAV barrier between two).
    pub(crate) batches: usize,
    pub(crate) bytes: u64,
}

/// A run's bytes a group of the program writes at most: a run longer is
/// cut, at destination offsets on four bytes, so that no two pieces share
/// a dword.
const CHUNK: u64 = 1024;
/// Groups a dispatch takes at most.
const MOST_GROUPS: usize = 65_535;

/// The table and dispatches for `copies`, in the order they were taken.
/// `None` where an offset does not fit the table's 32 bits (the caller
/// sends the copies as before).
pub(crate) fn plan(copies: &[Copy]) -> Option<Plan> {
    let live: Vec<&Copy> = copies.iter().filter(|c| c.len > 0).collect();
    let mut out = Plan::default();
    if live.is_empty() {
        return Some(out);
    }
    for c in &live {
        let fits = |a: u64| a.checked_add(c.len).is_some_and(|e| e <= u64::from(u32::MAX));
        if !fits(c.at) || !fits(c.offset) {
            return None;
        }
    }
    let (batches, _) = crate::host::plan_copy_runs(live.len(), true, |i| (0, live[i].at, live[i].len));
    for (b, batch) in batches.iter().enumerate() {
        let mut order: Vec<usize> = batch.clone();
        order.sort_unstable_by_key(|&i| (live[i].source, live[i].at));
        let mut first_of_batch = true;
        let mut i = 0;
        while i < order.len() {
            let source = live[order[i]].source;
            let start = out.table.len();
            // This source's runs, those that continue one another joined.
            let mut cur: Option<Copy> = None;
            while i < order.len() && live[order[i]].source == source {
                let c = *live[order[i]];
                cur = match cur {
                    Some(p) if p.at + p.len == c.at && p.offset + p.len == c.offset => Some(Copy { len: p.len + c.len, ..p }),
                    Some(p) => {
                        push_run(&mut out.table, p);
                        Some(c)
                    }
                    None => Some(c),
                };
                i += 1;
            }
            if let Some(p) = cur {
                push_run(&mut out.table, p);
            }
            let mut at = start;
            while at < out.table.len() {
                let groups = (out.table.len() - at).min(MOST_GROUPS);
                out.dispatches.push(Dispatch {
                    first: at as u32,
                    groups: groups as u32,
                    source,
                    barrier: b > 0 && first_of_batch,
                });
                first_of_batch = false;
                at += groups;
            }
        }
    }
    out.batches = batches.len();
    out.bytes = out.table.iter().map(|r| u64::from(r[2])).sum();
    Some(out)
}

/// `run` into `table`, cut into pieces of about [`CHUNK`] bytes at
/// destination offsets on four bytes.
fn push_run(table: &mut Vec<[u32; 4]>, run: Copy) {
    let (mut at, mut offset, end) = (run.at, run.offset, run.at + run.len);
    while end - at > CHUNK {
        let cut = (at + CHUNK) & !3;
        let n = cut - at;
        table.push([at as u32, offset as u32, n as u32, 0]);
        at = cut;
        offset += n;
    }
    table.push([at as u32, offset as u32, (end - at) as u32, 0]);
}

/// The program: a group of 64 threads per run, a thread per destination
/// dword in turn. A dword the run covers whole is stored; one it covers in
/// part gets its bytes alone (an `and` that clears them, an `or` that sets
/// them: two runs of a batch share no byte, so the atomics of two runs on
/// one dword commute). Sources are read by dwords, a byte at a time.
pub(crate) const SCATTER: &str = r#"
cbuffer Batch : register(b0) { uint first; };
StructuredBuffer<uint4> runs : register(t0);
StructuredBuffer<uint> src : register(t1);
RWStructuredBuffer<uint> dst : register(u0);

uint src_byte(uint s) { return (src[s >> 2] >> ((s & 3) * 8)) & 0xFF; }

[numthreads(64, 1, 1)]
void main(uint3 g : SV_GroupID, uint3 t : SV_GroupThreadID) {
    uint4 r = runs[first + g.x];
    uint d0 = r.x, s0 = r.y, n = r.z;
    uint end = d0 + n;
    uint last = (end + 3) >> 2;
    for (uint w = (d0 >> 2) + t.x; w < last; w += 64) {
        uint base = w << 2;
        uint lo = max(base, d0);
        uint hi = min(base + 4, end);
        uint value = 0;
        uint mask = 0;
        if (lo == base && hi == base + 4 && ((s0 + (base - d0)) & 3) == 0) {
            dst[w] = src[(s0 + (base - d0)) >> 2];
            continue;
        }
        for (uint b = lo; b < hi; b++) {
            uint sh = (b - base) * 8;
            value |= src_byte(s0 + (b - d0)) << sh;
            mask |= 0xFFu << sh;
        }
        if (mask == 0xFFFFFFFFu) {
            dst[w] = value;
        } else {
            uint was;
            InterlockedAnd(dst[w], ~mask, was);
            InterlockedOr(dst[w], value, was);
        }
    }
}
"#;

/// The program's pipeline and root signature (one constant, the table, the
/// source, the card buffer).
struct Pipe {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pipe {}
unsafe impl Sync for Pipe {}

fn pipe() -> Option<&'static Pipe> {
    static PIPE: OnceLock<Option<Pipe>> = OnceLock::new();
    PIPE.get_or_init(|| {
        let made = make_pipe();
        match &made {
            Ok(_) => tracing::info!("the fed heap's copies: one pass on the card per send (LARP_FEED_SCATTER)"),
            Err(e) => tracing::warn!(error = %e, "the fed heap's scatter: no pipeline; the copies go as before"),
        }
        made.ok()
    })
    .as_ref()
}

fn make_pipe() -> windows::core::Result<Pipe> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let host = crate::host::host().ok_or_else(windows::core::Error::empty)?;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers are ours.
    let compiled = unsafe {
        D3DCompile(
            SCATTER.as_ptr().cast(),
            SCATTER.len(),
            windows::core::s!("fed heap scatter"),
            None,
            None,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
            tracing::warn!("the fed heap's scatter: its program did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = crate::host::root_signature_from_params(
        &host.device,
        &[
            crate::host::root_param_constants(0, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ],
    )?;
    // SAFETY: the blob's own bytes; a live root signature.
    let pso = unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })?
    };
    Ok(Pipe { root, pso })
}

/// Upload memory for the tables.
static TABLES: Mutex<Staging> = Mutex::new(Staging::new("upload memory of the fed heap's scatter tables", |_, _| {}));

/// The table of `plan` in upload memory taken by submission `number`:
/// (buffer, offset). Memory is made with the lock let go.
fn table_memory(plan: &Plan, number: u64) -> Option<(ID3D12Resource, u64)> {
    let bytes = (plan.table.len() * 16) as u64;
    let mut made: Option<Made> = None;
    loop {
        let mut tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
        match tables.cut_from(bytes, &mut made) {
            Ok(piece) => {
                // SAFETY: the piece's mapping holds `bytes` bytes.
                unsafe { std::ptr::copy_nonoverlapping(plan.table.as_ptr().cast::<u8>(), piece.data, bytes as usize) };
                tables.taken(piece.arena, number);
                let idle = tables.trim_now();
                drop(tables);
                crate::staging::let_go(idle);
                drop(made);
                if piece.arena.is_none() {
                    // A buffer of its own: kept until the submission has finished.
                    crate::host::retire(piece.buffer.clone());
                }
                return Some((piece.buffer, piece.offset));
            }
            Err(want) => {
                drop(tables);
                drop(made.take());
                made = Some(want.make()?);
            }
        }
    }
}

/// What records `plan` into an open direct list, each time it is called: the
/// table goes into upload memory taken by submission `number`, `sources[i]`
/// is source `i`, `dst` the card buffer (unordered access allowed). `None`
/// where the pipeline or the table's memory cannot be had.
pub(crate) fn prepared(
    number: u64,
    dst: &ID3D12Resource,
    sources: &[&ID3D12Resource],
    plan: Plan,
) -> Option<crate::aheadlist::Scatter> {
    if plan.dispatches.is_empty() {
        return Some(Box::new(|_| ()));
    }
    let pipe = pipe()?;
    let (table, offset) = table_memory(&plan, number)?;
    crate::submitwork::add(crate::submitwork::SCATTER_SENDS, 1);
    crate::submitwork::add(crate::submitwork::SCATTER_RUNS, plan.table.len() as u64);
    crate::submitwork::add(crate::submitwork::SCATTER_BYTES, plan.bytes);
    crate::submitwork::add(crate::submitwork::SCATTER_DISPATCHES, plan.dispatches.len() as u64);
    // SAFETY: live buffers the caller keeps until submission `number` has
    // finished (the table: its arena, or retired above).
    let (table_at, dst_at, sources) = unsafe {
        (
            table.GetGPUVirtualAddress() + offset,
            dst.GetGPUVirtualAddress(),
            sources.iter().map(|s| s.GetGPUVirtualAddress()).collect::<Vec<u64>>(),
        )
    };
    let dispatches = plan.dispatches;
    Some(Box::new(move |list| {
        // SAFETY: an open list; the buffers as above.
        unsafe {
            list.SetComputeRootSignature(&pipe.root);
            list.SetPipelineState(&pipe.pso);
            list.SetComputeRootShaderResourceView(1, table_at);
            list.SetComputeRootUnorderedAccessView(3, dst_at);
            let uav = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
            let mut source = usize::MAX;
            for d in &dispatches {
                if d.barrier {
                    list.ResourceBarrier(&[uav.clone()]);
                }
                if d.source != source {
                    source = d.source;
                    list.SetComputeRootShaderResourceView(2, sources[source]);
                }
                list.SetComputeRoot32BitConstants(0, 1, (&d.first as *const u32).cast(), 0);
                list.Dispatch(d.groups, 1, 1);
            }
            list.ResourceBarrier(&[uav]);
        }
    }))
}

/// `LARP_FEED_SCATTER`, on unless `0`: the fed heap's copies of a send as one pass on
/// the card ([`prepared`]); off unless `1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::perf_flags::speed_on("LARP_FEED_SCATTER"))
}

#[cfg(test)]
mod tests;
