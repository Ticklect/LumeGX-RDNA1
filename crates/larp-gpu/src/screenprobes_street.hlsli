// The street's light by place (`crate::screenprobes::street`, LARP_PROBE_STREET_LIGHT): pasted at the end of the pass's
// text only with the switch. By night the light a ray outside takes where it finds nothing on screen was one number for
// the whole picture (the title's lamps over the probes on screen, `lamp_term_miss`): another for every way the camera
// looked, without colour, and none at all without the lamps' list. Most of a street's indirect light by night comes that
// way: from the lit pavement and fronts 10 to 40 metres off. Here the lit surfaces are remembered by where they are: cells
// of SL_CELL metres about the camera, each with the mean of last frame's picture of its surfaces less our own indirect
// light, kept while it is off screen. The level at a place is the mean over the cells, those near it counting most, so it
// changes with the place and not with the view, has the lamps' colour, and a dark side street far from the lit one stays
// dark. No gain: it is the mean light of the surfaces there.
//
// By day and at dusk nothing is kept and the trace is as without it (`street_night`); in between the two are blended.
//
// In `sky`, past the levels: the head (the grid's origin in the world, the share the trace takes; whether cells are
// held, the most a cell counts for), then a level a point of the grid (16 bytes), the groups of cells (32), the cells (36:
// tag, weight, colour; then this frame's sums in fixed point and their count).
static const uint SL_HEAD = LAMP_AT + 96;
static const uint SL_LEVELS = SL_HEAD + 32;
static const uint SL_GROUPS = SL_LEVELS + 1024 * 16;
static const uint SL_CELLS = SL_GROUPS + 256 * 32;
static const uint SL_BYTES = 36;
static const float SL_CELL = 2.5;
static const int3 SL_SIDE = int3(32, 32, 8);
// The grid's points: 5 metres apart over the cells' box.
static const float SL_STEP = 5;
static const int3 SL_POINTS = int3(16, 16, 4);
// The distance at which a group counts for a quarter (metres; against the ray-traced street by night, 12 leaves the least
// error over its five fifths of brightness, 8 to 16 are within 0.25 EV).
static const float SL_NEAR = 12;
// The most a cell counts for: this many times the square of the cells' mean root of luminance. A lamp's own disc or a
// sign fills a cell of its own and would else carry the street.
static const float SL_MOST = 8;
// The share a frame (at 30 a second) of a cell's new light and of its weight; an unseen cell's weight halves in 2 minutes.
static const float SL_SHARE = 0.06;
static const float SL_LIFE = 3600;
static const float SL_UNIT = 8192;

bool sl_on() { return (hygiene & (HY_STREET | HY_HOLD)) == HY_STREET && has_stencil != 0 && (g4_flags & G4_CUBE) != 0; }
// 1 by night, 0 by day and at dusk: the sky's level (30 degrees up, the scene's units) is about 0.01 by night, 600 at sunset
// and 7000 at noon; from 20 up the sky outshines what street lamps give by far.
float street_night() { return 1 - saturate(log2(max(cube_level_at(0.5), 1e-9) / 2.5) / 3); }
// The box's first cell: groups of cells are whole in it.
int3 sl_base() { return int3(floor(eye() / float3(10, 10, 5))) * int3(4, 4, 2) - SL_SIDE / 2; }
// A figure or a vehicle by the title's stencil classes: it moves.
bool sl_body(uint s) { return (s & 0x43u) == 0x41u || (s & 3u) == 1u || (s & 7u) == 2u; }
uint sl_cell(int3 c) {
    // The cells of a group (4 x 4 x 2) lie side by side.
    uint3 w = uint3(c & (SL_SIDE - 1));
    uint3 g = w / uint3(4, 4, 2), i = w % uint3(4, 4, 2);
    return SL_CELLS + (((g.z * 8 + g.y) * 8 + g.x) * 32 + (i.z * 4 + i.y) * 4 + i.x) * SL_BYTES;
}

// 4096 points of the picture, others each frame, added to their cells.
[numthreads(64, 1, 1)]
void street_find(uint3 id : SV_DispatchThreadID)
{
    float inv_k = asfloat(k_now.Load(4));
    if (!sl_on() || have_history == 0 || !(inv_k > 0 && inv_k < 1e20) || street_night() <= 0) return;
    float ratio = asfloat(k_before.Load(0)) * inv_k;
    if (!(ratio > 1.0 / 256 && ratio < 256)) return;
    float2 size = render_size();
    float2 at = (float2(id.x & 63, id.x >> 6) + frac(float(value & 0xfffu) * float2(0.7548776662, 0.5698402910))) / 64;
    int2 c = min(int2(at * size), int2(size) - 1);
    float d = depth[c];
    uint st = stencil[c].g;
    if (!(d > 0) || (st & stencil_bits) != 0 || sl_body(st)) return;
    float3x3 r = basis();
    float z = lin_depth(d);
    int3 cell = int3(floor((eye() + position(r, c, z, size)) / SL_CELL)), base = sl_base();
    if (any(cell < base) || any(cell >= base + SL_SIDE)) return;
    float4 kept;
    int2 kt = kept_texel(c, d, z, r, size, last_view(), kept);
    if (kt.x < 0) return;
    float3 a = (hygiene & HY_LOOP) != 0 ? albedo[c].rgb : 0;
    float3 light = max(kept_light(kept.rgb, kt, a, loop_share) * (ratio / inv_k), 0);
    float l = dot(light, LUMA);
    if (!(l < 1e20)) return;
    light *= min(1, 32 / max(l, 1e-9));
    uint3 q = uint3(min(light, 64) * SL_UNIT + 0.5);
    uint at_cell = sl_cell(cell) + 20;
    sky.InterlockedAdd(at_cell, q.x);
    sky.InterlockedAdd(at_cell + 4, q.y);
    sky.InterlockedAdd(at_cell + 8, q.z);
    sky.InterlockedAdd(at_cell + 12, 1);
}

groupshared float4 sl_light[64];
groupshared float4 sl_place[64];
// This frame's light eased into the cells, and each group's sums: a thread a cell, two groups of cells at a time.
[numthreads(64, 1, 1)]
void street_cells(uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    // (No return before the barrier.)
    bool night = sl_on() && street_night() > 0;
    uint group = gid.x * 2 + gi / 32, k = gi % 32;
    int3 w = int3(group & 7, (group >> 3) & 7, group >> 6) * int3(4, 4, 2) + int3(k & 3, (k >> 2) & 3, k >> 4);
    int3 base = sl_base();
    int3 local = (w - base) & (SL_SIDE - 1);
    int3 world = base + local;
    uint tag = 0x80000000u | (world.x & 1023) | (world.y & 1023) << 10 | (world.z & 1023) << 20;
    uint slot = SL_CELLS + (group * 32 + k) * SL_BYTES;
    uint2 head = sky.Load2(slot);
    float3 light = asfloat(sky.Load3(slot + 8));
    uint4 sum = sky.Load4(slot + 20);
    float2 state = asfloat(sky.Load2(SL_HEAD + 16));
    bool held = state.x == 1 && head.x == tag && asfloat(head.y) > 0 && all(abs(light) < 1e20);
    float weight = held ? asfloat(head.y) * exp2(-steps_now() / SL_LIFE) : 0;
    if (night && sum.w > 0) {
        float3 now = float3(sum.rgb) / (SL_UNIT * sum.w);
        light = held ? lerp(light, now, eased(SL_SHARE)) : now;
        weight = lerp(weight, 1, eased(SL_SHARE));
        sky.Store4(slot + 20, uint4(0, 0, 0, 0));
    }
    if (!night) {
        weight = 0;
    } else if (weight > 0) {
        sky.Store2(slot, uint2(tag, asuint(weight)));
        sky.Store3(slot + 8, asuint(light));
    } else {
        light = 0;
        if (head.x != 0) sky.Store2(slot, uint2(0, 0));
    }
    float l = dot(light, LUMA);
    float3 capped = state.y > 0 && l > state.y ? light * (state.y / l) : light;
    sl_light[gi] = float4(capped, 1) * weight;
    sl_place[gi] = float4((float3(local) + 0.5) * SL_CELL, sqrt(l)) * weight;
    GroupMemoryBarrierWithGroupSync();
    if (k != 0 || !night) return;
    float4 a = 0, b = 0;
    [loop] for (uint i = 0; i < 32; i++) {
        a += sl_light[gi + i];
        b += sl_place[gi + i];
    }
    sky.Store4(SL_GROUPS + group * 32, asuint(a));
    sky.Store4(SL_GROUPS + group * 32 + 16, asuint(b));
}

groupshared float4 sl_group_light[256];
groupshared float4 sl_group_place[256];
// The level at the grid's points, and the head.
[numthreads(256, 1, 1)]
void street_levels(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex)
{
    float night = sl_on() ? street_night() : 0;
    float4 a = asfloat(sky.Load4(SL_GROUPS + gi * 32)), b = asfloat(sky.Load4(SL_GROUPS + gi * 32 + 16));
    sl_group_light[gi] = a;
    sl_group_place[gi] = float4(a.w > 0 ? b.xyz / a.w : 0, b.w);
    GroupMemoryBarrierWithGroupSync();
    if (!(night > 0)) {
        // By day nothing is held.
        if (id.x == 0 && (hygiene & HY_HOLD) == 0) {
            sky.Store4(SL_HEAD, uint4(0, 0, 0, 0));
            sky.Store2(SL_HEAD + 16, uint2(0, 0));
        }
        return;
    }
    float3 at = (float3(id.x & 15, (id.x >> 4) & 15, id.x >> 8) + 0.5) * SL_STEP;
    float4 sum = 0;
    float2 roots = 0;
    [loop] for (uint i = 0; i < 256; i++) {
        float4 g = sl_group_light[i], p = sl_group_place[i];
        float3 v = p.xyz - at;
        float near = 1 / (1 + dot(v, v) / (SL_NEAR * SL_NEAR));
        sum += g * (near * near);
        roots += float2(p.w, g.w);
    }
    sky.Store4(SL_LEVELS + id.x * 16, asuint(float4(sum.w > 0 ? sum.rgb / sum.w : 0, 0)));
    if (id.x != 0) return;
    // Nothing is given before the most a cell counts for is known, and little while few cells are.
    float root = roots.y > 0 ? roots.x / roots.y : 0;
    bool known = asfloat(sky.Load(SL_HEAD + 20)) > 0;
    float share = known ? night * saturate((roots.y - 2) / 14) : 0;
    sky.Store4(SL_HEAD, asuint(float4(float3(sl_base()) * SL_CELL, share)));
    sky.Store2(SL_HEAD + 16, asuint(float2(1, SL_MOST * root * root)));
}

// The level at world point `p` (rgb, the scene's units) and the share the trace takes of it (w; 0 by day).
float4 street_light(float3 p) {
    float4 head = asfloat(sky.Load4(SL_HEAD));
    if ((hygiene & HY_STREET) == 0 || !(head.w > 0)) return 0;
    float3 f = clamp((p - head.xyz) / SL_STEP - 0.5, 0, float3(SL_POINTS - 1) - 0.001);
    int3 i = int3(f);
    f -= i;
    float3 sum = 0;
    [unroll] for (uint c = 0; c < 8; c++) {
        int3 o = int3(c & 1, (c >> 1) & 1, c >> 2), q = i + o;
        float3 w = lerp(1 - f, f, float3(o));
        sum += w.x * w.y * w.z * asfloat(sky.Load3(SL_LEVELS + ((q.z * 16 + q.y) * 16 + q.x) * 16));
    }
    return all(sum < 1e20) ? float4(sum, head.w) : 0;
}
