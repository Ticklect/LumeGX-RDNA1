cbuffer C : register(b0) {
    uint value; uint count; uint width; uint height;
    uint probes; uint tiles; uint have_history; uint has_stencil;
    uint steps; float reach; uint history_w; uint history_h;
    uint stencil_bits; uint exit_frame; uint exit_cap; uint exit_outdoors;
    // The title's probe grid: a tile's side in pixels, and the probes a tile has (its global illumination quality).
    uint probe_tile; uint exit_deep; uint lamps_held; uint kept_history;
    uint unused3; uint unused4;
    uint unused5; uint probe_sets;
    // The pass's hygiene by bit (`HY_*`), the frames a kept mean lasts unrefreshed, and the share of our own
    // indirect light taken out of what a ray reads back; the frames at 30 a second this trace stands for.
    uint hygiene; uint expire_frames; float loop_share; float frame_steps;
};
// The time since the trace before as frames at 30 a second (0, not given: one frame). The pass's easings and
// ages go by it, so a kept mean follows a change in as many seconds at 8 frames a second as at 60.
cbuffer G4 : register(b1) {
    // G4_* by bit in the low byte, the openings uploaded above it; the share of the probes' light a reflection miss
    // inside takes (`reflection_fill`); the reflections' exits' cells across and down (G4_EXITS).
    // (`screenprobes_sky.hlsli`; declared here, before the figure's test below reads it.)
    uint g4_word; float refl_share; uint g4_exits;
    // Slots no longer read, kept so the layout stays.
    uint g4_unused0; uint g4_unused1; uint g4_unused2; uint g4_unused3; uint g4_unused4; uint g4_unused5;
    uint g4_unused6;
};
#define g4_flags (g4_word & 0xffu)
#define portal_count (g4_word >> 8)
float steps_now() { return frame_steps > 0 ? frame_steps : 1; }
// A per-frame share of a new value (at 30 frames a second), for this trace's time.
float eased(float share) { return frame_steps > 0 ? 1 - pow(1 - share, frame_steps) : share; }
// The upscaler asked a reset (a camera cut) since the trace before: the kept means are dropped (and the
// kept colour is not read this frame, `have_history` 0).
static const uint HY_RESET = 1;
// A kept mean (sky, room, outdoor surfaces, lamps' level) not refreshed for `expire_frames` traces is dropped:
// its .w counts the traces since it was last refreshed (1: this one). Otherwise a mean is held for ever while
// nothing of its kind is in view (a day sky was seen held at night).
static const uint HY_EXPIRE = 2;
// The sun's disc is not the sky: a sky pixel counts for no more than four times the luminance of the sky's
// kept mean, in the mean (as the ambient pass's own sky level holds it) and where a ray reads the sky on
// screen. Otherwise a texel looking at the sun took the sun, and the kept mean carried it.
static const uint HY_SUN = 4;
// The pass's robustness (HY_ROBUST): the room's level is not left at zero by a cut (taken whole from that frame), the
// sun is held under the sky cube's level where no kept sky is held, and a trace whose camera jumped away from the
// main view (HY_HOLD) adds nothing to the kept sums.
static const uint HY_ROBUST = 1u << 13;
static const uint HY_HOLD = 1u << 14;
// The openings' light inside from their solid angles (`openings_light`), and a ray out of the room through the grid
// keeps the room's level where that is brighter (`sky_term`).
static const uint HY_OPEN_SOLID = 1u << 15;
// The sky cube's level that way (`screenprobes_sky.hlsli`).
float cube_level_at(float z);
// The most a sky sample counts for: four times the luminance of the kept sky (`kept`, the scene's units) x
// `to_units` (to the units of the sample); no limit without a kept sky or without HY_SUN (with HY_ROBUST, four times
// the sky cube's level 30 degrees up where it is bound).
float sun_most(float4 kept, float to_units) {
    float l = dot(kept.rgb, float3(0.2126, 0.7152, 0.0722)) * to_units;
    if ((hygiene & HY_SUN) != 0 && kept.w > 0 && l > 0 && l < 1e20) return 4 * l;
    float c = (hygiene & (HY_SUN | HY_ROBUST)) == (HY_SUN | HY_ROBUST) ? cube_level_at(0.5) * to_units : 0;
    return c > 0 && c < 1e20 ? 4 * c : 1e30;
}
// Light that is not finite (a NaN or an infinity from a bad unit or a lamp record) is taken as none, where a ray
// reads it and before it is written for the title's filters and resolve: one such value spreads through a
// probe's cap and mean, and through the resolve's history.
static const uint HY_SCRUB = 8;
// The kept colour is brought to this frame's units by the true ratio of the two frames' exposures, not by 1
// when the ratio is past 0.25..4 (a jump of 2 EV or more: a door, a cut); past 8 EV it is not read.
static const uint HY_SCALE = 16;
// A ray reads last frame's colour where the surface it reached (or the sky it saw) was in last frame's view,
// not at this frame's pixel: reprojected with last frame's camera (kept at byte 128 of `sky` by `keep_view`)
// and checked against last frame's depth (the kept colour's alpha). A surface last frame did not show there
// is not read: the ray counts as one that reached nothing.
static const uint HY_REPROJECT = 32;
// The title's frame constants are bound: the camera's move between the frames is known (else turns only).
static const uint HY_EYE = 64;
float3 scrubbed(float3 c) {
    return (hygiene & HY_SCRUB) == 0 || all(abs(c) < 1e30) ? c : 0;
}
float3 sun_held(float3 c, float most) {
    float l = dot(c, float3(0.2126, 0.7152, 0.0722));
    return l > most ? c * (most / l) : c;
}
RWByteAddressBuffer words : register(u0);
RWTexture2D<uint> image : register(u1);
RWTexture2D<float4> history : register(u2);
RWByteAddressBuffer records : register(u3);
RWByteAddressBuffer means : register(u4);
RWByteAddressBuffer flags : register(u5);
RWByteAddressBuffer sky : register(u6);
Texture2D<float> depth : register(t0);
Texture2D<uint2> stencil : register(t1);
// The player's figure (stencil bits 0 and 6 without 1). With the sky term or the openings (the set's sky term,
// the set's openings, G4 bits 1 and 2) it is not part of the room: a probe's or a mirror's ray passes it, it marks no
// cell of the occupancy grid and counts in no kept mean, so the figure walking in front of a door or a window
// neither shades the room nor sets its level.
bool figure_at(int2 at) {
    return has_stencil != 0 && (g4_word & 3u) != 0 && (stencil[at].g & 0x43u) == 0x41u;
}
ByteAddressBuffer camera : register(t2);
ByteAddressBuffer k_now : register(t3);
ByteAddressBuffer k_before : register(t4);
Texture2D<float4> colour : register(t5);
// The title's lamps this frame (512 bytes each) and their colours (16 bytes each), for the lamps' level.
ByteAddressBuffer lamps : register(t6);
ByteAddressBuffer lamp_colours : register(t7);
// The title's frame constants: the camera's world position at byte 944.
ByteAddressBuffer globals : register(t8);
float3 eye() { return asfloat(globals.Load3(944)); }
float3 un_e5(uint w) { return float3(w & 511, (w >> 9) & 511, (w >> 18) & 511) * exp2(float(w >> 27) - 24); }
// The loop's break (HY_LOOP): the G-buffer's colour (an sRGB view: linear) and the diffuse light the title's
// probe resolve made last frame from our probes (R9G9B9E5), both at the scene's size.
Texture2D<float4> albedo : register(t9);
Texture2D<uint> resolved : register(t10);
static const uint HY_LOOP = 128;
// A probe's 64 rays are drawn each at a place within its texel's cell, the same offset for the probe's texels,
// another each frame (the R2 sequence by the frame, shifted by a hash of the probe): the title's temporal
// resolve (up to 16 frames) then averages over each texel's solid angle, where fixed rays gave it the same
// directions every frame, and so nothing to average. Without it, the texel's centre.
static const uint HY_JITTER = 256;
float2 ray_offset(uint probe) {
    if ((hygiene & HY_JITTER) == 0) return 0.5;
    uint h = probe * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28) + 4)) ^ h) * 277803737u;
    h = (h >> 22) ^ h;
    float2 shift = float2(h & 0xffffu, h >> 16) / 65536.0;
    return frac(shift + float(value & 0xfffu) * float2(0.7548776662, 0.5698402910));
}
// The title's sky cube (HY_SKY_CUBE; the sky plus the distant ground, 128 x 128 x 6, R11G11B10F, as the title's ray
// misses read it): where no kept sky mean is held (none seen yet, or dropped by a cut or by HY_EXPIRE), a ray outside
// that reaches nothing takes the cube's light in its direction, x 8 to the scene's units (the title's own constant),
// in place of none. Read by face and texel (D3D's cube layout, the world's axes as the title samples it).
Texture2DArray<float4> sky_cube : register(t11);
static const uint HY_SKY_CUBE = 512;
// The probes' spatial filter (`filter`) over the neighbours of 1 (HY_FILTER1) or 2 (HY_FILTER2) tiles about: the trace
// writes each texel's light and its ray's distance into `words` (u0, 8 bytes a texel), and the filter writes the
// image and the means from them.
static const uint HY_FILTER1 = 1u << 10;
static const uint HY_FILTER2 = 1u << 11;
uint filter_radius() { return (hygiene & HY_FILTER2) != 0 ? 2 : (hygiene & HY_FILTER1) != 0 ? 1 : 0; }
// A ray whose hit last frame did not show (HY_REPROJECT), and outside a hit with no kept colour to read, takes the
// brighter of the probe's valid hits' mean and the surface's G-buffer colour times the level it is lit by (inside the
// room's level a ray that reaches nothing takes, outside the cube's ground level); the rule for a ray that reaches
// nothing only where neither is known. Otherwise a surface the player's figure covered last frame read as a hole.
static const uint HY_REJECT_FILL = 1u << 12;
// The distance a ray that reached nothing is given for the filter.
static const float FAR_T = 1000;
float3 cube_sky(float3 d) {
    float3 a = abs(d);
    uint face;
    float2 st;
    float ma;
    if (a.x >= a.y && a.x >= a.z) { face = d.x >= 0 ? 0 : 1; ma = a.x; st = float2(d.x >= 0 ? -d.z : d.z, -d.y); }
    else if (a.y >= a.z) { face = d.y >= 0 ? 2 : 3; ma = a.y; st = float2(d.x, d.y >= 0 ? d.z : -d.z); }
    else { face = d.z >= 0 ? 4 : 5; ma = a.z; st = float2(d.z >= 0 ? d.x : -d.x, -d.y); }
    uint w, h, n;
    sky_cube.GetDimensions(w, h, n);
    if (w == 0 || n < 6 || !(ma > 0)) return 0;
    float2 uv = saturate((st / ma + 1) * 0.5);
    uint2 t = min(uint2(uv * float2(w, h)), uint2(w, h) - 1);
    float3 c = sky_cube.Load(int4(t, face, 0)).rgb * 8;
    return all(c == c) && all(c < 1e30) ? max(c, 0) : 0;
}
// The resolved light's size, read once a thread.
uint2 texture_size(Texture2D<uint> t) {
    uint w, h;
    t.GetDimensions(w, h);
    return uint2(w, h);
}
static const uint2 RESOLVED_SIZE = texture_size(resolved);
// Last frame's colour at kept texel `h` (its units) with our own indirect light taken out: a share of the
// G-buffer's colour at this frame's pixel `c` (the surface the ray reached) times the resolved diffuse light
// where that surface was last frame (the kept texel's first pixel). What is left is the light our probes did
// not bring: the direct light, the sky, the emissive surfaces. The rest of that colour (the albedo times the
// diffuse our probes gave last frame) is what came round the loop. `share` is the pass's loop_share.
// `k` is that texel's colour and `a` the G-buffer's colour at `c`, both as the caller read them.
float3 kept_light(float3 k, int2 h, float3 a, float share) {
    if ((hygiene & HY_LOOP) == 0) return k;
    float3 own = a * un_e5(resolved[min(uint2(h * 2), RESOLVED_SIZE - 1)]);
    float3 left = k - share * own;
    return all(abs(left) < 1e30) ? max(left, 0) : k;
}

// The probe of a group: rows of GROUPS_ROW groups, since a dispatch takes no more than 65535 along one side and the
// title's grid at ultra has more probes than that on a large screen. Groups past the last probe do nothing.
static const uint GROUPS_ROW = 32768;
uint probe_of(uint3 gid) { return gid.y * GROUPS_ROW + gid.x; }

// `count` words, then the bytes of `width` as a mask of one word more: a buffer of a byte a probe need not end on a
// word, and what lies past it is another buffer's.
[numthreads(64, 1, 1)]
void fill(uint3 id : SV_DispatchThreadID)
{
    if (id.x < count) words.Store(id.x * 4, value);
    else if (id.x == count && width != 0) {
        uint old;
        words.InterlockedAnd(id.x * 4, ~width, old);
        words.InterlockedOr(id.x * 4, value & width, old);
    }
}

[numthreads(8, 8, 1)]
void clear(uint3 id : SV_DispatchThreadID)
{
    if (id.x < width && id.y < height) image[id.xy] = value;
}

// The upscaler's colour at half size: the mean of each 2 x 2, finite values only.
[numthreads(8, 8, 1)]
void lit(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= history_w || id.y >= history_h) return;
    float3 sum = 0;
    float n = 0;
    for (uint k = 0; k < 4; k++) {
        uint2 p = min(id.xy * 2 + uint2(k & 1, k >> 1), uint2(width - 1, height - 1));
        float3 c = colour[p].rgb;
        if (all(c == c) && all(abs(c) < 65000)) { sum += max(c, 0); n += 1; }
    }
    // With HY_REPROJECT the alpha holds the depth `keep_view` wrote for this colour's frame.
    history[id.xy] = float4(n > 0 ? sum / n : 0, (hygiene & HY_REPROJECT) != 0 ? history[id.xy].a : 1);
}

// The camera (ActivateProbes' t1+1). Its depth terms are read once a thread, where the program starts.
static const float2 DEPTH_TERMS = asfloat(camera.Load2(8));
float lin_depth(float d) {
    return DEPTH_TERMS.x / (DEPTH_TERMS.y + 1 - d);
}
float2 render_size() { return float2(asfloat(camera.Load(68)), asfloat(camera.Load(72))); }
// Distances on screen in pixels go with the render height, about the title's 1088 (within 5%: 1).
float pixel_scale() {
    float s = render_size().y / 1088;
    return s > 0 && abs(s - 1) >= 0.05 ? s : 1;
}
int scaled_px(float px, float s) { return max(1, int(round(px * s))); }
// Where probe p's texel t is in the image: the probes in rows of the image's width / 8 (256 in the title's 2048);
// false past its end.
bool atlas_at(uint p, uint2 t, out uint2 at) {
    uint w, h;
    image.GetDimensions(w, h);
    uint row = max(w / 8, 1u);
    at = uint2(p % row, p / row) * 8 + t;
    return at.y < h;
}
float3x3 basis() {
    return float3x3(asfloat(camera.Load3(16)), asfloat(camera.Load3(28)), asfloat(camera.Load3(40)));
}
float2 ndc_of(float2 pixel, float2 size) {
    return float2(2 * (pixel.x + 0.5) / size.x - 1, 1 - 2 * (pixel.y + 0.5) / size.y);
}
// A pixel and its linear depth to a camera-relative world position.
float3 position(float3x3 r, float2 pixel, float z, float2 size) {
    return z * mul(r, float3(ndc_of(pixel, size), 1));
}
float3x3 inverse3(float3x3 m) {
    float3 a = m[0], b = m[1], c = m[2];
    float3 r0 = cross(b, c), r1 = cross(c, a), r2 = cross(a, b);
    float det = dot(a, r0);
    return transpose(float3x3(r0, r1, r2)) / det;
}
// A camera-relative world position to (pixel, linear depth).
float3 project(float3x3 inv, float3 p, float2 size) {
    float3 v = mul(inv, p);
    float2 ndc = v.xy / v.z;
    return float3((ndc.x + 1) * 0.5 * size.x - 0.5, (1 - ndc.y) * 0.5 * size.y - 0.5, v.z);
}

// Last frame's view (HY_REPROJECT), at byte 128 of `sky`: the ray basis's rows (36 bytes), the camera's world
// position (12), the render size (8), then 1 at byte 184 once written. The kept colour's alpha holds last
// frame's linear depth at each texel (0: the sky).
static const uint VIEW_AT = 128;
// This frame's view kept for the next, and its depth into the kept colour's alpha: after the trace, before the
// upscaler's colour of this frame is kept (`lit` leaves the alpha as it is).
[numthreads(8, 8, 1)]
void keep_view(uint3 id : SV_DispatchThreadID)
{
    float2 size = render_size();
    if (all(id.xy == 0)) {
        float3x3 r = basis();
        sky.Store3(VIEW_AT, asuint(r[0]));
        sky.Store3(VIEW_AT + 12, asuint(r[1]));
        sky.Store3(VIEW_AT + 24, asuint(r[2]));
        sky.Store3(VIEW_AT + 36, asuint((hygiene & HY_EYE) != 0 ? eye() : float3(0, 0, 0)));
        sky.Store2(VIEW_AT + 48, asuint(size));
        sky.Store(VIEW_AT + 56, 1);
    }
    if (id.x >= history_w || id.y >= history_h) return;
    int2 at = min(int2(id.xy) * 2, int2(size) - 1);
    float d = depth[at];
    history[id.xy] = float4(history[id.xy].rgb, d > 0 ? lin_depth(d) : 0);
}

// Last frame's view as the trace reads it: the inverse of its basis, the camera's move since (world, this
// frame's position less last's; 0 without HY_EYE) and its render size. `ok` false where none is kept.
struct View { float3x3 inv; float3 moved; float2 size; bool ok; };
View last_view() {
    View v;
    v.ok = (hygiene & HY_REPROJECT) != 0 && sky.Load(VIEW_AT + 56) == 1;
    float3x3 r = float3x3(asfloat(sky.Load3(VIEW_AT)), asfloat(sky.Load3(VIEW_AT + 12)), asfloat(sky.Load3(VIEW_AT + 24)));
    v.inv = inverse3(r);
    v.moved = (hygiene & HY_EYE) != 0 ? eye() - asfloat(sky.Load3(VIEW_AT + 36)) : float3(0, 0, 0);
    v.size = asfloat(sky.Load2(VIEW_AT + 48));
    v.ok = v.ok && all(v.size >= 1) && all(abs(v.inv[0]) < 1e30);
    return v;
}
// The texel of the kept colour that shows what pixel `c` of this frame shows (the sky where its depth is 0),
// or -1 where last frame did not show it there. Without HY_REPROJECT, the texel at the same place. `d` is the
// depth at `c` and `zl` its linear depth (read for d above 0 only), as the caller has them; `kept` the texel's
// colour (read where the texel is not -1).
int2 kept_texel(int2 c, float d, float zl, float3x3 r, float2 size, View last, out float4 kept) {
    kept = 0;
    int2 top = int2(history_w, history_h) - 1;
    if ((hygiene & HY_REPROJECT) == 0) {
        int2 h = min(c / 2, top);
        kept = history[h];
        return h;
    }
    if (!last.ok) return int2(-1, -1);
    bool far = !(d > 0);
    // A surface: its place from last frame's camera. The sky: its direction, the same from anywhere.
    float3 p = far ? mul(r, float3(ndc_of(c, size), 1)) : position(r, c, zl, size) + last.moved;
    float3 q = project(last.inv, p, last.size);
    if (!(q.z > 0.01) || any(q.xy < 0) || any(q.xy > last.size - 1)) return int2(-1, -1);
    int2 h = min(int2(q.xy * 0.5), top);
    kept = history[h];
    if (far) return kept.a == 0 ? h : int2(-1, -1);
    // Last frame's depth there within 5% (as the title's own resolve holds its history) and 5 cm.
    return kept.a > 0 && abs(kept.a - q.z) <= 0.05 * q.z + 0.05 ? h : int2(-1, -1);
}

float3 unpack_normal(uint w) {
    return normalize(float3(w & 255, (w >> 8) & 255, (w >> 16) & 255) * (1 / 127.5) - 1);
}
uint pack_normal(float3 n, uint rest) {
    uint3 b = uint3(round(saturate(n * 0.5 + 0.5) * 255));
    return b.x | (b.y << 8) | (b.z << 16) | (rest & 0xff000000u);
}

// The mean colour of the sky seen last frame (where this frame's depth is 0), carried over when none is seen.
// Kept in the scene's own units (last frame's colour x its k), so frames of other exposures in between
// do not leave it in a stale unit; the trace brings it to this frame's (x 1 / k).
// One more trace without a refresh of the mean at byte `b` of `sky` (HY_EXPIRE).
void age_mean(uint b) {
    float4 old = asfloat(sky.Load4(b));
    if (!(old.w > 0)) return;
    float age = old.w + steps_now();
    sky.Store4(b, age > float(expire_frames) ? uint4(0, 0, 0, 0) : asuint(float4(old.rgb, age)));
}
#include "screenprobes_lamps.hlsli"
groupshared float4 sky_sum[256];
[numthreads(256, 1, 1)]
void sky_mean(uint3 tid : SV_GroupThreadID)
{
    float4 s = 0;
    float k_was = asfloat(k_before.Load(0));
    // HY_SUN: no sky sample counts for more than four times the sky kept (in last frame's units).
    float sky_most = sun_most(asfloat(sky.Load4(0)), k_was > 0 && k_was < 1e20 ? 1 / k_was : 0);
    if (have_history != 0) {
        for (uint k = 0; k < 16; k++) {
            uint i = tid.x * 16 + k;
            // Over the part of the kept colour this frame renders to.
            uint hw = min(history_w, (uint(render_size().x) + 1) / 2), hh = min(history_h, (uint(render_size().y) + 1) / 2);
            uint2 h = uint2((i % 64) * hw / 64 + 2, (i / 64) * hh / 64 + 2);
            if (h.x < hw && h.y < hh) {
                uint2 at = min(h * 2, uint2(width - 1, height - 1));
                if (depth[at] == 0) {
                    s += float4(sun_held(history[h].rgb, sky_most), 1);
                }
            }
        }
    }
    sky_sum[tid.x] = s;
    GroupMemoryBarrierWithGroupSync();
    for (uint w = 128; w > 0; w >>= 1) {
        if (tid.x < w) sky_sum[tid.x] += sky_sum[tid.x + w];
        GroupMemoryBarrierWithGroupSync();
    }
    float k = asfloat(k_before.Load(0));
    // A camera cut: the means kept from the view before go, so none of its light reaches the new one.
    if (tid.x == 0 && (hygiene & HY_RESET) != 0) {
        [unroll] for (uint b = 0; b < 80; b += 16) sky.Store4(b, uint4(0, 0, 0, 0));
    }
    if (tid.x == 0 && sky_sum[0].w >= 8 && k > 0 && k < 1e20) {
        float4 old = asfloat(sky.Load4(0));
        float3 now = sky_sum[0].rgb / sky_sum[0].w * k;
        float3 kept = old.w > 0 && all(old.rgb == old.rgb) ? lerp(old.rgb, now, eased(0.2)) : now;
        sky.Store4(0, asuint(float4(kept, 1)));
    } else if (tid.x == 0 && (hygiene & HY_EXPIRE) != 0) {
        age_mean(0);
    }
}

// The normal at a pixel from the depth around it (the side with the nearer depth), facing the camera.
float3 depth_normal(float3x3 r, int2 c, float3 p, float z, float2 size) {
    int2 hi = int2(size) - 1;
    float zl = lin_depth(depth[clamp(c - int2(1, 0), 0, hi)]), zr = lin_depth(depth[clamp(c + int2(1, 0), 0, hi)]);
    float zu = lin_depth(depth[clamp(c - int2(0, 1), 0, hi)]), zd = lin_depth(depth[clamp(c + int2(0, 1), 0, hi)]);
    float3 dx = abs(zr - z) < abs(zl - z) ? position(r, c + float2(1, 0), zr, size) - p : p - position(r, c - float2(1, 0), zl, size);
    float3 dy = abs(zd - z) < abs(zu - z) ? position(r, c + float2(0, 1), zd, size) - p : p - position(r, c - float2(0, 1), zu, size);
    float3 n = normalize(cross(dy, dx));
    return dot(n, p) > 0 ? -n : n;
}

// The probes placed as the activation of rays placed them: a thread a tile. The base probe (slot t) is marked
// traced; up to the grid's sets (three more on a grid of four, slots t + tiles x k) at the centres of the tile's
// quarters no probe of it represents.
[numthreads(64, 1, 1)]
void place(uint3 id : SV_DispatchThreadID)
{
    uint t = id.x;
    if (t >= tiles) return;
    uint3 b = records.Load3(t * 12);
    float zb = asfloat(b.y);
    if (!(zb >= 0)) return;
    records.Store(t * 12, b.x | 0x80000000u);
    float2 size = render_size();
    float3x3 r = basis();
    uint across = (uint(size.x) + probe_tile - 1) / probe_tile;
    uint2 tile = uint2(t % across, t / across);
    float3 ps[4];
    float3 ns[4];
    ps[0] = position(r, float2(b.x & 0x1fff, (b.x >> 13) & 0x1fff), zb, size);
    ns[0] = unpack_normal(b.z);
    uint have = 1;
    for (uint k = 0; k < 4 && have < min(probe_sets, 4u); k++) {
        int2 c = int2(tile * probe_tile + probe_tile / 4 + uint2(k & 1, k >> 1) * (probe_tile / 2));
        if (c.x >= int(size.x) || c.y >= int(size.y)) continue;
        float d = depth[c];
        if (d <= 0) continue;
        float z = lin_depth(d);
        float3 p = position(r, c, z, size);
        float3 n = depth_normal(r, c, p, z, size);
        bool covered = false;
        for (uint j = 0; j < have; j++) {
            covered = covered || (abs(dot(ns[j], p - ps[j])) < 0.03 * z && dot(n, ns[j]) > 0.9);
        }
        if (covered) continue;
        records.Store3((t + tiles * have) * 12, uint3(uint(c.x) | (uint(c.y) << 13) | 0xa0000000u, asuint(z), pack_normal(n, b.z)));
        ps[have] = p;
        ns[have] = n;
        have++;
    }
}

// Texel (t) of the 8 x 8 tile to a direction on the hemisphere of normal n (Clarberg's equal-area map in Duff's frame,
// as the spatial filter reads them).
float3 texel_direction_at(float2 t, float3 n);
float3 texel_direction(uint2 t, float3 n) {
    return texel_direction_at(float2(t) + 0.5, n);
}
// The same at a place within the tile (texel t's cell is t .. t + 1).
float3 texel_direction_at(float2 t, float3 n) {
    float u = t.x * 0.25 - 1, v = t.y * 0.25 - 1;
    float a = (u + v) * 0.5, b = (u - v) * 0.5;
    float d = 1 - abs(a) - abs(b);
    float rr = 1 - abs(d);
    float phi = (rr > 0 ? (abs(b) - abs(a)) / rr + 1 : 1) * 0.78539816;
    float k = rr * sqrt(2 - rr * rr);
    float3 l = float3((a < 0 ? -1 : 1) * abs(cos(phi)) * k, (b < 0 ? -1 : 1) * abs(sin(phi)) * k, 1 - rr * rr);
    float s = n.z >= 0 ? 1 : -1;
    float w = 1 / (s + n.z);
    float3 tx = float3(s * n.x * n.x * w - 1, s * n.x * n.y * w, s * n.x);
    float3 bx = float3(n.x * n.y * w, n.y * n.y * w - s, n.y);
    return normalize(l.x * tx + l.y * bx + l.z * n);
}

// The texel (y x 8 + x) of the 8 x 8 tile of normal n holding direction d, the inverse of texel_direction; 64 when d
// is below n's hemisphere.
uint texel_of(float3 d, float3 n) {
    float s = n.z >= 0 ? 1 : -1;
    float w = 1 / (s + n.z);
    float3 tx = float3(s * n.x * n.x * w - 1, s * n.x * n.y * w, s * n.x);
    float3 bx = float3(n.x * n.y * w, n.y * n.y * w - s, n.y);
    float3 l = float3(dot(d, tx), dot(d, bx), dot(d, n));
    if (l.z < 0) return 64;
    float rr = sqrt(saturate(1 - l.z));
    // atan(|y| / |x|) / (pi / 2), by a fit good to 0.004 radians (a texel spans 0.4).
    float lo = min(abs(l.x), abs(l.y)), hi = max(abs(l.x), abs(l.y));
    float r = hi > 0 ? lo / hi : 0;
    float share = (0.785398 * r + 0.273 * r * (1 - r)) * (2 / 3.14159265);
    share = abs(l.y) > abs(l.x) ? 1 - share : share;
    float a = rr * (1 - share) * (l.x < 0 ? -1 : 1), b = rr * share * (l.y < 0 ? -1 : 1);
    uint2 t = uint2(clamp(floor((float2(a + b, a - b) + 1) * 4), 0, 7));
    return t.y * 8 + t.x;
}

// The producer's float -> R9G9B9E5 (the filter's store: clamp to 65408, a shared exponent by adding a power of two).
uint e5(float3 c) {
    c = clamp(c, 0, 65408.0);
    float m = max(max(c.x, c.y), max(c.z, asfloat(0x37800000)));
    uint e = (asuint(m) + 0x07804000u) & 0x7f800000u;
    float ef = asfloat(e);
    return (asuint(c.z + ef) << 18) | ((e << 4) + 0x10000000u) | (asuint(c.y + ef) << 9) | (asuint(c.x + ef) & 0x1ffu);
}

// The sky term, the openings and the reflections' fill (`crate::screenprobes::sky`; the layer pastes the file here).
#include "screenprobes_sky.hlsli"

groupshared float4 hits[64];
groupshared float4 logs[64];
// The rays outside the grid or the screen settled, open and blocked ([`occ_way`]), summed with `hits`.
groupshared float2 ways[64];
// The mean albedo about the probe's pixel ([`local_albedo`]), read once a group for the sky term outside.
groupshared float probe_albedo;
groupshared float4 lights[64];

// Whether a ray at a depth is through an opening whose frame is at another. With exit_deep, only once it is
// clearly behind the frame, and never where no frame was found: a ray passing in front of a wide opening, or
// starting on its frame, does not leave by it.
bool through(float z, float frame) {
    return exit_deep != 0 ? (frame > 0 && z >= 1.1 * frame) : z >= 0.9 * frame;
}

// The farthest surface within 32 pixels of a sky pixel (320 with exit_deep), along the four axes (0: none, all sky); the
// pixels at the title's 1088 rows, scaled with the render height. It stops early once a ray at depth z is not through a
// frame that far: a farther one could not make it through.
float frame_depth(int2 at, int2 hi, uint reach_steps, float z) {
    float far = 0;
    float s = pixel_scale();
    const int2 axes[4] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1) };
    const int steps_out[6] = { 4, 12, 32, 80, 160, 320 };
    [unroll] for (uint a = 0; a < 4; a++) {
        [unroll] for (uint k = 0; k < 6; k++) {
            if (k >= reach_steps) break;
            float d = depth[clamp(at + axes[a] * scaled_px(steps_out[k], s), 0, hi)];
            if (d > 0) { far = max(far, lin_depth(d)); break; }
        }
        if (far > 0 && !through(z, far)) break;
    }
    return far;
}

// The farthest surface of the room within 32 pixels of a pixel outside it (320 with exit_deep), along the four
// axes (0: none). It stops early as `frame_depth` does.
float room_frame_depth(int2 at, int2 hi, uint reach_steps, float z) {
    float far = 0;
    float s = pixel_scale();
    const int2 axes[4] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1) };
    const int steps_out[6] = { 4, 12, 32, 80, 160, 320 };
    [unroll] for (uint a = 0; a < 4; a++) {
        [unroll] for (uint k = 0; k < 6; k++) {
            if (k >= reach_steps) break;
            int2 c = clamp(at + axes[a] * scaled_px(steps_out[k], s), 0, hi);
            float d = depth[c];
            if (d > 0 && (stencil[c].g & stencil_bits) != 0) { far = max(far, lin_depth(d)); break; }
        }
        if (far > 0 && !through(z, far)) break;
    }
    return far;
}

// The ceilings (HY_CEIL): a hit inside, on the room, is held under CEIL_HIT x the room's level (the light a ray of a
// probe inside that reaches nothing takes); a hit on a surface outside the room seen through an opening, and a ray
// that left through one, under CEIL_OUT x the brighter of the room's level and what a ray that way meets beyond an
// opening (the street, or the sky for a steep ray). Above the ceiling light is taken down by a soft knee,
// c (1 + ln(L / c)). Without it a ray through a window at night that met a street lamp, a car's lights or a sign took
// its whole colour, held only by the probe's own cap, which a room lit low leaves high: a white spot on the wall.
static const uint HY_CEIL = 1u << 20;
static const float CEIL_HIT = 12;
static const float CEIL_OUT = 8;
float3 soft_held(float3 c, float most) {
    float l = dot(c, LUMA);
    return most > 0 && most < 1e20 && l > most ? c * (most * (1 + log(l / most)) / l) : c;
}
// The ceiling of a ray's light (0: none): `hit` on the surface at `stop_at`, or `exited` through an opening.
// `base` is the level the ceiling is a multiple of (0 with none).
float light_ceiling(bool hit, bool exited, bool inside, int2 stop_at, float3 dir, bool floor_on, float3 floor_light, float ground_level, CubeLevels cube, out float base) {
    base = 0;
    float inv_k = asfloat(k_now.Load(4));
    if ((hygiene & HY_CEIL) == 0 || !inside || !(inv_k > 0 && inv_k < 1e20)) return 0;
    float r_room = dot(floor_on ? floor_light : lamp_term_miss(0, true, 0, inv_k, ground_level), LUMA);
    bool outdoor = hit && (stencil[stop_at].g & stencil_bits) == 0;
    float r_out = (exited || outdoor) && (g4_flags & G4_CUBE) != 0 ? dot(beyond_opening(dir, cube.ground * k_street(), cube.sky), LUMA) * inv_k : 0;
    base = (exited || outdoor) ? max(r_out, r_room) : r_room;
    float c = (hit && !outdoor ? CEIL_HIT : CEIL_OUT) * base;
    if (!(base > 0 && base < 1e20)) base = 0;
    return c > 0 && c < 1e20 ? c : 0;
}

// The local hold (HY_LOCAL_CAP): a hit is held under LOCAL_K x the brighter of the light around the probe on screen
// (the geometric mean of the kept colour's luminance at 8 x 8 points 6 texels apart about the probe's own pixel, this
// frame's units), the geometric mean of the probe's hits where it has 8 or more, and the ceiling's level inside, by
// the same soft knee. A probe facing open air has few hits, and its own cap follows the one bright hit it has: a ray
// that met a lamp's disc on screen took the lamp's whole colour and the filter spread it, a white spot that came and
// went with the rays' jitter.
static const uint HY_LOCAL_CAP = 1u << 23;
static const float LOCAL_K = 8;


#ifdef KEPT_LIGHT
// The light kept by its place in the world (`screenprobes_kept.hlsli`, pasted at the end): what a ray takes where it
// reaches nothing on screen, inside and by night outside, whatever the camera looks at (HY_KEPT: it is kept).
static const uint HY_KEPT = 1u << 27;
float kept_night();
void air_about(uint gi, uint p, bool wanted, float3 surface, float3 n);
void air_face(uint gi, bool inside);
float3 air_towards(float3 d);
float3 air_round();
float3 air_half(float3 n);
bool air_known();
void air_told(uint p, bool active, bool inside);
#endif
#ifdef STREET_LIGHT
// The street's light by place (`screenprobes_street.hlsli`, pasted at the end): its level at a world point (rgb, the
// scene's units) and the share of it the trace takes (w: 0 by day, and while too little of the street is known).
static const uint HY_STREET = 1u << 28;
float4 street_light(float3 p);
#endif

// A group a probe slot, a thread a texel: the ray along the texel's direction marched against the depth.
[numthreads(8, 8, 1)]
void trace(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex)
{
    // No return before the group's barriers: an inactive probe's threads march nothing and write nothing.
    uint p = probe_of(gid);
    uint3 w = p < probes ? records.Load3(p * 12) : uint3(0, asuint(-1.0), 0);
    float z = asfloat(w.y);
    bool active = z >= 0;
    float2 size = render_size();
    float3x3 r = basis();
    float3x3 inv = inverse3(r);
    int2 pixel = int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff);
    float3 n = unpack_normal(w.z);
    // HY_JITTER: the ray drawn at a place within its texel's cell, another each frame and probe.
    float3 dir = texel_direction_at(float2(tid.xy) + ray_offset(p), n);
    float3 origin = position(r, pixel, z, size) + n * (0.02 + 0.004 * z);
    // This frame's exposure's inverse, read once.
    float inv_k_now = asfloat(k_now.Load(4));
    float ratio = asfloat(k_before.Load(0)) * inv_k_now;
    float scale = (ratio > 0.25 && ratio < 4) ? ratio : 1;
    bool use_history = have_history != 0;
    if ((hygiene & HY_SCALE) != 0) {
        // The kept colour in this frame's units whatever the exposure did between (a door, a cut); a ratio
        // past 8 EV or not finite is a unit read wrong, and the kept colour is not read this frame.
        use_history = use_history && ratio > 1.0 / 256 && ratio < 256;
        scale = use_history ? ratio : 1;
    }
    float2 hsize = float2(history_w, history_h);
    // HY_LOCAL_CAP: this thread's point of the light around the probe, as a log (read before the march).
    bool local_on = (hygiene & HY_LOCAL_CAP) != 0 && active && use_history;
    float local_log = 0;
    if (local_on) {
        int2 h = clamp(pixel / 2 + (int2(tid.xy) * 2 - 7) * 3, 0, int2(history_w, history_h) - 1);
        float l = dot(history[h].rgb, LUMA) * scale;
        local_log = log2(clamp(l, 1e-4, 1e20));
    }
    bool hit = false;
    // A hit whose surface last frame did not show there (HY_REPROJECT).
    bool rejected = false;
    View before = last_view();
    float3 light = 0;
    int2 hi = int2(size) - 1;
    float last = 0;
    // The sky pixel the ray last crossed on screen (an opening it left through), and whether it crossed one.
    int2 sky_at = 0;
    bool sky_crossed = false;
    bool inside = has_stencil != 0 && (stencil[clamp(pixel, 0, hi)].g & stencil_bits) != 0;
#ifdef KEPT_LIGHT
    // The light of the air about the probe (this frame's units) and the share of it taken: whole inside, by night outside.
    float kept_share = active && (hygiene & HY_KEPT) != 0 && inv_k_now > 0 && inv_k_now < 1e20 ? (inside ? 1 : kept_night()) : 0;
    air_about(gi, p, kept_share > 0 && (g4_flags & G4_OCC) != 0, position(r, pixel, z, size), n);
    GroupMemoryBarrierWithGroupSync();
    if (kept_share > 0 && gi < 6) air_face(gi, inside);
    GroupMemoryBarrierWithGroupSync();
    float3 kept_room = kept_share > 0 ? kept_share * inv_k_now * air_round() : 0;
    float3 kept_way = kept_share > 0 ? kept_share * inv_k_now * air_towards(dir) : 0;
#ifdef STREET_LIGHT
    // The street's surfaces farther off than the air looks, by night; past the air (14 m) they alone.
    float4 street = kept_share > 0 && !inside ? street_light(eye() + position(r, pixel, z, size)) : 0;
    street.rgb *= street.w * inv_k_now;
    if (street.w > 0 && !air_known()) { kept_room = street.rgb; kept_way = street.rgb; }
    if (dot(street.rgb, LUMA) > dot(kept_room, LUMA)) kept_room = street.rgb;
#endif
    float kept_level = dot(kept_room, LUMA);
#endif
    // The loop's break, whole inside as outside: a hit reads last frame's light less our own that came round, so
    // surfaces lit only by our probes cannot hold a room at a dark fixed point of their own.
    float share = loop_share;
    // Inside a room with the openings (the set's openings), what a room's surfaces get from each other comes from
    // the room's level instead: a hit takes at least its colour times the light a ray that reaches nothing takes
    // (the lamps' bounce level and the openings' fill), worked out once for the probe before the march.
    // The sky cube's levels, read once (0 where it is not bound).
    CubeLevels cube = cube_levels();
    float ground_level = open_level_on() ? dot(cube.ground, LUMA) : 0;
    bool floor_on = active && inside && (g4_flags & G4_OPENINGS) != 0 && (hygiene & (HY_LOOP | HY_LAMP_ALBEDO)) != 0;
    float3 floor_light = floor_on ? lamp_term_miss(0, true, 0, inv_k_now, ground_level) : 0;
#ifdef KEPT_LIGHT
    if (kept_share > 0) {
        floor_on = (hygiene & (HY_LOOP | HY_LAMP_ALBEDO)) != 0;
        floor_light = kept_room;
    }
#endif
    // Where the ray stopped on a surface (reached or rejected) and how far along it (FAR_T: it reached nothing).
    float hit_t = FAR_T;
    int2 stop_at = 0;
    // The ray ends on a vehicle's unseen side (CAR_SHADE).
    bool in_vehicle = false;
    for (uint i = 1; i <= (active ? steps : 0); i++) {
        float f = float(i) / steps;
        float t = reach * f * f + 0.03;
        float3 q = project(inv, origin + dir * t, size);
        if (q.z <= 0.05 || any(q.xy < 0) || any(q.xy > size - 1)) break;
        float d = depth[int2(q.xy)];
        if (d <= 0) {
            // Over an opening in the picture. The ray leaves through it only once it is as deep as the
            // opening's frame (the farthest surface beside it): before that it only passes in front of it.
            // (Inside only: a ray outside never takes the daylight it crossed.)
            if (inside && (exit_frame == 0 || through(q.z, frame_depth(int2(q.xy), hi, exit_deep != 0 ? 6 : 3, q.z)))) { sky_at = int2(q.xy); sky_crossed = true; }
            last = t;
            continue;
        }
        float zs = lin_depth(d);
        // In front of a surface outside the room, seen through an opening: the ray leaves there too. (Over the
        // figure: what lies behind it is not known; the ray goes on, neither leaving nor stopping there.)
        if (exit_outdoors != 0 && inside && q.z < zs) {
            uint g = stencil[int2(q.xy)].g;
            if ((g & stencil_bits) == 0 && !((g4_word & 3u) != 0 && (g & 0x43u) == 0x41u)
                && (exit_frame == 0 || through(q.z, room_frame_depth(int2(q.xy), hi, exit_deep != 0 ? 6 : 3, q.z)))) {
                sky_at = int2(q.xy);
                sky_crossed = true;
            }
        }
        float thick = max(0.15, (t - last) * 1.5 + 0.02 * zs);
        if (q.z > zs + 0.01 && q.z < zs + thick && !figure_at(int2(q.xy))) {
            // (HY_REPROJECT: a surface last frame did not show there counts as reaching nothing)
            float4 kept;
            int2 kt = kept_texel(int2(q.xy), d, zs, r, size, before, kept);
            hit_t = t;
            stop_at = int2(q.xy);
            if (use_history && kt.x < 0) { rejected = true; break; }
            hit = true;
            // The G-buffer's colour there, read once for both.
            float3 a = (use_history && (hygiene & HY_LOOP) != 0) || floor_on ? albedo[int2(q.xy)].rgb : 0;
            if (use_history) light = scrubbed(kept_light(kept.rgb, kt, a, share) * scale);
#ifdef KEPT_LIGHT
            // What is left of last frame's colour is the light straight on the surface: what it sends back of the rest comes on top.
            if (kept_share > 0 && floor_on) light += scrubbed(saturate(a) * floor_light);
            else
#endif
            if (floor_on) light = max(light, scrubbed(saturate(a) * floor_light));
            break;
        }
#ifdef CAR_SHADE
        // Behind the side of a vehicle the camera sees: the vehicle is there (ground outside only).
        if (!inside && n.z > CAR_GROUND && q.z > zs + 0.01 && q.z < zs + CAR_DEPTH && vehicle_at(int2(q.xy))) {
            in_vehicle = true;
            hit_t = t;
            break;
        }
#endif
        last = t;
    }
    // Inside, a ray that left through an opening takes the daylight seen there.
    bool exited = active && !hit && !rejected && inside && sky_crossed && use_history;
    // The depth there, read once.
    float sky_d = exited ? depth[sky_at] : 1;
    float4 kept_exit_colour = 0;
    int2 kept_exit = exited ? kept_texel(sky_at, sky_d, sky_d > 0 ? lin_depth(sky_d) : 0, r, size, before, kept_exit_colour) : int2(-1, -1);
    exited = exited && kept_exit.x >= 0;
    float3 exit_albedo = exited && (hygiene & HY_LOOP) != 0 ? albedo[sky_at].rgb : 0;
    float3 daylight = exited ? scrubbed(kept_light(kept_exit_colour.rgb, kept_exit, exit_albedo, share) * scale) : 0;
    // HY_SUN: the sky read on screen held under four times the sky's kept mean (this frame's units).
    float sky_most = sun_most(asfloat(sky.Load4(0)), inv_k_now);
    if (exited && sky_d == 0) daylight = sun_held(daylight, sky_most);
    // HY_CEIL: a hit or an exit inside held under a soft ceiling of the light the room's rays are known to get.
    float ceiling_base = 0;
    float ceiling = active && (hit || exited) ? light_ceiling(hit, exited, inside, stop_at, dir, floor_on, floor_light, ground_level, cube, ceiling_base) : 0;
    if (hit) light = soft_held(light, ceiling);
    else daylight = soft_held(daylight, ceiling);
    bool capped_exit = exited && exit_cap != 0;
    // A hit far brighter than the probe's others (a lamp, the sun on a small surface: a speck once gathered) is
    // brought to 8 x the geometric mean of the probe's hits, by luminance. With exit_cap, the rays that left
    // through an opening count with the hits and are held the same way: a probe that saw an opening with a
    // few rays only no longer takes the full daylight on them.
    float lum = dot(hit ? light : daylight, float3(0.2126, 0.7152, 0.0722));
    logs[gi] = float4((hit || capped_exit) ? float2(log2(max(lum, 1e-4)), 1) : 0, local_on ? float2(local_log, 1) : 0);
    if (gi == 0) probe_albedo = active && !inside && (g4_flags & G4_SKY) != 0 ? local_albedo(pixel) : 0;
    GroupMemoryBarrierWithGroupSync();
    for (uint a = 32; a > 0; a >>= 1) {
        if (active && gi < a) logs[gi] += logs[gi + a];
        GroupMemoryBarrierWithGroupSync();
    }
    float cap = logs[0].y > 0 ? 8 * exp2(logs[0].x / logs[0].y) : 0;
#ifdef KEPT_LIGHT
    // Beside the light kept about the probe a bright hit is no outlier: held to its few dark hits a probe lost most of the
    // light of the window or the lit pavement it saw.
    cap = max(cap, 8 * kept_level);
#endif
    // HY_LOCAL_CAP: held before the cap, so the hits' mean and the refill take the held light.
    if (hit && logs[0].w > 0) {
        float near_level = max(exp2(logs[0].z / logs[0].w), ceiling_base);
        if (logs[0].y >= 8) near_level = max(near_level, exp2(logs[0].x / logs[0].y));
#ifdef KEPT_LIGHT
        near_level = max(near_level, kept_level);
#endif
        light = soft_held(light, LOCAL_K * near_level);
        lum = dot(light, float3(0.2126, 0.7152, 0.0722));
    }
    if (hit && lum > cap) light *= cap / lum;
    if (capped_exit && lum > cap) daylight *= cap / lum;
    hits[gi] = hit ? float4(light, 1) : 0;
    // the set's sky term outside: the grid's way for a ray that reached nothing on screen (`occ_way`), and the
    // probe's share of open sky among its rays the grid or the screen settled (a surface reached or crossed is
    // blocked): what a ray through cells never seen takes as its chance of reaching the sky. Summed with the hits
    // (a probe inside has none: 0.5).
#ifdef CAR_SHADE
    // (A ray that met a vehicle counts by the way behind it: a vehicle says nothing of the sky above cells never seen,
    // and counted as blocked it took the light of a broad patch of road about it.)
    bool on_vehicle = active && !inside && (in_vehicle || ((hit || rejected) && vehicle_at(stop_at)));
    uint way = active && !inside && (!hit || on_vehicle) ? occ_way(origin, n, dir) : OCC_WAY_BLOCKED;
    bool met = (hit || rejected) && !on_vehicle;
    ways[gi] = active && !inside ? float2(!met && way == OCC_WAY_OPEN ? 1 : 0, met || way == OCC_WAY_BLOCKED ? 1 : 0) : 0;
#else
    uint way = active && !inside && !hit ? occ_way(origin, n, dir) : OCC_WAY_BLOCKED;
    ways[gi] = active && !inside ? float2(!hit && !rejected && way == OCC_WAY_OPEN ? 1 : 0, hit || rejected || way == OCC_WAY_BLOCKED ? 1 : 0) : 0;
#endif
    GroupMemoryBarrierWithGroupSync();
    for (uint b = 32; b > 0; b >>= 1) {
        if (active && gi < b) {
            hits[gi] += hits[gi + b];
            if (!inside) ways[gi] += ways[gi + b];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    float4 own = hits[0];
    float settled = ways[0].x + ways[0].y;
    float p_open = settled > 0 ? ways[0].x / settled : 0.5;
    float3 hit_mean = own.w > 0 ? own.rgb / own.w : 0;
    // HY_REJECT_FILL: a rejected hit, and outside a hit with no kept colour, takes the brighter of the probe's valid
    // hits' mean and the surface's colour times its level.
    bool refill = (hygiene & HY_REJECT_FILL) != 0 && active && (rejected || (hit && !use_history && !inside));
    bool refilled = false;
    float3 fill_light = 0;
#ifdef KEPT_LIGHT
    bool from_kept = false;
#endif
    if (refill) {
        float inv_k = inv_k_now;
        uint aw, ah;
        albedo.GetDimensions(aw, ah);
        float3 rho = aw > 0 ? saturate(albedo[clamp(stop_at, 0, hi)].rgb) : 0;
        float3 surf = inside ? rho * floor_light : (inv_k > 0 && inv_k < 1e20 ? rho * cube.ground * inv_k : 0);
        bool have_mean = own.w > 0 && use_history;
        bool have_surf = aw > 0 && dot(surf, LUMA) > 0 && all(surf < 1e30);
        refilled = have_mean || have_surf;
        fill_light = have_mean && (!have_surf || dot(hit_mean, LUMA) >= dot(surf, LUMA)) ? hit_mean : surf;
#ifdef KEPT_LIGHT
        // A surface last frame did not show: what is kept of it.
        if (inside ? kept_share > 0 : dot(kept_way, LUMA) > (refilled ? dot(fill_light, LUMA) : 0)) {
            refilled = true;
            from_kept = true;
        }
#endif
    }
    // the set's openings: the room's openings' light on this ray (every thread: it has barriers).
    float3 opening_level;
    float3 opening = openings_light(gi, active && !hit && inside, active && inside, origin, n, dir, asfloat(k_now.Load(4)), cube, opening_level);
    // Their mean over the probe's rays, summed over the probes inside (the player's figure left out) for the room's
    // level (`lamp_level`, next frame), over the cube's ground level. With HY_OPEN_SOLID, from their solid angles.
    bool open_solid = (hygiene & HY_OPEN_SOLID) != 0;
#ifdef KEPT_LIGHT
    hits[gi] = active ? float4(open_solid ? opening_level : opening, hit ? 0 : dot(kept_way, LUMA)) : 0;
#else
    hits[gi] = active ? float4(open_solid ? opening_level : opening, 0) : 0;
#endif
    GroupMemoryBarrierWithGroupSync();
    for (uint gs = 32; gs > 0; gs >>= 1) {
        if (active && gi < gs) hits[gi] += hits[gi + gs];
        GroupMemoryBarrierWithGroupSync();
    }
#ifdef KEPT_LIGHT
    // The air holds the light of what the other rays found on screen too, and the openings' that are added as lights of
    // their own: what those gave the probe is taken out of what is left for these.
    float kept_all = kept_share > 0 ? 64 * kept_share * inv_k_now * dot(air_half(n), LUMA) : 0;
    float kept_got = dot(own.rgb, LUMA) + dot(hits[0].rgb, LUMA) * (open_solid ? 64 * inv_k_now : 1);
    if (hits[0].w > 0) kept_way *= clamp((kept_all - kept_got) / hits[0].w, 0.25, 1);
#ifdef STREET_LIGHT
    if (dot(street.rgb, LUMA) > dot(kept_way, LUMA)) kept_way = street.rgb;
#endif
    if (kept_share == 0)
#endif
    if (gi == 0 && active && inside && open_level_on() && (hygiene & HY_HOLD) == 0 && (stencil[clamp(pixel, 0, hi)].g & 0x43u) != 0x41u) {
        float inv_k = asfloat(k_now.Load(4));
        float3 got = open_solid ? hits[0].rgb / ground_level : hits[0].rgb / (64 * inv_k * ground_level);
        if (inv_k > 0 && inv_k < 1e20 && ground_level > 0 && ground_level < 1e30 && all(got == got)) {
            uint3 q = uint3(clamp(got, 0, 16) * OPEN_UNIT + 0.5);
            sky.InterlockedAdd(OPEN_SUMS, q.x);
            sky.InterlockedAdd(OPEN_SUMS + 4, q.y);
            sky.InterlockedAdd(OPEN_SUMS + 8, q.z);
            sky.InterlockedAdd(OPEN_SUMS + 12, 1);
        }
    }
#ifdef KEPT_LIGHT
    if (from_kept) fill_light = kept_way;
#endif
    if (refilled) {
        light = fill_light;
#ifdef CAR_SHADE
    } else if (in_vehicle) {
        light = vehicle_light(cube.ground, probe_albedo, inv_k_now);
#ifdef KEPT_LIGHT
        light = max(light, probe_albedo * kept_room);
#endif
#endif
    } else if (active && !hit) {
        float4 seen_sky = asfloat(sky.Load4(0));
        float inv_k = inv_k_now;
        bool sky_ok = seen_sky.w > 0 && all(seen_sky.rgb == seen_sky.rgb) && inv_k > 0 && inv_k < 1e20;
        float3 sky_mean = sky_ok ? seen_sky.rgb * inv_k : 0;
        // HY_SKY_CUBE: no kept sky; the title's sky that way in its place (this frame's units).
        if (!sky_ok && (hygiene & HY_SKY_CUBE) != 0 && inv_k > 0 && inv_k < 1e20) sky_mean = cube_sky(dir) * inv_k;
        if (exited) {
            // Out through a window or a door to the sky seen there: daylight comes in.
            light = daylight;
        } else if (inside) {
            // The mean of the probe's own hits; the lamps' level and the openings follow.
            light = hit_mean;
        } else if (dir.z > -0.05) {
            light = sky_mean;
            float3 far = project(inv, dir, size);
            if (use_history && far.z > 0 && all(far.xy >= 0) && all(far.xy <= size - 1) && depth[int2(far.xy)] == 0) {
                float4 kept_far;
                int2 kf = kept_texel(int2(far.xy), 0, 0, r, size, before, kept_far);
                if (kf.x >= 0) light = sun_held(kept_far.rgb * scale, sky_most);
            }
        } else {
            light = own.w > 0 ? hit_mean : sky_mean * 0.25;
        }
        // The lamps' level (the set's lamps' level, screenprobes_lamps.hlsli): inside before the openings are added,
        // outside after the sky term, so the brighter of the two is kept.
#ifdef KEPT_LIGHT
        if (!exited && inside && kept_share > 0) light = kept_way;
        else
#endif
        if (!exited && inside) light = lamp_term_miss(light, inside, own, inv_k, ground_level);
        // the set's sky term, the set's openings: the sky cube through the occupancy grid, the openings inside.
        if (!exited && (g4_flags & (G4_SKY | G4_OPENINGS)) != 0) light = sky_term(light, inside, origin, n, dir, probe_albedo, inv_k, opening, way, p_open, cube);
#ifdef KEPT_LIGHT
        // By night the light kept that way, in the stead of the view's lamps.
        if (!inside && kept_share > 0) {
            float3 level = (1 - kept_share) * lamp_term_miss(0, inside, own, inv_k, ground_level) + kept_way;
            if (dot(level, LUMA) > dot(light, LUMA)) light = level;
        } else
#endif
        if (!exited && !inside) light = lamp_term_miss(light, inside, own, inv_k, ground_level);
    }
    light = scrubbed(light);
    // With the filter, the texel's light and its ray's distance (negative: a rejected hit) go to `words` for it,
    // and the filter writes the image and the mean.
    bool filtered = filter_radius() != 0;
    if (active && filtered) words.Store2((p * 64 + gi) * 8, uint2(e5(light), asuint(rejected ? -hit_t : hit_t)));
    else if (active) {
        uint2 at;
        if (atlas_at(p, tid.xy, at)) image[at] = e5(light);
    }
    lights[gi] = float4(light, 1);
    GroupMemoryBarrierWithGroupSync();
    for (uint c = 32; c > 1; c >>= 1) {
        if (active && gi < c) lights[gi] += lights[gi + c];
        GroupMemoryBarrierWithGroupSync();
    }
#ifdef KEPT_LIGHT
    if (gi == 0 && (hygiene & HY_KEPT) != 0) air_told(p, active && kept_share > 0, inside);
#endif
    if (gi == 0 && active) {
        float3 s = lights[0].rgb + lights[1].rgb;
        if (!filtered) means.Store(p * 4, e5(s / 64));
        uint shift = (p & 1) * 16;
        uint old;
        flags.InterlockedOr((p / 2) * 4, 8u << shift, old);
    }
}

// The probes' light blended with their neighbours', before the gathers read it (HY_FILTER1, HY_FILTER2): a group a
// probe, a thread a texel. The neighbours are every probe of the (2 radius + 1)^2 tiles around (all four sets); each is
// weighted by its distance from the probe's plane (relative to the probe's depth), by how close its normal is (texels
// are directions about the normal), and not at all when one is inside a room and the other is not, when one is on the
// player's figure and the other is not, or when it was not placed. A neighbour's texel is weighted by the angle
// between the texel's direction and the direction from this probe to the neighbour's hit (its distance kept to this
// texel's own): a near surface the neighbour sees in that direction keeps its shadow. The tile's frame turns over where
// the normal's height changes sign, so for a neighbour across that line the texel of the same direction is looked up in
// its tile; elsewhere the frames differ little between close normals and the same texel is read. Weights are
// normalised, the probe's own at 1 (a quarter where its hit was rejected): light is moved between probes, not made.
static const float FILTER_PLANE = 1000;
static const float FILTER_ANGLE = 0.1745;
groupshared float4 near_at[100];
// The neighbour's normal, read for a neighbour whose frame is the other way up (its slot's top bit set).
groupshared float3 near_n[100];
groupshared uint near_slot[100];
groupshared uint near_count;
bool on_figure(int2 at) { return has_stencil != 0 && (stencil[at].g & 0x43u) == 0x41u; }
// The firefly clamp (HY_FIREFLY).
static const uint HY_FIREFLY = 1u << 21;
static const float FIREFLY_K = 4;
// Neighbour i's texel for texel gi of direction dir (the probe at x, its own ray's distance own_t): its light, and its
// weight (0: not taken).
float near_texel(uint i, uint gi, float3 dir, float3 x, float own_t, out float3 light) {
    light = 0;
    float4 a = near_at[i];
    uint slot = near_slot[i];
    uint texel = gi;
    [branch] if (slot >= 0x80000000u) {
        texel = texel_of(dir, near_n[i]);
        if (texel >= 64) return 0;
    }
    uint2 v = words.Load2(((slot & 0x7fffffffu) * 64 + texel) * 8);
    float3 to = a.xyz + dir * min(abs(asfloat(v.y)), own_t) - x;
    float cs = dot(to, dir) * rsqrt(max(dot(to, to), 1e-12));
    // The angle, close enough for small ones.
    float off = sqrt(max(2 - 2 * cs, 0));
    light = un_e5(v.x);
    return a.w * saturate(1 - off / FILTER_ANGLE);
}

[numthreads(64, 1, 1)]
void filter(uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    uint p = probe_of(gid);
    uint3 w = p < probes ? records.Load3(p * 12) : uint3(0, asuint(-1.0), 0);
    float z = asfloat(w.y);
    // No return before the group's barriers: an inactive probe's threads write nothing.
    bool active = z >= 0;
    float2 size = render_size();
    float3x3 r = basis();
    int2 hi = int2(size) - 1;
    int2 pixel = int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff);
    float3 n = unpack_normal(w.z);
    float3 x = position(r, pixel, z, size);
    bool inside = has_stencil != 0 && (stencil[clamp(pixel, 0, hi)].g & stencil_bits) != 0;
    bool figure = on_figure(clamp(pixel, 0, hi));
    uint across = (uint(size.x) + probe_tile - 1) / probe_tile;
    uint t = p % tiles;
    int2 tile = int2(t % across, t / across);
    uint side = min(filter_radius(), 2u) * 2 + 1;
    uint area = side * side;
    if (gi == 0) near_count = 0;
    GroupMemoryBarrierWithGroupSync();
    for (uint e = gi; e < (active ? area * min(probe_sets, 4u) : 0); e += 64) {
        uint k = e / area, j = e % area;
        int2 c = tile + int2(int(j % side), int(j / side)) - int(side / 2);
        uint q = uint(c.y) * across + uint(c.x) + tiles * k;
        if (all(c >= 0) && c.x < int(across) && uint(c.y) * across + uint(c.x) < tiles && q != p) {
            uint3 v = records.Load3(q * 12);
            float zq = asfloat(v.y);
            int2 pq = clamp(int2(v.x & 0x1fff, (v.x >> 13) & 0x1fff), 0, hi);
            float3 xq = position(r, pq, zq, size);
            float rel = dot(n, xq - x) / z;
            bool in_q = has_stencil != 0 && (stencil[pq].g & stencil_bits) != 0;
            float3 nq = unpack_normal(v.z);
            float facing = saturate((dot(n, nq) - 0.8) * (1 / 0.15));
            float weight = zq >= 0 && in_q == inside && on_figure(pq) == figure ? exp2(-FILTER_PLANE * rel * rel) * facing : 0;
            if (weight >= 0.01) {
                uint at;
                InterlockedAdd(near_count, 1, at);
                near_at[at] = float4(xq, weight);
                near_n[at] = nq;
                near_slot[at] = q | ((nq.z >= 0) != (n.z >= 0) ? 0x80000000u : 0);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    float3 dir = texel_direction(uint2(gi & 7, gi >> 3), n);
    uint2 own = active ? words.Load2((p * 64 + gi) * 8) : 0;
    float own_t = asfloat(own.y);
    float total = own_t < 0 ? 0.25 : 1;
    float3 own_light = un_e5(own.x);
    own_t = abs(own_t);
    uint found = near_count;
    // HY_FIREFLY, inside a room: no sample counts for more than FIREFLY_K x the texel's robust mean (the fourth power of
    // the weighted mean of the samples' fourth roots, the texel's own among them), where its neighbours weigh 1 or more.
    float most = 1e30;
    if ((hygiene & HY_FIREFLY) != 0 && inside) {
        float roots = total * pow(max(dot(own_light, LUMA), 0), 0.25);
        float near_weight = 0;
        for (uint j = 0; j < found; j++) {
            float3 l;
            float wt = near_texel(j, gi, dir, x, own_t, l);
            roots += wt * pow(max(dot(l, LUMA), 0), 0.25);
            near_weight += wt;
        }
        float robust = pow(roots / (total + near_weight), 4);
        if (near_weight >= 1 && robust > 0) most = FIREFLY_K * robust;
    }
    float3 sum = sun_held(own_light, most) * total;
    for (uint i = 0; i < found; i++) {
        float3 l;
        float wt = near_texel(i, gi, dir, x, own_t, l);
        sum += wt * sun_held(l, most);
        total += wt;
    }
    float3 light = sum / total;
    uint2 at_image;
    if (active && atlas_at(p, uint2(gi & 7, gi >> 3), at_image)) image[at_image] = e5(light);
    lights[gi] = float4(light, 1);
    GroupMemoryBarrierWithGroupSync();
    for (uint b = 32; b > 1; b >>= 1) {
        if (active && gi < b) lights[gi] += lights[gi + b];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0 && active) means.Store(p * 4, e5((lights[0].rgb + lights[1].rgb) / 64));
}

// Which mirror rays of the surfaces inside a room leave it through an opening: a thread a cell of 2 x 2 pixels,
// a word a cell in `words` (1: leaves), rows of half the width. The pixel's normal is taken from the depth and
// its mirror ray marched against the depth as a probe's is; it leaves once it is clearly behind the frame of an
// opening (the sky, or a surface outside the room, behind it) and reaches nothing after. For the reflections:
// on a host without ray queries every reflected ray misses, and only these see the sky. A ray that
// has crossed an opening looks for no other frame (the word is the same: only a hit after it undoes the crossing).
[numthreads(8, 8, 1)]
void reflect_exits(uint3 id : SV_DispatchThreadID)
{
    uint hw = (width + 1) / 2, hh = (height + 1) / 2;
    if (id.x >= hw || id.y >= hh) return;
    float2 size = render_size();
    int2 hi = int2(size) - 1;
    int2 c = clamp(int2((float2(id.xy) + 0.5) / float2(hw, hh) * size), 0, hi);
    uint leaves = 0;
    float d = depth[c];
    if (d > 0 && has_stencil != 0 && (stencil[c].g & stencil_bits) != 0) {
        float3x3 r = basis();
        float3x3 inv = inverse3(r);
        float z = lin_depth(d);
        float3 p = position(r, c, z, size);
        float3 n = depth_normal(r, c, p, z, size);
        float3 dir = reflect(normalize(p), n);
        float3 origin = p + n * (0.02 + 0.004 * z);
        float last = 0;
        bool crossed = false;
        bool hit = false;
        for (uint i = 1; i <= 32; i++) {
            float f = float(i) / 32;
            float t = 12 * f * f + 0.03;
            float3 q = project(inv, origin + dir * t, size);
            if (q.z <= 0.05 || any(q.xy < 0) || any(q.xy > size - 1)) break;
            int2 at = int2(q.xy);
            float ds = depth[at];
            if (ds > 0 && figure_at(at)) { last = t; continue; }
            if (ds <= 0) {
                [branch] if (!crossed)
                {
                    float frame = frame_depth(at, hi, 6, q.z);
                    if (frame > 0 && q.z >= 1.1 * frame) crossed = true;
                }
                last = t;
                continue;
            }
            float zs = lin_depth(ds);
            [branch] if (!crossed)
            if (q.z < zs && (stencil[at].g & stencil_bits) == 0) {
                float frame = room_frame_depth(at, hi, 6, q.z);
                if (frame > 0 && q.z >= 1.1 * frame) crossed = true;
            }
            float thick = max(0.15, (t - last) * 1.5 + 0.02 * zs);
            if (q.z > zs + 0.01 && q.z < zs + thick) { hit = true; break; }
            last = t;
        }
        leaves = (crossed && !hit) ? 1 : 0;
    }
    words.Store((id.y * hw + id.x) * 4, leaves);
}
