//! Indirect execution's arguments, bounded before the GPU reads them. The
//! title's own compute passes write most of them; a pass we drop or
//! translate wrongly leaves whatever the memory held, and a draw of four
//! billion vertices or a dispatch past the host's limits runs until the
//! host resets the display driver. So active records are copied and clamped
//! on the GPU into a device-local scratch buffer, just before execution, by a
//! compute shader of ours (HLSL compiled by the system's compiler; a 5.1
//! shader with its root signature inside), leaving the title's argument and
//! count buffers untouched.
//!
//! Each clamp of a recording writes a place of the list's scratch buffer
//! of its own (`HostList::indirect_slot`), which stays in the common state
//! as the host copies do: what orders the record's write before the
//! clamp's read is the title's barrier to execute-indirect, widened to the
//! clamp's compute read (`crate::barriers` `Read::widen`), and the clamp's
//! write before the fetch one global barrier after it
//! (`crate::barriers::Wait::ClampAfter`). The budget's words are touched
//! by atomics only (in the source below), between clamps unordered. The
//! executions that read the scratch record no barrier of their own.
//!
//! When a count buffer is given, threads at or past `min(max, count)` return
//! immediately without charging the list's budget or reading uninitialized
//! tail slots. Each list has a budget (2^27 vertex instances or threads,
//! groups counted as 64 threads, mesh groups as 128): active records past it
//! run empty, saturating without 32-bit wraparound so a list of thousands of
//! garbage records cannot run for seconds either.
//!
//! A draw record of 2^23 or more vertices or indices an instance, and a
//! mesh record over 65,535 groups, is a slot the title has not filled (it
//! leaves all ones there): such a record runs empty and charges nothing.
//!
//! shortcut: the bounds (below 2^23 vertices an instance, 2^26 vertex
//! instances, 65,535 groups per dimension and 2^20 per dispatch,
//! one-dimensional mesh dispatches, the budget) cut legitimate work beyond them; raise them if
//! the title needs more.

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

// Written for both compilers `D3DCompile` may be: Microsoft's and, under
// Wine, vkd3d-shader's, which lacks `ByteAddressBuffer`/`RWByteAddressBuffer`
// methods, `[allow_uav_condition]`, and embedded `[RootSignature(...)]`.
// Root SRVs/UAVs take structured word buffers identically.
const SOURCE: &str = r#"
cbuffer Record : register(b0) {
    uint kind;
    uint stride;
    uint records;
    uint args_offset;
    // Bit 0: a count buffer bounds the records. Bit 2: one dispatch,
    // written as SPLIT records of at most 65,535 groups in x each. Bit 3:
    // the check below.
    uint has_count;
    // (In the check: the program's tag.)
    uint count_offset;
    // Bit 4 of has_count: mesh dispatches of a pipeline run as records
    // (`crate::meshrecords`): each record's groups in parts of at most
    // per_part, each part written as a dispatch (its groups) and a draw
    // (corners vertices, its groups as instances), RECORD_WORDS words a part;
    // parts of them a record (`record_parts`).
    uint per_part;
    uint corners;
    uint parts;
    // Bit 6 of has_count, with bit 4: the records batched (`crate::draw`
    // `State::flush_mesh`): one part a record, its records' place taken
    // from `alloc[0]` (rb bytes a group, from ring_lo/ring_hi on, at most
    // ring_bytes), its address written before the dispatch's and the
    // draw's words, BATCH_WORDS words a record. Bit 7: the batch's start,
    // `alloc[0]` back to rb (0, or the middle for the second half). In a
    // batched record `spare` is its index k; its place is also written to
    // alloc[PLACES + k] for the place view.
    uint rb;
    uint ring_lo;
    uint ring_hi;
    uint ring_bytes;
    uint spare;
};
StructuredBuffer<uint> src_args : register(t0);
StructuredBuffer<uint> count_buf : register(t1);
RWStructuredBuffer<uint> dst_args : register(u0);
// The list's work so far (vertex instances, threads): past the budget,
// records run empty.
RWStructuredBuffer<uint> budget : register(u1);
static const uint BUDGET = 1u << 27;
// The vertices or indices an instance from which a draw record runs empty.
static const uint MOST_DRAW = 1u << 23;
// Groups of one dispatch; more run empty.
static const uint GROUPS = 1u << 20;
static const uint SPLIT = 2;
static const uint RECORD_WORDS = 8;
static const uint BATCH_WORDS = 12;
// Word 0: the batch's place in the ring. From PLACES on: each record's
// place (word PLACES - 1 stays 0).
RWStructuredBuffer<uint> alloc : register(u2);
static const uint PLACES = 16;
// Bit 9 of has_count: a whole batch in one dispatch, one record a thread.
// Per record: args offset, count offset, has count, place index, groups a
// part, corners, bytes a group, and the word in dst_args its batched
// record is written at (its place in the batch, so a batch's records lie
// in the batch's order however its clamps are grouped).
StructuredBuffer<uint> fold : register(t2);
static const uint FOLD_WORDS = 8;
// Each group charges the budget once: the costs of its records go here,
// one thread charges their sum, saturating as each record would in lane
// order, and every thread then reads whether its own record fitted. A
// compare and swap per record, 64 threads racing for one word, cost a
// round for each record, and in memory the CPU maps (where the
// budget was) every atomic crosses the bus on a card of its own.
#ifdef FAST_FOLDED
groupshared uint partials[8];
groupshared uint need_fits;
#endif
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    if ((has_count & 128u) != 0) {
        if (id.x == 0) {
            alloc[0] = rb;
            // (where this batch started, for its high-water mark in budget word 11)
            alloc[1] = rb;
        }
        return;
    }
    uint eff_count = records;
    // Bit 3: the check of one dispatch record executed as made (one group,
    // diagnostics): budget word 7 counts a record that asks more than
    // 65,535 groups in a dimension, word 8 takes the largest x, word 9 the
    // tag of a program whose record did. No record is active then: nothing
    // else is charged or written.
    if ((has_count & 8u) != 0) {
        if (id.x == 0) {
            uint at = args_offset / 4u;
            uint3 given = uint3(src_args[at], src_args[at + 1u], src_args[at + 2u]);
            uint was;
            if (max(given.x, max(given.y, given.z)) > 65535u) {
                InterlockedAdd(budget[7], 1u, was);
                InterlockedMax(budget[9], count_offset, was);
            }
            InterlockedMax(budget[8], given.x, was);
        }
        eff_count = 0;
    }
    bool split = (has_count & 4u) != 0;
    if ((has_count & 1u) != 0) {
        eff_count = min(eff_count, count_buf[count_offset / 4u]);
    }
    bool folded = (has_count & 512u) != 0;
    uint my_args = args_offset;
    uint sp = spare;
    uint pp = per_part;
    uint cn = corners;
    uint rbb = rb;
    bool fold_live = true;
    uint dst_word = id.x * BATCH_WORDS;
    if (folded && id.x < records) {
        uint t = id.x * FOLD_WORDS;
        my_args = fold[t];
        sp = fold[t + 3u];
        pp = fold[t + 4u];
        cn = fold[t + 5u];
        rbb = fold[t + 6u];
        dst_word = fold[t + 7u];
        if ((fold[t + 2u] & 1u) != 0) {
            fold_live = count_buf[fold[t + 1u] / 4u] > 0u;
        }
    }
    // Threads past the records take part in the group's charge (cost 0)
    // and store nothing.
    bool active = id.x < eff_count && fold_live;
    uint stride_words = stride / 4u;
    uint src_at = folded ? my_args / 4u : (args_offset / 4u) + id.x * stride_words;
    uint dst_at = id.x * stride_words;
    uint rkind = kind;
    uint cost = 0;
    uint asked = 0;
    uint2 draw_counts = uint2(0, 0);
    uint3 groups = uint3(0, 0, 0);
    if (gi == 0) {
#ifdef FAST_FOLDED
        need_fits = 1u;
#endif
        largest_asked = 0;
        all_asked = 0;
    }
    if (active && rkind <= 1) {
        // Draws: vertex or index count, then instances.
        uint2 want = uint2(src_args[src_at], src_args[src_at + 1u]);
        // A record of MOST_DRAW vertices or indices an instance, or more, is
        // no draw of the title's (a slot it has not filled): it runs empty
        // and charges nothing (a window checker found 90 records of 2^24
        // vertices in one list).
        if (want.x >= MOST_DRAW) {
            want = uint2(0, 0);
        }
        uint count = want.x;
        uint instances = min(want.y, (1u << 26) / max(count, 1u));
        cost = count * instances;
        draw_counts = uint2(count, instances);
    } else if (active && rkind == 2) {
        uint3 given = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        uint3 g = min(given, uint3(65535u, 65535u, 65535u));
        // In parts: one dimension, and not the garbage of an argument
        // nothing wrote.
        if (split && g.y <= 1u && g.z <= 1u && given.x <= SPLIT * 65535u) {
            g.x = given.x;
        }
        // x * y fits 32 bits; the whole count may not.
        if (g.z != 0 && g.x * g.y > GROUPS / g.z) {
            g = uint3(0, 0, 0);
        }
        cost = g.x * g.y * g.z * 64u;
        groups = g;
    } else if (active) {
        // Mesh dispatches: the console's are one-dimensional.
        uint3 g = uint3(src_args[src_at], src_args[src_at + 1u], src_args[src_at + 2u]);
        // A record over the most a dispatch runs is a slot the title has
        // not filled (all ones): empty, and not counted as asked either.
        // As 65,535 groups, its meshlets would read through the garbage
        // beside it, past every buffer.
        if (g.x > 65535u) {
            g = uint3(0, 0, 0);
        }
        asked = g.x;
        g = uint3(g.x, min(g.y, 1u), min(g.z, 1u));
        cost = g.x * g.y * g.z * 128u;
        groups = g;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && rkind > 2) {
        // Diagnostics, in the budget buffer's next words (below): the
        // largest group count a mesh record asked for, and the groups
        // asked in all.
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    // The group's own records: none for a group past a count buffer's
    // count (an execution may ask for thousands and count a few), which
    // touches the budget not at all, as its threads did not before.
    uint first = id.x - gi;
    uint n = eff_count > first ? min(64u, eff_count - first) : 0u;
#ifdef FAST_FOLDED
    // Eight independent partial sums. Inactive lanes wrote zero to costs.
    // 64 * 65535 * 128 < 2^29. Only folded mesh records meet this bound.
    if (folded && rkind == 10u) {
        if (gi < 8u) {
            uint subtotal = 0;
            [unroll] for (uint j = 0; j < 8; ++j) subtotal += costs[gi + 8u*j];
            partials[gi] = subtotal;
        }
        GroupMemoryBarrierWithGroupSync();
        if (gi == 0) {
            uint total = 0;
            [unroll] for (uint j = 0; j < 8; ++j) total += partials[j];
            uint base = 0;
            if (total != 0) {
                InterlockedOr(budget[0], 0, base);
                while (base < BUDGET) {
                    uint old;
                    InterlockedCompareExchange(budget[0], base, min(base + total, BUDGET), old);
                    if (old == base) break;
                    base = old;
                }
            }
            need_fits = (total > BUDGET - min(base, BUDGET)) ? 1u : 0u;
            if (need_fits != 0) {
                for (uint k = 0; k < n; ++k) {
                    uint charge = costs[k];
                    fits[k] = (charge == 0u || base + charge <= BUDGET) ? 1u : 0u;
                    base = min(BUDGET, base + charge);
                }
            }
        }
    } else
#endif
    if (gi == 0 && n > 0) {
        // What the records charge, from `before` on, in lane order: a
        // record that does not fit whole runs empty and takes the rest.
        // Only the group's own records are walked.
        uint before;
        InterlockedOr(budget[0], 0, before);
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next <= c) ? BUDGET : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            InterlockedCompareExchange(budget[0], before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at <= c) ? BUDGET : (at + c);
            }
            fits[k] = fit;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0) {
        uint was;
        InterlockedMax(budget[1], largest_asked, was);
        InterlockedAdd(budget[2], all_asked, was);
    }
    bool records_mode = (has_count & 16u) != 0;
    bool batched = records_mode && (has_count & 64u) != 0;
    // Bit 5: the records are drawn indexed, one instance of `corners` indices a group.
    bool indexed = (has_count & 32u) != 0;
    uint record_parts = records_mode ? parts : 0u;
    if (!active) {
        // Records past the count still run (the CPU executes every part of
        // every record): as nothing.
        if (batched && id.x < records) {
            alloc[PLACES + sp] = 0u;
            uint b = dst_word;
            dst_args[b] = ring_lo; dst_args[b + 1u] = ring_hi; dst_args[b + 2u] = 0u; dst_args[b + 3u] = 0u; dst_args[b + 4u] = 0u;
            dst_args[b + 5u] = ring_lo; dst_args[b + 6u] = ring_hi; dst_args[b + 7u] = cn; dst_args[b + 8u] = 0u;
            dst_args[b + 9u] = 0u; dst_args[b + 10u] = 0u; dst_args[b + 11u] = 0u;
        } else if (records_mode && id.x < records) {
            for (uint k = 0; k < record_parts; k++) {
                uint w = (id.x * record_parts + k) * RECORD_WORDS;
                dst_args[w] = 0u; dst_args[w + 1u] = 0u; dst_args[w + 2u] = 0u;
                dst_args[w + 3u] = indexed ? 0u : corners; dst_args[w + 4u] = 0u; dst_args[w + 5u] = 0u; dst_args[w + 6u] = 0u;
                dst_args[w + 7u] = 0u;
            }
        }
        return;
    }
    bool over;
#ifdef FAST_FOLDED
    if (folded && rkind == 10u && need_fits == 0u) over = false;
    else
#endif
    over = fits[gi] == 0;
#ifdef RECORD_STATS
    {
        // Diagnostics, budget words 5 and 6: the records whose counts
        // leave here other than the title wrote them (5), all (6).
        bool changed;
        if (rkind <= 1) {
            uint2 out2 = over ? uint2(0, 0) : draw_counts;
            changed = out2.x != src_args[src_at] || out2.y != src_args[src_at + 1u];
        } else {
            uint3 out3 = over ? uint3(0, 0, 0) : groups;
            changed = out3.x != src_args[src_at] || out3.y != src_args[src_at + 1u] || out3.z != src_args[src_at + 2u];
        }
        uint noted;
        InterlockedAdd(budget[6], 1u, noted);
        if (changed) {
            InterlockedAdd(budget[5], 1u, noted);
        }
    }
#endif
    if (rkind <= 1) {
        if (over) {
            draw_counts = uint2(0, 0);
        }
        dst_args[dst_at] = draw_counts.x;
        dst_args[dst_at + 1u] = draw_counts.y;
        for (uint off = 2u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    } else {
        if (over) {
            groups = uint3(0, 0, 0);
        }
        if (batched) {
            // One part: its groups' place in the ring, taken here; a record
            // the ring has no room left for runs empty (budget word 10).
            uint n = min(groups.y * groups.z == 0u ? 0u : groups.x, pp);
            uint size = (n * rbb + 255u) & ~255u;
            uint lo = ring_lo;
            uint hi = ring_hi;
            if (n > 0u) {
                uint off;
                InterlockedAdd(alloc[0], size, off);
                if (off > ring_bytes || ring_bytes - off < size) {
                    n = 0u;
                    uint was;
                    InterlockedAdd(budget[10], 1u, was);
                } else {
                    uint was;
                    InterlockedMax(budget[11], off + size - alloc[1], was);
                    lo = ring_lo + off;
                    hi = ring_hi + (lo < ring_lo ? 1u : 0u);
                }
            }
            alloc[PLACES + sp] = lo - ring_lo;
            uint b = dst_word;
            dst_args[b] = lo; dst_args[b + 1u] = hi; dst_args[b + 2u] = n; dst_args[b + 3u] = 1u; dst_args[b + 4u] = 1u;
            dst_args[b + 5u] = lo; dst_args[b + 6u] = hi; dst_args[b + 7u] = cn; dst_args[b + 8u] = n;
            dst_args[b + 9u] = 0u; dst_args[b + 10u] = 0u; dst_args[b + 11u] = 0u;
            return;
        }
        if (records_mode) {
            uint all = groups.y * groups.z == 0u ? 0u : groups.x;
            for (uint k = 0; k < record_parts; k++) {
                uint before = k * per_part;
                uint n = all > before ? min(all - before, per_part) : 0u;
                uint w = (id.x * record_parts + k) * RECORD_WORDS;
                dst_args[w] = n; dst_args[w + 1u] = 1u; dst_args[w + 2u] = 1u;
                if (indexed) {
                    // (index count, one instance, first index, base vertex, first instance)
                    dst_args[w + 3u] = n * corners; dst_args[w + 4u] = n == 0u ? 0u : 1u; dst_args[w + 5u] = 0u; dst_args[w + 6u] = 0u;
                } else {
                    // (vertex count, instances, first vertex, first instance)
                    dst_args[w + 3u] = corners; dst_args[w + 4u] = n; dst_args[w + 5u] = 0u; dst_args[w + 6u] = 0u;
                }
                dst_args[w + 7u] = 0u;
            }
            return;
        }
        if (split) {
            for (uint part = 0; part < SPLIT; part++) {
                uint before = part * 65535u;
                uint x = groups.x > before ? min(groups.x - before, 65535u) : 0u;
                dst_args[dst_at + part * 3u] = x;
                dst_args[dst_at + part * 3u + 1u] = groups.y;
                dst_args[dst_at + part * 3u + 2u] = groups.z;
            }
            return;
        }
        dst_args[dst_at] = groups.x;
        dst_args[dst_at + 1u] = groups.y;
        dst_args[dst_at + 2u] = groups.z;
        for (uint off = 3u; off < stride_words; off += 1u) {
            dst_args[dst_at + off] = src_args[src_at + off];
        }
    }
}
"#;

struct Clamp {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Clamp {}
// SAFETY: as above.
unsafe impl Sync for Clamp {}

fn clamp() -> Option<&'static Clamp> {
    // A refusal (want of memory at a first use under pressure, no host
    // yet) is not kept for the run: indirect execution is dropped only
    // until the next attempt is due (`crate::oom`).
    static CLAMP: crate::oom::OnceRetry<Clamp> = crate::oom::OnceRetry::new();
    CLAMP.get_or_try(|| match make() {
        Ok(c) => crate::oom::Attempt::Made(c),
        Err(e) => {
            if crate::oom::is_oom_code(e.code().0) {
                crate::oom::note_failure("the argument clamp's pipeline", 0);
            }
            tracing::warn!(error = %e, "no argument clamp yet: indirect execution dropped until it is asked for again");
            crate::oom::Attempt::Failed
        }
    })
}

/// The clamp's pipeline: one of our own that any run can make, for what
/// the host says of itself in a pipeline's cached blob
/// (`crate::pipeline::blobs`).
pub(crate) fn own_pipeline() -> Option<&'static ID3D12PipelineState> {
    clamp().map(|c| &c.pso)
}

fn make() -> windows::core::Result<Clamp> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    make_for(device)
}

fn make_for(device: &ID3D12Device) -> windows::core::Result<Clamp> {
    // Folded clamps sum their costs in eight partial sums (about 0.55 ms less clamping);
    // LARP_CLAMP_PARTIALS=0 keeps the one ordered walk.
    // The counts of records clamped (budget words 5 and 6), two atomics a record: diagnostics builds only.
    let mut source = String::new();
    if cfg!(feature = "diagnostics") {
        source.push_str("#define RECORD_STATS 1\n");
    }
    if std::env::var("LARP_CLAMP_PARTIALS").as_deref() != Ok("0") {
        source.push_str("#define FAST_FOLDED 1\n");
    }
    source.push_str(SOURCE);
    make_from(device, &source)
}

/// The clamp compiled from `source`.
fn make_from(device: &ID3D12Device, source: &str) -> windows::core::Result<Clamp> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("clamp"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("argument clamp: its shader did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let root = root_signature(device)?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(Clamp { root, pso })
    }
}

/// Constants b0 ([`CONSTANTS`] words), SRVs t0..t1, UAVs u0..u2, and SRV t2 (the folded records).
fn root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    crate::host::root_signature_from_params(
        device,
        &[
            crate::host::root_param_constants(0, CONSTANTS as u32),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 2),
        ],
    )
}

/// Minimum record byte stride for a supported PC indirect argument `kind`.
fn min_stride(kind: u32) -> Option<u32> {
    match kind {
        0 => Some(16),
        1 => Some(20),
        2 | 10 => Some(12),
        _ => None,
    }
}

/// Validates record alignment and returns the scratch byte size `stride * records`.
fn validate_layout(
    (kind, stride, records): (u32, u32, u32),
    src_offset: u64,
    count_offset: Option<u64>,
) -> Option<u64> {
    let min = min_stride(kind)?;
    if stride < min || !stride.is_multiple_of(4) || !src_offset.is_multiple_of(4) {
        return None;
    }
    if count_offset.is_some_and(|off| !off.is_multiple_of(4)) {
        return None;
    }
    let bytes = u64::from(stride).checked_mul(u64::from(records))?;
    (bytes <= u64::from(u32::MAX)).then_some(bytes)
}

/// The parts [`bound_split`] makes of a dispatch, the most groups of each,
/// and the bytes between them.
pub(crate) const SPLIT: u32 = 2;
pub(crate) const PART: u32 = 65_535;
pub(crate) const PART_BYTES: u64 = 12;

/// Records, in `list`, the non-destructive clamp of the record at `src` of
/// one dispatch that a program with a group base runs
/// (`larp_shader::emit::USER_GROUP_BASE`), one of [`OVER`], into a
/// device-local scratch buffer ([`record_clamp_at`]): [`SPLIT`]
/// records follow each
/// other in the scratch buffer, of which the first has the first [`PART`]
/// groups in x and the next the ones after (empty if there are none). The
/// console runs 115,200 groups in one dispatch (the title's final
/// gather of indirect light: 8 for each 16x16 tile of 2560x1440); clamped
/// to what the host runs, the tiles at the bottom of the screen kept what
/// they showed before. The scratch buffer, and where in it the records are.
pub(crate) fn bound_split(list: &HostList, src: (&ID3D12Resource, u64)) -> Option<(ID3D12Resource, u64)> {
    let spec = (2, 12, 1);
    validate_layout(spec, src.1, None)?;
    let (c, budget) = (clamp()?, list.budget()?);
    let bytes = u64::from(SPLIT) * PART_BYTES;
    let (dst, at) = list.indirect_slot(bytes)?;
    clamp_into_at(list, c, (&dst, at), budget, src, None, spec, IN_PARTS, [0; 8]).then_some((dst, at))
}

/// Bytes the clamp writes for one part of a mesh record run as records
/// ([`mesh_records_args`]): a dispatch's three words, then a draw's four.
pub(crate) const RECORD_PART_BYTES: u64 = 32;

/// The most groups of one mesh record run as records ([`mesh_records_args`]):
/// `LARP_MESH_RECORDS_GROUPS` (1 to 65,535), else 4,096. A record's groups
/// past them run nothing. Every part a record may take is executed, empty
/// or not (two barriers and two indirect executions each): parts enough for
/// the 65,535 groups the clamp passes made each record 15 to 33 parts of
/// which the title's records (a few hundred groups at most, the report's
/// "largest group count asked") filled the first, and the lists of a frame
/// tens of thousands of commands.
pub(crate) fn most_record_groups() -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("LARP_MESH_RECORDS_GROUPS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map_or(4096, |n| n.clamp(1, 65_535))
    })
}

/// The parts of [`mesh_records_args`]: as many as `per_part` groups take of
/// the most groups a mesh record runs ([`most_record_groups`]).
pub(crate) fn record_parts(per_part: u32) -> u32 {
    most_record_groups().div_ceil(per_part.max(1))
}

/// Records, in `list`, the clamp of the `records` mesh dispatch records at
/// `src` (`stride` bytes apart; `count` bounds them) of a pipeline run as
/// records (`crate::meshrecords`) into a place of the scratch buffer: for
/// each record, [`record_parts`] parts of at most `per_part` groups, each a
/// dispatch of its groups and a draw of `corners` vertices, one instance a
/// group ([`RECORD_PART_BYTES`] each, record by record). Records past the
/// count, and parts past a record's groups, run nothing. The scratch buffer
/// and where in it the parts are.
pub(crate) fn mesh_records_args(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    stride: u32,
    records: u32,
    per_part: u32,
    corners: u32,
    indexed: bool,
) -> Option<(ID3D12Resource, u64)> {
    let spec = (10, stride, records);
    validate_layout(spec, src.1, count.map(|(_, off)| off))?;
    let (c, budget) = (clamp()?, list.budget()?);
    let parts = record_parts(per_part);
    let bytes = u64::from(records) * u64::from(parts) * RECORD_PART_BYTES;
    let (dst, at) = list.indirect_slot(bytes)?;
    let how = if indexed { RECORDS | RECORDS_INDEXED } else { RECORDS };
    clamp_into_at(list, c, (&dst, at), budget, src, count, spec, how, [per_part, corners, parts, 0, 0, 0, 0, 0])
        .then_some((dst, at))
}

/// Bytes of a batched record's arguments ([`mesh_records_batch_args`]): the
/// records' place (8 bytes) and the dispatch's three words, then the place
/// again and the draw's four words, then a spare word.
pub(crate) const BATCH_RECORD_BYTES: u64 = 48;
/// Where in those the draw's place and words start.
pub(crate) const BATCH_DRAW_AT: u64 = 20;
/// Offsets of the dispatch and draw words, for signatures without a root argument.
pub(crate) const BATCH_DISPATCH_WORDS_AT: u64 = 8;
pub(crate) const BATCH_DRAW_WORDS_AT: u64 = 28;

/// Place words in the allocation buffer: one per record, up to [`MOST_PLACES`] per half.
const PLACES: u64 = 16;
pub(crate) const MOST_PLACES: usize = 1024;
const PLACE_WORDS: usize = 2 * MOST_PLACES;

/// Address of record `k`'s place word, or of a word that is always 0.
pub(crate) fn mesh_place(k: Option<usize>) -> Option<u64> {
    let word = k.map_or(PLACES - 1, |k| PLACES + k.min(PLACE_WORDS - 1) as u64);
    alloc_gpu().map(|a| a + 4 * word)
}

/// The batched records' allocation words (word 0: the bytes of the ring a
/// batch has taken), made on first use: 64 KiB, zeroed by D3D12. A
/// refusal is retried after a backoff, not kept for the run
/// (`crate::oom`); while there is none, a batched clamp is not recorded
/// at all ([`record_passes`]), never recorded against the budget buffer
/// in its place.
fn alloc_gpu() -> Option<u64> {
    static MADE: crate::oom::OnceRetry<(ID3D12Resource, u64)> = crate::oom::OnceRetry::new();
    MADE.get_or_try(|| {
        let Some(host) = host() else { return crate::oom::Attempt::Failed };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 1 << 16,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        let r = unsafe {
            host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
        };
        let Some(buffer) = r.as_ref().ok().and(made) else {
            if r.as_ref().err().is_some_and(|e| crate::oom::is_oom_code(e.code().0)) {
                crate::oom::note_failure("the batched records' allocation words", 1 << 16);
            }
            tracing::warn!(error = ?r.err(), "mesh records: no batch allocation words yet, batched records dropped until asked for again");
            return crate::oom::Attempt::Failed;
        };
        crate::host::name(&buffer, || "mesh records' batch allocation".to_owned());
        // SAFETY: a plain query of a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        crate::oom::Attempt::Made((buffer, gpu))
    })
    .map(|(_, gpu)| *gpu)
}

/// Records, in `list`, the start of a batch of mesh records: the ring's
/// place back to 0 (the caller orders it before the batch's clamps).
pub(crate) fn mesh_records_batch_start(list: &HostList, start: u64) -> bool {
    let (Some(c), Some(budget), Some(alloc)) = (clamp(), list.budget(), alloc_gpu()) else {
        return false;
    };
    let mut constants = [0u32; CONSTANTS];
    constants[4] = BATCH_START;
    // Where the ring starts (the rb word).
    constants[9] = start.min(u64::from(u32::MAX)) as u32;
    // SAFETY: an open list; our root signature and pipeline; live buffers.
    unsafe {
        let l = &list.list();
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRoot32BitConstants(0, CONSTANTS as u32, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, budget);
        l.SetComputeRootShaderResourceView(2, budget);
        l.SetComputeRootUnorderedAccessView(3, budget);
        l.SetComputeRootUnorderedAccessView(4, budget);
        l.SetComputeRootUnorderedAccessView(5, alloc);
        l.SetComputeRootShaderResourceView(6, budget);
        l.Dispatch(1, 1, 1);
    }
    true
}

/// Records, in `list`, the clamp of one mesh dispatch record at `src`
/// (`count` bounds it) of a pipeline run as records, batched
/// (`crate::draw` `State::flush_mesh`): its groups (at most
/// [`most_record_groups`]) take a place of `rb` bytes each in the ring at
/// `ring` (`ring_bytes`), and the place's address with the dispatch's
/// words, then with the draw's (`corners` vertices, the groups as
/// instances), go into a place of the scratch buffer ([`BATCH_RECORD_BYTES`]);
/// at most `per_part` groups. No barrier: the caller orders the batch's
/// clamps before its executions.
pub(crate) fn mesh_records_batch_args(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    stride: u32,
    (per_part, corners, rb): (u32, u32, u32),
    (ring, ring_bytes): (u64, u64),
    k: usize,
) -> Option<(ID3D12Resource, u64)> {
    let spec = (10, stride, 1);
    validate_layout(spec, src.1, count.map(|(_, off)| off))?;
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_VALIDATE);
    let (c, budget) = (clamp()?, list.budget()?);
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_LOOKUP);
    let (dst, at) = list.indirect_slot(BATCH_RECORD_BYTES)?;
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_SLOT);
    let words = [
        per_part.min(most_record_groups()),
        corners,
        1,
        rb,
        ring as u32,
        (ring >> 32) as u32,
        ring_bytes.min(u64::from(u32::MAX)) as u32,
        k.min(PLACE_WORDS - 1) as u32,
    ];
    record_clamp_at(c, &list.list(), (&dst, at), budget, src, count, spec, RECORDS | RECORDS_BATCHED, words)
        .then_some((dst, at))
}

/// One record for [`mesh_batch_clamps`].
pub(crate) struct FoldItem<'a> {
    pub src: (&'a ID3D12Resource, u64),
    pub count: Option<(&'a ID3D12Resource, u64)>,
    pub stride: u32,
    /// Groups a part, corners, bytes a group.
    pub sizes: (u32, u32, u32),
    /// Place index ([`mesh_place`]).
    pub k: usize,
}

const FOLD_WORDS: usize = 8;

/// `LARP_MESH_CLAMP_FOLD=0` goes back to one clamp dispatch per record.
fn fold_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_MESH_CLAMP_FOLD").is_ok_and(|v| v.trim() == "0"))
}

/// `LARP_MESH_CLAMP_GLOBAL=0` folds only consecutive records sharing buffers
/// (the default). Global grouping is opt-in: a finite budget can admit a
/// different record if interleaved groups run in a different order. On, every record whose
/// arguments and count live in the same buffers shares one clamp dispatch,
/// however the batch interleaves them.
fn fold_global() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MESH_CLAMP_GLOBAL").is_ok_and(|v| v.trim() == "1"))
}

/// The groups of a batch's records that share one folded clamp dispatch:
/// indices into `keys` (each record's source buffer and count buffer, or
/// None where the record cannot be clamped), in the batch's order within a
/// group, groups in the order their first record appears. A record with no
/// count buffer joins a group of its source buffer whatever count buffer
/// the group reads (the fold table says per record whether it has one).
/// With `global` false only a consecutive run groups, as before: a record
/// that cannot be clamped, another source buffer, or a second count buffer
/// ends the run.
fn fold_groups(keys: &[Option<(u64, Option<u64>)>], global: bool) -> Vec<Vec<usize>> {
    let mut groups: Vec<(u64, Option<u64>, Vec<usize>)> = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        let Some((src, count)) = *key else { continue };
        let joins = |g: &(u64, Option<u64>, Vec<usize>)| {
            g.0 == src && (g.1.is_none() || count.is_none() || g.1 == count)
        };
        let at = if global {
            groups.iter().position(joins)
        } else {
            // The last group, and only while the run is unbroken.
            groups.len().checked_sub(1).filter(|&g| groups[g].2.last() == Some(&(i - 1)) && joins(&groups[g]))
        };
        match at {
            Some(g) => {
                if groups[g].1.is_none() {
                    groups[g].1 = count;
                }
                groups[g].2.push(i);
            }
            None => groups.push((src, count, vec![i])),
        }
    }
    groups.into_iter().map(|(_, _, members)| members).collect()
}

/// Clamps a batch's records in as few dispatches as possible: records whose arguments (and
/// counts) live in the same buffers share one dispatch ([`fold_groups`]).
/// Same output as [`mesh_records_batch_args`] per record; None where a
/// record can't be clamped. Grouping changes nothing a record's clamp
/// writes: each thread reads its own record and count, writes its own
/// place in the batch's argument block (the fold table's last word) and
/// its own place word; the ring places and the budget are taken by atomics
/// between dispatches unordered, as they were between the consecutive
/// runs. The batch's argument block is taken whole, in the batch's order,
/// so consecutive records' arguments stay consecutive for the executions
/// that follow ([`crate::draw`] `State::flush_mesh`).
pub(crate) fn mesh_batch_clamps(
    list: &HostList,
    items: &[FoldItem<'_>],
    (ring, ring_bytes): (u64, u64),
) -> Vec<Option<(ID3D12Resource, u64)>> {
    if !fold_on() {
        return items
            .iter()
            .map(|it| mesh_records_batch_args(list, it.src, it.count, it.stride, it.sizes, (ring, ring_bytes), it.k))
            .collect();
    }
    let mut out: Vec<Option<(ID3D12Resource, u64)>> = (0..items.len()).map(|_| None).collect();
    let (Some(c), Some(budget)) = (clamp(), list.budget()) else { return out };
    let addressed: Vec<Option<(u64, u32, u64, u32, bool)>> = items
        .iter()
        .map(|it| {
            let bytes = validate_layout((10, it.stride, 1), it.src.1, it.count.map(|(_, off)| off))?;
            // SAFETY: a live D3D12 buffer resource.
            let src_base = unsafe { it.src.0.GetGPUVirtualAddress() };
            if !src_base.is_multiple_of(4) {
                return None;
            }
            let (src_gpu, args_off) = match it.src.1.checked_add(bytes).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (src_base, it.src.1 as u32),
                None => (src_base.checked_add(it.src.1)?, 0),
            };
            let (count_gpu, count_off, has) = match it.count {
                Some((buf, off)) => {
                    // SAFETY: a live D3D12 buffer resource.
                    let base = unsafe { buf.GetGPUVirtualAddress() };
                    if !base.is_multiple_of(4) {
                        return None;
                    }
                    match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                        Some(_) => (base, off as u32, true),
                        None => (base.checked_add(off)?, 0, true),
                    }
                }
                None => (0, 0, false),
            };
            Some((src_gpu, args_off, count_gpu, count_off, has))
        })
        .collect();
    let keys: Vec<Option<(u64, Option<u64>)>> = addressed
        .iter()
        .map(|a| a.map(|(src, _, count, _, has)| (src, has.then_some(count))))
        .collect();
    // The whole batch's arguments in one block, in the batch's order. If
    // the block cannot be had, the consecutive grouping below takes a
    // block a run, as before, and loses only the runs it cannot place.
    let block = fold_global()
        .then(|| list.indirect_slot(BATCH_RECORD_BYTES * items.len() as u64))
        .flatten();
    let groups = fold_groups(&keys, block.is_some());
    let most = most_record_groups();
    let mut passes: Vec<Pass> = Vec::new();
    for members in &groups {
        let n = members.len();
        let (src_gpu, run_count) = match keys[members[0]] {
            Some((src, count)) => (src, count),
            None => continue,
        };
        // A group whose first records have no count buffer takes the count
        // buffer of a later one (the table says which records read it).
        let run_count = run_count.or_else(|| members.iter().find_map(|&i| keys[i].and_then(|(_, c)| c)));
        let placed = match &block {
            Some((dst, at)) => Some((dst.clone(), *at)),
            None => list.indirect_slot(BATCH_RECORD_BYTES * n as u64),
        };
        let (Some((dst, at)), Some((table, words))) = (placed, list.scratch((n * FOLD_WORDS * 4) as u64)) else {
            continue;
        };
        // SAFETY: `n * FOLD_WORDS` words of upload memory the list holds until it is reset.
        let table_words = unsafe { std::slice::from_raw_parts_mut(words.cast::<u32>(), n * FOLD_WORDS) };
        for (m, &i) in members.iter().enumerate() {
            let it = &items[i];
            let Some((_, args_off, _, count_off, has)) = addressed[i] else { continue };
            // Where this record's arguments go, in words from the block's
            // start: its place in the batch with the whole block, its
            // place in the run without.
            let place = if block.is_some() { i } else { m };
            table_words[m * FOLD_WORDS..(m + 1) * FOLD_WORDS].copy_from_slice(&[
                args_off,
                count_off,
                u32::from(has),
                it.k.min(PLACE_WORDS - 1) as u32,
                it.sizes.0.min(most),
                it.sizes.1,
                it.sizes.2,
                (place * (BATCH_RECORD_BYTES / 4) as usize) as u32,
            ]);
            out[i] = Some((dst.clone(), at + BATCH_RECORD_BYTES * place as u64));
        }
        let first = &items[members[0]];
        let constants = [
            10,
            first.stride,
            n as u32,
            0,
            RECORDS | RECORDS_BATCHED | RECORDS_FOLDED,
            0,
            first.sizes.0.min(most),
            first.sizes.1,
            1,
            first.sizes.2,
            ring as u32,
            (ring >> 32) as u32,
            ring_bytes.min(u64::from(u32::MAX)) as u32,
            0,
        ];
        // SAFETY: a live D3D12 buffer resource.
        let dst_gpu = unsafe { dst.GetGPUVirtualAddress() } + at;
        passes.push((src_gpu, run_count.unwrap_or(src_gpu), dst_gpu, constants, n as u32, table));
    }
    if !record_passes(c, &list.list(), budget, &passes) {
        // Nothing was recorded (no allocation buffer for a batched
        // clamp): no record of the batch may run from its scratch.
        return (0..items.len()).map(|_| None).collect();
    }
    out
}

/// Words of the clamp's constants (`b0`): the mesh records' three
/// ([`mesh_records_args`]: groups a part, vertices a draw, parts a record),
/// then the batched records' five ([`mesh_records_batch_args`]: bytes a
/// group, the ring's address and bytes, one spare).
const CONSTANTS: usize = 14;

/// Bits of the clamp's `has_count`.
const IN_PARTS: u32 = 4;
/// Mesh records ([`mesh_records_args`]).
const RECORDS: u32 = 16;
/// With [`RECORDS`]: each part's draw is indexed, `corners` indices a group in one instance.
const RECORDS_INDEXED: u32 = 32;
/// With [`RECORDS`]: batched records ([`mesh_records_batch_args`]).
const RECORDS_BATCHED: u32 = 64;
/// The start of a batch: the ring's place back to 0 ([`mesh_records_batch_start`]).
const BATCH_START: u32 = 128;
/// With [`RECORDS_BATCHED`]: the whole batch in one dispatch ([`mesh_batch_clamps`]).
const RECORDS_FOLDED: u32 = 512;
/// The check of a record executed as made ([`record_check`]).
#[cfg(feature = "diagnostics")]
const CHECK: u32 = 8;

/// Why an indirect dispatch of a program with a group base is executed as
/// the title made it, not in parts ([`bounded`]): what keeps its record at
/// or below [`PART`] groups in x at every render size the layer gives (at
/// most 3840x2160: 240 x 136 tiles of 16 pixels), or that nothing read
/// says it can pass them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Bound {
    /// The CPU writes the count and caps it: the batch cull's blocks
    /// (at most 17 and 1,024).
    Cpu = 0,
    /// The writer adds a fixed amount once per group of a dispatch of its
    /// own (the classified gathers, at most 9,180 at 2160p; the
    /// reconstruction, 1,170 at 1080p; the water simulation, 1,024).
    Writer = 1,
    /// The writer adds once per 16x16 tile of the screen (at most 32,640).
    Screen = 2,
    /// No bound is read for it, and nothing read says its record can pass
    /// the limit (it is not one of [`OVER`]); a diagnostics build checks
    /// every such record ([`record_check`]).
    Unread = 3,
}

/// The programs whose indirect dispatches are executed in parts
/// ([`bound_split`]): by their writer's arithmetic the record can pass
/// [`PART`] groups in x at a render size the layer gives.
/// By hash, in order.
const OVER: &[&str] = &[
    "0ea6fac38d096770", // DenoiseShadowMaskLDSPacked: by content
    "0f303afc7d91c03a", // TrailMapBlitBlurCombineFade_indirect: 65,536 at any size
    "1a90e86251be0059", // IndirectApplyDiffusionInScattering: 58,320 at 2160p Quality, ~130,000 native
    "1f1fbd86759b3da2", // ProjDecalReduceClassification_Scalarized: 129,600 at 2160p
    "2dc364df5d3278b8", // FinalGather_0_1_1_0: 115,200 at 1440p
    "34992f2b65a789a5", // TemporalResolve1_Alpha: 129,600 at 2160p
    "559d9f0184e15fe3", // TraceShadowRays_Checkerboard: by content
    "71883e40620a567a", // TemporalResolve2_Opaque_FrameStatistics: 129,600 at 2160p
    "731a39171b568298", // IndirectApplyDiffusionInScattering_HeatHaze: as 1a90e86251be0059
    "940c2635dc1312f4", // FinalGather_1_1_1_0: 115,200 at 1440p
    "b96880482a17f632", // ProjDecalReduceClassification_Vectorized
    "c4183d3cbee28e8e", // ProjDecalResolve_Vectorized
    "cad2edef5ecea3ba", // Transmission: 129,600 at 2160p
    "e4a9f58e3acfcf7b", // ProjDecalResolve_Scalarized
];

/// The programs whose record's bound is read ([`Bound`]), by hash, in
/// order.
const BOUNDED: &[(&str, Bound)] = &[
    ("0184869d6e47e5fa", Bound::Writer), // Gather_Classified_8
    ("037ba4fa5aecbf89", Bound::Writer), // Gather_Classified_15
    ("06796b9a23b4a7b1", Bound::Writer), // GatherRaymarchedLocalLightsClassified13
    ("0a4eca09cad151c0", Bound::Writer), // Gather_Classified_31
    ("0d6e8ac93ccea91b", Bound::Writer), // GatherRaymarchedLocalLightsClassified6
    ("13f18b271bfdaca6", Bound::Writer), // GatherRaymarchedLocalLightsClassified28
    ("1ac5f63486c4698b", Bound::Writer), // GatherRaymarchedLocalLightsClassified30
    ("20ab5ea44cad8dca", Bound::Writer), // GatherRaymarchedLocalLightsClassified3
    ("26cf79a814c4a7c8", Bound::Writer), // Gather_Classified_25
    ("2854b7f2e22168ed", Bound::Screen), // NearPlaneTileClassificationSingleRender_UseEarlyOut
    ("2862e80ae0bfbd1f", Bound::Writer), // Gather_Classified_5
    ("2d1a812e23c2b70f", Bound::Writer), // GatherRaymarchedLocalLightsClassified11
    ("2dc1a06791036e46", Bound::Writer), // GatherRaymarchedLocalLightsClassified8
    ("374e035a642e7955", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck_UseEarlyOut
    ("38c735dff962d023", Bound::Writer), // Sweep
    ("3b471c122be79b3e", Bound::Cpu), // BatchCullMeshlets
    ("481d8caa494c661c", Bound::Writer), // Gather_Classified_22
    ("4a88a9732b2f30c4", Bound::Writer), // GatherRaymarchedLocalLightsClassified10
    ("4c97c2ac777ebc3c", Bound::Writer), // GatherRaymarchedLocalLightsClassified5
    ("4c9cd93d98b9347f", Bound::Writer), // GatherRaymarchedLocalLightsClassified15
    ("4fed4bf6248dbea2", Bound::Writer), // GatherRaymarchedLocalLightsClassified29
    ("542917a7b1af4dcd", Bound::Writer), // GatherRaymarchedLocalLightsClassified21
    ("5b919f378a79b1a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified19
    ("5d31643ffcd84085", Bound::Writer), // Gather_Classified_27
    ("5d6ccbb896943e8f", Bound::Screen), // NearPlaneTileClassificationSingleRender
    ("5e197ce95da2d6ad", Bound::Writer), // GatherRaymarchedLocalLightsClassified22
    ("63381c3250b287fa", Bound::Screen), // SpatialFilter_Std
    ("6697dff15287e544", Bound::Writer), // GatherRaymarchedLocalLightsClassified16
    ("6f47c21364591991", Bound::Screen), // NearPlaneTileClassificationSingleRender_BoundsCheck
    ("7398df71d31fc190", Bound::Writer), // GatherRaymarchedLocalLightsClassified4
    ("756fa3f4e4b4e935", Bound::Writer), // Gather_Classified_29
    ("764ca63daec9c616", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows
    ("776d835da5ffa646", Bound::Writer), // Gather_Classified_18
    ("782e8e19cfa21ce1", Bound::Writer), // GatherRaymarchedLocalLightsClassified12
    ("7a071f906f98311b", Bound::Writer), // GatherRaymarchedLocalLightsClassified20
    ("7c1419b5888b6d38", Bound::Writer), // Gather_Classified_4
    ("7cd148448c6f5f5e", Bound::Screen), // ClearTileSingleRender
    ("84eafa50504bc9ef", Bound::Writer), // Gather_Classified_16
    ("85f8e9aba7fde2a6", Bound::Writer), // Gather_Classified_20
    ("87df99711607dd60", Bound::Writer), // Gather_Classified_19
    ("8a7b68076089f7a8", Bound::Writer), // Gather_Classified_17
    ("8bbcbda6008eaa37", Bound::Writer), // Gather_Classified_2
    ("8d0899ce5fcf72a7", Bound::Writer), // GatherRaymarchedLocalLightsClassified9
    ("90f66a7ce8cd6085", Bound::Writer), // Gather_Classified_7
    ("9146291b38ea9ce1", Bound::Cpu), // BatchCullInitArgs
    ("915ed81ea580a276", Bound::Writer), // Gather_Classified_3
    ("919bafe017d59512", Bound::Writer), // Gather_Classified_11
    ("95233550c259a69e", Bound::Writer), // GatherRaymarchedLocalLightsClassified31
    ("962a7cfc5520cf4f", Bound::Writer), // GatherRaymarchedLocalLightsClassified7
    ("982f3cccd5c04294", Bound::Writer), // ReconstructRaymarchClassifiedNoAlpha
    ("9c15f00bc28065f6", Bound::Writer), // GatherRaymarchedLocalLightsClassified0
    ("9c6637ef8c1f1d96", Bound::Writer), // Gather_Classified_13
    ("a76402b7158613cf", Bound::Writer), // Gather_Classified_23
    ("a9983f75e1e974a1", Bound::Writer), // GatherRaymarchedLocalLightsClassified14
    ("aa1b3f9d32f16240", Bound::Screen), // FillTileSingleRender
    ("ab8bd5a9904baf76", Bound::Writer), // GatherRaymarchedLocalLightsClassified2
    ("b3077d23eaff71b8", Bound::Writer), // Gather_Classified_14
    ("b461734931c923ed", Bound::Writer), // GatherRaymarchedLocalLightsClassified18
    ("b4939788e50c1ed7", Bound::Writer), // Gather_Classified_12
    ("b90ad53ea8b086b0", Bound::Writer), // GatherRaymarchedLocalLightsClassified26
    ("bba90b2f0ff2eada", Bound::Writer), // Gather_Classified_9
    ("bc6ca78d5425c179", Bound::Writer), // Gather_Classified_1
    ("c33149466b5352ed", Bound::Writer), // Gather_Classified_28
    ("c5c4a7e31b5aa399", Bound::Writer), // GatherRaymarchedLocalLightsClassified27
    ("c7feccae4e01e454", Bound::Writer), // Gather_Classified_0
    ("ce30cb330ef34306", Bound::Writer), // Gather_Classified_10
    ("d1934235b4c1a802", Bound::Writer), // GatherRaymarchedLocalLightsClassified17
    ("d6328cc01ebc6026", Bound::Screen), // FillTileSingleRender_BoundsCheck
    ("d650520811a54b13", Bound::Screen), // ClearTileSingleRender_BoundsCheck
    ("d9978c76c746d809", Bound::Writer), // ReconstructRaymarchClassifiedFull
    ("dafaedf3b3cf3c09", Bound::Writer), // GatherRaymarchedLocalLightsClassified1
    ("db18772fff8e2c62", Bound::Writer), // Gather_Classified_21
    ("dd1a1a8167ae636e", Bound::Writer), // Gather_Classified_24
    ("df3aef23e6df0b24", Bound::Writer), // Gather_Classified_6
    ("e1efefa86dc88889", Bound::Writer), // ComputeTimestep
    ("e5008781a83e9e6d", Bound::Writer), // Gather_Classified_26
    ("e510f34f4e2abadb", Bound::Writer), // GatherRaymarchedLocalLightsClassified23
    ("e71c92f2a86c8760", Bound::Writer), // GatherRaymarchedLocalLightsClassified24
    ("e8dae012dd07a9ba", Bound::Cpu), // BatchCullMeshlets_ParaboloidShadows_Prev
    ("ede59e0c382bd4d9", Bound::Writer), // Gather_Classified_30
    ("fb251bdc3c450bd3", Bound::Writer), // GatherRaymarchedLocalLightsClassified25
    ("fc5e66f8f873d3bb", Bound::Cpu), // BatchCullMeshlets_Prev
    ("ff6fdf23ce0b9048", Bound::Screen), // SpatialFilter
];

/// Whether an indirect dispatch of program `hash` is executed as the title
/// made it, and why: every program but those of [`OVER`].
pub(crate) fn bounded(hash: &str) -> Option<Bound> {
    if OVER.binary_search(&hash).is_ok() {
        return None;
    }
    Some(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).map_or(Bound::Unread, |i| BOUNDED[i].1))
}

/// Diagnostics: in `list`, before the execution of the record at `src` of a
/// program [`bounded`] exempts, one group of the clamp's pipeline that reads
/// the record and notes in the list's budget words whether a dimension
/// passes [`PART`] (word 7) and the largest x (word 8). It writes no record
/// and charges no budget: no barrier after it. The title's barrier that
/// orders the clamp's read of a record (`crate::barriers` `Read::widen`)
/// orders it. Replaces the list's compute root signature and pipeline
/// (callers bind theirs after). False, with nothing recorded, if the
/// record or the clamp is not there.
#[cfg(feature = "diagnostics")]
pub(crate) fn record_check(list: &HostList, (src, src_offset): (&ID3D12Resource, u64), tag: u32) -> bool {
    let Some(bytes) = validate_layout((2, 12, 1), src_offset, None) else { return false };
    let (Some(c), Some(budget)) = (clamp(), list.budget()) else { return false };
    // SAFETY: a live D3D12 buffer resource.
    let base = unsafe { src.GetGPUVirtualAddress() };
    let (src_gpu, args_offset) = match src_offset.checked_add(bytes).filter(|&end| end <= u64::from(u32::MAX)) {
        Some(_) => (base, src_offset as u32),
        None => (base + src_offset, 0),
    };
    if !src_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    list.note_op(|| "check (ours, the group counts of a record executed as made by its count's bound)".to_owned());
    let constants = [2u32, 12, 1, args_offset, CHECK, tag, 0, 0, 0, 0, 0, 0, 0, 0];
    // SAFETY: an open list; our root signature and pipeline; the record's
    // buffer and the list's budget words, live. Nothing is written but the
    // budget's words 7 and 8, by atomics.
    unsafe {
        let l = &list.list();
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRootUnorderedAccessView(4, budget);
        // The check writes no allocation word (its mode is neither
        // batched nor a batch start, `alloc_for_passes`), so the budget
        // bound there is a dummy the shader never touches, not a
        // fallback the clamp writes through.
        let alloc = alloc_for_passes(&[(0, 0, 0, constants, 1, 0)], alloc_gpu(), budget)
            .expect("the check mode writes no allocation word");
        l.SetComputeRootUnorderedAccessView(5, alloc);
        l.SetComputeRoot32BitConstants(0, CONSTANTS as u32, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, src_gpu);
        // Not written in the check mode.
        l.SetComputeRootUnorderedAccessView(3, budget);
        l.SetComputeRootShaderResourceView(6, src_gpu);
        l.Dispatch(1, 1, 1);
    }
    true
}

/// Diagnostics, from the budget words of a list's last run (word 7: exempt
/// records that asked more than [`PART`] groups in a dimension; word 8: the
/// largest x one asked; word 9: the tag of a program one of them was of,
/// its hash's first eight digits), since the last report.
#[cfg(feature = "diagnostics")]
pub(crate) static EXEMPT_ASKED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The clamp into `list`'s scratch buffer `dst` from `at` bytes on, a place
/// no earlier clamp of the recording wrote (`HostList::indirect_slot`):
/// the scratch stays common, nothing orders the clamp's write after earlier
/// work (the title's barrier, widened, orders the record it reads), and one
/// global barrier orders it before the fetch.
#[allow(clippy::too_many_arguments)]
fn clamp_into_at(
    list: &HostList,
    c: &Clamp,
    (dst, at): (&ID3D12Resource, u64),
    budget: u64,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    spec: (u32, u32, u32),
    how: u32,
    records_words: [u32; 8],
) -> bool {
    let recorded = record_clamp_at(c, &list.list(), (dst, at), budget, src, count, spec, how, records_words);
    if recorded {
        crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    }
    recorded
}

/// Records the clamp, the records written from `dst_at` bytes into `dst`,
/// with no barrier and no transition ([`record_passes`]). `how`:
/// [`IN_PARTS`], one dispatch in parts ([`bound_split`]); 0, not. False,
/// with nothing recorded, if the layout or the addresses do not fit the
/// clamp.
#[allow(clippy::too_many_arguments)]
fn record_clamp_at(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, dst_at): (&ID3D12Resource, u64),
    budget: u64,
    (src, src_offset): (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    (kind, stride, records): (u32, u32, u32),
    how: u32,
    records_words: [u32; 8],
) -> bool {
    let Some(bytes) = validate_layout(
        (kind, stride, records),
        src_offset,
        count.map(|(_, off)| off),
    ) else {
        return false;
    };
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_VALIDATE);
    // SAFETY: live D3D12 buffer resources.
    let (src_base, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_base.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return false;
    }
    let (src_gpu, args_offset) = match src_offset
        .checked_add(bytes)
        .filter(|&end| end <= u64::from(u32::MAX))
    {
        Some(_) => (src_base, src_offset as u32),
        None => {
            let Some(rebased) = src_base.checked_add(src_offset) else {
                return false;
            };
            (rebased, 0)
        }
    };
    let (count_gpu, has_count, count_offset) = match count {
        Some((buf, off)) => {
            // SAFETY: a live D3D12 buffer resource.
            let base = unsafe { buf.GetGPUVirtualAddress() };
            if !base.is_multiple_of(4) {
                return false;
            }
            match off.checked_add(4).filter(|&end| end <= u64::from(u32::MAX)) {
                Some(_) => (base, 1u32, off as u32),
                None => {
                    let Some(rebased) = base.checked_add(off) else {
                        return false;
                    };
                    (rebased, 1u32, 0u32)
                }
            }
        }
        None => (src_gpu, 0u32, 0u32),
    };
    let [per_part, corners, parts, rb, ring_lo, ring_hi, ring_bytes, spare] = records_words;
    let constants = [
        kind,
        stride,
        records,
        args_offset,
        has_count | how,
        count_offset,
        per_part,
        corners,
        parts,
        rb,
        ring_lo,
        ring_hi,
        ring_bytes,
        spare,
    ];
    record_passes(c, l, budget, &[(src_gpu, count_gpu, dst_gpu, constants, records, src_gpu)])
}

/// One pass of the clamp: the source, count (or table) and destination
/// GPU addresses, its constants, and its records.
/// The last address is the fold table (unused when not folded).
type Pass = (u64, u64, u64, [u32; CONSTANTS], u32, u64);

/// Whether a clamp pass with these constants writes the allocation
/// buffer (`alloc` in the source): a batched records pass (its place
/// taken from `alloc[0]`, each record's place written to
/// `alloc[PLACES + k]`) or a batch's start (`alloc[0]`/`alloc[1]` back
/// to the ring's start). Every other mode leaves `alloc` untouched:
/// those are the only writes to it in the source.
fn pass_writes_alloc(constants: &[u32; CONSTANTS]) -> bool {
    let how = constants[4];
    how & BATCH_START != 0 || (how & RECORDS != 0 && how & RECORDS_BATCHED != 0)
}

/// The address to bind as the clamp's allocation UAV for `passes`, given
/// the allocation buffer's address if it could be made. Without it, a
/// pass that writes the allocation words has nowhere to write them:
/// `None`, and the caller records nothing. (Binding the budget buffer
/// there instead, as this did, had the batched clamp `InterlockedAdd`
/// budget word 0 and write place addresses over budget words 16 on:
/// the counters that bound execution, corrupted exactly when the card
/// could not make a 64 KiB buffer.) A pass that writes no allocation
/// word binds the budget as a dummy the shader never touches, so plain
/// clamps still run with no allocation buffer.
fn alloc_for_passes(passes: &[Pass], alloc: Option<u64>, budget: u64) -> Option<u64> {
    match alloc {
        Some(alloc) => Some(alloc),
        None if passes.iter().any(|pass| pass.4 > 0 && pass_writes_alloc(&pass.3)) => None,
        None => Some(budget),
    }
}

/// Batched clamp passes dropped for want of the allocation buffer
/// ([`alloc_for_passes`]), since the start.
pub(crate) static ALLOC_MISSING_DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Records `passes` into `l`, the passes alone (the caller orders them,
/// [`clamp_into_at`]). False, with nothing recorded, if a pass writes
/// the allocation words and the allocation buffer could not be made
/// ([`alloc_for_passes`]): the batch is dropped rather than written
/// through the budget buffer.
fn record_passes(c: &Clamp, l: &ID3D12GraphicsCommandList, budget: u64, passes: &[Pass]) -> bool {
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_PREP);
    let Some(alloc) = alloc_for_passes(passes, alloc_gpu(), budget) else {
        ALLOC_MISSING_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "indirect: no allocation buffer for a batched mesh-records clamp; \
                 the batch is dropped (said once; counted)"
            );
        });
        return false;
    };
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
    // SAFETY: an open list; our root signature and pipeline; live source,
    // count, scratch destination, budget and allocation buffers (the
    // allocation address is the budget's only where no pass writes it,
    // `alloc_for_passes`). `src` and `count` stay
    // in `COMMON` / `GENERIC_READ` via implicit buffer promotion, and the
    // scratch destination stays `COMMON`, as the host copies do.
    unsafe {
        let mut bound = false;
        // The root views the pass before left set: a pass that reads and
        // writes where it did sets only its constants again. Nothing
        // between passes changes them (the dispatches are ours).
        let mut views: Option<(u64, u64, u64, u64)> = None;
        for &(src_gpu, count_gpu, dst_gpu, constants, records, fold_gpu) in passes {
            if records == 0 {
                continue;
            }
            if crate::meshsteps::active() {
                crate::meshsteps::clamp_pass([budget, alloc, src_gpu, count_gpu, dst_gpu], &constants);
            }
            if !bound {
                l.SetComputeRootSignature(&c.root);
                l.SetPipelineState(&c.pso);
                l.SetComputeRootUnorderedAccessView(4, budget);
                l.SetComputeRootUnorderedAccessView(5, alloc);
                bound = true;
                crate::meshsteps::lap(crate::meshsteps::Step::F_A_STATE);
            }
            l.SetComputeRoot32BitConstants(0, CONSTANTS as u32, constants.as_ptr().cast(), 0);
            let was = views.replace((src_gpu, count_gpu, dst_gpu, fold_gpu));
            if was.is_none_or(|(src, ..)| src != src_gpu) {
                l.SetComputeRootShaderResourceView(1, src_gpu);
            }
            if was.is_none_or(|(_, count, ..)| count != count_gpu) {
                l.SetComputeRootShaderResourceView(2, count_gpu);
            }
            if was.is_none_or(|(.., dst, _)| dst != dst_gpu) {
                l.SetComputeRootUnorderedAccessView(3, dst_gpu);
            }
            if was.is_none_or(|(.., fold)| fold != fold_gpu) {
                l.SetComputeRootShaderResourceView(6, fold_gpu);
            }
            crate::meshsteps::lap(crate::meshsteps::Step::F_A_CONSTS);
            l.Dispatch(records.div_ceil(64), 1, 1);
            crate::meshsteps::lap(crate::meshsteps::Step::F_A_DISPATCH);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lists are binary searched, so they must be sorted, and a program
    /// of both would be run as made.
    #[test]
    fn over_and_bounded_are_sorted_and_apart() {
        assert!(OVER.windows(2).all(|w| w[0] < w[1]), "OVER is not sorted");
        assert!(BOUNDED.windows(2).all(|w| w[0].0 < w[1].0), "BOUNDED is not sorted");
        for hash in OVER {
            assert!(BOUNDED.binary_search_by(|(h, _)| (*h).cmp(hash)).is_err(), "{hash} in both");
            assert_eq!(bounded(hash), None, "{hash}");
        }
    }

    /// The trail map asks for 65,536 groups in x at any size, the two
    /// in-scattering diffusion passes for more than [`PART`] at a native
    /// 2160p render size: run in parts.
    #[test]
    fn trail_map_and_in_scattering_run_in_parts() {
        for hash in ["0f303afc7d91c03a", "1a90e86251be0059", "731a39171b568298"] {
            assert_eq!(bounded(hash), None, "{hash}");
        }
        assert_eq!(bounded("2dc364df5d3278b8"), None);
        assert_eq!(bounded("ff6fdf23ce0b9048"), Some(Bound::Screen));
        assert_eq!(bounded("0000000000000000"), Some(Bound::Unread));
    }

    /// A batched pass with no allocation buffer is dropped, never
    /// written through the budget buffer; a plain pass, which writes
    /// no allocation word, binds the budget as an untouched dummy.
    #[test]
    fn a_batched_clamp_without_the_alloc_buffer_is_dropped_not_aliased_to_the_budget() {
        let pass = |how: u32, records: u32| {
            let mut constants = [0u32; CONSTANTS];
            constants[4] = how;
            (0, 0, 0, constants, records, 0)
        };
        let (alloc, budget) = (0x1000u64, 0x2000u64);
        // Batched, folded batched, and a batch start write `alloc`.
        for how in [RECORDS | RECORDS_BATCHED, RECORDS | RECORDS_BATCHED | RECORDS_FOLDED, BATCH_START] {
            assert!(pass_writes_alloc(&pass(how, 1).3), "{how:#x}");
            assert_eq!(alloc_for_passes(&[pass(how, 1)], None, budget), None, "{how:#x}");
            assert_eq!(alloc_for_passes(&[pass(how, 1)], Some(alloc), budget), Some(alloc), "{how:#x}");
            // No records: nothing is dispatched, nothing writes.
            assert_eq!(alloc_for_passes(&[pass(how, 0)], None, budget), Some(budget), "{how:#x}");
        }
        // Plain, in-parts, unbatched records and the check write none.
        for how in [0, IN_PARTS, RECORDS, RECORDS | RECORDS_INDEXED] {
            assert!(!pass_writes_alloc(&pass(how, 1).3), "{how:#x}");
            assert_eq!(alloc_for_passes(&[pass(how, 1)], None, budget), Some(budget), "{how:#x}");
        }
        #[cfg(feature = "diagnostics")]
        assert!(!pass_writes_alloc(&pass(CHECK, 1).3));
        // One batched pass among plain ones drops the whole recording.
        assert_eq!(alloc_for_passes(&[pass(0, 1), pass(RECORDS | RECORDS_BATCHED, 1)], None, budget), None);
    }

    /// Global folding groups a batch's interleaved records by their
    /// buffers, keeping the batch's order in a group; a record with no
    /// count buffer joins its source buffer's group; one that cannot be
    /// clamped is in no group and breaks no group.
    #[test]
    fn fold_groups_globally_by_buffers() {
        let (a, b, x, y) = (0x1000, 0x2000, 0x3000, 0x4000);
        let keys = [
            Some((a, Some(x))),
            Some((b, Some(x))),
            Some((a, Some(x))),
            None,
            Some((a, None)),
            Some((b, Some(y))),
            Some((a, Some(y))),
            Some((b, None)),
        ];
        assert_eq!(fold_groups(&keys, true), vec![vec![0, 2, 4], vec![1, 7], vec![5], vec![6]]);
        // No count first, then a count: one group, reading that count.
        let keys = [Some((a, None)), Some((b, None)), Some((a, Some(x)))];
        assert_eq!(fold_groups(&keys, true), vec![vec![0, 2], vec![1]]);
        assert_eq!(fold_groups(&[], true), Vec::<Vec<usize>>::new());
        assert_eq!(fold_groups(&[None, None], true), Vec::<Vec<usize>>::new());
    }

    /// Without global folding, only a consecutive run groups, as before:
    /// another buffer, a second count buffer, or a record that cannot be
    /// clamped ends the run, and the same buffers later start a new one.
    #[test]
    fn fold_groups_consecutive_runs_only() {
        let (a, b, x, y) = (0x1000, 0x2000, 0x3000, 0x4000);
        let keys = [
            Some((a, Some(x))),
            Some((a, None)),
            Some((a, Some(y))),
            Some((a, Some(y))),
            None,
            Some((a, Some(y))),
            Some((b, None)),
            Some((b, Some(x))),
        ];
        assert_eq!(fold_groups(&keys, false), vec![vec![0, 1], vec![2, 3], vec![5], vec![6, 7]]);
    }

    /// The clamp is compiled at run time, so check it here.
    #[test]
    fn the_clamp_compiles() {
        let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        // SAFETY: the source and names live through the call; the out pointers are ours.
        let r = unsafe {
            D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), s!("clamp"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
        };
        if r.is_err() {
            // SAFETY: the blob's own bytes.
            let text = errors.map(|e| unsafe {
                String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())).into_owned()
            });
            panic!("the clamp does not compile: {text:?}");
        }
        assert!(code.is_some());
    }
}
