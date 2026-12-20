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
// SH (fill), t6 the virtual table, t7 the cache's constants. b0's spare slots: the bytes or cells the target holds,
// the probes the SH buffer holds, and whether the log's counts are kept.
RWByteAddressBuffer wc_target : register(u7);
#define wc_table lamps
#define wc_consts lamp_colours
#define wc_limit unused1
#define wc_probes_most unused2
#define wc_counting unused3
// In `sky`: the room's mean light (rgb, the probes inside), the probes counted, then the log's counts: probes that
// marked a cell, cells with a probe, cells written from a probe, cells written with the room's mean, and their L0's
// luminance x 16; then this frame's k.
static const uint WC_AT = 256;
static const uint WC_MARKED = WC_AT + 20;
static const uint WC_FOUND = WC_AT + 24;
static const uint WC_FROM_PROBE = WC_AT + 28;
static const uint WC_FROM_ROOM = WC_AT + 32;
static const uint WC_L0 = WC_AT + 36;
static const uint WC_K = WC_AT + 40;
static const float WC_PI = 3.14159265;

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
// inside and how many were counted. One group.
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
    }
}

float3 wc_safe(float3 c) {
    return all(c == c) && all(abs(c) < 1e30) ? c : 0;
}
uint wc_halves(float a, float b) {
    return f32tof16(clamp(a, -65000, 65000)) | (f32tof16(clamp(b, -65000, 65000)) << 16);
}

// A thread a cell of the cache: a cell the virtual table gives a probe is written our light. On screen, in front of
// (or at most a cell behind) the nearest of our probes in the 3 x 3 tiles about it, and that probe inside a room: the
// SH of the probe's 64 texels (its hemisphere; the other half its mean). A probe outside: the title's value is kept.
// Off screen, behind the camera, hidden or with no probe near: inside a room (half of our probes or more inside) the
// room's mean light as L0 alone, so no cell inside is lit by the sky; outside the title's value is kept.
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
    float3 c0 = 0, c1 = 0, c2 = 0, c3 = 0, c4 = 0, c5 = 0, c6 = 0, c7 = 0, c8 = 0;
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
            c0 += l * 0.282095;
            c1 += l * (0.488603 * d.y);
            c2 += l * (0.488603 * d.z);
            c3 += l * (0.488603 * d.x);
            c4 += l * (1.092548 * d.x * d.y);
            c5 += l * (1.092548 * d.y * d.z);
            c6 += l * (0.315392 * (3 * d.z * d.z - 1));
            c7 += l * (1.092548 * d.x * d.z);
            c8 += l * (0.546274 * (d.x * d.x - d.y * d.y));
        }
        // A texel's solid angle (the map is of equal area: 2 pi / 64 a texel of each half).
        float s = to_cache * (2 * WC_PI / 64);
        c0 *= s; c1 *= s; c2 *= s; c3 *= s; c4 *= s; c5 *= s; c6 *= s; c7 *= s; c8 *= s;
        if (wc_counting != 0) sky.InterlockedAdd(WC_FROM_PROBE, 1);
    } else {
        uint4 room = sky.Load4(WC_AT);
        uint counted = sky.Load(WC_AT + 16);
        if (room.w == 0 || room.w * 2 < counted) return;
        c0 = wc_safe(asfloat(room.xyz)) * (to_cache * 4 * WC_PI * 0.282095);
        if (wc_counting != 0) sky.InterlockedAdd(WC_FROM_ROOM, 1);
    }
    if (wc_counting != 0) sky.InterlockedAdd(WC_L0, uint(clamp(dot(c0, float3(0.2126, 0.7152, 0.0722)) * 16, 0, 65535)));
    uint at = probe * 56;
    uint kept = wc_target.Load(at + 52) & 0xffff0000u;
    wc_target.Store4(at, uint4(wc_halves(c0.r, c0.g), wc_halves(c0.b, c3.r), wc_halves(c1.r, c1.g), wc_halves(c1.b, c3.g)));
    wc_target.Store4(at + 16, uint4(wc_halves(c2.r, c2.g), wc_halves(c2.b, c3.b), wc_halves(c7.r, c7.g), wc_halves(c7.b, c8.r)));
    wc_target.Store4(at + 32, uint4(wc_halves(c5.r, c5.g), wc_halves(c5.b, c8.g), wc_halves(c4.r, c4.g), wc_halves(c4.b, c8.b)));
    wc_target.Store2(at + 48, uint2(wc_halves(c6.r, c6.g), (f32tof16(clamp(c6.b, -65000, 65000)) & 0xffffu) | kept));
}
