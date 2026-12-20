// The title's world irradiance cache fed from our probes (`crate::screenprobes::worldcache`, LARP_PROBE_WORLD_CACHE=1).
// Pasted at the end of the pass's text only with the switch: without it the text, and so every program, is as before.
//
// The cache (the title's): 5 levels of 32 x 32 x 32 cells about the camera, a cell `z + Nz y + Nz Nxy x + Nxy Nxy Nz L`;
// its constants (2044 bytes) hold the cells across and up at 0x58c and 0x590, the levels at 0x730, a level's box as
// (offset, scale) at 0x634 + 16 L (and z's scale at 0x690 + 16 L), its centre and half size at 0x594 + 16 L (z's half
// size at 0x5f0 + 16 L). The activation is a byte a cell (64: wanted; the title counts it down a frame at a time), the
// virtual table a word a cell (-1: none, bit 29: not ready, else the probe in bits 0-16), a probe 56 bytes of halves:
// L2 SH of radiance / 8, as (L00.rgb, L11.r) (L1-1.rgb, L11.g) (L10.rgb, L11.b) (L21.rgb, L22.r) (L2-1.rgb, L22.g)
// (L2-2.rgb, L22.b) (L20.rgb, a half of the title's own).
//
// The views, on root parameters the trace leaves free at these dispatches: u7 the activation (marks) or the probes'
// SH (fill), t6 the virtual table, t7 the cache's constants, u0 our store (fill). b0's spare slots: the bytes or cells
// the target holds, the probes the SH buffer holds, whether the log's counts are kept, and the store's bits
// (`screenprobes_cache_trace.hlsli`, pasted before the trace).
//
// Our store: the cache's light kept where it is in the world, so a cell keeps the light our probes gave it while it is
// off screen. A slot of 64 bytes for each cell of the title's cache, at the cell's world index wrapped (as the occupancy
// grid's), whatever probe the title gives the cell: the SH as the title's probe holds it (14 words), then the world
// cell that wrote it (x and y in the low and high halves of word 14, z in word 15's low half, bit 16 set). A slot whose
// tag names another cell holds nothing for this one. After the slots, the levels as the fill last saw them, for the
// trace: (cells across, up, levels, 1), then a level's (centre, half size across) and (half size up) in 32 bytes.
RWByteAddressBuffer wc_target : register(u7);
#define wc_table lamps
#define wc_consts lamp_colours
#define wc_limit unused1
#define wc_probes_most unused2
#define wc_counting unused3
#define wc_store words
// In `sky`: the room's mean light (rgb, the probes inside), the probes counted, then the log's counts: probes that
// marked a cell, cells with a probe, cells written from a probe and with the room's mean, and their L0's luminance x 16;
// then this frame's k; then cells written from kept light, from their neighbours, the rays answered from the store and
// as before (`screenprobes_cache_trace.hlsli`), and the cells whose slot holds light.
static const uint WC_AT = 256;
static const uint WC_MARKED = WC_AT + 20;
static const uint WC_FOUND = WC_AT + 24;
static const uint WC_FROM_PROBE = WC_AT + 28;
static const uint WC_FROM_ROOM = WC_AT + 32;
static const uint WC_L0 = WC_AT + 36;
static const uint WC_K = WC_AT + 40;
static const uint WC_KEPT = WC_AT + 44;
static const uint WC_NEAR = WC_AT + 48;
static const uint WC_HELD = WC_AT + 60;
// Cells written before the title's sampling (`cache_sampled`).
static const uint WC_SAMPLED = WC_AT + 64;
// The last k the room's mean was made with, past the counts the log sets to zero.
static const uint WC_K_KEPT = WC_AT + 72;
static const float WC_PI = 3.14159265;
// The store's slots (the title's 32 x 32 x 32 x 5 cells), their bytes, and where the levels are after them.
static const uint WC_SLOTS = 163840;
static const uint WC_SLOT = 64;
static const uint WC_HEAD = WC_SLOTS * WC_SLOT;
// A cell's light from a probe on screen goes into what its slot holds by this share a frame at 30 frames a second
// (`eased`): an exponential mean over about 19 frames, as long as the title's own resolve keeps (up to 16), so one
// frame's jittered rays or another nearest probe do not swing the cell, and a light turned on reaches 95 % in a second.
static const float WC_BLEND = 0.1;
// The steps of a ray through the store, a cell of the finest level each.
static const uint WC_RAY_STEPS = 8;

// The level of the cache whose box holds the camera-relative point `p`, and the point in that level's cells (the
// cells across and up as floats); false past the last level.
bool wc_level(float3 p, out uint level, out float3 g) {
    uint2 n = wc_consts.Load2(0x58c);
    uint levels = min(wc_consts.Load(0x730), 16u);
    level = 0;
    g = 0;
    for (uint l = 0; l < levels; l++) {
        float4 a = asfloat(wc_consts.Load4(0x634 + 16 * l));
        float sz = asfloat(wc_consts.Load(0x690 + 16 * l));
        float3 c = float3(p.x * a.w + a.x, p.y * a.w + a.y, p.z * sz + a.z);
        if (all(abs(c) < 1)) {
            level = l;
            g = (c * 0.5 + 0.5) * float3(n.x, n.x, n.y);
            return true;
        }
    }
    return false;
}

uint wc_cell(int3 c, uint level) {
    uint2 n = wc_consts.Load2(0x58c);
    return uint(c.z) + n.y * uint(c.y) + n.y * n.x * uint(c.x) + n.x * n.x * n.y * level;
}

// The world cell of camera-relative point `p` (the camera at `e`) in cells of `s` (across, across, up) of a level of
// `n` (across, up) cells: its slot in the store and the tag that names it.
void wc_world(float3 p, float3 e, float3 s, uint2 n, uint level, out uint slot, out uint2 tag) {
    int3 c = int3(floor((e + p) / s));
    int3 m = int3(n.x, n.x, n.y);
    uint3 u = uint3(((c % m) + m) % m);
    slot = u.z + n.y * u.y + n.y * n.x * u.x + n.x * n.x * n.y * level;
    tag = uint2((uint(c.x) & 0xffffu) | (uint(c.y) << 16), (uint(c.z) & 0xffffu) | (1u << 16));
}

uint wc_halves(float a, float b) {
    return f32tof16(clamp(a, -65000, 65000)) | (f32tof16(clamp(b, -65000, 65000)) << 16);
}
float2 wc_two(uint w) {
    return float2(f16tof32(w & 0xffffu), f16tof32(w >> 16));
}
// The 14 words of an SH at byte `at` (the title's order) as its nine coefficients.
void wc_load(RWByteAddressBuffer b, uint at, out float3 c[9]) {
    uint4 w0 = b.Load4(at), w1 = b.Load4(at + 16), w2 = b.Load4(at + 32);
    uint2 w3 = b.Load2(at + 48);
    float2 h0 = wc_two(w0.x), h1 = wc_two(w0.y), h2 = wc_two(w0.z), h3 = wc_two(w0.w);
    float2 h4 = wc_two(w1.x), h5 = wc_two(w1.y), h6 = wc_two(w1.z), h7 = wc_two(w1.w);
    float2 h8 = wc_two(w2.x), h9 = wc_two(w2.y), h10 = wc_two(w2.z), h11 = wc_two(w2.w);
    float2 h12 = wc_two(w3.x), h13 = wc_two(w3.y);
    c[0] = float3(h0.x, h0.y, h1.x);
    c[1] = float3(h2.x, h2.y, h3.x);
    c[2] = float3(h4.x, h4.y, h5.x);
    c[3] = float3(h1.y, h3.y, h5.y);
    c[4] = float3(h10.x, h10.y, h11.x);
    c[5] = float3(h8.x, h8.y, h9.x);
    c[6] = float3(h12.x, h12.y, h13.x);
    c[7] = float3(h6.x, h6.y, h7.x);
    c[8] = float3(h7.y, h9.y, h11.y);
}
// The nine coefficients as the 14 words at byte `at`, the 28th half's high bits (the title's own) from `kept`.
void wc_save(RWByteAddressBuffer b, uint at, float3 c[9], uint kept) {
    b.Store4(at, uint4(wc_halves(c[0].r, c[0].g), wc_halves(c[0].b, c[3].r), wc_halves(c[1].r, c[1].g), wc_halves(c[1].b, c[3].g)));
    b.Store4(at + 16, uint4(wc_halves(c[2].r, c[2].g), wc_halves(c[2].b, c[3].b), wc_halves(c[7].r, c[7].g), wc_halves(c[7].b, c[8].r)));
    b.Store4(at + 32, uint4(wc_halves(c[5].r, c[5].g), wc_halves(c[5].b, c[8].g), wc_halves(c[4].r, c[4].g), wc_halves(c[4].b, c[8].b)));
    b.Store2(at + 48, uint2(wc_halves(c[6].r, c[6].g), (f32tof16(clamp(c[6].b, -65000, 65000)) & 0xffffu) | kept));
}
// The L00 of the SH at byte `at`.
float3 wc_l00(RWByteAddressBuffer b, uint at) {
    uint2 w = b.Load2(at);
    return float3(wc_two(w.x), f16tof32(w.y & 0xffffu));
}

// A thread a probe record: the cell corner of the eight about the probe's point that faces back along the view ray most
// (as the title's own trace marks it) is marked wanted, 64, in the activation.
[numthreads(64, 1, 1)]
void cache_marks(uint3 id : SV_DispatchThreadID)
{
    uint p = id.x;
    if (p >= probes) return;
    uint3 w = records.Load3(p * 12);
    float z = asfloat(w.y);
    if (!(z > 0 && z < 1e5)) return;
    float3 x = position(basis(), float2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), z, render_size());
    uint level;
    float3 g;
    if (!wc_level(x, level, g)) return;
    uint2 n = wc_consts.Load2(0x58c);
    int3 base = int3(g - 0.5);
    float3 back = -normalize(x);
    float best = -2;
    int3 chosen = int3(-1, -1, -1);
    for (uint k = 0; k < 8; k++) {
        int3 c = base + int3((k >> 2) & 1, (k >> 1) & 1, k & 1);
        if (any(c < 0) || c.x >= int(n.x) || c.y >= int(n.x) || c.z >= int(n.y)) continue;
        float s = dot(normalize(float3(c) + 0.5 - g), back);
        if (s > best) {
            best = s;
            chosen = c;
        }
    }
    if (chosen.x < 0) return;
    uint cell = wc_cell(chosen, level);
    if (cell >= wc_limit) return;
    uint at = cell & ~3u, shift = (cell & 3u) * 8;
    // Every writer writes 64: clear the byte, then set it.
    wc_target.InterlockedAnd(at, ~(0xffu << shift));
    wc_target.InterlockedOr(at, 64u << shift);
    if (wc_counting != 0) sky.InterlockedAdd(WC_MARKED, 1);
}

groupshared float4 wc_sums[256];
groupshared uint wc_counts[256];
// The room's mean light: the mean of the probes inside a room (stencil bit 3 at the probe's pixel), with how many are
// inside and how many were counted. One group. With the store, its levels as the fill sees them (for the trace).
[numthreads(256, 1, 1)]
void cache_room(uint gi : SV_GroupIndex)
{
    float2 size = render_size();
    int2 hi = int2(size) - 1;
    float4 s = 0;
    uint all_n = 0;
    for (uint p = gi; p < probes; p += 256) {
        uint3 w = records.Load3(p * 12);
        if (!(asfloat(w.y) >= 0)) continue;
        all_n++;
        int2 px = clamp(int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), 0, hi);
        if (!(has_stencil != 0 && (stencil[px].g & stencil_bits) != 0)) continue;
        float3 m = un_e5(means.Load(p * 4));
        if (all(m == m) && all(m < 1e30)) s += float4(m, 1);
    }
    wc_sums[gi] = s;
    wc_counts[gi] = all_n;
    if ((wc_store_bits & WC_READ) != 0 && gi < 8) {
        uint2 n = wc_consts.Load2(0x58c);
        uint levels = min(wc_consts.Load(0x730), 8u);
        if (gi == 0) wc_store.Store4(WC_HEAD, uint4(n, levels, n.x * n.x * n.y * levels <= WC_SLOTS ? 1 : 0));
        if (gi < levels) {
            wc_store.Store4(WC_HEAD + 16 + 32 * gi, wc_consts.Load4(0x594 + 16 * gi));
            wc_store.Store4(WC_HEAD + 32 + 32 * gi, uint4(wc_consts.Load(0x5e4 + 16 * gi + 12), 0, 0, 0));
        }
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint b = 128; b > 0; b >>= 1) {
        if (gi < b) {
            wc_sums[gi] += wc_sums[gi + b];
            wc_counts[gi] += wc_counts[gi + b];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0) {
        float4 t = wc_sums[0];
        sky.Store4(WC_AT, uint4(asuint(t.w > 0 ? t.rgb / t.w : 0), uint(t.w)));
        sky.Store(WC_AT + 16, wc_counts[0]);
        sky.Store(WC_K, k_now.Load(0));
        sky.Store(WC_K_KEPT, k_now.Load(0));
    }
}

float3 wc_safe(float3 c) {
    return all(c == c) && all(abs(c) < 1e30) ? c : 0;
}

// A thread a cell of the cache: a cell the virtual table gives a probe is written our light. On screen, in front of
// (or at most a cell behind) the nearest of our probes in the 3 x 3 tiles about it, and that probe inside a room: the
// SH of the probe's 64 texels (its hemisphere; the other half its mean), with the store blended into what its slot
// holds (WC_BLEND) and written from that. A probe outside: the title's value is kept. Off screen, behind the camera,
// hidden or with no probe near: what the cell's slot holds where it holds light (the light kept); else inside a room
// (half of our probes or more inside) the mean L0 of the slots of its six neighbours that hold light, or with none the
// room's mean light, as L0 alone (neither is stored), so no cell inside is lit by the sky; outside the title's value
// is kept. Without the store (WC_READ clear) a cell off screen inside takes the room's mean.
[numthreads(64, 1, 1)]
void cache_fill(uint3 id : SV_DispatchThreadID)
{
    uint cell = id.x;
    if (cell >= wc_limit) return;
    uint e = wc_table.Load(cell * 4);
    if (e == 0xffffffffu || ((e >> 29) & 1u) != 0) return;
    uint probe = e & 0x1ffffu;
    if (probe >= wc_probes_most) return;
    uint2 n = wc_consts.Load2(0x58c);
    uint per = n.x * n.x * n.y;
    uint levels = wc_consts.Load(0x730);
    if (per == 0 || cell / per >= levels) return;
    if (wc_counting != 0) sky.InterlockedAdd(WC_FOUND, 1);
    uint level = cell / per, rest = cell % per;
    uint3 c = uint3(rest / (n.y * n.x), (rest / n.y) % n.x, rest % n.y);
    float4 box = asfloat(wc_consts.Load4(0x594 + 16 * level));
    float half_z = asfloat(wc_consts.Load(0x5e4 + 16 * level + 12));
    float3 u = (float3(c) + 0.5) / float3(n.x, n.x, n.y) * 2 - 1;
    float3 centre = box.xyz + float3(box.w * u.x, box.w * u.y, half_z * u.z);
    float size_m = 2 * max(box.w / n.x, half_z / n.y);
    // The cell's slot in our store, and whether it holds this cell's light.
    float3 cell_size = float3(2 * box.w / n.x, 2 * box.w / n.x, 2 * half_z / n.y);
    bool stored = (wc_store_bits & WC_READ) != 0 && per * levels <= WC_SLOTS && all(cell_size > 0);
    uint slot = 0;
    uint2 tag = 0;
    // (The title's frame constants are bound only where the store is.)
    float3 at_eye = 0;
    [branch] if (stored) {
        at_eye = eye();
        wc_world(centre, at_eye, cell_size, n, level, slot, tag);
    }
    stored = stored && slot < WC_SLOTS;
    bool held = stored && all(wc_store.Load2(slot * WC_SLOT + 56) == tag);
    if (held && wc_counting != 0) sky.InterlockedAdd(WC_HELD, 1);

    float2 size = render_size();
    int2 hi = int2(size) - 1;
    float3x3 r = basis();
    float3 v = project(inverse3(r), centre, size);
    bool on = v.z > 0.05 && all(v.xy >= 0) && v.x < size.x && v.y < size.y;
    uint near_p = 0xffffffffu;
    float near_d = 1e30, near_z = 0;
    if (on) {
        uint across = (uint(size.x) + 31) / 32;
        int2 tile = int2(uint2(v.xy) / 32);
        for (uint j = 0; j < 36; j++) {
            int2 tc = tile + int2(int(j % 3), int((j / 3) % 3)) - 1;
            if (any(tc < 0) || tc.x >= int(across)) continue;
            uint t = uint(tc.y) * across + uint(tc.x);
            if (t >= tiles) continue;
            uint q = t + tiles * (j / 9);
            uint3 w = records.Load3(q * 12);
            float zq = asfloat(w.y);
            if (!(zq >= 0)) continue;
            float3 xq = position(r, float2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), zq, size);
            float d = dot(xq - centre, xq - centre);
            if (d < near_d) {
                near_d = d;
                near_p = q;
                near_z = zq;
            }
        }
    }
    float k = asfloat(k_now.Load(0)), eighth = asfloat(k_now.Load(12));
    float to_cache = k > 0 && k < 1e20 && eighth > 0 && eighth < 1 ? k * eighth : 0;
    if (to_cache == 0) return;
    float3 sh[9];
    [unroll] for (uint i = 0; i < 9; i++) sh[i] = 0;
    bool seen = near_p != 0xffffffffu && near_d <= 4 * size_m * size_m && v.z <= near_z + size_m;
    if (seen) {
        uint3 w = records.Load3(near_p * 12);
        int2 px = clamp(int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), 0, hi);
        if (!(has_stencil != 0 && (stencil[px].g & stencil_bits) != 0)) return;
        float3 nrm = unpack_normal(w.z);
        float3 mean = 0;
        [loop] for (uint t = 0; t < 128; t++) {
            uint2 tt = uint2(t % 8, (t / 8) % 8);
            uint2 at;
            if (!atlas_at(near_p, tt, at)) return;
            float3 d = texel_direction(tt, nrm);
            float3 l;
            if (t < 64) {
                l = wc_safe(un_e5(image[at]));
                mean += l * (1.0 / 64);
            } else {
                d = -d;
                l = mean;
            }
            sh[0] += l * 0.282095;
            sh[1] += l * (0.488603 * d.y);
            sh[2] += l * (0.488603 * d.z);
            sh[3] += l * (0.488603 * d.x);
            sh[4] += l * (1.092548 * d.x * d.y);
            sh[5] += l * (1.092548 * d.y * d.z);
            sh[6] += l * (0.315392 * (3 * d.z * d.z - 1));
            sh[7] += l * (1.092548 * d.x * d.z);
            sh[8] += l * (0.546274 * (d.x * d.x - d.y * d.y));
        }
        // A texel's solid angle (the map is of equal area: 2 pi / 64 a texel of each half).
        float s = to_cache * (2 * WC_PI / 64);
        [unroll] for (uint i2 = 0; i2 < 9; i2++) sh[i2] *= s;
        if (stored) {
            // Into what the slot holds for this cell; a slot of another cell (or none) takes the light whole.
            if (held) {
                float3 old[9];
                wc_load(wc_store, slot * WC_SLOT, old);
                float a = eased(WC_BLEND);
                [unroll] for (uint i3 = 0; i3 < 9; i3++) sh[i3] = lerp(old[i3], sh[i3], a);
            }
            wc_save(wc_store, slot * WC_SLOT, sh, 0);
            wc_store.Store2(slot * WC_SLOT + 56, tag);
        }
        if (wc_counting != 0) sky.InterlockedAdd(WC_FROM_PROBE, 1);
    } else if (held) {
        // Off screen: the light the cell was given while it was seen.
        wc_load(wc_store, slot * WC_SLOT, sh);
        if (wc_counting != 0) sky.InterlockedAdd(WC_KEPT, 1);
    } else {
        uint4 room = sky.Load4(WC_AT);
        uint counted = sky.Load(WC_AT + 16);
        if (room.w == 0 || room.w * 2 < counted) return;
        float3 near_sum = 0;
        float near_n = 0;
        if (stored) {
            // The six neighbours' kept light, L0 alone.
            for (uint f = 0; f < 6; f++) {
                float3 o = 0;
                o[f / 2] = (f & 1) != 0 ? 1 : -1;
                uint s2;
                uint2 t2;
                wc_world(centre + o * cell_size, at_eye, cell_size, n, level, s2, t2);
                if (s2 < WC_SLOTS && all(wc_store.Load2(s2 * WC_SLOT + 56) == t2)) {
                    near_sum += wc_safe(wc_l00(wc_store, s2 * WC_SLOT));
                    near_n += 1;
                }
            }
        }
        if (near_n > 0) {
            sh[0] = near_sum / near_n;
            if (wc_counting != 0) sky.InterlockedAdd(WC_NEAR, 1);
        } else {
            sh[0] = wc_safe(asfloat(room.xyz)) * (to_cache * 4 * WC_PI * 0.282095);
            if (wc_counting != 0) sky.InterlockedAdd(WC_FROM_ROOM, 1);
        }
    }
    if (wc_counting != 0) sky.InterlockedAdd(WC_L0, uint(clamp(dot(sh[0], float3(0.2126, 0.7152, 0.0722)) * 16, 0, 65535)));
    uint at = probe * 56;
    uint kept = wc_target.Load(at + 52) & 0xffff0000u;
    wc_save(wc_target, at, sh, kept);
}

// Before the title's sampling of the cache (`CS_LightMixer_SampleIrradianceCache`, whose records the record-form
// emitters read: the phone's screen): a thread a cell of its virtual table. A cell whose store slot holds light is
// written that light; inside a room (by the room's mean last made) any other cell the mean L0 of its kept neighbours,
// else the room's mean; outside a cell the store does not hold keeps the title's value. The store is bound at u0,
// the probes' SH the sampling reads at u7.
[numthreads(64, 1, 1)]
void cache_sampled(uint3 id : SV_DispatchThreadID)
{
    uint cell = id.x;
    if (cell >= wc_limit) return;
    uint e = wc_table.Load(cell * 4);
    if (e == 0xffffffffu || ((e >> 29) & 1u) != 0) return;
    uint probe = e & 0x1ffffu;
    if (probe >= wc_probes_most) return;
    uint2 n = wc_consts.Load2(0x58c);
    uint per = n.x * n.x * n.y;
    uint levels = wc_consts.Load(0x730);
    if (per == 0 || cell / per >= levels || per * levels > WC_SLOTS) return;
    uint level = cell / per, rest = cell % per;
    uint3 c = uint3(rest / (n.y * n.x), (rest / n.y) % n.x, rest % n.y);
    float4 box = asfloat(wc_consts.Load4(0x594 + 16 * level));
    float half_z = asfloat(wc_consts.Load(0x5e4 + 16 * level + 12));
    float3 u = (float3(c) + 0.5) / float3(n.x, n.x, n.y) * 2 - 1;
    float3 centre = box.xyz + float3(box.w * u.x, box.w * u.y, half_z * u.z);
    float3 cell_size = float3(2 * box.w / n.x, 2 * box.w / n.x, 2 * half_z / n.y);
    if (!all(cell_size > 0)) return;
    float3 at_eye = eye();
    uint slot;
    uint2 tag;
    wc_world(centre, at_eye, cell_size, n, level, slot, tag);
    if (slot >= WC_SLOTS) return;
    float3 sh[9];
    [unroll] for (uint i = 0; i < 9; i++) sh[i] = 0;
    if (all(wc_store.Load2(slot * WC_SLOT + 56) == tag)) {
        wc_load(wc_store, slot * WC_SLOT, sh);
    } else {
        uint4 room = sky.Load4(WC_AT);
        uint counted = sky.Load(WC_AT + 16);
        if (room.w == 0 || room.w * 2 < counted) return;
        float3 near_sum = 0;
        float near_n = 0;
        for (uint f = 0; f < 6; f++) {
            float3 o = 0;
            o[f / 2] = (f & 1) != 0 ? 1 : -1;
            uint s2;
            uint2 t2;
            wc_world(centre + o * cell_size, at_eye, cell_size, n, level, s2, t2);
            if (s2 < WC_SLOTS && all(wc_store.Load2(s2 * WC_SLOT + 56) == t2)) {
                near_sum += wc_safe(wc_l00(wc_store, s2 * WC_SLOT));
                near_n += 1;
            }
        }
        float k = asfloat(sky.Load(WC_K_KEPT));
        float to_cache = k > 0 && k < 1e20 ? k * 0.125 : 0;
        if (near_n > 0) sh[0] = near_sum / near_n;
        else if (to_cache > 0) sh[0] = wc_safe(asfloat(room.xyz)) * (to_cache * 4 * WC_PI * 0.282095);
        else return;
    }
    if (wc_counting != 0) sky.InterlockedAdd(WC_SAMPLED, 1);
    uint at = probe * 56;
    uint kept = wc_target.Load(at + 52) & 0xffff0000u;
    wc_save(wc_target, at, sh, kept);
}

// A ray of a probe inside that reached nothing on screen (`screenprobes_cache_trace.hlsli`): the cells of the store
// along it, a cell of the finest level a step, up to WC_RAY_STEPS of them or the first solid cell of the occupancy
// grid; the last of them that holds light gives it. That is light arriving at the place the ray would have reached;
// what the surface there sends back is the room's mean colour (the lamps' level's, else 0.35, held to 0.02..0.8) times
// its mean, the L00 x Y00 (radiance), x 8 to the scene's units and x inv_k to this frame's. In the trace the store is
// bound at u7.
bool wc_ray(float3 o, float3 d, float inv_k, inout float3 light) {
    if ((wc_store_bits & WC_READ) == 0 || !(inv_k > 0 && inv_k < 1e20)) return false;
    uint4 head = wc_target.Load4(WC_HEAD);
    if (head.w != 1 || head.x == 0 || head.y == 0) return false;
    uint levels = min(head.z, 8u);
    float3 e = eye();
    float step = 2 * asfloat(wc_target.Load(WC_HEAD + 28)) / head.x;
    if (!(step > 0 && step < 1e4)) return false;
    bool grid = (g4_flags & G4_OCC) != 0;
    int3 origin = occ_origin();
    float3 found = 0;
    bool got = false;
    [loop] for (uint i = 1; i <= WC_RAY_STEPS; i++) {
        float3 p = o + d * (step * i);
        if (grid) {
            int gc = occ_at(int3(floor((e + p) / occ_cell)), origin);
            if (gc >= 0 && occ.Load(gc) == OCC_SOLID) break;
        }
        uint level = levels;
        float3 s = 0;
        for (uint l = 0; l < levels; l++) {
            float4 a = asfloat(wc_target.Load4(WC_HEAD + 16 + 32 * l));
            float hz = asfloat(wc_target.Load(WC_HEAD + 32 + 32 * l));
            float3 off = abs(p - a.xyz);
            if (off.x < a.w && off.y < a.w && off.z < hz) {
                level = l;
                s = float3(2 * a.w / head.x, 2 * a.w / head.x, 2 * hz / head.y);
                break;
            }
        }
        if (level >= levels || !all(s > 0)) break;
        uint slot;
        uint2 tag;
        wc_world(p, e, s, head.xy, level, slot, tag);
        if (slot >= WC_SLOTS || any(wc_target.Load2(slot * WC_SLOT + 56) != tag)) continue;
        found = wc_l00(wc_target, slot * WC_SLOT);
        got = true;
    }
    if (!got) return false;
    float rho = asfloat(sky.Load(LAMP_AT + 12));
    rho = rho > 0 && rho < 1e20 ? clamp(rho, 0.02, 0.8) : 0.35;
    float3 l = rho * wc_safe(found) * 0.282095 * 8 * inv_k;
    if (!all(l >= 0)) return false;
    light = l;
    return true;
}
