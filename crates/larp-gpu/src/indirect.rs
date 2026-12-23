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
    // `alloc[0]` back to rb's bytes, or with bit 8 left where the batch
    // before ended (the second of a pair takes what the first left). Bit 10,
    // in a batched record: a second set of arguments follows those of all
    // the records, with the groups of a record the ring had no room for, at
    // the ring's start (empty for the others): it runs after the batch,
    // alone in the ring. In a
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
// Word 0: the batch's place in the ring, word 1: all its records asked for,
// both in ROOM bytes. From PLACES on: each record's place in bytes (word
// PLACES - 1 stays 0).
RWStructuredBuffer<uint> alloc : register(u2);
static const uint PLACES = 16;
// Bit 9 of has_count: a whole batch in one dispatch, one record a thread.
// Per record: args offset, count offset, has count, place index, groups a
// part, corners, bytes a group.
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
// Batched records: what each asks of the ring, in ROOM bytes; the group's
// place and whether all of it fitted; else each record's own place.
static const uint ROOM = 256u;
static const uint NO_ROOM = 0xffffffffu;
groupshared uint rooms[64];
groupshared uint room_sums[8];
groupshared uint room_at;
groupshared uint room_whole;
groupshared uint spots[64];
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    if ((has_count & 128u) != 0) {
        if (id.x == 0) {
            if ((has_count & 256u) == 0) alloc[0] = rb / ROOM;
            alloc[1] = 0u;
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
    if (folded && id.x < records) {
        uint t = id.x * FOLD_WORDS;
        my_args = fold[t];
        sp = fold[t + 3u];
        pp = fold[t + 4u];
        cn = fold[t + 5u];
        rbb = fold[t + 6u];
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
    // A batched record's groups that run, and its place in the ring. The
    // group takes room for all its records at once; where that does not fit,
    // one thread gives it out in lane order, and only what does not fit runs
    // empty (budget word 10; word 3 if it runs after the batch): room is
    // never taken for a record that is left out, and the same records are
    // left out each time. Budget word 11: the most a batch asked for, fitted
    // or not (`crate::meshrecords::asked`).
    bool again = batched && (has_count & 1024u) != 0;
    uint again_n = 0u;
    uint room_n = 0u;
    uint room_spot = 0u;
    if (batched) {
        bool fitted = fits[gi] != 0;
#ifdef FAST_FOLDED
        if (folded && rkind == 10u && need_fits == 0u) fitted = true;
#endif
        if (active && fitted && groups.y * groups.z != 0u) {
            room_n = min(groups.x, pp);
        }
        rooms[gi] = (room_n * rbb + (ROOM - 1u)) / ROOM;
        GroupMemoryBarrierWithGroupSync();
        if (gi < 8u) {
            uint sum = 0;
            [unroll] for (uint j = 0; j < 8; ++j) sum += rooms[gi + 8u * j];
            room_sums[gi] = sum;
        }
        GroupMemoryBarrierWithGroupSync();
        if (gi == 0) {
            uint total = 0;
            [unroll] for (uint j = 0; j < 8; ++j) total += room_sums[j];
            uint end = ring_bytes / ROOM;
            uint at = 0;
            room_whole = total == 0u ? 1u : 0u;
            if (total != 0u) {
                uint was;
                InterlockedAdd(alloc[1], total, was);
                InterlockedMax(budget[11], was + total, was);
                InterlockedOr(alloc[0], 0, at);
                while (at <= end && end - at >= total) {
                    uint old;
                    InterlockedCompareExchange(alloc[0], at, at + total, old);
                    if (old == at) {
                        room_whole = 1u;
                        break;
                    }
                    at = old;
                }
            }
            room_at = at;
            if (room_whole == 0u) {
                // (the last pass of the loop below leaves the places it took)
                uint lost = 0;
                [loop] while (true) {
                    uint next = at;
                    lost = 0;
                    for (uint k = 0; k < n; ++k) {
                        uint room = rooms[k];
                        bool in_ring = room != 0u && next <= end && end - next >= room;
                        spots[k] = in_ring ? next : NO_ROOM;
                        if (in_ring) next += room;
                        else if (room != 0u) lost += 1u;
                    }
                    if (next == at) break;
                    uint old;
                    InterlockedCompareExchange(alloc[0], at, next, old);
                    if (old == at) break;
                    at = old;
                }
                uint was;
                if (again) InterlockedAdd(budget[3], lost, was);
                else InterlockedAdd(budget[10], lost, was);
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (room_n > 0u) {
            if (room_whole != 0u) {
                InterlockedAdd(room_at, rooms[gi], room_spot);
            } else {
                room_spot = spots[gi];
            }
            if (room_spot == NO_ROOM) {
                again_n = room_n;
                room_n = 0u;
                room_spot = 0u;
            }
        }
    }
    if (!active) {
        // Records past the count still run (the CPU executes every part of
        // every record): as nothing.
        if (batched && id.x < records) {
            alloc[PLACES + sp] = 0u;
            uint b = id.x * BATCH_WORDS;
            dst_args[b] = ring_lo; dst_args[b + 1u] = ring_hi; dst_args[b + 2u] = 0u; dst_args[b + 3u] = 0u; dst_args[b + 4u] = 0u;
            dst_args[b + 5u] = ring_lo; dst_args[b + 6u] = ring_hi; dst_args[b + 7u] = cn; dst_args[b + 8u] = 0u;
            dst_args[b + 9u] = 0u; dst_args[b + 10u] = 0u; dst_args[b + 11u] = 0u;
            if (again) {
                for (uint w = 0; w < BATCH_WORDS; w++) dst_args[(records + id.x) * BATCH_WORDS + w] = 0u;
            }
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
            // One part, at the place taken above.
            uint n = room_n;
            uint lo = ring_lo + room_spot * ROOM;
            uint hi = ring_hi + (lo < ring_lo ? 1u : 0u);
            alloc[PLACES + sp] = lo - ring_lo;
            uint b = id.x * BATCH_WORDS;
            dst_args[b] = lo; dst_args[b + 1u] = hi; dst_args[b + 2u] = n; dst_args[b + 3u] = 1u; dst_args[b + 4u] = 1u;
            dst_args[b + 5u] = lo; dst_args[b + 6u] = hi; dst_args[b + 7u] = cn; dst_args[b + 8u] = n;
            dst_args[b + 9u] = 0u; dst_args[b + 10u] = 0u; dst_args[b + 11u] = 0u;
            if (again) {
                // (a record left out has its place, above, at the ring's start already)
                uint s = (records + id.x) * BATCH_WORDS;
                dst_args[s] = ring_lo; dst_args[s + 1u] = ring_hi; dst_args[s + 2u] = again_n; dst_args[s + 3u] = 1u; dst_args[s + 4u] = 1u;
                dst_args[s + 5u] = ring_lo; dst_args[s + 6u] = ring_hi; dst_args[s + 7u] = cn; dst_args[s + 8u] = again_n;
                dst_args[s + 9u] = 0u; dst_args[s + 10u] = 0u; dst_args[s + 11u] = 0u;
            }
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
    static CLAMP: crate::madeonce::MadeOnce<Clamp> = crate::madeonce::MadeOnce::new();
    CLAMP.get_or_try("the argument clamp of indirect execution", crate::shortmem::Of::Pc, 1 << 16, || Ok(make()?))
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

/// The batched records' allocation words (words 0 and 1: what of the ring a
/// batch has taken and asked for, in 256 bytes), made on first use: 64 KiB, zeroed by D3D12.
fn alloc_gpu() -> Option<u64> {
    static MADE: crate::madeonce::MadeOnce<(ID3D12Resource, u64)> = crate::madeonce::MadeOnce::new();
    MADE.get_or_try("mesh records' batch allocation", crate::shortmem::Of::Card, 1 << 16, || {
        let host = host().ok_or(crate::madeonce::Not::Off)?;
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
        r?;
        let buffer = made.ok_or(crate::madeonce::Not::Off)?;
        crate::host::name(&buffer, || "mesh records' batch allocation".to_owned());
        // SAFETY: a plain query of a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        Ok((buffer, gpu))
    })
    .map(|(_, gpu)| *gpu)
}

/// Records, in `list`, the start of a batch of mesh records: the ring's
/// place back to 0, or with `after` left where the list's batch before
/// ended (the caller orders it before the batch's clamps).
pub(crate) fn mesh_records_batch_start(list: &HostList, after: bool) -> bool {
    let (Some(c), Some(budget), Some(alloc)) = (clamp(), list.budget(), alloc_gpu()) else {
        return false;
    };
    let mut constants = [0u32; CONSTANTS];
    constants[4] = if after { BATCH_START | BATCH_AFTER } else { BATCH_START };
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
/// at most `per_part` groups. With `again`, the arguments of its run after
/// the batch follow ([`Clamped`]). No barrier: the caller orders the batch's
/// clamps before its executions.
pub(crate) fn mesh_records_batch_args(
    list: &HostList,
    src: (&ID3D12Resource, u64),
    count: Option<(&ID3D12Resource, u64)>,
    stride: u32,
    (per_part, corners, rb): (u32, u32, u32),
    (ring, ring_bytes): (u64, u64),
    k: usize,
    again: bool,
) -> Option<Clamped> {
    let spec = (10, stride, 1);
    validate_layout(spec, src.1, count.map(|(_, off)| off))?;
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_VALIDATE);
    let (c, budget) = (clamp()?, list.budget()?);
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_LOOKUP);
    let (dst, at) = list.indirect_slot(BATCH_RECORD_BYTES * (1 + u64::from(again)))?;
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
    let how = RECORDS | RECORDS_BATCHED | if again { RECORDS_AGAIN } else { 0 };
    record_clamp_at(c, &list.list(), (&dst, at), budget, src, count, spec, how, words)
        .then_some((dst, at, at + BATCH_RECORD_BYTES))
}

/// A batched record's arguments: the buffer, where its own are, and where those of its run after
/// the batch are (empty unless the ring had no room for it), if they were asked for (`again`).
pub(crate) type Clamped = (ID3D12Resource, u64, u64);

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

/// Clamps a batch's records in as few dispatches as possible: records whose arguments (and
/// counts) live in the same buffers share one dispatch. Same output as
/// [`mesh_records_batch_args`] per record; None where a record can't be clamped. `again`: with
/// the arguments of a second run, after the batch, for what the ring has no room for.
pub(crate) fn mesh_batch_clamps(
    list: &HostList,
    items: &[FoldItem<'_>],
    (ring, ring_bytes): (u64, u64),
    again: bool,
) -> Vec<Option<Clamped>> {
    if !fold_on() {
        return items
            .iter()
            .map(|it| mesh_records_batch_args(list, it.src, it.count, it.stride, it.sizes, (ring, ring_bytes), it.k, again))
            .collect();
    }
    let mut out: Vec<Option<Clamped>> = (0..items.len()).map(|_| None).collect();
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
    let mut passes: Vec<Pass> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let Some((src_gpu, ..)) = addressed[i] else {
            i += 1;
            continue;
        };
        // Find the run of records sharing buffers.
        let mut run_count: Option<u64> = None;
        let mut j = i;
        while j < items.len() {
            let Some((s, _, count_gpu, _, has)) = addressed[j] else { break };
            if s != src_gpu || (has && run_count.is_some_and(|r| r != count_gpu)) {
                break;
            }
            if has {
                run_count = Some(count_gpu);
            }
            j += 1;
        }
        let n = j - i;
        let (Some((dst, at)), Some((table, words))) =
            (list.indirect_slot(BATCH_RECORD_BYTES * n as u64 * (1 + u64::from(again))), list.scratch((n * FOLD_WORDS * 4) as u64))
        else {
            i = j;
            continue;
        };
        // SAFETY: `n * FOLD_WORDS` words of upload memory the list holds until it is reset.
        let table_words = unsafe { std::slice::from_raw_parts_mut(words.cast::<u32>(), n * FOLD_WORDS) };
        for (m, it) in items[i..j].iter().enumerate() {
            let Some((_, args_off, _, count_off, has)) = addressed[i + m] else { continue };
            table_words[m * FOLD_WORDS..(m + 1) * FOLD_WORDS].copy_from_slice(&[
                args_off,
                count_off,
                u32::from(has),
                it.k.min(PLACE_WORDS - 1) as u32,
                it.sizes.0.min(most_record_groups()),
                it.sizes.1,
                it.sizes.2,
                0,
            ]);
            out[i + m] = Some((dst.clone(), at + BATCH_RECORD_BYTES * m as u64, at + BATCH_RECORD_BYTES * (n + m) as u64));
        }
        let first = &items[i];
        let constants = [
            10,
            first.stride,
            n as u32,
            0,
            RECORDS | RECORDS_BATCHED | RECORDS_FOLDED | if again { RECORDS_AGAIN } else { 0 },
            0,
            first.sizes.0.min(most_record_groups()),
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
        i = j;
    }
    record_passes(c, &list.list(), budget, &passes);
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
/// With [`BATCH_START`]: left where the batch before ended.
const BATCH_AFTER: u32 = 256;
/// With [`RECORDS_BATCHED`]: the whole batch in one dispatch ([`mesh_batch_clamps`]).
const RECORDS_FOLDED: u32 = 512;
/// With [`RECORDS_BATCHED`]: and the arguments of a second run for what the ring has no room for.
const RECORDS_AGAIN: u32 = 1024;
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
/// [`PART`] groups in x at a render size the layer gives. Every program made
/// of the same source, for the player's settings pick between them: the
/// lamps' shadow masks are cleaned up by other programs with traced lamp
/// shadows set on, and by programs of one tile a group instead of two.
/// By hash, in order.
const OVER: &[&str] = &[
    "04e36794ef6fdf63", // DenoiseShadowMask: as 0ea6fac38d096770
    "0ea6fac38d096770", // DenoiseShadowMaskLDSPacked: by content
    "0f303afc7d91c03a", // TrailMapBlitBlurCombineFade_indirect: 65,536 at any size
    "0ffd3b911e35e7d0", // TemporalResolve1_Opaque_FrameStatistics: as 34992f2b65a789a5
    "1963cfb471a3cf19", // DenoiseShadowMaskPacked: as 0ea6fac38d096770
    "1990de5f0da40d2e", // FinalGather_1_1_0_0: as 940c2635dc1312f4
    "1a90e86251be0059", // IndirectApplyDiffusionInScattering: 58,320 at 2160p Quality, ~130,000 native
    "1f1fbd86759b3da2", // ProjDecalReduceClassification_Scalarized: 129,600 at 2160p
    "20b29129b7ef19a1", // FinalGather_1_1_1_1: as 940c2635dc1312f4
    "280ca1bc1c661b09", // FinalGather_0_0_0_0: as 940c2635dc1312f4
    "2dc364df5d3278b8", // FinalGather_0_1_1_0: 115,200 at 1440p
    "34992f2b65a789a5", // TemporalResolve1_Alpha: 129,600 at 2160p
    "4e816e1ef600ddcf", // TraceShadowRays_Fullres: as 559d9f0184e15fe3
    "4ffbe3ba14ce55f2", // FinalGather_0_0_0_1: as 940c2635dc1312f4
    "50d8d611c254e5ed", // FinalGather_0_1_0_0: as 940c2635dc1312f4
    "559d9f0184e15fe3", // TraceShadowRays_Checkerboard: by content
    "6547aeeef562cc81", // TemporalResolve1_Opaque: as 34992f2b65a789a5
    "6a6ba6d64dfab671", // FinalGather_0_0_1_1: as 940c2635dc1312f4
    "6f2179fb967ad15a", // FinalGather_0_0_1_0: as 940c2635dc1312f4
    "6f6258015564a908", // FinalGather_1_0_1_0: as 940c2635dc1312f4
    "71883e40620a567a", // TemporalResolve2_Opaque_FrameStatistics: 129,600 at 2160p
    "731a39171b568298", // IndirectApplyDiffusionInScattering_HeatHaze: as 1a90e86251be0059
    "743d27046a4314fb", // FinalGather_1_0_1_1: as 940c2635dc1312f4
    "940c2635dc1312f4", // FinalGather_1_1_1_0: 115,200 at 1440p
    "9a33a94e28209a2f", // TemporalResolve2_Water: as 71883e40620a567a
    "a7ea75e2653e54d1", // DenoiseShadowMaskLDS: as 0ea6fac38d096770
    "b1eb5db361c10621", // DenoiseShadowMaskPoissonDisc: as 0ea6fac38d096770
    "b96880482a17f632", // ProjDecalReduceClassification_Vectorized
    "c07823591d4c66c0", // DenoiseShadowMaskPoissonDiscPacked: as 0ea6fac38d096770
    "c4183d3cbee28e8e", // ProjDecalResolve_Vectorized
    "c940b98b5601d7a8", // FinalGather_1_1_0_1: as 940c2635dc1312f4
    "cad2edef5ecea3ba", // Transmission: 129,600 at 2160p
    "cdaa46da629ca631", // TemporalResolve1_Water: as 34992f2b65a789a5
    "d0e2a82c01b3fdf1", // FinalGather_0_1_0_1: as 940c2635dc1312f4
    "d19c3febe49c9d35", // FinalGather_0_1_1_1: as 940c2635dc1312f4
    "dcfecfae48dceed5", // FinalGather_1_0_0_1: as 940c2635dc1312f4
    "e4a9f58e3acfcf7b", // ProjDecalResolve_Scalarized
    "fbfcd5cf080a1ed0", // FinalGather_1_0_0_0: as 940c2635dc1312f4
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
        l.SetComputeRootUnorderedAccessView(5, alloc_gpu().unwrap_or(budget));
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
    record_passes(c, l, budget, &[(src_gpu, count_gpu, dst_gpu, constants, records, src_gpu)]);
    true
}

/// One pass of the clamp: the source, count (or table) and destination
/// GPU addresses, its constants, and its records.
/// The last address is the fold table (unused when not folded).
type Pass = (u64, u64, u64, [u32; CONSTANTS], u32, u64);

/// Records `passes` into `l`, the passes alone (the caller orders them,
/// [`clamp_into_at`]).
fn record_passes(c: &Clamp, l: &ID3D12GraphicsCommandList, budget: u64, passes: &[Pass]) {
    crate::meshsteps::lap(crate::meshsteps::Step::F_A_PREP);
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::IndirectBounded, 1);
    // SAFETY: an open list; our root signature and pipeline; live source,
    // count, scratch destination, and budget buffers. `src` and `count` stay
    // in `COMMON` / `GENERIC_READ` via implicit buffer promotion, and the
    // scratch destination stays `COMMON`, as the host copies do.
    unsafe {
        let mut bound = false;
        for &(src_gpu, count_gpu, dst_gpu, constants, records, fold_gpu) in passes {
            if records == 0 {
                continue;
            }
            if crate::meshsteps::active() {
                crate::meshsteps::clamp_pass([budget, alloc_gpu().unwrap_or(budget), src_gpu, count_gpu, dst_gpu], &constants);
            }
            if !bound {
                l.SetComputeRootSignature(&c.root);
                l.SetPipelineState(&c.pso);
                l.SetComputeRootUnorderedAccessView(4, budget);
                l.SetComputeRootUnorderedAccessView(5, alloc_gpu().unwrap_or(budget));
                bound = true;
                crate::meshsteps::lap(crate::meshsteps::Step::F_A_STATE);
            }
            l.SetComputeRoot32BitConstants(0, CONSTANTS as u32, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, src_gpu);
            l.SetComputeRootShaderResourceView(2, count_gpu);
            l.SetComputeRootUnorderedAccessView(3, dst_gpu);
            l.SetComputeRootShaderResourceView(6, fold_gpu);
            crate::meshsteps::lap(crate::meshsteps::Step::F_A_CONSTS);
            l.Dispatch(records.div_ceil(64), 1, 1);
            crate::meshsteps::lap(crate::meshsteps::Step::F_A_DISPATCH);
        }
    }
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

    /// What cleans up and traces the shadow masks is one of several
    /// programs, by the player's settings, over the same records.
    #[test]
    fn each_settings_programs_run_in_parts() {
        let masks = [
            "0ea6fac38d096770", "a7ea75e2653e54d1", "1963cfb471a3cf19", "04e36794ef6fdf63", "b1eb5db361c10621",
            "c07823591d4c66c0", "559d9f0184e15fe3", "4e816e1ef600ddcf",
        ];
        for hash in masks {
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

    /// A batch's clamp run on `device`: records asking for `groups` groups of
    /// `rb` bytes, in the ring from `start` to `end`. Each record's place and
    /// groups, then budget words 10 (left out) and 11 (asked for).
    fn batch_on(device: &ID3D12Device, groups: &[u32], rb: u32, ring: (u32, u32)) -> (Vec<(u32, u32)>, u32, u32) {
        let (places, budget) = batches_of(device, groups, &[groups.len()], rb, ring, false);
        (places.iter().map(|p| (p.0, p.1)).collect(), budget[10], budget[11])
    }

    /// The clamps of batches of `sizes` records, one after the other, each from where the one
    /// before ended: each record's place, groups, and (with `again`) groups of its second run;
    /// then the budget words.
    fn batches_of(
        device: &ID3D12Device,
        groups: &[u32],
        sizes: &[usize],
        rb: u32,
        (start, end): (u32, u32),
        again: bool,
    ) -> (Vec<(u32, u32, u32)>, Vec<u32>) {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::core::Interface;
        let n = groups.len();
        let buffer = |kind: D3D12_HEAP_TYPE, bytes: usize| -> ID3D12Resource {
            let (flags, state) = match kind {
                D3D12_HEAP_TYPE_DEFAULT => (D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
                D3D12_HEAP_TYPE_UPLOAD => (D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ),
                _ => (D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST),
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut made = None;
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            // SAFETY: plain creation of a buffer.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.expect("a buffer");
            made.expect("a buffer")
        };
        // The records' arguments, then the folded table.
        let mut words: Vec<u32> = groups.iter().flat_map(|&g| [g, 1, 1]).collect();
        let table_at = words.len() * 4;
        for k in 0..n as u32 {
            words.extend([k * 12, 0, 0, k, 4096, 3, rb, 0]);
        }
        let (dst_bytes, alloc_bytes) = (2 * n * BATCH_RECORD_BYTES as usize, 8192);
        let given = buffer(D3D12_HEAP_TYPE_UPLOAD, words.len() * 4);
        let [dst, budget, alloc] = [dst_bytes, 256, alloc_bytes].map(|b| buffer(D3D12_HEAP_TYPE_DEFAULT, b));
        let back = buffer(D3D12_HEAP_TYPE_READBACK, dst_bytes + 256);
        // SAFETY: plain D3D12 calls on objects made here, which live until the queue is done.
        unsafe {
            let mut to = std::ptr::null_mut();
            given.Map(0, None, Some(&mut to)).expect("mapped");
            std::ptr::copy_nonoverlapping(words.as_ptr(), to.cast(), words.len());
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let l: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            let c = make_for(device).expect("the clamp");
            let at = given.GetGPUVirtualAddress();
            l.SetComputeRootSignature(&c.root);
            l.SetPipelineState(&c.pso);
            for (param, gpu) in [(1, at), (2, at)] {
                l.SetComputeRootShaderResourceView(param, gpu);
            }
            for (param, buffer) in [(4, &budget), (5, &alloc)] {
                l.SetComputeRootUnorderedAccessView(param, buffer.GetGPUVirtualAddress());
            }
            let uav = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
            let mut from = 0usize;
            for &size in sizes {
                l.SetComputeRootShaderResourceView(6, at + (table_at + from * FOLD_WORDS * 4) as u64);
                l.SetComputeRootUnorderedAccessView(3, dst.GetGPUVirtualAddress() + 2 * from as u64 * BATCH_RECORD_BYTES);
                let mut first = [0u32; CONSTANTS];
                (first[4], first[9]) = (if from == 0 { BATCH_START } else { BATCH_START | BATCH_AFTER }, start);
                l.SetComputeRoot32BitConstants(0, CONSTANTS as u32, first.as_ptr().cast(), 0);
                l.Dispatch(1, 1, 1);
                l.ResourceBarrier(std::slice::from_ref(&uav));
                let how = RECORDS | RECORDS_BATCHED | RECORDS_FOLDED | if again { RECORDS_AGAIN } else { 0 };
                let all = [10, 12, size as u32, 0, how, 0, 4096, 3, 1, rb, 0, 0, end, 0];
                l.SetComputeRoot32BitConstants(0, CONSTANTS as u32, all.as_ptr().cast(), 0);
                l.Dispatch(size.div_ceil(64) as u32, 1, 1);
                l.ResourceBarrier(std::slice::from_ref(&uav));
                from += size;
            }
            for (from, at, bytes) in [(&dst, 0, dst_bytes), (&budget, dst_bytes, 256)] {
                l.ResourceBarrier(&[crate::host::transition(from, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                l.CopyBufferRegion(&back, at as u64, from, 0, bytes as u64);
            }
            l.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(l.cast().expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("signalled");
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).expect("done");
            let mut from = std::ptr::null_mut();
            back.Map(0, None, Some(&mut from)).expect("mapped");
            let read = std::slice::from_raw_parts(from.cast::<u32>(), (dst_bytes + 256) / 4);
            let mut places = Vec::new();
            let mut from = 0usize;
            for &size in sizes {
                for k in 0..size {
                    let [own, second] = [k, size + k].map(|k| &read[(2 * from + k) * 12..][..12]);
                    for w in [own, second] {
                        assert_eq!((w[0], w[2]), (w[5], w[8]), "record {k}: its draw is not its dispatch's");
                    }
                    assert_eq!(second[0], 0, "record {k}: its second run is not at the ring's start");
                    places.push((own[0], own[2], second[2]));
                }
                from += size;
            }
            (places, read[dst_bytes / 4..].to_vec())
        }
    }

    /// With `again`, what the ring has no room for has its groups in the second run, and nothing
    /// else has; it is told apart from what is not drawn at all.
    fn second_runs_on(device: &ID3D12Device) {
        let (rb, mib) = (1000u32, 1u32 << 20);
        let many: Vec<u32> = (0..128).map(|k| k * 7 % 40).collect();
        let mut one_large = many[..60].to_vec();
        one_large[9] = 1040;
        for groups in [&many, &one_large, &vec![3; 70]] {
            let (places, budget) = batches_of(device, groups, &[groups.len()], rb, (0, mib), true);
            assert!(places.iter().zip(groups).all(|(p, &g)| p.1 + p.2 == g && (p.1 == 0 || p.2 == 0)));
            let second = places.iter().filter(|p| p.2 > 0).count();
            assert_eq!((budget[3] as usize, budget[10]), (second, 0));
            assert_eq!(second > 0, groups.len() != 70);
        }
    }

    /// The second batch of a pair takes what the first left, more than a half or less, and
    /// touches nothing of the first's.
    fn pairs_share_on(device: &ID3D12Device) {
        let (rb, mib) = (1024u32, 1u32 << 20);
        // (of 1,024 KiB: 700 and 300 fit, and 300 and 700; 700 and 400 do not)
        for (sizes, lost) in [([700u32, 300], 0), ([300, 700], 0), ([700, 400], 1)] {
            let groups: Vec<u32> = sizes.iter().flat_map(|&s| [s / 10; 10]).collect();
            let (places, budget) = batches_of(device, &groups, &[10, 10], rb, (0, mib), false);
            let mut taken: Vec<(u32, u32)> = places.iter().filter(|p| p.1 > 0).map(|p| (p.0, p.0 + p.1 * rb)).collect();
            taken.sort_unstable();
            assert!(taken.windows(2).all(|w| w[0].1 <= w[1].0) && taken.iter().all(|t| t.1 <= mib), "{sizes:?}");
            assert_eq!(budget[10] > 0, lost > 0, "{sizes:?}");
            // What one batch asked for, not the pair.
            assert_eq!(budget[11] << 8, sizes[0].max(sizes[1]) * rb, "{sizes:?}");
        }
    }

    /// Records given room do not overlap and lie in the ring; one that is
    /// left out would not have fitted in what is left; which ones they are
    /// does not change from run to run; what was asked for is told whole.
    fn batches_on(device: &ID3D12Device) {
        let (rb, mib) = (1000u32, 1u32 << 20);
        let size = |g: u32| (g * rb).next_multiple_of(256);
        let small: Vec<u32> = (0..60).map(|k| k % 12).collect();
        // One record in the way that asks for more than is left, among small ones.
        let mut one_large = small.clone();
        one_large[2] = 1000;
        one_large[9] = 900;
        // Two groups of threads, past the room.
        let many: Vec<u32> = (0..128).map(|k| 1 + k * 7 % 40).collect();
        for (name, groups, whole) in [("small", &small, true), ("one large", &one_large, false), ("many", &many, false)] {
            for start in [0, mib] {
                let end = start + mib;
                let (places, lost, asked) = batch_on(device, groups, rb, (start, end));
                let mut taken: Vec<(u32, u32)> =
                    places.iter().filter(|p| p.1 > 0).map(|&(at, g)| (at, at + size(g))).collect();
                taken.sort_unstable();
                assert!(taken.iter().all(|t| t.0 >= start && t.1 <= end), "{name}: out of the ring");
                assert!(taken.windows(2).all(|w| w[0].1 <= w[1].0), "{name}: records overlap");
                let left = mib - taken.iter().map(|t| t.1 - t.0).sum::<u32>();
                let out: Vec<usize> = (0..groups.len()).filter(|&k| groups[k] > 0 && places[k].1 == 0).collect();
                assert!(places.iter().zip(groups).all(|(p, &g)| p.1 == g || p.1 == 0), "{name}: cut");
                assert_eq!(lost as usize, out.len(), "{name}");
                assert_eq!(out.is_empty(), whole, "{name}");
                assert!(out.iter().all(|&k| size(groups[k]) > left), "{name}: {out:?} left out with {left} bytes free");
                assert_eq!(u64::from(asked) << 8, groups.iter().map(|&g| u64::from(size(g))).sum::<u64>(), "{name}");
                if groups.len() <= 64 {
                    // (where each lies may change: a card with several waves a group gives places in their order)
                    let groups_of = |places: &[(u32, u32)]| places.iter().map(|p| p.1).collect::<Vec<u32>>();
                    let again = batch_on(device, groups, rb, (start, end)).0;
                    assert_eq!(groups_of(&again), groups_of(&places), "{name}: another choice");
                }
            }
        }
    }

    #[test]
    #[ignore = "makes a device"]
    fn a_batch_leaves_out_only_what_does_not_fit() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter. (The software
        // adapter faults on the clamp, as on the one before this test.)
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a device");
        let device = device.expect("a device");
        batches_on(&device);
        second_runs_on(&device);
        pairs_share_on(&device);
    }
}
