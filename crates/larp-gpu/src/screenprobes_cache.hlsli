// Our light store (`crate::screenprobes::worldcache`, LARP_PROBE_WORLD_CACHE, on by default), laid out as the title's world cache
// is (its levels and cells, read from the cache's constants), and the adaptive emitters' brightness from it.
// Pasted at the end of the pass's text only with the switch: without it the text, and so every program, is as before.
//
// The cache's geometry (the title's): 5 levels of 32 x 32 x 32 cells about the camera, a cell `z + Nz y + Nz Nxy x +
// Nxy Nxy Nz L`; its constants (2044 bytes) hold the cells across and up at 0x58c and 0x590, the levels at 0x730, a
// level's centre and half size at 0x594 + 16 L (z's half size at 0x5f0 + 16 L). An SH is 56 bytes of halves: L2 SH of
// radiance / 8, as (L00.rgb, L11.r) (L1-1.rgb, L11.g) (L10.rgb, L11.b) (L21.rgb, L22.r) (L2-1.rgb, L22.g)
// (L2-2.rgb, L22.b) (L20.rgb, one more).
//
// The store: a slot of 64 bytes for each cell, at the cell's world index wrapped (as the occupancy grid's): the SH (14
// words), then the world cell that wrote it (x and y in the low and high halves of word 14, z in word 15's low half,
// bit 16 set) and the frame it was last written in (word 15's bits 17-31). A slot whose tag names another cell, or
// written more than WC_LIFE frames ago, holds nothing. After the slots, the levels as the fill last saw them, for the
// trace and the emitters: (cells across, up, levels, 1), then a level's (centre, half size across) and (half size up)
// in 32 bytes. The store is u0 in the fill and the emitters' pass, u7 in the trace. t7 is the cache's constants.
RWByteAddressBuffer wc_target : register(u7);
#define wc_consts lamp_colours
#define wc_counting unused3
#define wc_store words
// In `sky`: the room's mean light (rgb, the probes inside), the probes counted, then the log's counts: cells written
// from a probe, their L0's luminance x 16, this frame's k; the rays answered from the store and as before
// (`screenprobes_cache_trace.hlsli`), the cells whose slot holds light and the adaptive emitters given a W; past the counts, the last k the room's mean
// was made with. At WC_EMITTED: the light L each adaptive emitter was given (64 floats a set), for the score.
static const uint WC_AT = 256;
static const uint WC_FROM_PROBE = WC_AT + 28;
static const uint WC_L0 = WC_AT + 36;
static const uint WC_K = WC_AT + 40;
static const uint WC_HELD = WC_AT + 60;
static const uint WC_K_KEPT = WC_AT + 72;
static const uint WC_WRITTEN = WC_AT + 64;
static const uint WC_EMITTED = 1024;
static const float WC_PI = 3.14159265;
// The store's slots (the title's 32 x 32 x 32 x 5 cells), their bytes, and where the levels are after them.
static const uint WC_SLOTS = 163840;
static const uint WC_SLOT = 64;
static const uint WC_HEAD = WC_SLOTS * WC_SLOT;
// A cell's light from a probe on screen goes into what its slot holds by this share a frame at 30 frames a second
// (`eased`): an exponential mean over about 19 frames, as long as the title's own resolve keeps (up to 16), so one
// frame's jittered rays or another nearest probe do not swing the cell, and a light turned on reaches 95 % in a second.
static const float WC_BLEND = 0.1;
// A slot not written again for this many frames (30 s at 30 a second) holds nothing: light kept off screen is
// replayed for a bounded time, so light from before a change (a lamp, the hour, a term of the pass) cannot persist
// in a cell the camera does not return to.
static const uint WC_LIFE = 900;
// The emitters read the store's cells within 3 of their own (a 7 m block at 1 m cells: the room's scale), leaving out
// their own and its 26 neighbours (within 1.5 m: the emitter, the hand and the body round it).
static const int WC_EMITTER_REACH = 3;
static const int WC_EMITTER_OWN = 1;
// The steps of a ray through the store, a cell of the finest level each.
static const uint WC_RAY_STEPS = 8;

// The world cell of camera-relative point `p` (the camera at `e`) in cells of `s` (across, across, up) of a level of
// `n` (across, up) cells: its slot in the store and the tag that names it.
void wc_world(float3 p, float3 e, float3 s, uint2 n, uint level, out uint slot, out uint2 tag) {
    int3 c = int3(floor((e + p) / s));
    int3 m = int3(n.x, n.x, n.y);
    uint3 u = uint3(((c % m) + m) % m);
    slot = u.z + n.y * u.y + n.y * n.x * u.x + n.x * n.x * n.y * level;
    tag = uint2((uint(c.x) & 0xffffu) | (uint(c.y) << 16), (uint(c.z) & 0xffffu) | (1u << 16));
}
// Whether slot `slot` holds the light of the cell `tag` names, written within WC_LIFE frames of frame `now`.
bool wc_holds(RWByteAddressBuffer b, uint slot, uint2 tag, uint now) {
    uint2 w = b.Load2(slot * WC_SLOT + 56);
    uint age = ((now & 0x7fffu) - (w.y >> 17)) & 0x7fffu;
    return w.x == tag.x && (w.y & 0x1ffffu) == tag.y && age <= WC_LIFE;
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
// The nine coefficients as the 14 words at byte `at`.
void wc_save(RWByteAddressBuffer b, uint at, float3 c[9]) {
    b.Store4(at, uint4(wc_halves(c[0].r, c[0].g), wc_halves(c[0].b, c[3].r), wc_halves(c[1].r, c[1].g), wc_halves(c[1].b, c[3].g)));
    b.Store4(at + 16, uint4(wc_halves(c[2].r, c[2].g), wc_halves(c[2].b, c[3].b), wc_halves(c[7].r, c[7].g), wc_halves(c[7].b, c[8].r)));
    b.Store4(at + 32, uint4(wc_halves(c[5].r, c[5].g), wc_halves(c[5].b, c[8].g), wc_halves(c[4].r, c[4].g), wc_halves(c[4].b, c[8].b)));
    b.Store2(at + 48, uint2(wc_halves(c[6].r, c[6].g), f32tof16(clamp(c[6].b, -65000, 65000)) & 0xffffu));
}
// The L00 of the SH at byte `at`.
float3 wc_l00(RWByteAddressBuffer b, uint at) {
    uint2 w = b.Load2(at);
    return float3(wc_two(w.x), f16tof32(w.y & 0xffffu));
}
float3 wc_safe(float3 c) {
    return all(c == c) && all(abs(c) < 1e30) ? c : 0;
}
// The finest level of the store's head whose box holds camera-relative `p`, its cells' size `s`; false past them.
bool wc_head_level(RWByteAddressBuffer b, uint4 head, float3 p, out uint level, out float3 s) {
    level = 0;
    s = 0;
    uint levels = min(head.z, 8u);
    for (uint l = 0; l < levels; l++) {
        float4 a = asfloat(b.Load4(WC_HEAD + 16 + 32 * l));
        float hz = asfloat(b.Load(WC_HEAD + 32 + 32 * l));
        float3 off = abs(p - a.xyz);
        if (off.x < a.w && off.y < a.w && off.z < hz) {
            level = l;
            s = float3(2 * a.w / head.x, 2 * a.w / head.x, 2 * hz / head.y);
            return all(s > 0);
        }
    }
    return false;
}

groupshared float4 wc_sums[256];
groupshared uint wc_counts[256];
// The room's mean light: the mean of the probes inside a room (stencil bit 3 at the probe's pixel), with how many are
// inside and how many were counted, and the store's levels as the cache's constants give them. One group.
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

// A thread a cell of the store's window (the cache's levels about the camera): a cell on screen, in front of (or at
// most a cell behind) the nearest of our probes in the 3 x 3 tiles about it, that probe inside a room, takes the SH of
// the probe's 64 texels (its hemisphere; the other half its mean), blended into what its slot holds (WC_BLEND). Any
// other cell is left as it is: off screen it keeps what it was given, for WC_LIFE frames.
[numthreads(64, 1, 1)]
void cache_fill(uint3 id : SV_DispatchThreadID)
{
    uint cell = id.x;
    if ((wc_store_bits & WC_READ) == 0) return;
    uint2 n = wc_consts.Load2(0x58c);
    uint per = n.x * n.x * n.y;
    uint levels = wc_consts.Load(0x730);
    if (per == 0 || per * levels > WC_SLOTS || cell >= per * levels) return;
    uint level = cell / per, rest = cell % per;
    uint3 c = uint3(rest / (n.y * n.x), (rest / n.y) % n.x, rest % n.y);
    float4 box = asfloat(wc_consts.Load4(0x594 + 16 * level));
    float half_z = asfloat(wc_consts.Load(0x5e4 + 16 * level + 12));
    float3 u = (float3(c) + 0.5) / float3(n.x, n.x, n.y) * 2 - 1;
    float3 centre = box.xyz + float3(box.w * u.x, box.w * u.y, half_z * u.z);
    float size_m = 2 * max(box.w / n.x, half_z / n.y);
    float3 cell_size = float3(2 * box.w / n.x, 2 * box.w / n.x, 2 * half_z / n.y);
    if (!all(cell_size > 0)) return;
    uint slot;
    uint2 tag;
    wc_world(centre, eye(), cell_size, n, level, slot, tag);
    if (slot >= WC_SLOTS) return;
    bool held = wc_holds(wc_store, slot, tag, value);
    if (held && wc_counting != 0) sky.InterlockedAdd(WC_HELD, 1);
    // This cell's light past its lifetime: the tag cleared, so its frame cannot wrap round to look recent again.
    if (!held && all((wc_store.Load2(slot * WC_SLOT + 56) & uint2(0xffffffffu, 0x1ffffu)) == tag)) wc_store.Store(slot * WC_SLOT + 60, 0);

    float2 size = render_size();
    int2 hi = int2(size) - 1;
    float3x3 r = basis();
    float3 v = project(inverse3(r), centre, size);
    if (!(v.z > 0.05 && all(v.xy >= 0) && v.x < size.x && v.y < size.y)) return;
    uint near_p = 0xffffffffu;
    float near_d = 1e30, near_z = 0;
    uint across = (uint(size.x) + probe_tile - 1) / probe_tile;
    int2 tile = int2(uint2(v.xy) / probe_tile);
    // The nine tiles 32 pixels apart, whatever the grid's tile.
    int apart = max(1, int(32 / probe_tile));
    for (uint j = 0; j < 9 * probe_sets; j++) {
        int2 tc = tile + (int2(int(j % 3), int((j / 3) % 3)) - 1) * apart;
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
    float k = asfloat(k_now.Load(0)), eighth = asfloat(k_now.Load(12));
    float to_cache = k > 0 && k < 1e20 && eighth > 0 && eighth < 1 ? k * eighth : 0;
    if (to_cache == 0) return;
    if (!(near_p != 0xffffffffu && near_d <= 4 * size_m * size_m && v.z <= near_z + size_m)) return;
    uint3 w = records.Load3(near_p * 12);
    int2 px = clamp(int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), 0, hi);
    if (!(has_stencil != 0 && (stencil[px].g & stencil_bits) != 0)) return;
    float3 sh[9];
    [unroll] for (uint i = 0; i < 9; i++) sh[i] = 0;
    float3 nrm = unpack_normal(w.z);
    float3 mean = 0;
    [loop] for (uint t2 = 0; t2 < 128; t2++) {
        uint2 tt = uint2(t2 % 8, (t2 / 8) % 8);
        uint2 at;
        if (!atlas_at(near_p, tt, at)) return;
        float3 d = texel_direction(tt, nrm);
        float3 l;
        if (t2 < 64) {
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
    // Into what the slot holds for this cell; a slot of another cell (or none, or too old) takes the light whole.
    if (held) {
        float3 old[9];
        wc_load(wc_store, slot * WC_SLOT, old);
        float a = eased(WC_BLEND);
        [unroll] for (uint i3 = 0; i3 < 9; i3++) sh[i3] = lerp(old[i3], sh[i3], a);
    }
    wc_save(wc_store, slot * WC_SLOT, sh);
    wc_store.Store2(slot * WC_SLOT + 56, uint2(tag.x, tag.y | ((value & 0x7fffu) << 17)));
    if (wc_counting != 0) {
        sky.InterlockedAdd(WC_FROM_PROBE, 1);
        sky.InterlockedAdd(WC_L0, uint(clamp(dot(sh[0], float3(0.2126, 0.7152, 0.0722)) * 16, 0, 65535)));
    }
}

// The title's curve of an adaptive emitter (LightMixOutputCS_Scene_Emitters b81a6353 0x1d60-0x1e20): luminance `l`
// (Rec. 709) and the exposure texel `e`; `s` the constants' first four words (white, toe, floor, gain), `s40` the
// fifth. x = l / (l e + 1); a = sat(white / s40), b = sat(x / s40); below a: a b / (toe (a - b) + b), else
// 1 + (b - 1)(1 - a) / (1.00000095 - b - toe (a - b)); held to 0..1. The brightness is base x max(floor, gain x that).
float wc_curve(float l, float e, float4 s, float s40) {
    float x = l * rcp(l * 0.99999994 * e + 1);
    float r40 = rcp(s40);
    float a = saturate(s.x * r40);
    float b = saturate(x * r40);
    float toe = s.y * (a - b);
    float f = b < a ? b * a * rcp(toe + b) : (b - 1) * (1 - a) * rcp(asfloat(0x3f800008u) - b - toe) + 1;
    return saturate(f);
}

// The pass's constants in b0 slots 4-8 (white, toe, floor, gain, s40) and the camera in 12-14.
float4 wc_curve_s() { return asfloat(uint4(probes, tiles, have_history, has_stencil)); }
float wc_curve_s40() { return asfloat(steps); }
// A word of set `set`'s records, and of its table (read and written), each set's views only where it is that set.
uint wc_record(uint set, uint at) {
    uint w;
    [branch] if (set == 0) w = lamps.Load(at);
    else w = lamp_colours.Load(at);
    return w;
}
float wc_table_w(uint set, uint at) {
    uint w;
    [branch] if (set == 0) w = wc_target.Load(at);
    else w = flags.Load(at);
    return asfloat(w);
}
void wc_table_set(uint set, uint at, float w) {
    [branch] if (set == 0) wc_target.Store(at, asuint(w));
    else flags.Store(at, asuint(w));
}

// The adaptive emitters' brightness from the store, after the title's LightMixOutputCS_Scene_Emitters (two groups: its
// two sets). b0: 0 the frame, 1 and 2 the emitters each set's views hold (records and table, the
// fewer), 4-8 the pass's constants (its t1+9: white, toe, floor, gain, s40), 12-14 the camera's
// world position, 21 WC_READ. t6 and t7 the two sets' records (128 bytes, the position at
// 0, base at +0x2c, mode at +0x40, selector at +0x44), t4 their counts (t1+3), u7 and u5 the tables the title wrote
// (16 bytes an emitter, W in the fourth word), t5 the exposure texel, u0 the store, u6 our sky buffer (the room's
// mean, k). For an adaptive emitter (mode bit 0x100) inside a room (by the room's mean last made): L from the store
// about its place (the held cells of the ring round it; none: the room's mean), in the title's units at its curve:
// the scene's light, the record form (selector >= 0) as irradiance (L00 x pi Y00 x 8), the direct form as radiance
// (L00 x Y00 x 8), luminance. W = the title's W / floor x max(floor, gain x curve(L)): the title's W on our path is
// its floor (base x its modulation x floor), so the modulation and tint it worked out stay as they are. A W above
// ten floors of the base (the most the tint allows) is the title's own light: left as it is. Outside: left as it is.
[numthreads(64, 1, 1)]
void cache_emitters(uint3 id : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    uint set = gid.x, i = gi;
    if ((wc_store_bits & WC_READ) == 0 || set > 1) return;
    uint n_set = min(k_before.Load(set * 4), set == 0 ? count : width);
    if (i >= n_set) return;
    uint r = i * 128;
    if ((wc_record(set, r + 0x40) & 0x100u) == 0) return;
    float3 pos = asfloat(uint3(wc_record(set, r), wc_record(set, r + 4), wc_record(set, r + 8)));
    int sel = asint(wc_record(set, r + 0x44));
    float base = asfloat(wc_record(set, r + 0x2c));
    uint4 room = sky.Load4(WC_AT);
    uint counted = sky.Load(WC_AT + 16);
    uint said = WC_EMITTED + set * 256 + i * 4;
    // Outside (fewer than half of our probes inside): the title's W stays, and the score says -1.
    sky.Store(said, asuint(-1.0));
    if (room.w == 0 || room.w * 2 < counted) return;
    float4 sc = wc_curve_s();
    float s40 = wc_curve_s40();
    float3 e = asfloat(uint3(stencil_bits, exit_frame, exit_cap));
    // The store's light about the emitter at the room's scale: the mean of the held cells of the finest level within
    // WC_EMITTER_REACH cells of the emitter's own, leaving out those within WC_EMITTER_OWN of it. The cells right at
    // the emitter hold what our probes on the emitter's own screen, the hand and the body round it saw (the camera's
    // closest surfaces, lit by the emitter itself and by the window in front of them); the ring round them holds the
    // room's light the emitter's own place gets. With none held there (or none lit), the room's mean.
    float3 c0 = 0;
    float held_n = 0;
    uint4 head = wc_store.Load4(WC_HEAD);
    uint level;
    float3 s;
    float3 p = pos - e;
    if (head.w == 1 && head.x > 0 && head.y > 0 && wc_head_level(wc_store, head, p, level, s)) {
        int3 own = int3(floor((e + p) / s));
        int span = 2 * WC_EMITTER_REACH + 1;
        [loop] for (int j = 0; j < span * span * span; j++) {
            int3 o = int3(j / (span * span), (j / span) % span, j % span) - WC_EMITTER_REACH;
            if (max(abs(o.x), max(abs(o.y), abs(o.z))) <= WC_EMITTER_OWN) continue;
            float3 q = (float3(own + o) + 0.5) * s - e;
            uint slot;
            uint2 tag;
            wc_world(q, e, s, head.xy, level, slot, tag);
            if (slot >= WC_SLOTS || !wc_holds(wc_store, slot, tag, value)) continue;
            c0 += wc_safe(wc_l00(wc_store, slot * WC_SLOT));
            held_n += 1;
        }
    }
    float k = asfloat(sky.Load(WC_K_KEPT));
    if (held_n > 0) c0 /= held_n;
    if (!(held_n > 0 && dot(c0, float3(0.2126, 0.7152, 0.0722)) > 0)) {
        if (!(k > 0 && k < 1e20)) return;
        c0 = wc_safe(asfloat(room.xyz)) * (k * 0.125 * 4 * WC_PI * 0.282095);
    }
    float l = dot(c0, float3(0.2126, 0.7152, 0.0722)) * (sel >= 0 ? 0.886227 : 0.282095) * 8;
    uint at = i * 16 + 12;
    float w_title = wc_table_w(set, at);
    sky.Store(said, asuint(l));
    if (!(sc.z > 0 && w_title >= 0 && w_title <= 10 * base * sc.z * 1.0001)) return;
    float w = w_title / sc.z * max(sc.z, sc.w * wc_curve(l, colour.Load(int3(0, 0, 0)).x, sc, s40));
    if (!(w == w && w < 1e30)) return;
    wc_table_set(set, at, w);
    if (wc_counting != 0) sky.InterlockedAdd(WC_WRITTEN, 1);
}

// The title's curve alone, for the tests: `count` (luminance, exposure) pairs from `records`, f into `means`.
[numthreads(64, 1, 1)]
void cache_curve(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= count) return;
    float2 q = asfloat(records.Load2(id.x * 8));
    means.Store(id.x * 4, asuint(wc_curve(q.x, q.y, wc_curve_s(), wc_curve_s40())));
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
        uint level;
        float3 s;
        if (!wc_head_level(wc_target, head, p, level, s)) break;
        uint slot;
        uint2 tag;
        wc_world(p, e, s, head.xy, level, slot, tag);
        if (slot >= WC_SLOTS || !wc_holds(wc_target, slot, tag, value)) continue;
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
