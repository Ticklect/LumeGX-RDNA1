// The probes' light without a trace (`LARP_SCREEN_PROBES_LIGHT=simple`, `screenprobes/simple.rs`): it depends on the
// place alone, not on where the camera looks. Outside by day each probe looks round through the occupancy grid of the
// world: a way that is open takes the title's sky cube, one that is blocked the ground's bounce (`sky_term`, as the
// trace's rays that reach nothing on screen). In rooms, and outside as the day goes, places in the air do the looking: what
// the camera sees lit is kept by its place in the world and stays while it is off screen (`kept_find`), the air takes it
// from there (`kept_air`), and each probe from the air about it, so no wall shows the grid's cells. The title's own gathers and temporal resolve then filter and apply it. Appended to `screenprobes.hlsl`, whose
// declarations it uses.

// What a thread met on its quarter of a way (`OCC_WAY_*` by bit); the ways open and blocked, and the light on the surface.
groupshared uint simple_met[64];
groupshared float4 simple_open[64];

// By day outside only whether a way is blocked counts: four of the sixteen steps of `occ_way`, every fourth from `first`, so
// the four threads of 2 x 2 texels walk one way between them.
uint simple_steps(float3 o, float3 n, float3 d, uint first) {
    if ((g4_flags & G4_OCC) == 0) return 0;
    float3 e = eye();
    int3 origin = int3(floor(e / occ_cell)) - int(occ_cells / 2);
    float3 from = e + o + n * (0.5 * occ_cell);
    uint met = 0;
    for (uint i = first; i < 16; i += 4) {
        float t = occ_cell * (0.7 + 1.1 * i) + 0.03 * i * i;
        int3 c = int3(floor((from + d * t) / occ_cell));
        int cell = occ_at(c, origin);
        if (cell < 0) break;
        uint w = occ.Load(cell);
        if (w == OCC_UNSEEN) met |= 1u << OCC_WAY_UNSEEN;
#ifdef OCC_OWN
        if (w == OCC_SOLID && occ_own(c, e, o, n, origin)) continue;
#endif
        if (w == OCC_SOLID) met |= 1u << OCC_WAY_BLOCKED;
    }
    return met;
}

// A group a probe slot, a thread a texel. By full day outside each four threads look one way, somewhere else within it each
// frame; otherwise the light of the air about the surface.
[numthreads(8, 8, 1)]
void simple_probes(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex)
{
    // No return before the group's barriers.
    uint p = probe_of(gid);
    uint3 w = p < probes ? records.Load3(p * 12) : uint3(0, asuint(-1.0), 0);
    float z = asfloat(w.y);
    bool active = z >= 0;
    float2 size = render_size();
    int2 pixel = int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff);
    float3 n = unpack_normal(w.z);
    bool inside = has_stencil != 0 && (stencil[clamp(pixel, 0, int2(size) - 1)].g & stencil_bits) != 0;
    float day = !inside ? asfloat(sky.Load(KEPT_CUBE + 16)) : 0;
    CubeLevels levels;
    levels.ground = asfloat(sky.Load3(KEPT_CUBE));
    levels.sky = asfloat(sky.Load(KEPT_CUBE + 12));
    float3 surface = active ? position(basis(), pixel, z, size) : 0;
    simple_met[gi] = 0;
    [branch] if (active && day > 0) {
        float3 look = texel_direction_at(float2(tid.xy & 6) + 2 * ray_offset(p), n);
        simple_met[gi] = simple_steps(surface + n * (0.02 + 0.004 * z), n, look, (tid.x & 1) + (tid.y & 1) * 2);
    }
    air_about(gi, p, active && day < 1, surface, n);
    if (gi == 0) probe_albedo = active && day > 0 ? local_albedo(pixel) : 0;
    GroupMemoryBarrierWithGroupSync();
    if (gi < 6) air_face(gi, inside);
    // By day outside, what each four threads' way met.
    uint quad = gi & ~9u;
    uint met = simple_met[quad] | simple_met[quad + 1] | simple_met[quad + 8] | simple_met[quad + 9];
    bool blocked = (met & (1u << OCC_WAY_BLOCKED)) != 0;
    GroupMemoryBarrierWithGroupSync();
    float3 dir = texel_direction(tid.xy, n);
    // The light from each way as the sides have it, brought to what the six give a surface of this normal: they are too few to
    // keep the light level with the surface apart from what is under it.
    float3 light = air_towards(dir), due = air_towards(n);
    float facing = max(dot(dir, n), 0);
    simple_open[gi] = float4(met == 0 ? 1 : 0, blocked ? 1 : 0, facing * dot(light, LUMA), facing);
    GroupMemoryBarrierWithGroupSync();
    for (uint a = 32; a > 0; a >>= 1) {
        if (gi < a) simple_open[gi] += simple_open[gi + a];
        GroupMemoryBarrierWithGroupSync();
    }
    float2 on_it = simple_open[0].zw;
    if (on_it.x > 0) light *= clamp(dot(due, LUMA) * on_it.y / on_it.x, 0.25, 4);
    if (day > 0 && levels.sky > 0) {
        float2 open = simple_open[0].xy;
        uint way = met == 0 ? OCC_WAY_OPEN : blocked ? OCC_WAY_BLOCKED : OCC_WAY_UNSEEN;
        float p_open = open.x + open.y > 0 ? open.x / (open.x + open.y) : 0.5;
        // (In the scene's units, as the rest: to the probes' below.)
        light = lerp(light, sky_term(light, false, surface + n * (0.02 + 0.004 * z), n, dir, probe_albedo, 1, 0, way, p_open, levels), day);
    }
    float inv_k = asfloat(k_now.Load(4));
    light *= inv_k > 0 && inv_k < 1e20 ? inv_k : 0;
    light = all(abs(light) < 1e30) ? light : 0;
    uint2 at;
    if (active && atlas_at(p, tid.xy, at)) image[at] = e5(light);
    lights[gi] = float4(light, 1);
    GroupMemoryBarrierWithGroupSync();
    for (uint b = 32; b > 1; b >>= 1) {
        if (gi < b) lights[gi] += lights[gi + b];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi != 0) return;
    air_told(p, active, inside);
    if (active) {
        means.Store(p * 4, e5((lights[0].rgb + lights[1].rgb) / 64));
        uint shift = (p & 1) * 16;
        uint old;
        flags.InterlockedOr((p / 2) * 4, 8u << shift, old);
    }
}
