// The room's level from places in the world (`crate::screenprobes::room`, LARP_PROBE_ROOM_PLACES): pasted at the end of
// the pass's text only with the switch. The level a ray of a probe inside takes where it reaches nothing (the lamps'
// mean light, the mean colour, the openings' light: `lamp_term_miss`) is a mean over surfaces of the room, but was a mean
// over the probes on screen, so it was another number for every way the camera looked. Here the surfaces are remembered:
// a place is a point of a surface inside, one for each cell of RP_CELL metres and way it faces, taken the first time a
// probe shows it and kept while it is off screen. Its light is worked out at that same point whatever the view: the
// title's lamps while it is on screen (their list and masks are the screen's), kept off screen; the openings always (they
// and the occupancy grid are of the world). The level is the mean over the places about the player that the grid does not
// show behind a wall, each counted once, by distance alone.
//
// A light that changes: places watched from one frame to the next are compared with themselves (never one place with
// another, which is what a turning camera does), and where together they moved by more than RP_GAIN_EV the places off
// screen are scaled alike, none past the brightest it was ever seen (a place lit by another lamp would otherwise be
// multiplied by what a lamp switched on does to a dark corner).
//
// The store (u0 in these passes and in `lamp_level`), 64 bytes a place: 0 its tag, 4 the pass it was last on screen in
// (<< 8; 0: never) and the passes running that the depth showed nothing there, 8 its colour, 12 its normal, 16 its world
// position, 28 how much of it the player's place sees (eased), 32 its lamps' light + RP_EPS, 44 that light as of the last
// scaling (R9G9B9E5), 48 the openings' light there over the cube's ground level,
// 60 the brightest its lamps' light was seen (luminance). Then the groups' sums, then the head.
static const uint RP_SLOTS = 32768;
static const uint RP_SLOT = 64;
static const uint RP_PARTS = RP_SLOTS * RP_SLOT;
static const uint RP_PART = 80;
static const uint RP_GROUPS = RP_SLOTS / 64;
// The head's: the player's place (xyz, 1 once set); the scaling (rgb, the pass it was found in, 0: none); the pass's
// number, the places' mean light uncapped and capped once (the caps of the next pass), their weight; the camera's place
// and the way it looked the pass before, and the sums its distance from the player is found by (`rp_place`).
static const uint RP_AT = RP_HEAD + 64;
static const uint RP_GAIN = RP_HEAD + 80;
static const uint RP_NOW = RP_HEAD + 96;
static const uint RP_EYE = RP_HEAD + 112;
static const float RP_CELL = 0.75;
// The places' distance from the player's place at which they no longer count (metres; heights count RP_FLAT times), and
// how far the player's place may lie from where the camera looks from before it is drawn along.
static const float RP_REACH = 10;
static const float RP_FLAT = 1.8;
static const float RP_LEASH = 0.3;
static const float RP_EPS = 1e-3;
static const float RP_GAIN_EV = 0.25;
// The shares a frame (at 30 a second) of a place's new light and of the level's (95 % in about 0.6 s each).
static const float RP_SHARE = 0.15;

// Whether all of `v` are numbers with an end, by their bits: the compiler takes no value for a NaN, and turns `!(a < b)`
// into `a >= b`, which a NaN fails.
bool rp_finite(float3 v) { return all((asuint(v) & 0x7fffffffu) < 0x7f800000u); }
// 1 where no solid cell of the grid lies between two world points, a cell at the first and a cell and a half at the
// second left out (furniture and the surface itself). The steps are counted (RP_STEPS of them reach past RP_REACH): as a
// walk of a float up to the distance it never ended where the distance was a NaN, and the card hung.
static const uint RP_STEPS = 40;
bool rp_clear(float3 a, float3 b) {
    if ((g4_flags & G4_OCC) == 0) return true;
    int3 origin = occ_origin();
    float3 v = b - a;
    float dist = length(v);
    float3 u = dist > 0 ? v / dist : 0;
    [loop] for (uint i = 0; i < RP_STEPS; i++) {
        float t = occ_cell * (1 + 0.8 * i);
        if (t >= dist - 1.5 * occ_cell) break;
        int cell = occ_at(int3(floor((a + u * t) / occ_cell)), origin);
        if (cell >= 0 && occ.Load(cell) == OCC_SOLID) return false;
    }
    return true;
}
// A figure or a vehicle by the title's stencil classes: it moves, so it is no place of the room.
bool rp_body(uint s) { return (s & 0x43u) == 0x41u || (s & 3u) == 1u || (s & 7u) == 2u; }

// The player's place, which a turn does not move: the camera goes round it, so it lies ahead of the camera by as much as
// the camera moves for a turn (e = place - r f, so r = -de.df / df.df, over the last 40 degrees or so of turning; 0 with
// the camera at the player's eyes), short of what stands there. The one kept is drawn along on a leash; taken anew after
// a cut, or where a wall has come between. `kept`: what the next pass needs.
float3 rp_place(out float4 kept[2]) {
    float3 e = eye();
    float3 f = normalize(mul(basis(), float3(0, 0, 1)));
    float4 a = asfloat(words.Load4(RP_EYE)), b = asfloat(words.Load4(RP_EYE + 16));
    float2 sums = float2(a.w, b.w);
    float3 de = e - a.xyz, df = f - b.xyz;
    if (!(sums.y > 0)) sums = float2(0.03, 0.02);
    else if ((hygiene & HY_RESET) == 0 && dot(de, de) < 1 && dot(df, df) < 1) sums += float2(-dot(de, df), dot(df, df));
    if (sums.y > 0.5) sums *= 0.5 / sums.y;
    // A camera that is none (a block of zeros gives no direction) leaves what is kept as it is.
    bool camera_ok = rp_finite(e) && rp_finite(f);
    kept[0] = camera_ok ? float4(e, sums.x) : rp_finite(a.xyz) ? a : 0;
    kept[1] = camera_ok ? float4(f, sums.y) : rp_finite(b.xyz) ? b : 0;
    float ahead = clamp(sums.x / sums.y, 0, 3);
    float2 size = render_size();
    float near = 100;
    [unroll] for (uint i = 0; i < 5; i++) {
        float2 o = i == 0 ? float2(0, 0) : 0.05 * float2(i == 1 ? 1 : i == 2 ? -1 : 0, i == 3 ? 1 : i == 4 ? -1 : 0);
        float d = depth[int2(size * (0.5 + o))];
        if (d > 0) near = min(near, lin_depth(d));
    }
    float3 now = e + f * min(ahead, max(near - 0.5, 0));
    float4 was = asfloat(words.Load4(RP_AT));
    bool was_ok = was.w == 1 && rp_finite(was.xyz);
    if (!camera_ok || !rp_finite(now)) return was_ok ? was.xyz : 0;
    if (!was_ok) return now;
    float3 v = now - was.xyz;
    float dist = length(v);
    if ((hygiene & HY_RESET) != 0 || dist >= 8) return now;
    float3 at = dist > RP_LEASH ? was.xyz + v * ((dist - RP_LEASH) / dist) : was.xyz;
    return rp_clear(now, at) ? at : now;
}

// New places from this frame's probes inside (1024 of them, others each frame), and the player's place.
[numthreads(256, 1, 1)]
void room_find(uint3 tid : SV_GroupThreadID)
{
    float4 kept[2];
    float3 at = rp_place(kept);
    AllMemoryBarrierWithGroupSync();
    if (tid.x == 0) {
        words.Store4(RP_AT, asuint(float4(at, 1)));
        words.Store4(RP_EYE, asuint(kept[0]));
        words.Store4(RP_EYE + 16, asuint(kept[1]));
        words.Store(RP_NOW, max(words.Load(RP_NOW) & 0xffffffu, 1u) + 1);
    }
    float2 size = render_size();
    float3x3 r = basis();
    int2 hi = int2(size) - 1;
    int3 mid = int3(floor(at / RP_CELL));
    uint stride = max(probes / 1024, 1u);
    for (uint k = 0; k < 4; k++) {
        uint p = (tid.x + 256 * k) * stride + value % stride;
        if (p >= probes) continue;
        uint3 w = records.Load3(p * 12);
        float z = asfloat(w.y);
        if (!(z >= 0) || has_stencil == 0) continue;
        int2 pixel = clamp(int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), 0, hi);
        uint st = stencil[pixel].g;
        if ((st & stencil_bits) == 0 || rp_body(st)) continue;
        float3 n = unpack_normal(w.z);
        float3 pos = eye() + position(r, pixel, z, size);
        int3 c = int3(floor((pos + 0.1 * n) / RP_CELL));
        if (any(abs(c - mid) >= int3(15, 15, 7))) continue;
        float3 a = abs(n);
        uint side = (a.x >= a.y && a.x >= a.z ? n.x : a.y >= a.z ? n.y : n.z) < 0 ? 1 : 0;
        uint slot = (((c.z & 15) * 32 + (c.y & 31)) * 32 + (c.x & 31) + side * (RP_SLOTS / 2)) * RP_SLOT;
        uint tag = 0x80000000u | side << 30 | (c.x & 1023) | (c.y & 1023) << 10 | (c.z & 1023) << 20;
        uint held = words.Load(slot);
        if (held == tag) continue;
        uint got;
        words.InterlockedCompareExchange(slot, held, tag, got);
        if (got != held) continue;
        words.Store3(slot + 4, uint3(0, 0, w.z));
        words.Store4(slot + 16, asuint(float4(pos, 0)));
        words.Store4(slot + 32, uint4(0, 0, 0, 0));
        words.Store4(slot + 48, uint4(0, 0, 0, 0));
    }
}

// The openings' light at a world point `p` of normal `n`, the scene's units: `openings_light`'s level.
float3 rp_openings(float3 p, float3 n, CubeLevels cube) {
    float3 ground = cube.ground * k_street();
    int3 origin = occ_origin();
    float3 from = p + n * (0.5 * occ_cell);
    float3 level = 0;
    uint many = min(portal_count, 256u);
    [loop] for (uint k = 0; k < many; k++) {
        float4 c0 = asfloat(portals.Load4(k * 64)), c1 = asfloat(portals.Load4(k * 64 + 16));
        float4 c2 = asfloat(portals.Load4(k * 64 + 32)), c3 = asfloat(portals.Load4(k * 64 + 48));
        bool quad = c0.w >= 4;
        float3 a = c0.xyz - p, b = c1.xyz - p, c = c2.xyz - p, q = c3.xyz - p;
        float3 centre = quad ? (a + b + c + q) * 0.25 : (a + b + c) / 3;
        float dist = length(centre);
        float3 dc = dist > 0 ? centre / dist : 0;
        if (!(dist < 40 && dot(dc, n) > -0.1)) continue;
        float omega = triangle_angle(a, b, c) + (quad ? triangle_angle(a, c, q) : 0);
        if (!(omega > 1e-5)) continue;
        float seen = 1;
        if ((g4_flags & G4_OCC) != 0) {
            seen = (opening_way(from, centre, origin) + opening_way(from, lerp(a, centre, 0.25), origin)
                + opening_way(from, lerp(b, centre, 0.25), origin) + opening_way(from, lerp(c, centre, 0.25), origin)
                + (quad ? opening_way(from, lerp(q, centre, 0.25), origin) : 0)) / (quad ? 5 : 4);
            if (OPEN_PLANE && seen > 0) {
                uint shut, total;
                seen *= opening_plane_open(c0.xyz, c1.xyz, c2.xyz, c3.xyz, quad, p, origin, shut, total);
            }
        }
        if (!(seen > 0)) continue;
        bool sky_way = dc.z > 0.05 && occ_open(p - eye() + centre, dc, dc, false);
        level += seen * omega / (2 * 3.14159265) * (sky_way ? beyond_opening(dc, ground, cube.sky) : ground);
    }
    return level;
}

float3 rp_capped(float3 e, float most) {
    float l = dot(e, LUMA);
    return most > 0 && l > most ? e * (most / l) : e;
}

groupshared float4 rp_sums[64][5];
// Every place: scaled with the light, looked at where it is on screen, dropped where its surface is gone, and summed.
[numthreads(64, 1, 1)]
void room_places(uint3 id : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    uint slot = id.x * RP_SLOT;
    float4 part[5] = { (float4)0, (float4)0, (float4)0, (float4)0, (float4)0 };
    uint4 head = words.Load4(slot);
    float4 at = asfloat(words.Load4(slot + 16));
    float3 off = (at.xyz - asfloat(words.Load3(RP_AT))) * float3(1, 1, RP_FLAT);
    float near = saturate(1 - dot(off, off) / (RP_REACH * RP_REACH));
    [branch] if (head.x != 0 && near > 0) {
        uint tick = words.Load(RP_NOW);
        uint last = head.y >> 8, missing = head.y & 255;
        float rho = asfloat(head.z);
        float3 n = unpack_normal(head.w);
        uint4 lit_words = words.Load4(slot + 32);
        float3 lit_now = asfloat(lit_words.xyz);
        float3 lit_then = un_e5(lit_words.w);
        float4 open_words = asfloat(words.Load4(slot + 48));
        float3 open = open_words.xyz;
        float brightest = open_words.w;
        float seen_by = at.w;
        bool fresh = last == 0;
        // The scaling the pass before found: what it was found on starts anew, the others follow.
        float4 gain = asfloat(words.Load4(RP_GAIN));
        if (asuint(gain.w) == tick - 1 && !fresh) {
            if (last == tick - 1) lit_then = lit_now;
            else if (seen_by > 0.5) {
                float most = max(brightest, dot(lit_now, LUMA));
                lit_now = lit_now * gain.rgb;
                lit_now *= min(most / max(dot(lit_now, LUMA), 1e-20), 1);
            }
        }
        float2 size = render_size();
        float3 rel = at.xyz - eye();
        float3 q = project(inverse3(basis()), rel, size);
        bool gone = false;
        if (dot(n, rel) < 0 && q.z > 0.1 && all(q.xy >= 1) && all(q.xy <= size - 2)) {
            int2 px = int2(q.xy + 0.5);
            float d = depth[px];
            float zs = d > 0 ? lin_depth(d) : 1e6;
            uint st = stencil[px].g;
            float slack = 0.05 + 0.02 * q.z;
            if (!rp_body(st)) {
                if (abs(zs - q.z) <= slack && (st & stencil_bits) != 0) {
                    // Watched since the pass before: worked out every fourth pass (by groups), eased. Come back into view: taken as
                    // it is now.
                    bool watched = last == tick - 1 && (hygiene & HY_RESET) == 0;
                    [branch] if (!watched || ((gid.x + tick) & 3) == 0) {
                        // A frame without the lamps' list or the colour is no lamp switched off: the place keeps what it has.
                        float3 e = lamp_term_on() ? min(lamps_at(rel, n, true, px), 1e5) + RP_EPS : max(lit_now, RP_EPS);
                        float a = (hygiene & HY_LAMP_ALBEDO) != 0 ? dot(saturate(albedo[px].rgb), LUMA) : fresh ? 0.35 : rho;
                        float share = watched ? 1 - pow(1 - eased(RP_SHARE), 4) : 1;
                        lit_now = lerp(lit_now, e, share);
                        rho = lerp(rho, a, share);
                        if (!watched) lit_then = lit_now;
                    }
                    brightest = max(brightest, dot(lit_now, LUMA));
                    last = tick;
                    missing = 0;
                } else if (zs > q.z + 2 * slack + 0.2) {
                    // Seen through: a door opened, a thing moved.
                    missing++;
                    gone = missing >= 12;
                }
            }
        }
        if (last == 0) gone = true;
        if (gone) {
            words.Store(slot, 0);
        } else {
            float way = rp_clear(asfloat(words.Load3(RP_AT)), at.xyz + 0.25 * n) ? 1 : 0;
            seen_by = fresh ? way : lerp(seen_by, way, eased(0.1));
            [branch] if (open_level_on() && (fresh || ((gid.x + tick) & 7) == 0)) {
                CubeLevels cube = cube_levels();
                float ground = dot(cube.ground, LUMA);
                float3 o = ground > 0 && ground < 1e30 ? clamp(rp_openings(at.xyz, n, cube) / ground, 0, 16) : 0;
                if (all(o == o)) open = fresh ? o : lerp(open, o, 0.5);
            }
            words.Store2(slot + 4, uint2(last << 8 | missing, asuint(rho)));
            words.Store(slot + 28, asuint(seen_by));
            words.Store4(slot + 32, uint4(asuint(lit_now), e5(lit_then)));
            words.Store4(slot + 48, asuint(float4(open, brightest)));
            float weight = near * near * seen_by;
            float3 e = max(lit_now - RP_EPS, 0);
            float4 caps = asfloat(words.Load4(RP_NOW));
            bool capped = (hygiene & HY_LAMP_OUTLIER) != 0 && caps.w > 0;
            part[0] = weight * float4(1, dot(e, LUMA), dot(capped ? rp_capped(e, LAMP_OUTLIER_K * caps.y) : e, LUMA), rho);
            part[1] = weight * float4(capped ? rp_capped(e, LAMP_OUTLIER_K * caps.z) : e, 0);
            part[2] = weight * float4(open, 0);
            if (last == tick) {
                part[3] = weight * float4(lit_now, 1);
                part[4] = weight * float4(lit_then, 0);
            }
        }
    }
    rp_sums[gi] = part;
    GroupMemoryBarrierWithGroupSync();
    if (gi != 0) return;
    [loop] for (uint i = 1; i < 64; i++)
        [unroll] for (uint j = 0; j < 5; j++) part[j] += rp_sums[i][j];
    [unroll] for (uint o = 0; o < 5; o++) words.Store4(RP_PARTS + gid.x * RP_PART + o * 16, asuint(part[o]));
}

// The level: the places' sums, where they weigh enough; else (a room seen from the street) the probes' on screen.
[numthreads(64, 1, 1)]
void room_level(uint gi : SV_GroupIndex)
{
    float4 part[5] = { (float4)0, (float4)0, (float4)0, (float4)0, (float4)0 };
    [loop] for (uint g = gi; g < RP_GROUPS; g += 64)
        [unroll] for (uint j = 0; j < 5; j++) part[j] += asfloat(words.Load4(RP_PARTS + g * RP_PART + j * 16));
    rp_sums[gi] = part;
    GroupMemoryBarrierWithGroupSync();
    if (gi != 0) return;
    [loop] for (uint i = 1; i < 64; i++)
        [unroll] for (uint j2 = 0; j2 < 5; j2++) part[j2] += rp_sums[i][j2];
    uint tick = words.Load(RP_NOW);
    float weight = part[0].x;
    words.Store3(RP_NOW + 4, asuint(weight > 0 ? float3(part[0].y / weight, part[0].z / weight, weight) : 0));
    // The light's change on the places watched.
    float was = dot(part[4].rgb, LUMA), is = dot(part[3].rgb, LUMA);
    bool changed = part[3].w >= 2 && was > 0 && is > 0 && abs(log2(is / was)) > RP_GAIN_EV;
    words.Store4(RP_GAIN, changed ? uint4(asuint(clamp(part[3].rgb / max(part[4].rgb, 1e-20), 1e-7, 1e7)), tick) : 0);

    float4 view = asfloat(words.Load4(RP_VIEW));
    float view_rho = asfloat(words.Load(RP_VIEW + 16));
    uint4 view_open = words.Load4(RP_VIEW + 32);
    bool fresh = (hygiene & HY_RESET) != 0;
    float4 old = asfloat(sky.Load4(LAMP_AT));
    float4 open = asfloat(sky.Load4(OPEN_AT));
    bool held = !fresh && old.w > 0 && all(abs(old) < 1e30);
    bool on_view = view.w >= 16;
    float share = on_view ? saturate((weight - 2) / 6) : weight > 0.5 ? 1 : 0;
    if (on_view || share > 0) {
        float over = 1 / max(weight, 1e-6), over_view = 1 / max(view.w, 1);
        float3 e = lerp(view.rgb * over_view, part[1].rgb * over, share);
        float a = clamp((hygiene & HY_LAMP_ALBEDO) != 0 ? lerp(view_rho * over_view, part[0].w * over, share) : 0.35, 0.02, 0.8);
        sky.Store4(LAMP_AT, asuint(held ? lerp(old, float4(e, a), eased(RP_SHARE)) : float4(e, a)));
        sky.Store(LAMP_AT + 32, asuint(1.0));
        if (open_level_on() && (share > 0 || view_open.w >= 16)) {
            float3 o_view = float3(view_open.xyz) / (OPEN_UNIT * max(view_open.w, 1u));
            float3 o = view_open.w >= 16 ? lerp(o_view, part[2].rgb * over, share) : part[2].rgb * over;
            bool open_held = !fresh && open.w > 0 && all(abs(open) < 1e30);
            sky.Store4(OPEN_AT, asuint(float4(open_held ? lerp(open.rgb, o, eased(RP_SHARE)) : o, 1)));
        } else if (!open_level_on()) {
            sky.Store4(OPEN_AT, uint4(0, 0, 0, 0));
        }
    } else {
        float age = asfloat(sky.Load(LAMP_AT + 32)) + steps_now();
        if (fresh || ((hygiene & HY_EXPIRE) != 0 && expire_frames != 0 && age > expire_frames)) {
            sky.Store4(LAMP_AT, uint4(0, 0, 0, 0));
            sky.Store4(OPEN_AT, uint4(0, 0, 0, 0));
            age = 0;
        }
        sky.Store(LAMP_AT + 32, asuint(age));
    }
}
