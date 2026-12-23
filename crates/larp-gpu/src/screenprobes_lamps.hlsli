// The lamps' level term (the set's lamps' level, hygiene bit HY_LAMP_TERM), included by screenprobes.hlsl after its
// views and helpers. The title's own lamps are evaluated at a sample of this frame's probes, as the title's tiled
// light (TL_PS_*_PBR_MATERIAL_*, shaders/replace/tl_pbr_light*.hlsli) evaluates their diffuse light: the tile's
// light list (CS_PrescalarizeLightLoop's t1+4, a tile of 8 x 8 pixels at any render size, a word of a range then 12 words
// of a bit a lamp), the interior and exterior gates (record +0x18 bits 20 and 21 against the stencil's room bit),
// the clip planes (bit 24, +0xa0), the range window, the near fade, the shape of each type (a sphere, a spot with
// its cone and beam, a tube, a rectangle by its corners' form factor) and the title's shadow masks (the mask
// program's t1+14, a word a block of 8 x 8 pixels and mask slot, slot-major), held to the lamp's mask strength
// (+0x63). The mean of that light over the probes inside a room (the player's figure left out) and the mean
// G-buffer colour there give the level a room's bounce reaches: BOUNCE x rho / (1 - rho) x the mean lamp light,
// every bounce of an enclosed room. A ray of a probe inside a room that reaches nothing on screen takes that level;
// with the openings (the set's openings) the daylight they let in adds its own fill, OPEN_FILL x that light;
// outside, the lamps flagged
// for the outside give one bounce off the ground (rho x their mean light).
//
// Not evaluated: the projector textures (texA +0x30, texB +0x4c) are bindless in the title's heap, which this
// pass does not bind; a lamp with one counts at PROJECTOR_SHARE (the title's measured mean for these assets).
// The sphere's lookup table (A+0xc80) is replaced by the analytic sphere form factor, and the diffuse lobe by its
// mean (DIFFUSE).

static const uint HY_LAMP_TERM = 1u << 16;    // the term is on, the light list bound
static const uint HY_LAMP_ALBEDO = 1u << 17;  // the G-buffer's colour (t9) is bound
static const uint HY_LAMP_MASKS = 1u << 18;   // the title's shadow masks (t14) are bound
static const uint HY_LAMP_VOLUME = 1u << 19;  // the light list is a 3D texture (t15), not an array (t13)
// The levels held steady (LARP_PROBE_STEADY_LEVEL): the same probes sampled every frame, and a kept level eased by
// STEADY_SHARE a frame towards a value within STEADY_JUMP EV of it, by the usual share beyond that (a lamp switched,
// a door, a cut). Otherwise the level stepped by a few hundredths of an EV every frame, up to 0.2, at night.
static const uint HY_STEADY = 1u << 24;
static const float STEADY_SHARE = 0.08;
static const float STEADY_JUMP = 1.0;
// A probe's lamps' light counts at most LAMP_OUTLIER_K times the frame's mean of its side (inside or outside), the mean
// taken again over the capped values (LARP_PROBE_LAMP_OUTLIER). Otherwise one probe of the thousand on or beside a
// lamp (a street light, a car's headlight: the lamp's r^2/d^2 with no floor inside its radius) carried the outside
// level up to 9 EV in a frame as the camera turned, and the indirect light with it, the player's figure left behind.
static const uint HY_LAMP_OUTLIER = 1u << 25;
static const float LAMP_OUTLIER_K = 4;
// The light list and the shadow masks, as the title's programs wrote them.
Texture2DArray<uint> lamp_list : register(t13);
Texture2D<uint> lamp_masks : register(t14);
Texture3D<uint> lamp_list_volume : register(t15);

// The level's place in `sky`, past the unused texels: the lamps' mean light inside (rgb, the scene's units) and the
// mean colour there (w); the outside lamps' mean light and the colour outside; then the frames since each was
// refreshed; then the openings' mean light inside (rgb over the cube's ground level, eased; w 1 where held) and,
// as the trace adds them, this frame's sums of it (1/1024 of the ground's level a unit) and the probes counted.
static const uint LAMP_AT = 256 + 64 * 64 * 16;
static const uint OPEN_AT = LAMP_AT + 48;
static const uint OPEN_SUMS = LAMP_AT + 64;
static const float OPEN_UNIT = 1024;
static const uint LAMP_SAMPLES = 1024;
// The title's diffuse lobe (1/pi)(1 - 0.3378 a) e2 (1 - F) at its mean: a = 0.25, e2 = 1, F = 0.05.
static const float DIFFUSE = 0.2766;
static const float PROJECTOR_SHARE = 0.3;
// The share of the enclosed room's bounce the probes take: the lamp law's constant measured against the ray-traced
// reference with the player's figure left out (about 0.7).
static const float BOUNCE = 0.7;
// The openings' daylight fill inside, over the light they let in (see lamp_term_miss).
// Fitted against the ray-traced picture: the least worst error over a living room by day, at dusk and at night, a
// closed-off interior at night and the street at 13:00 and 18:30, with OPEN_GAMMA (the living room by day and at dusk then
// within 0.35 EV; a fill in proportion to the light left the room by day 1 EV bright and at dusk 1 EV dark).
static const float OPEN_FILL = 4.0;
// The fill follows the openings' light to the power OPEN_GAMMA about OPEN_REF (their light in the living room by day,
// the scene's units): OPEN_FILL x OPEN_REF x (light / OPEN_REF)^OPEN_GAMMA. Below 1 the room's daylight falls off less
// than the window's from day to dusk, as the reference's does (1 would be linear).
static const float OPEN_GAMMA = 0.8;
static const float OPEN_REF = 6.3;
// With HY_OPEN_SOLID (the openings' light from their solid angles, whatever the probes' rays reach on screen), the same
// fitted again over the same scenes (the openings' light in the living room by day is
// then about 23, 3.6 times what the rays that reached nothing gave): within 0.3 EV by day, 0.5 at dusk and at night.
static const float OPEN_FILL_SOLID = 1.4252;
static const float OPEN_GAMMA_SOLID = 0.8;
float k_bounce() { return BOUNCE; }
float k_open_fill() { return (hygiene & HY_OPEN_SOLID) != 0 ? OPEN_FILL_SOLID : OPEN_FILL; }
float k_open_gamma() { return (hygiene & HY_OPEN_SOLID) != 0 ? OPEN_GAMMA_SOLID : OPEN_GAMMA; }
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
// A kept level `old` eased towards `now` by `share` a frame, or with HY_STEADY by STEADY_SHARE while the two are within
// STEADY_JUMP EV of each other.
float3 level_eased(float3 old, float3 now, float share) {
    if ((hygiene & HY_STEADY) != 0) {
        float lo = dot(old, LUMA), ln = dot(now, LUMA);
        if (lo > 0 && ln > 0 && abs(log2(ln / lo)) < STEADY_JUMP) share = STEADY_SHARE;
    }
    return lerp(old, now, eased(share));
}
float level_eased(float old, float now, float share) {
    if ((hygiene & HY_STEADY) != 0 && old > 0 && now > 0 && abs(log2(now / old)) < STEADY_JUMP) share = STEADY_SHARE;
    return lerp(old, now, eased(share));
}

bool lamp_term_on() { return (hygiene & HY_LAMP_TERM) != 0; }
// The openings with the sky cube (the trace's G4_OPENINGS | G4_CUBE): the room's level holds their light too.
bool open_level_on() { return (g4_flags & 6u) == 6u; }
bool room_level_on() { return lamp_term_on() || open_level_on(); }

float lamp_half(uint at, uint b) {
    uint w = lamps.Load(at + (b & ~3u));
    return f16tof32((b & 2) != 0 ? w >> 16 : w);
}
uint lamp_byte(uint at, uint b) { return (lamps.Load(at + (b & ~3u)) >> ((b & 3) * 8)) & 255; }
float3 lamp_half3(uint at, uint b) { return float3(lamp_half(at, b), lamp_half(at, b + 2), lamp_half(at, b + 4)); }
float3 unit_or_z(float3 v) { float l = length(v); return l > 1e-6 ? v / l : float3(0, 0, 1); }

// Irradiance from a sphere of sin^2 of its half angle `sin2` at a cosine `nl`, over pi sin^2 (the analytic
// stand-in for the title's table): sat(nl) while the sphere is above the horizon.
float sphere_ff(float nl, float sin2) {
    nl = clamp(nl, -1, 1);
    sin2 = clamp(sin2, 1e-9, 0.999999);
    if (nl * nl > sin2) return max(nl, 0);
    float st = sqrt(max(1 - nl * nl, 1e-12));
    float x = sqrt(1 / sin2 - 1);
    float y = clamp(-x * nl / st, -1, 1);
    float sty = st * sqrt(1 - y * y);
    return max(((nl * acos(y) - x * sty) * sin2 + atan(sty / x)) / (3.14159265 * sin2), 0);
}
float tri_solid_angle(float3 a, float3 b, float3 d) {
    float la = length(a), lb = length(b), ld = length(d);
    float num = abs(dot(a, cross(b, d)));
    float den = la * lb * ld + dot(a, b) * ld + dot(a, d) * lb + dot(b, d) * la;
    return 2 * atan2(num, den);
}

// Whether lamp `index` is in the light list of the tile at `tile`.
uint lamp_list_word(uint2 tile, uint slice) {
    return (hygiene & HY_LAMP_VOLUME) != 0 ? lamp_list_volume[uint3(tile, slice)] : lamp_list[uint3(tile, slice)];
}

// The title's diffuse light of lamp record `i` at camera-relative `p` with normal `n` (the scene's units, before
// the G-buffer's colour), its shadow mask read at block `block`.
float3 lamp_light(uint i, float3 p, float3 n, bool inside, uint2 block) {
    // The list may be another frame's than the records: a lamp past the records bound (0: not given) is none. They are
    // a root view, whose reads D3D12 does not keep inside the buffer.
    if (i >= (lamps_held != 0 ? lamps_held : 384u)) return 0;
    uint at = i * 512;
    uint bits = lamps.Load(at + 24);
    if ((bits >> 17) & 1) return 0;                    // the player's figure only
    if (((bits >> 20) & 1) && !inside) return 0;       // inside rooms only
    if (((bits >> 21) & 1) && inside) return 0;        // outside only
    float4 col = asfloat(lamp_colours.Load4(min(lamps.Load(at + 16) & 0x1ff, 383u) * 16));
    if (!(col.w > 0) || !all(col.rgb == col.rgb) || all(col.rgb <= 0)) return 0;
    float3 C = asfloat(lamps.Load3(at));
    float3 Lv = C - p;
    float d2 = max(dot(Lv, Lv), 1e-8);
    float3 Ln = Lv * rsqrt(d2);
    float vis = 1;
    if (bits & 0x1000000u) {
        float cp = 1;
        uint planes = min(lamp_byte(at, 0x3f), 4u);
        for (uint k = 0; k < planes; k++) {
            float4 pl = asfloat(lamps.Load4(at + 0xa0 + 32 * k));
            float t = saturate(dot(-Lv, pl.xyz) + pl.w);
            cp *= t * t;
        }
        vis *= (bits >> 27) & 1 ? 1 - cp : cp;
    }
    uint slot = lamps.Load(at + 0x54) & 0x1ff;
    // The masks: 48 slots side by side, each as wide as the frame's blocks across.
    uint mw, mh;
    lamp_masks.GetDimensions(mw, mh);
    if (slot < 48 && (hygiene & HY_LAMP_MASKS) != 0 && block.x < mw / 48 && block.y < mh) {
        uint w = lamp_masks[uint2(slot * (mw / 48) + block.x, block.y)];
        float sh = w == 0 ? 0 : (w == 0xf || w == 0xffffffffu) ? 1 : 0.5;
        vis *= 1 + (sh - 1) * (lamp_byte(at, 0x63) / 255.0);
    }
    if (!(vis > 0)) return 0;
    float f0c = lamp_half(at, 12);
    float r = lamp_half(at, 0x2c);
    float r2l = r * r;
    float inten0 = asfloat(lamps.Load(at + 0x58));
    float fall2 = saturate(lamp_half(at, 0x3c) * d2 + asfloat(lamps.Load(at + 0x38)));
    float3 D = unit_or_z(lamp_half3(at, 20));
    uint type = bits >> 30;
    float df = 0;
    if (type == 0) {
        float ratio = r2l / d2;
        float win = saturate(1 - (f0c * d2) * (f0c * d2));
        df = inten0 * ratio * win * win * fall2 * sphere_ff(dot(n, Ln), ratio);
    } else if (type == 1) {
        float3 Lp = C + D * (lamp_byte(at, 0x43) / 255.0) - p;
        float l2 = max(dot(Lp, Lp), 1e-8);
        float ratio = r2l / (r2l + l2);
        float cosL = saturate(-dot(D, Ln));
        float dDL = dot(Lv, D);
        float pp = length(D * dDL - Lv);
        float e1c = saturate(max(0, -dDL - lamp_half(at, 0x5e)) * lamp_half(at, 0x5c));
        float h44 = lamp_half(at, 0x44), h46 = lamp_half(at, 0x46);
        float e1s = saturate(((h44 - h46) * e1c * e1c * (3 - 2 * e1c) + h46) * pp);
        float win = saturate(1 - (f0c * d2) * (f0c * d2));
        float cone = saturate(cosL * lamp_half(at, 28) + lamp_half(at, 30));
        float cc = cone * cone;
        float cpoly = cc * cc * (3 - 2 * cc) + cone - cc;
        float A = win * win * fall2 * cone * cpoly * (1 - e1s * e1s * (3 - 2 * e1s));
        df = inten0 * ratio * A * sphere_ff(dot(n, Lp * rsqrt(l2)), ratio);
    } else if (type == 2) {
        float len = lamp_half(at, 0x2e);
        float3 sg = len * D;
        float3 a0 = C - D * 0.5 * len;
        float tt = saturate(dot(p - a0, sg) / max(len * len, 1e-12));
        float3 Lc = a0 + tt * sg - p;
        float dc2 = max(dot(Lc, Lc), 1e-8);
        float ratio = r2l / dc2;
        float win = saturate(1 - (f0c * dc2) * (f0c * dc2));
        float fc = saturate(lamp_half(at, 0x3c) * dc2 + asfloat(lamps.Load(at + 0x38)));
        df = inten0 * ratio * win * win * fc * sphere_ff(dot(n, Lc * rsqrt(dc2)), ratio);
    } else {
        if (dot(D, Lv) >= 0) return 0;                  // lit on the side it faces only
        float3 T = unit_or_z(lamp_half3(at, 32));
        float3 Bv = cross(T, D);
        float s70 = r, s77 = lamp_half(at, 0x2e);
        float qT = dot(-Lv, T), qB = dot(-Lv, Bv);
        bool gT = qT >= 0, gB = qB >= 0;
        float sw = gT ? s70 : -s70, shh = gB ? s77 : -s77;
        float3 m8 = -(sw * T + qB * Bv + Lv), m7 = -(shh * Bv + qT * T + Lv);
        float u80 = dot(T, m8) / max(length(m8), 1e-6), u70 = dot(Bv, m7) / max(length(m7), 1e-6);
        float e71 = saturate((gT ? -u80 : u80) * lamp_half(at, 28) + lamp_half(at, 30));
        float e70 = saturate((gB ? -u70 : u70) * lamp_half(at, 0x28) + lamp_half(at, 0x2a));
        float win = saturate(1 - (f0c * d2) * (f0c * d2));
        float A = fall2 * (3 - 2 * e71) * (3 - 2 * e70) * (win * e71 * e70) * (win * e71 * e70);
        float3 tw = T * s70, bh = Bv * s77;
        float3 c0 = Lv + tw + bh, c1 = Lv + tw - bh, c2 = Lv - tw + bh, c3 = Lv - tw - bh;
        float om = tri_solid_angle(c0, c1, c3) + tri_solid_angle(c0, c3, c2);
        float cs = saturate(dot(n, normalize(c0))) + saturate(dot(n, normalize(c1))) + saturate(dot(n, normalize(c2)))
            + saturate(dot(n, normalize(c3))) + 4 * saturate(dot(n, Ln));
        df = (1 / (8 * 3.14159265)) * inten0 * A * om * cs;
    }
    float tex = (lamps.Load(at + 0x30) & 0xffffff) != 0 ? PROJECTOR_SHARE : 1;
    float3 e = max(col.rgb, 0) * col.w * max(df, 0) * vis * tex * DIFFUSE;
    return all(abs(e) < 1e30) ? e : 0;
}

// The light of every lamp in the list of the tile at `pixel`.
float3 lamps_at(float3 p, float3 n, bool inside, int2 pixel) {
    uint2 block = uint2(pixel) / 8;
    uint lw, lh, ld;
    if ((hygiene & HY_LAMP_VOLUME) != 0) lamp_list_volume.GetDimensions(lw, lh, ld);
    else lamp_list.GetDimensions(lw, lh, ld);
    if (block.x >= lw || block.y >= lh) return 0;
    if (lamp_list_word(block, 0) == 0xffffffffu) return 0;
    float3 sum = 0;
    for (uint s = 0; s < 12; s++) {
        uint m = lamp_list_word(block, s + 1);
        while (m != 0) {
            uint b = firstbitlow(m);
            m &= m - 1;
            sum += lamp_light(s * 32 + b, p, n, inside, block);
        }
    }
    return sum;
}

#ifdef ROOM_PLACES
// The level inside is made from places in the world (`screenprobes_room.hlsli`): this pass leaves the probes' sums inside
// in that store's head (their lamps' light and count, their colour, the openings' sums) and only the level outside in `sky`.
static const uint HY_PLACES = 1u << 27;
static const uint RP_HEAD = 32768 * 64 + 512 * 80;
static const uint RP_VIEW = RP_HEAD;
bool places_on() { return (hygiene & HY_PLACES) != 0; }
#endif
groupshared float4 lamp_in[256];
groupshared float4 lamp_out[256];
groupshared float2 lamp_rho[256];
// The level: a group of 256 threads over LAMP_SAMPLES of this frame's probes (another subset each frame), after
// the placement and before the trace. The means are eased over frames: the lamps' light by a quarter a frame,
// the colour by a tenth (one group of probes is not a whole room).
[numthreads(256, 1, 1)]
void lamp_level(uint3 tid : SV_GroupThreadID)
{
    if (!room_level_on()) return;
    float2 size = render_size();
    float3x3 r = basis();
    int2 hi = int2(size) - 1;
    float4 si = 0, so = 0;
    float2 rho = 0;
    uint stride = max(probes / LAMP_SAMPLES, 1u);
    // Each probe's light and side, kept for the cap (HY_LAMP_OUTLIER); w: 1 inside, 0 outside, -1 none.
    float4 seen[LAMP_SAMPLES / 256];
    for (uint k = 0; k < LAMP_SAMPLES / 256; k++) {
        seen[k] = float4(0, 0, 0, -1);
        uint p = (tid.x + 256 * k) * stride + ((hygiene & HY_STEADY) != 0 ? 0 : (value * 7919u + tid.x * 13u) % stride);
        if (p >= probes) continue;
        uint3 w = records.Load3(p * 12);
        float z = asfloat(w.y);
        if (!(z >= 0)) continue;
        int2 pixel = clamp(int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff), 0, hi);
        uint st = has_stencil != 0 ? stencil[pixel].g : 0;
        // The player's figure (stencil bits 0 and 6 without 1): its own lamps and colour are not the room's.
        if ((st & 0x43) == 0x41) continue;
        bool inside = (st & stencil_bits) != 0;
        float3 n = unpack_normal(w.z);
        float3 pos = position(r, pixel, z, size);
        float3 e = lamp_term_on() ? lamps_at(pos, n, inside, pixel) : 0;
        float a = (hygiene & HY_LAMP_ALBEDO) != 0 ? dot(saturate(albedo[pixel].rgb), LUMA) : 0;
        if (inside) { si += float4(e, 1); rho.x += a; }
        else { so += float4(e, 1); rho.y += a; }
        seen[k] = float4(e, inside ? 1 : 0);
    }
    if ((hygiene & HY_LAMP_OUTLIER) != 0) {
        // Twice: the mean of each side, then each probe's light capped at K times it, from the capped values again.
        [unroll] for (uint again = 0; again < 2; again++) {
            lamp_in[tid.x] = si;
            lamp_out[tid.x] = so;
            GroupMemoryBarrierWithGroupSync();
            for (uint h = 128; h > 0; h >>= 1) {
                if (tid.x < h) { lamp_in[tid.x] += lamp_in[tid.x + h]; lamp_out[tid.x] += lamp_out[tid.x + h]; }
                GroupMemoryBarrierWithGroupSync();
            }
            float2 most = LAMP_OUTLIER_K * float2(dot(lamp_in[0].rgb, LUMA) / max(lamp_in[0].w, 1), dot(lamp_out[0].rgb, LUMA) / max(lamp_out[0].w, 1));
            GroupMemoryBarrierWithGroupSync();
            si.rgb = 0;
            so.rgb = 0;
            for (uint q = 0; q < LAMP_SAMPLES / 256; q++) {
                if (seen[q].w < 0) continue;
                float cap = seen[q].w > 0 ? most.x : most.y;
                float l = dot(seen[q].rgb, LUMA);
                if (l > cap) seen[q].rgb *= cap / l;
                if (seen[q].w > 0) si.rgb += seen[q].rgb;
                else so.rgb += seen[q].rgb;
            }
        }
    }
    lamp_in[tid.x] = si;
    lamp_out[tid.x] = so;
    lamp_rho[tid.x] = rho;
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 128; s > 0; s >>= 1) {
        if (tid.x < s) { lamp_in[tid.x] += lamp_in[tid.x + s]; lamp_out[tid.x] += lamp_out[tid.x + s]; lamp_rho[tid.x] += lamp_rho[tid.x + s]; }
        GroupMemoryBarrierWithGroupSync();
    }
    if (tid.x != 0) return;
#ifdef ROOM_PLACES
    if (places_on()) {
        words.Store4(RP_VIEW, asuint(lamp_in[0]));
        words.Store(RP_VIEW + 16, asuint(lamp_rho[0].x));
        words.Store4(RP_VIEW + 32, sky.Load4(OPEN_SUMS));
    }
#endif
    float4 age = asfloat(sky.Load4(LAMP_AT + 32));
    // HY_ROBUST: a cut takes this frame's level whole, not eased from the view before, and drops only what it has none of.
    bool fresh = (hygiene & (HY_RESET | HY_ROBUST)) == (HY_RESET | HY_ROBUST);
    bool2 refreshed = false;
    [unroll] for (uint o = 0; o < 2; o++) {
        float4 sum = o == 0 ? lamp_in[0] : lamp_out[0];
        float rho_sum = o == 0 ? lamp_rho[0].x : lamp_rho[0].y;
        uint b = LAMP_AT + 16 * o;
        float4 old = asfloat(sky.Load4(b));
        bool held = !fresh && old.w > 0 && all(abs(old) < 1e30);
#ifdef ROOM_PLACES
        if (o == 0 && places_on()) { sum.w = 0; held = false; }
#endif
        if (sum.w >= 16) {
            refreshed[o] = true;
            float3 e = sum.rgb / sum.w;
            float a = (hygiene & HY_LAMP_ALBEDO) != 0 ? rho_sum / sum.w : 0.35;
            a = clamp(a, 0.02, 0.8);
            sky.Store4(b, asuint(held ? float4(level_eased(old.rgb, e, 0.25), level_eased(old.w, a, 0.1)) : float4(e, a)));
            age[o] = 1;
        } else if (held) {
            age[o] += steps_now();
            // Out of view for longer than a kept mean lasts (HY_EXPIRE): dropped, as the other means are.
            if ((hygiene & HY_EXPIRE) != 0 && expire_frames != 0 && age[o] > expire_frames) {
                sky.Store4(b, uint4(0, 0, 0, 0));
                age[o] = 0;
            }
        }
    }
#ifdef ROOM_PLACES
    if (places_on()) {
        sky.Store4(OPEN_SUMS, uint4(0, 0, 0, 0));
        if ((hygiene & HY_RESET) != 0) {
            if (!refreshed.y) sky.Store4(LAMP_AT + 16, uint4(0, 0, 0, 0));
            age[1] = refreshed.y ? 1 : 0;
        }
        sky.Store(LAMP_AT + 36, asuint(age[1]));
        return;
    }
#endif
    // The openings' light the last trace gave the probes inside (the player's figure left out), eased as the
    // lamps' light; dropped with the room's mean.
    uint4 sums = sky.Load4(OPEN_SUMS);
    float4 open = asfloat(sky.Load4(OPEN_AT));
    bool open_held = !fresh && open.w > 0 && all(abs(open) < 1e30);
    bool open_now = open_level_on() && sums.w >= 16;
    if (open_now) {
        float3 now = float3(sums.xyz) / (OPEN_UNIT * sums.w);
        sky.Store4(OPEN_AT, asuint(float4(open_held ? level_eased(open.rgb, now, 0.25) : now, 1)));
    } else if (!open_level_on() || age[0] == 0) {
        sky.Store4(OPEN_AT, uint4(0, 0, 0, 0));
    }
    sky.Store4(OPEN_SUMS, uint4(0, 0, 0, 0));
    if (fresh) {
        [unroll] for (uint c = 0; c < 2; c++) {
            if (!refreshed[c]) sky.Store4(LAMP_AT + 16 * c, uint4(0, 0, 0, 0));
            age[c] = refreshed[c] ? 1 : 0;
        }
        if (!open_now) sky.Store4(OPEN_AT, uint4(0, 0, 0, 0));
    } else if ((hygiene & HY_RESET) != 0) {
        // A camera cut: nothing of the view before is kept.
        sky.Store4(LAMP_AT, uint4(0, 0, 0, 0));
        sky.Store4(LAMP_AT + 16, uint4(0, 0, 0, 0));
        sky.Store4(OPEN_AT, uint4(0, 0, 0, 0));
        age = 0;
    }
    sky.Store4(LAMP_AT + 32, asuint(age));
}

// What a probe ray that reached nothing on screen takes with the term (this frame's units, `inv_k` the scene's
// to them): inside, the room's bounce level BOUNCE x rho / (1 - rho) x the lamps' mean light, plus, with the
// openings, OPEN_FILL x theirs (`ground`: the cube's ground level, the scene's units) (`own`, the probe's hits,
// is not used); outside, one bounce of the outside lamps (rho x their mean light). `light` stays where it is brighter.
float3 lamp_term_miss(float3 light, bool inside, float4 own, float inv_k, float ground) {
    if (!(inside ? room_level_on() : lamp_term_on()) || !(inv_k > 0 && inv_k < 1e20)) return light;
    float4 m = asfloat(sky.Load4(LAMP_AT + (inside ? 0 : 16)));
    if (!(m.w > 0) || !all(abs(m) < 1e30)) return light;
    // The openings' fill: calibrated to the title's own ray-traced room level by day, which exceeds the light
    // entering through the openings; zero when no openings light.
    float3 fill = 0;
    if (inside && open_level_on()) {
        float4 open = asfloat(sky.Load4(OPEN_AT));
        float3 e = open.rgb * ground;
        float l = dot(e, LUMA);
        if (open.w > 0 && all(abs(open) < 1e30) && ground > 0 && ground < 1e30 && l > 0)
            fill = k_open_fill() * e * pow(l / OPEN_REF, k_open_gamma() - 1);
    }
    float3 level = ((inside ? k_bounce() * m.w / (1 - m.w) : m.w) * m.rgb + fill) * inv_k;
    return dot(light, LUMA) >= dot(level, LUMA) ? light : level;
}
