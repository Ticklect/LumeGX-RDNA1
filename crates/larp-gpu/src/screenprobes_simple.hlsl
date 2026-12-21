// The probes' light without a trace (`LARP_SCREEN_PROBES_LIGHT=simple`, `screenprobes/simple.rs`): last frame's lit
// colour of the surfaces on screen kept as a coarse grid, and each probe lit softly by it. The title's own gathers and
// temporal resolve then filter and apply it. Appended to `screenprobes.hlsl`, whose declarations it uses.

// The grid, in `sky` past the means kept there and past the light store's words (its counts at 256, the terms' at
// 512, the adaptive emitters' light at 1024-1535): a cell is its light (the scene's units; w 1 once written) and its
// surfaces' linear depth. Behind the cells, the whole grid's light, held; all of it below the lamps' level (LAMP_AT).
static const uint SIMPLE_W = 32;
static const uint SIMPLE_H = 18;
static const uint SIMPLE_CELLS = SIMPLE_W * SIMPLE_H;
static const uint SIMPLE_AT = 2048;
static const uint SIMPLE_HELD = SIMPLE_AT + SIMPLE_CELLS * 32;
// The share of the light seen that a probe takes (under 1: our own light in that colour cannot grow without end).
static const float SIMPLE_SHARE = 0.75;
// The share of what the held light is above a probe's own that the probe takes: a turn to a dark corner does not go
// black at once.
static const float SIMPLE_HOLD = 0.45;

// A mean that follows a rise quickly and a fall slowly, and after a camera cut either one quickly. It is never
// emptied: a cut that dropped the grid left every probe without light for a frame, a black flash.
float3 simple_eased(float3 old, float3 now, float rise, float fall) {
    if ((hygiene & HY_RESET) != 0) return lerp(old, now, 0.5);
    return lerp(old, now, eased(dot(now, LUMA) > dot(old, LUMA) ? rise : fall));
}
float2 simple_cell_pixel(uint i, float2 at) {
    return (float2(i % SIMPLE_W, i / SIMPLE_W) + at) / float2(SIMPLE_W, SIMPLE_H) * render_size();
}

[numthreads(64, 1, 1)]
void simple_grid(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    if (i >= SIMPLE_CELLS) return;
    uint at = SIMPLE_AT + i * 32;
    float k = asfloat(k_before.Load(0));
    float3 sum = 0;
    float zs = 0, n = 0;
    if (have_history != 0 && k > 0 && k < 1e20) {
        int2 hi = int2(render_size()) - 1;
        int2 htop = int2(history_w, history_h) - 1;
        for (uint s = 0; s < 64; s++) {
            int2 c = clamp(int2(simple_cell_pixel(i, (float2(s % 8, s / 8) + 0.5) / 8)), 0, hi);
            float d = depth[c];
            if (d <= 0 || on_figure(c)) continue;
            float3 l = history[min(c / 2, htop)].rgb;
            if (!all(abs(l) < 1e20)) continue;
            sum += l;
            zs += lin_depth(d);
            n += 1;
        }
    }
    float4 old = asfloat(sky.Load4(at));
    if (!all(abs(old) < 1e30)) old = 0;
    if (n > 0) {
        float3 now = sum / n * k;
        float3 kept = old.w > 0 ? simple_eased(old.rgb, now, 0.2, 0.05) : now;
        sky.Store4(at, asuint(float4(kept, 1)));
        sky.Store(at + 16, asuint(zs / n));
    }
}

groupshared float4 simple_sum[64];

[numthreads(64, 1, 1)]
void simple_mean(uint gi : SV_GroupIndex)
{
    float4 s = 0;
    for (uint i = gi; i < SIMPLE_CELLS; i += 64) {
        float4 c = asfloat(sky.Load4(SIMPLE_AT + i * 32));
        if (c.w > 0) s += float4(c.rgb, 1);
    }
    simple_sum[gi] = s;
    GroupMemoryBarrierWithGroupSync();
    for (uint w = 32; w > 0; w >>= 1) {
        if (gi < w) simple_sum[gi] += simple_sum[gi + w];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi != 0) return;
    float4 old = asfloat(sky.Load4(SIMPLE_HELD));
    if (!all(abs(old) < 1e30)) old = 0;
    if (simple_sum[0].w > 0) {
        float3 now = simple_sum[0].rgb / simple_sum[0].w;
        float3 kept = old.w > 0 ? simple_eased(old.rgb, now, 0.1, 0.01) : now;
        sky.Store4(SIMPLE_HELD, asuint(float4(kept, 1)));
    } else {
        sky.Store4(SIMPLE_HELD, asuint(old));
    }
}

groupshared float4 simple_light_sum[64];
groupshared float4 simple_dir_sum[64];

// A group a probe slot, a thread a texel. Each thread first takes its share of the cells: a cell counts by the share
// of the probe's surroundings it covers (its size over its distance), more in front of the probe's surface than
// behind. The group's sum is one light and the direction most of it comes from.
[numthreads(8, 8, 1)]
void simple_probes(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex)
{
    // No return before the group's barriers.
    uint p = gid.x;
    uint3 w = p < probes ? records.Load3(p * 12) : uint3(0, asuint(-1.0), 0);
    float z = asfloat(w.y);
    bool active = z >= 0;
    float2 size = render_size();
    float3x3 r = basis();
    int2 pixel = int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff);
    float3 n = unpack_normal(w.z);
    float3 x = position(r, pixel, z, size);
    float4 light_sum = 0;
    float4 dir_sum = 0;
    for (uint i = gi; active && i < SIMPLE_CELLS; i += 64) {
        float4 c = asfloat(sky.Load4(SIMPLE_AT + i * 32));
        float cz = asfloat(sky.Load(SIMPLE_AT + i * 32 + 16));
        if (!(c.w > 0) || !(cz > 0)) continue;
        float3 v = position(r, simple_cell_pixel(i, 0.5), cz, size) - x;
        float d2 = max(dot(v, v), 1e-6);
        float3 to = v * rsqrt(d2);
        float cover = cz * cz * (1.0 / 256);
        float weight = cover / (d2 + cover) * (0.55 + 0.45 * dot(n, to));
        light_sum += float4(c.rgb, 1) * weight;
        float l = dot(c.rgb, LUMA) * weight;
        dir_sum += float4(to * l, l);
    }
    simple_light_sum[gi] = light_sum;
    simple_dir_sum[gi] = dir_sum;
    GroupMemoryBarrierWithGroupSync();
    for (uint a = 32; a > 0; a >>= 1) {
        if (gi < a) {
            simple_light_sum[gi] += simple_light_sum[gi + a];
            simple_dir_sum[gi] += simple_dir_sum[gi + a];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    float4 all_light = simple_light_sum[0];
    float4 all_dir = simple_dir_sum[0];
    float3 mean = all_light.w > 0 ? all_light.rgb / all_light.w : 0;
    float3 toward = all_dir.w > 0 ? all_dir.xyz / all_dir.w : 0;
    float3 dir = texel_direction(tid.xy, n);
    float3 light = mean * clamp(1 + dot(dir, toward), 0.25, 2);
    float4 held = asfloat(sky.Load4(SIMPLE_HELD));
    if (held.w > 0 && all(abs(held.rgb) < 1e30)) light += SIMPLE_HOLD * max(held.rgb - light, 0);
    float inv_k = asfloat(k_now.Load(4));
    inv_k = inv_k > 0 && inv_k < 1e20 ? inv_k : 0;
    light *= SIMPLE_SHARE * inv_k;
    // Outside a room, the upward directions see the sky the camera saw.
    bool inside = has_stencil != 0 && (stencil[clamp(pixel, 0, int2(size) - 1)].g & stencil_bits) != 0;
    float4 seen = asfloat(sky.Load4(0));
    if (!inside && seen.w > 0 && all(abs(seen.rgb) < 1e30)) light = lerp(light, seen.rgb * inv_k, saturate(dir.z));
    light = all(abs(light) < 1e30) ? light : 0;
    uint2 at;
    if (active && atlas_at(p, tid.xy, at)) image[at] = e5(light);
    lights[gi] = float4(light, 1);
    GroupMemoryBarrierWithGroupSync();
    for (uint b = 32; b > 1; b >>= 1) {
        if (gi < b) lights[gi] += lights[gi + b];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0 && active) {
        means.Store(p * 4, e5((lights[0].rgb + lights[1].rgb) / 64));
        uint shift = (p & 1) * 16;
        uint old;
        flags.InterlockedOr((p / 2) * 4, 8u << shift, old);
    }
}
