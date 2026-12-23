// The light kept (`sky`, past the lamps' level): for each cell of the occupancy grid six slots of 8 bytes, one a side its surface may face
// (+x, -x, +y, -y, +z, -z), so the two sides of a wall are kept apart. A slot is its light (R9G9B9E5, the scene's units)
// and which of the cells that share it (each axis' cell / 64, 4 bits) wrote it when (the clock in 8 ticks, 20 bits).
static const uint KEPT_AT = LAMP_AT + 96;
static const uint KEPT_SLOTS = occ_cells * occ_cells * occ_cells * 6;
// Behind them, for up to KEPT_PROBES of the probes, the mean light of the air about them (as a slot's) and where
// they were (1 outside, 2 inside, 0 no probe; and 4 where the light is not known), for the held means.
static const uint KEPT_PROBES_AT = KEPT_AT + KEPT_SLOTS * 8;
static const uint KEPT_PROBES = 4096;
// A slot not written for this long holds nothing (two minutes, in 8 ticks of a 30th of a second).
static const uint KEPT_LIFE = 450;

// In `sky`, past the means kept there and past the light store's words (its counts at 256, the terms' at 512, the
// adaptive emitters' light at 1024-1535), below the lamps' level (LAMP_AT):
// - the mean light of the surfaces about the probes, outside and inside, for what no camera has seen yet;
// - the sky cube's ground (three words) and sky level, and how far it is day (`daylight_gate`: 0 at night or without one);
// - the clock (ticks of a 30th of a second), the time before which nothing kept is read (in 8 ticks), for how many ticks
//   the light in view has been changed (below 0: darker) and by how much it was last frame; this frame's sums for that;
// - whether any surface takes light from the air (not by full day outside), and how far it is night (`street_night`).
static const uint KEPT_STATE = 2048;
static const uint KEPT_HELD = KEPT_STATE;
static const uint KEPT_CUBE = KEPT_STATE + 32;
static const uint KEPT_CLOCK = KEPT_STATE + 52;
static const uint KEPT_SUMS = KEPT_STATE + 68;
static const uint KEPT_AIR_ON = KEPT_STATE + 76;
static const uint KEPT_NIGHT = KEPT_STATE + 80;
// The share of the light kept that a probe takes (under 1: our own light in it cannot grow without end).
static const float KEPT_SHARE = 0.9;
// A slot's share of the new light a tick, and what bounds that: a pixel's to so many times the mean of its slot's others
// in the group, all of it to so many times what the slot holds, or a level just visible.
static const float KEPT_EASE = 0.2;
static const float KEPT_PIXEL = 8;
static const float KEPT_RISE = 4;
static const float KEPT_LEAST = 0.02;

// 1 by night, 0 by day and at dusk: the sky's level (30 degrees up, the scene's units) is about 0.01 by night, 600 at sunset
// and 7000 at noon; from 20 up the sky outshines what street lamps give by far.
float street_night() { return 1 - saturate(log2(max(cube_level_at(0.5), 1e-9) / 2.5) / 3); }

uint kept_tag(int3 c) {
    uint3 w = uint3(c >> 6) & 15;
    return w.x | w.y << 4 | w.z << 8;
}
// Whether slot `s` holds light for cell `c`: the light, and how long ago it was seen.
bool kept_read(uint s, int3 c, uint2 clock, out float3 light, out uint age) {
    uint2 w = sky.Load2(KEPT_AT + s * 8);
    light = un_e5(w.x);
    uint at = w.y >> 12;
    age = clock.x - at;
    return at != 0 && (w.y & 0xfff) == kept_tag(c) && at >= clock.y && age <= KEPT_LIFE;
}
// The clock and the time before which nothing is read, in 8 ticks.
uint2 kept_clock() {
    uint2 w = sky.Load2(KEPT_CLOCK);
    return uint2(uint(asfloat(w.x) / 8) + 1, w.y);
}

groupshared uint kept_slot[64];
groupshared float3 kept_light_of[64];
// The slots of the group that stay in view, and how much more light they get than they hold (in 256ths, summed).
groupshared uint kept_seen;
groupshared int kept_more;

// The light of a pixel in every 16 x 16, another each frame, into its slot: last frame's colour of the surface it shows,
// where last frame showed it. The pixels of a slot in the group count as one. Not the figure, people or vehicles; not a
// surface a wall stands on in the grid, a metre and a half high or more (its foot: the ground on both of its sides is in that cell).
[numthreads(8, 8, 1)]
void kept_find(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex)
{
    float2 size = render_size();
    int2 at = int2(id.xy * 16 + uint2(ray_offset(id.y * 256 + id.x) * 16));
    float k = asfloat(k_before.Load(0));
    int3 c = 0;
    uint slot = 0xffffffffu;
    float3 light = 0;
    if (gi == 0) { kept_seen = 0; kept_more = 0; }
    if (kept_history != 0 && k > 0 && k < 1e20 && (g4_flags & G4_OCC) != 0 && at.x < int(size.x) && at.y < int(size.y)) {
        float d = depth[at];
        uint s = has_stencil != 0 ? stencil[at].g : 0;
        if (d > 0 && (s & 3) != 1 && (s & 7) != 2) {
            float3x3 r = basis();
            float z = lin_depth(d);
            float4 kept;
            int2 h = kept_texel(at, d, z, r, size, last_view(), kept);
            float3 p = position(r, at, z, size);
            float3 n = depth_normal(r, at, p, z, size);
            float3 a = abs(n);
            uint axis = a.z >= max(a.x, a.y) ? 2 : a.x >= a.y ? 0 : 1;
            bool back = n[axis] < 0;
            c = int3(floor((eye() + p) / occ_cell));
            int3 over = c + int3(axis == 0, axis == 1, axis == 2) * (back ? -1 : 1);
            int3 origin = occ_origin();
            int cell = occ_at(c, origin);
            bool stands = true;
            [unroll] for (int m = 1; m <= 3; m++) {
                int above = occ_at(c + (over - c) * m, origin);
                stands = stands && above >= 0 && occ.Load(above) == OCC_SOLID;
            }
            light = kept.rgb * k;
            if (h.x >= 0 && cell >= 0 && !stands && !thin_at(at, z) && all(light >= 0) && all(light < 1e20))
                slot = uint(cell / 4) * 6 + axis * 2 + (back ? 1 : 0);
        }
    }
    kept_slot[gi] = slot;
    kept_light_of[gi] = light;
    GroupMemoryBarrierWithGroupSync();
    if (slot != 0xffffffffu) {
        float sum = 0, top = 0, n = 0;
        uint first = 64;
        for (uint i = 0; i < 64; i++) {
            if (kept_slot[i] != slot) continue;
            first = min(first, i);
            float l = dot(kept_light_of[i], LUMA);
            sum += l;
            top = max(top, l);
            n += 1;
        }
        if (first == gi) {
            float most = n > 1 ? KEPT_PIXEL * max((sum - top) / (n - 1), KEPT_LEAST * k) : 1e30;
            float3 now = 0;
            for (uint j = 0; j < 64; j++) if (kept_slot[j] == slot) now += sun_held(kept_light_of[j], most) / n;
            uint2 clock = kept_clock();
            float3 old;
            uint age;
            if (kept_read(slot, c, clock, old, age)) {
                // (What has just come into view again may well have changed since; that is no switch.)
                if (age <= 2) {
                    InterlockedAdd(kept_seen, 1);
                    InterlockedAdd(kept_more, int(256 * (min((dot(now, LUMA) + 1e-3 * k) / (dot(old, LUMA) + 1e-3 * k), 2) - 1)));
                }
                now = sun_held(now, KEPT_RISE * max(dot(old, LUMA), KEPT_LEAST * k));
                now = lerp(old, now, (hygiene & HY_RESET) != 0 || abs(asfloat(sky.Load(KEPT_CLOCK + 8))) >= 4 ? 0.5 : eased(KEPT_EASE));
            }
            // Rounded up or down by chance, so that a small step is not lost in the 9 bits.
            float unit = exp2(floor(log2(max(max(now.r, max(now.g, now.b)), 1e-6))) - 8);
            now += (ray_offset(slot).x - 0.5) * unit;
            sky.Store2(KEPT_AT + slot * 8, uint2(e5(max(now, 0)), kept_tag(c) | clock.x << 12));
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0) {
        sky.InterlockedAdd(KEPT_SUMS, kept_seen);
        sky.InterlockedAdd(KEPT_SUMS + 4, asuint(kept_more));
    }
}

groupshared float4 kept_out[64];
groupshared float4 kept_in[64];
groupshared uint kept_rooms;

// Once a frame, for every probe: the held means from what the probes' ways ended on last frame, the sky cube's levels,
// the clock. Where the surfaces that stay in view have, from one frame to the next, a fifth more or less light on the
// mean than is kept for them, and still have it after a flash's time, a light was switched: what is kept off screen from
// before is not read any more, and what is in view follows quickly.
[numthreads(64, 1, 1)]
void kept_means(uint gi : SV_GroupIndex)
{
    float4 o = 0, s = 0;
    uint rooms = 0;
    if (gi == 0) kept_rooms = 0;
    GroupMemoryBarrierWithGroupSync();
    for (uint i = gi; i < KEPT_PROBES; i += 64) {
        uint2 w = sky.Load2(KEPT_PROBES_AT + i * 8);
        if (w.y == 1) o += float4(un_e5(w.x), 1);
        if (w.y == 2) s += float4(un_e5(w.x), 1);
        if ((w.y & 2) != 0) rooms = 1;
    }
    if (rooms != 0) InterlockedOr(kept_rooms, 1);
    kept_out[gi] = o;
    kept_in[gi] = s;
    GroupMemoryBarrierWithGroupSync();
    for (uint w = 32; w > 0; w >>= 1) {
        if (gi < w) {
            kept_out[gi] += kept_out[gi + w];
            kept_in[gi] += kept_in[gi + w];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi != 0) return;
    CubeLevels cube = cube_levels();
    sky.Store4(KEPT_CUBE, asuint(float4(cube.ground, cube.sky)));
    float day = (g4_flags & G4_CUBE) != 0 ? daylight_gate() : 0;
    sky.Store(KEPT_CUBE + 16, asuint(day));
    sky.Store(KEPT_NIGHT, asuint((g4_flags & G4_CUBE) != 0 ? street_night() : 0));
    sky.Store(KEPT_AIR_ON, kept_rooms != 0 || day < 1 ? 1 : 0);
    for (uint m = 0; m < 2; m++) {
        float4 sum = m == 0 ? kept_out[0] : kept_in[0];
        float4 old = asfloat(sky.Load4(KEPT_HELD + m * 16));
        if (!(sum.w > 0)) continue;
        float3 now = sum.rgb / sum.w;
        float3 kept = old.w > 0 && all(abs(old) < 1e30) ? lerp(old.rgb, now, (hygiene & HY_RESET) != 0 ? 0.5 : eased(0.4)) : now;
        sky.Store4(KEPT_HELD + m * 16, asuint(float4(kept, 1)));
    }
    float4 t = asfloat(sky.Load4(KEPT_CLOCK));
    uint2 sums = sky.Load2(KEPT_SUMS);
    float more = sums.x >= 16 ? asint(sums.y) / (256.0 * sums.x) : 0;
    float was = t.z;
    t.x += steps_now();
    // From a calm frame to a changed one, not bit by bit as while the camera turns; after a cut, not before it is calm.
    if ((hygiene & HY_RESET) != 0) t.z = 100;
    else if (was == 0) t.z = abs(t.w) < 0.05 && abs(more) > 0.18 ? sign(more) : 0;
    else t.z = more * sign(was) > 0.12 || (was == 100 && more < -0.12) ? was + sign(was) * steps_now() : 0;
    t.w = more;
    if (abs(was) < 4 && abs(t.z) >= 4 && (hygiene & HY_RESET) == 0) sky.Store(KEPT_CLOCK + 4, uint(t.x / 8));
    sky.Store(KEPT_CLOCK, asuint(t.x));
    sky.Store2(KEPT_CLOCK + 8, asuint(t.zw));
    sky.Store2(KEPT_SUMS, uint2(0, 0));
}

// The light in the air (behind the probes' words): two grids about the camera of 32 x 32 x 16 places, 0.5 m and
// 1 m apart, each the centre of a cell of the occupancy grid. A place looks 64 ways round and keeps the light on a surface
// facing each of the six directions (+x, -x, +y, -y, +z, -z: R9G9B9E5, the scene's units), then which place that is and when (as a
// slot's) and a word not used. A surface takes its light from the places about it on its own side of the walls, so its light
// has no edge where the grid's cells have one, and what stands close to a wall takes nothing from it.
static const uint AIR_AT = KEPT_PROBES_AT + KEPT_PROBES * 8;
static const int3 AIR_CELLS = int3(32, 32, 16);
static const uint AIR_PLACES = 32 * 32 * 16;
// One in so many of the places looks round in a frame (all of them after a cut).
static const uint AIR_EVERY = 4;
// What an opening no camera has seen gives of the light beyond it: a curtain may hang before it.
static const float AIR_UNSEEN_OPENING = 0.5;
static const float3 AIR_SIDES[6] = { float3(1, 0, 0), float3(-1, 0, 0), float3(0, 1, 0), float3(0, -1, 0), float3(0, 0, 1), float3(0, 0, -1) };

// Place `k` of the grid whose places are `s` cells apart: its bytes, and its tag.
uint air_at(int3 k, int s) {
    uint3 u = uint3(k & (AIR_CELLS - 1));
    return AIR_AT + ((s - 1) * AIR_PLACES + (u.z * 32 + u.y) * 32 + u.x) * 32;
}
uint air_tag(int3 k) {
    uint3 w = uint3(k.x >> 5, k.y >> 5, k.z >> 4) & 15;
    return w.x | w.y << 4 | w.z << 8;
}
int3 air_low(float3 e, int s) { return int3(floor(e / (occ_cell * s))) - AIR_CELLS / 2; }

// The light kept on the sides of cell `c` that face a ray along `d`, each by how squarely it does. w: 1, less
// where only sides it grazes hold any (a sill says little of the wall under it). With `wide` (a ray's share of the view
// is wider than a cell there) the four cells beside it on the surface it meets most squarely count with it: few of a
// probe's rays meet a patch of sun or the wall behind a lamp, and not the same number each frame.
float4 kept_place(int cell, int3 c, float3 d, bool wide) {
    uint2 clock = kept_clock();
    float3 a = abs(d);
    float4 sum = 0;
    uint face = 6, age;
    float squarest = 0;
    float3 l, own = 0;
    [unroll] for (uint axis = 0; axis < 3; axis++) {
        uint f = axis * 2 + (d[axis] < 0 ? 0 : 1);
        if (!kept_read(uint(cell / 4) * 6 + f, c, clock, l, age)) continue;
        sum += float4(l, 1) * a[axis];
        if (a[axis] > squarest) { squarest = a[axis]; face = f; own = l; }
    }
    [branch] if (wide && squarest > 0) {
        int3 origin = occ_origin();
        int3 u = face < 2 ? int3(0, 1, 0) : int3(1, 0, 0), v = face < 4 ? int3(0, 0, 1) : int3(0, 1, 0);
        float4 round = float4(own, 1);
        [unroll] for (uint i = 0; i < 4; i++) {
            int3 b = c + (i < 2 ? u : v) * (i % 2 == 0 ? 1 : -1);
            int at = occ_at(b, origin);
            if (at >= 0 && kept_read(uint(at / 4) * 6 + face, b, clock, l, age)) round += float4(l, 1);
        }
        sum.rgb += (round.rgb / round.w - own) * squarest;
    }
    return sum * min(1 / max(sum.w, 1e-6), 4 / (a.x + a.y + a.z));
}

// What a way is; one that is lost ran into what no camera has seen, one that is hidden met a wall behind that.
static const uint KEPT_OPEN = 0;
static const uint KEPT_BLOCKED = 1;
static const uint KEPT_LOST = 2;
static const uint KEPT_HIDDEN = 3;
// The way from a point of the air (the world's) to the first solid cell within 16 m, in steps of a cell, which no wall
// fits between: what it is, and the light kept there as `kept_place`'s. A wall beyond cells never seen may not be the first.
float4 kept_end(float3 from, float3 d, int3 origin, out uint what) {
    what = KEPT_LOST;
    bool lost = false;
    [loop] for (uint i = 0; i < 32; i++) {
        int3 c = int3(floor((from + d * (occ_cell * (0.5 + i))) / occ_cell));
        int cell = occ_at(c, origin);
        if (cell < 0) break;
        uint w = occ.Load(cell);
        lost = lost || w == OCC_UNSEEN;
        if (w == OCC_SOLID) {
            if (lost) { what = KEPT_HIDDEN; return 0; }
            what = KEPT_BLOCKED;
            return kept_place(cell, c, d, i >= 3);
        }
    }
    if (!lost) what = KEPT_OPEN;
    return 0;
}

// The room's openings (`portals`, the nearest first): the planes from a place through each one's edges, all facing in
// or all out, and w: whether there is one.
groupshared float4 air_edges[64][4];
groupshared uint air_near;
groupshared float4 air_ways[64];
groupshared float3 air_dirs[64];
groupshared float4 air_mean;

// A group a place, a thread a way.
[numthreads(64, 1, 1)]
void kept_air(uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    bool all_of_them = (hygiene & HY_RESET) != 0;
    uint id = all_of_them ? gid.x : gid.x * AIR_EVERY + value % AIR_EVERY;
    int s = id < AIR_PLACES ? 1 : 2;
    float3 e = eye();
    int3 origin = occ_origin(), low = air_low(e, s);
    int3 k = low + ((int3(id & 31, (id >> 5) & 31, (id >> 10) & 15) - low) & (AIR_CELLS - 1));
    int3 c = k * s;
    // Not where nothing is looked up: by full day outside no surface takes light from the air.
    bool wanted = (g4_flags & G4_OCC) != 0 && sky.Load(KEPT_AIR_ON) != 0;
    int own = occ_at(c, origin);
    wanted = wanted && own >= 0 && occ.Load(own) == OCC_EMPTY;
    if (gi == 0) air_near = 0;
    GroupMemoryBarrierWithGroupSync();
    // Only by a surface: a solid cell within two cells.
    if (wanted) {
        int3 o = int3(gi & 3, (gi >> 2) & 3, gi >> 4);
        int at = occ_at(c + o - (o < 2 ? 2 : 1), origin);
        if (at >= 0 && occ.Load(at) == OCC_SOLID) InterlockedOr(air_near, 1);
    }
    GroupMemoryBarrierWithGroupSync();
    wanted = wanted && air_near != 0;
    float2 u = ray_offset(id);
    float4 way = 0;
    uint what = KEPT_LOST;
    float z = 1 - (gi + u.x) / 32, turn = 2.3999632 * gi + 6.2831853 * u.y;
    float3 d = float3(sqrt(max(1 - z * z, 0)) * float2(cos(turn), sin(turn)), z);
    float3 levels_ground = asfloat(sky.Load3(KEPT_CUBE));
    float level_sky = asfloat(sky.Load(KEPT_CUBE + 12));
    if (wanted) {
        way = kept_end((c + 0.5 + 0.4 * (float3(u, frac(u.x + u.y)) * 2 - 1)) * occ_cell, d, origin, what);
    }
    // The openings no camera has seen from here: a room whose window has been behind the camera since the start has its
    // light too.
    uint count = wanted && (g4_flags & G4_OPENINGS) != 0 ? min(portal_count, 64u) : 0;
    air_edges[gi][0] = 0;
    if (gi < count) {
        float3 from = (c + 0.5) * occ_cell;
        float4 c0 = asfloat(portals.Load4(gi * 64));
        float3 a = c0.xyz - from, b = asfloat(portals.Load3(gi * 64 + 16)) - from, v = asfloat(portals.Load3(gi * 64 + 32)) - from;
        float3 q = c0.w >= 4 ? asfloat(portals.Load3(gi * 64 + 48)) - from : v;
        float3 middle = (a + b + v) / 3;
        if (dot(middle, middle) < 16 * 16) {
            air_edges[gi][0] = float4(cross(a, b), 1);
            air_edges[gi][1] = float4(cross(b, v), 0);
            air_edges[gi][2] = float4(c0.w >= 4 ? cross(v, q) : cross(v, a), 0);
            air_edges[gi][3] = float4(c0.w >= 4 ? cross(q, a) : cross(v, a), 0);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    float out_of_it = what == KEPT_OPEN ? 1 : 0;
    if (what == KEPT_LOST) {
        [loop] for (uint i = 0; i < count && out_of_it == 0; i++) {
            if (air_edges[i][0].w == 0) continue;
            float4 side = float4(dot(d, air_edges[i][0].xyz), dot(d, air_edges[i][1].xyz), dot(d, air_edges[i][2].xyz), dot(d, air_edges[i][3].xyz));
            if (all(side > 0) || all(side < 0)) out_of_it = AIR_UNSEEN_OPENING;
        }
    }
    // Out of a room, or up: what lies beyond.
    if (out_of_it > 0) way = float4(level_sky > 0 ? out_of_it * beyond_opening(d, levels_ground * k_street(), level_sky) : 0, 1);
    air_ways[gi] = way;
    air_dirs[gi] = d;
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0) {
        float4 sum = 0;
        for (uint i = 0; i < 64; i++) sum += air_ways[i];
        // What a way takes whose end no camera has seen: the mean of the others, the held one among them as 4 of 64.
        float4 held = asfloat(sky.Load4(KEPT_HELD + 16));
        air_mean = float4((sum.rgb + 4 * (all(abs(held.rgb) < 1e30) ? held.rgb : 0)) / (sum.w + 4), sum.w);
    }
    GroupMemoryBarrierWithGroupSync();
    uint at = air_at(k, s);
    float3 now = 0;
    bool done = wanted && air_mean.w > 0;
    if (done && gi < 6) {
        float n = 0;
        for (uint i = 0; i < 64; i++) {
            float f = max(dot(air_dirs[i], AIR_SIDES[gi]), 0);
            now += f * (air_ways[i].rgb + (1 - air_ways[i].w) * air_mean.rgb);
            n += f;
        }
        now /= n;
        uint2 clock = kept_clock();
        uint w = sky.Load(at + 24);
        if ((w & 0xfff) == air_tag(k) && (w >> 12) != 0 && clock.x - (w >> 12) < KEPT_LIFE && !all_of_them) {
            float3 old = un_e5(sky.Load(at + gi * 4));
            float a = dot(now, LUMA), b = dot(old, LUMA);
            now = lerp(old, now, lerp(0.35, 1, saturate(1.5 * abs(a - b) / max(max(a, b), 1e-20) - 0.15)));
        }
        now = all(now >= 0) && all(now < 1e20) ? now : 0;
        sky.Store(at + gi * 4, e5(now));
    }
    // (The places a wall or a door has come over hold nothing.)
    AllMemoryBarrierWithGroupSync();
    if (gi == 0 && (done || !wanted)) sky.Store(at + 24, done ? air_tag(k) | kept_clock().x << 12 : 0);
}

groupshared float air_weight[64];
groupshared uint air_of[64];
groupshared float3 air_faces[6];
groupshared float air_got;

// Whether the air of two cells is one: a way of single cells along the axes, in one of two orders, meets no solid one.
bool air_joined(int3 a, int3 b, int3 origin) {
    [loop] for (uint first = 0; first < 2; first++) {
        int3 c = a;
        bool clear = true;
        [loop] for (uint i = 0; i < 3 && clear; i++) {
            uint axis = (first + i) % 3;
            int3 one = int3(axis == 0, axis == 1, axis == 2);
            int3 by = one * (b[axis] > a[axis] ? 1 : -1);
            [loop] for (int left = abs(b[axis] - a[axis]); left > 0 && clear; left--) {
                c += by;
                int at = occ_at(c, origin);
                clear = at >= 0 && occ.Load(at) == OCC_EMPTY;
            }
        }
        if (clear) return true;
    }
    return false;
}

// Before a barrier: thread `gi`'s place of the air about the surface of probe `p` (camera-relative), and its share.
void air_about(uint gi, uint p, bool wanted, float3 surface, float3 n) {
    air_weight[gi] = 0;
    air_of[gi] = 0;
    float3 e = eye();
    int3 origin = occ_origin();
    // The places about the surface: of the finer grid near the camera, by chance of either at the border between them.
    float3 off = abs(surface) * float3(1, 1, 2);
    float reach = max(off.x, max(off.y, off.z)) + ray_offset(p + 7919).x;
    int s = reach < 6.5 ? 1 : 2;
    [branch] if (wanted && reach < 14) {
        // The air on the surface's own side of every wall: straight off it, or where that is solid for 0.8 m (along a wall)
        // towards the camera, which sees it.
        float3 to_eye = -surface / max(length(surface), 1e-4);
        float far = min(length(surface), 2.5);
        int3 air = 0;
        bool found = false;
        [loop] for (float t = -0.8; t < far && !found; t += 0.2) {
            air = int3(floor((e + surface + (t < -0.05 ? n * (0.85 + t) : n * 0.05 + to_eye * max(t, 0.05))) / occ_cell));
            int at = occ_at(air, origin);
            found = at >= 0 && occ.Load(at) == OCC_EMPTY;
        }
        if (found) {
            float spacing = occ_cell * s;
            // The 4 x 4 x 4 places about a point a third of their spacing off the surface: each counts less with its distance,
            // and nothing where the next surface's four begin.
            float3 mid = (e + surface + n * (0.35 * spacing) - 0.5 * occ_cell) / spacing;
            int3 k = int3(floor(mid)) + int3(gi & 3, (gi >> 2) & 3, gi >> 4) - 1;
            int3 low = air_low(e, s);
            uint at = air_at(k, s);
            uint held = sky.Load(at + 24);
            if (all(k >= low) && all(k < low + AIR_CELLS) && (held & 0xfff) == air_tag(k) && (held >> 12) >= kept_clock().y && held >> 12 != 0) {
                float3 v = (float3(k * s) + 0.5) * occ_cell - e - surface;
                float3 r = float3(k) - mid, fade = saturate(1 - r * r / 4);
                float weight = exp(-1.2 * dot(r, r)) * fade.x * fade.y * fade.z * saturate(dot(v, n) / (0.5 * occ_cell));
                if (weight > 0.004 && air_joined(air, k * s, origin)) {
                    air_weight[gi] = weight;
                    air_of[gi] = at;
                }
            }
        }
    }
}
// Between two barriers, for the first six threads: the light the air about the surface has from a side.
void air_face(uint gi, bool inside) {
    float3 sum = 0;
    float all_w = 0;
    for (uint i = 0; i < 64; i++) {
        if (!(air_weight[i] > 0)) continue;
        sum += air_weight[i] * un_e5(sky.Load(air_of[i] + gi * 4));
        all_w += air_weight[i];
    }
    // Where no place about has light yet, the held mean.
    float4 held = asfloat(sky.Load4(KEPT_HELD + (inside ? 16 : 0)));
    air_faces[gi] = all_w > 0 ? sum / all_w : all(abs(held.rgb) < 1e30) ? held.rgb : 0;
    if (gi == 0) air_got = all_w;
}
// After them: the light that comes to the surface from `d` (the scene's units).
float3 air_towards(float3 d) {
    float3 d2 = d * d;
    return KEPT_SHARE * (d2.x * air_faces[d.x < 0 ? 1 : 0] + d2.y * air_faces[d.y < 0 ? 3 : 2] + d2.z * air_faces[d.z < 0 ? 5 : 4]);
}
// The mean of the light from all ways, and from the half of them before a surface of normal `n`.
float3 air_round() {
    float3 sum = 0;
    for (uint i = 0; i < 6; i++) sum += air_faces[i];
    return KEPT_SHARE / 6 * sum;
}
float3 air_half(float3 n) {
    float3 sum = 0;
    for (uint i = 0; i < 6; i++) sum += air_faces[i] * (0.5 + 0.5 * dot(n, AIR_SIDES[i]));
    return KEPT_SHARE / 3 * sum;
}
// Whether the air about the surface holds light (else the held mean stands for it).
bool air_known() { return air_got > 0; }
float kept_night() { return asfloat(sky.Load(KEPT_NIGHT)); }
// One thread of a probe: its air's mean light, for the held means.
void air_told(uint p, bool active, bool inside) {
    uint every = (probes + KEPT_PROBES - 1) / KEPT_PROBES;
    if (p % every == 0 && (hygiene & HY_HOLD) == 0) {
        bool known = active && air_got > 0;
        float3 mean = 0;
        for (uint i = 0; i < 6; i++) mean += air_faces[i] / 6;
        sky.Store2(KEPT_PROBES_AT + p / every * 8, uint2(known ? e5(mean) : 0, active ? (inside ? 2 : 1) | (known ? 0 : 4) : 0));
    }
}
