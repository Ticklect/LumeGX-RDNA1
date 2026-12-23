//! Behind the screen probes' temporal resolve, on cards without ray queries (`LARP_PROBE_HISTORY_FILL=0` leaves it out).
//!
//! The resolve blends each pixel's diffuse light with its own light of the frames before, a sixteenth of the new
//! at most, and starts afresh where it finds no history: ground a moving figure or vehicle uncovers. That ground
//! then averages only the light of the frames since, the light beside the body, while the ground next to it still
//! holds older light, and for the frames the two take to meet every frame's uncovered strip shows as a copy of the
//! body's outline. Here a ground pixel whose history is clearly shorter than that of ground beside it at its depth
//! takes that ground's resolved light and its history's length, so it goes on as if it had not been covered.
//! Pixels whose history is as long as their neighbours' are not written. The fill runs a few times over, each
//! time reaching from the ground it filled before.
//!
//! The first of them (`LARP_PROBE_FILL_FAR=0`: like the others) reaches about a metre and a half of ground instead of 32 pixels, along
//! the pixel's own plane. The player's vehicle seen from above uncovers half a metre of road a frame, some 150
//! pixels and more, and is 600 wide: the rounds of 32 pixels came in from its sides and from behind and never met, so the
//! middle of the strip kept the one frame's light it had, a thin black band behind the bumper in a building's shade.
//! Not inside a room (the title's mark in the scene's stencil): what a turning camera brings into view there would
//! take light from as far away for settled, and its own comes in by a sixteenth a frame.
use super::*;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_PROBE_HISTORY_FILL").is_ok_and(|v| v.trim() == "0") && fast();
        if on {
            tracing::info!("screen probes: uncovered ground takes its neighbours' light history behind the resolve (LARP_PROBE_HISTORY_FILL=0 leaves it out)");
        }
        on
    })
}

/// Whether the first round reaches far along the pixel's plane (`LARP_PROBE_FILL_FAR=0`: no).
fn far() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_PROBE_FILL_FAR").is_ok_and(|v| v.trim() == "0");
        if on {
            tracing::info!("screen probes: the history fill's first round reaches far along the ground (LARP_PROBE_FILL_FAR=0 leaves it out)");
        }
        on
    })
}

/// Whether a dispatch of `hash` is followed by the fill ([`dispatched`]).
pub(crate) fn after_wanted(hash: &str) -> bool {
    crate::ambient::PROBES.contains(&hash) && on()
}

/// How much shorter than a neighbour's a pixel's history is before it takes the neighbour's (in frames).
const GAP: u32 = 3;
/// How many times the fill runs behind a resolve. Each reaches 32 pixels (45 on the diagonals) from ground with
/// a longer history, the ground it filled the time before included: a fast vehicle uncovers a strip wider than
/// one reach in a frame.
pub(super) const ROUNDS: u32 = 4;

pub(super) const SOURCE: &str = "cbuffer C : register(b0) { uint width; uint height; uint gap; uint far; uint cars; };\r
RWByteAddressBuffer words : register(u0);\r
RWTexture2D<uint> light : register(u1);\r
RWTexture2D<uint> counts : register(u2);\r
RWTexture2D<float> depth : register(u8);\r
Texture2D<uint2> stencil : register(t1);\r
float3 d5(uint v) { return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0); }\r
uint e5(float3 c) {\r
    c = clamp(c, 0, 65408.0);\r
    float m = max(c.r, max(c.g, c.b));\r
    int e = max(-16, (int)floor(log2(max(m, 1e-30)))) + 16;\r
    float d = exp2(float(e - 24));\r
    if (floor(m / d + 0.5) >= 512.0) { d *= 2; e += 1; }\r
    uint3 q = (uint3)floor(c / d + 0.5);\r
    return q.r | (q.g << 9) | (q.b << 18) | ((uint)e << 27);\r
}\r
static const int2 DIRS[8] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1), int2(1, 1), int2(1, -1), int2(-1, 1), int2(-1, -1) };\r
static const int RINGS[4] = { 3, 8, 16, 32 };\r
// How many times the rings' reach the far round goes at depth z: 12 (384 pixels of 1920) up to 5 metres, as many less\r
// as the ground lies further, at least 1.\r
float far_scale(float z) { return clamp(60.0 / z, 1.0, 12.0) * width / 1920.0; }\r
// The shade of vehicles (`cars` the bytes of one half of what the trace's `car_shade` writes; 0: none). The resolve's\r
// light holds the shade a vehicle threw where it was in the frames before: `moved` takes it to where the vehicle is now,\r
// and light taken from ground further off has its own shade taken out and the pixel's put in.\r
RWByteAddressBuffer shade : register(u4);\r
struct View { float3x3 r; float3 at; float2 size; uint frame; uint tile; uint across; };\r
View view_at(uint b) {\r
    View v;\r
    v.r = float3x3(asfloat(shade.Load3(b)), asfloat(shade.Load3(b + 12)), asfloat(shade.Load3(b + 24)));\r
    v.at = asfloat(shade.Load3(b + 36));\r
    v.size = asfloat(shade.Load2(b + 48));\r
    v.frame = shade.Load(b + 56);\r
    v.tile = max(shade.Load(b + 64), 1);\r
    v.across = shade.Load(b + 68);\r
    return v;\r
}\r
// This frame's half: the later one.\r
uint now_half() { return shade.Load(56) >= shade.Load(cars + 56) ? 0 : cars; }\r
// The four tiles about pixel p, and the place between them.\r
void about(float2 p, uint tile, uint across, out uint4 t, out float4 w) {\r
    float2 c = clamp((p + 0.5) / tile - 0.5, 0, float2(across - 1, (cars - 80) / 8 / across - 1));\r
    uint2 lo = uint2(c), up = min(lo + 1, uint2(across, (cars - 80) / 8 / across) - 1);\r
    float2 f = c - lo;\r
    t = uint4(lo.y * across + lo.x, lo.y * across + up.x, up.y * across + lo.x, up.y * across + up.x);\r
    w = float4((1 - f.x) * (1 - f.y), f.x * (1 - f.y), (1 - f.x) * f.y, f.x * f.y);\r
}\r
// The share of its light vehicles leave the ground at pixel p, `height` high, at depth z (1: no vehicle near).\r
float open_at(uint b, float2 p, uint tile, uint across, float height, float z) {\r
    uint4 t;\r
    float4 w;\r
    about(p, tile, across, t, w);\r
    float sum = 0, n = 0;\r
    for (uint k = 0; k < 4; k++) {\r
        float2 v = asfloat(shade.Load2(b + 80 + t[k] * 8));\r
        if (v.x <= 1 && abs(v.y - height) < 0.2 + 0.03 * z) { sum += v.x * (w[k] + 0.001); n += w[k] + 0.001; }\r
    }\r
    return n > 0 ? sum / n : 1;\r
}\r
bool by_vehicle(uint b, float2 p, uint tile, uint across) {\r
    uint4 t;\r
    float4 w;\r
    about(p, tile, across, t, w);\r
    float least = 1;\r
    for (uint k = 0; k < 4; k++) least = min(least, asfloat(shade.Load(b + 80 + t[k] * 8)));\r
    return least < 0.985;\r
}\r
float3 place_of(View v, float2 p, float z) {\r
    return z * mul(v.r, float3(2 * (p.x + 0.5) / v.size.x - 1, 1 - 2 * (p.y + 0.5) / v.size.y, 1));\r
}\r
// Once a frame, before the fill: the part of a ground pixel's light that is of the frames before gets the shade of now\r
// in place of the shade then (at the ground's place in the frame before's view), so none stays behind a vehicle that\r
// moves and none is missing where it has come to.\r
[numthreads(8, 8, 1)]\r
void moved(uint3 id : SV_DispatchThreadID) {\r
    if (id.x >= width || id.y >= height) return;\r
    uint now = now_half(), before = now == 0 ? cars : 0;\r
    uint tile = max(shade.Load(now + 64), 1), across = shade.Load(now + 68);\r
    if (across == 0 || !by_vehicle(now, id.xy, tile, across)) return;\r
    uint meta = counts[id.xy];\r
    float z = abs(depth[id.xy]);\r
    uint c = meta & 15;\r
    if (meta >= 64 || c < 2 || z <= 0 || shade.Load(now + 60) != 0 || shade.Load(now + 72) != 0) return;\r
    View v = view_at(now), o = view_at(before);\r
    if (o.frame + 1 != v.frame || o.tile != tile || o.across != across) return;\r
    float3 p = place_of(v, id.xy, z);\r
    float ground = v.at.z + p.z;\r
    float3 q = p + v.at - o.at;\r
    float3 a = o.r[0], b = o.r[1], d = o.r[2];\r
    float3x3 inv = transpose(float3x3(cross(b, d), cross(d, a), cross(a, b))) / dot(a, cross(b, d));\r
    float3 s = mul(inv, q);\r
    if (s.z <= 0.05) return;\r
    float2 was = (float2(s.x, -s.y) / s.z + 1) * 0.5 * o.size - 0.5;\r
    if (any(was < 0) || any(was > o.size - 1)) return;\r
    float open = open_at(now, id.xy, tile, across, ground, z), open_then = open_at(before, was, tile, across, ground, s.z);\r
    float share = 1.0 - 1.0 / c;\r
    float change = open / max(open_then, 0.01);\r
    light[id.xy] = e5(d5(light[id.xy]) * lerp(1, clamp(change, 0.2, 2), share));\r
    // Ground that comes out from under a vehicle: its light was too little of what it gets now to go by. The fill gives\r
    // it that of the ground about it.\r
    if (change > 1.5) counts[id.xy] = (meta & 0xF0u) | 1;\r
}\r
// 1/depth at q where it shows ground within 8% of depth z, else 0.\r
float ground_at(int2 q, float z) {\r
    if (q.x < 0 || q.y < 0 || q.x >= (int)width || q.y >= (int)height || counts[q] >= 64) return 0;\r
    float zq = abs(depth[q]);\r
    return zq > 0 && abs(zq - z) <= 0.08 * z ? 1.0 / zq : 0;\r
}\r
// The slope of 1/depth across the screen at p, which on a plane is the same everywhere: from the ground 16 pixels to\r
// either side, or to one where the other shows none of it. False: neither does.\r
bool slope(int2 p, int2 off, float z, out float g) {\r
    float ahead = ground_at(p + off, z), behind = ground_at(p - off, z), here = 1.0 / z;\r
    g = ahead > 0 && behind > 0 ? (ahead - behind) / 32.0 : ahead > 0 ? (ahead - here) / 16.0 : (here - behind) / 16.0;\r
    return ahead > 0 || behind > 0;\r
}\r
// Whether p or a pixel 8 beside it carries the title's mark of a room's inside (read where `far` is 2).\r
bool in_room(int2 p) {\r
    uint marks = stencil[p].g;\r
    for (uint k = 0; k < 8; k++) marks |= stencil[clamp(p + DIRS[k] * 8, 0, int2(width, height) - 1)].g;\r
    return (marks & 8) != 0;\r
}\r
// The pixel's light and count as they are to be: its own, or its longer-lived neighbours'.\r
[numthreads(8, 8, 1)]\r
void fill(uint3 id : SV_DispatchThreadID) {\r
    if (id.x >= width || id.y >= height) return;\r
    uint meta = counts[id.xy];\r
    // The pixel's own light is never written back (`back` writes only where the count changed, and then the\r
    // neighbours' mean), and its depth is read only where the count lets it take theirs.\r
    uint2 result = uint2(0, meta);\r
    uint c = meta & 15;\r
    float z = 0;\r
    [branch] if (meta < 64 && c + gap <= 15) z = abs(depth[id.xy]);\r
    // The shade was moved for this frame.\r
    if (cars != 0 && all(id.xy == 0)) shade.Store(now_half() + 72, 1);\r
    if (z > 0) {\r
        bool shaded = false;\r
        uint half_at = 0, tile = 1, across = 1;\r
        // (Not `height`: that is the picture's.)\r
        float ground = 0;\r
        if (cars != 0) {\r
            half_at = now_half();\r
            tile = max(shade.Load(half_at + 64), 1);\r
            across = shade.Load(half_at + 68);\r
            shaded = across != 0 && by_vehicle(half_at, id.xy, tile, across);\r
            if (shaded) {\r
                View v = view_at(half_at);\r
                ground = v.at.z + place_of(v, id.xy, z).z;\r
            }\r
        }\r
        int lived[32];\r
        int best = -1;\r
        float2 g = 0;\r
        bool plane = far != 0 && !(far == 2 && in_room(int2(id.xy))) && slope(int2(id.xy), int2(16, 0), z, g.x) && slope(int2(id.xy), int2(0, 16), z, g.y);\r
        float scale = plane ? far_scale(z) : 1.0;\r
        for (uint k = 0; k < 32; k++) {\r
            int2 off = int2(DIRS[k & 7] * (RINGS[k >> 3] * scale));\r
            int2 q = int2(id.xy) + off;\r
            lived[k] = -1;\r
            if (q.x < 0 || q.y < 0 || q.x >= (int)width || q.y >= (int)height) continue;\r
            uint mq = counts[q];\r
            float zq = abs(depth[q]);\r
            bool same = plane ? zq > 0 && abs(zq * (1.0 / z + dot(g, float2(off))) - 1.0) <= 0.03 : abs(zq - z) <= 0.08 * z;\r
            if (mq < 64 && same) { lived[k] = (int)(mq & 15); best = max(best, lived[k]); }\r
        }\r
        if (best >= (int)(c + gap)) {\r
            float3 sum = 0;\r
            float n = 0;\r
            for (uint j = 0; j < 32; j++) {\r
                if (lived[j] < best - 1) continue;\r
                int2 q = int2(id.xy) + int2(DIRS[j & 7] * (RINGS[j >> 3] * scale));\r
                float3 l = d5(light[q]);\r
                if (shaded) {\r
                    float open = open_at(half_at, q, tile, across, ground, z);\r
                    if (open < 0.5) continue;\r
                    l /= open;\r
                }\r
                sum += l;\r
                n += 1;\r
            }\r
            float3 mean = sum / max(n, 1) * (shaded ? open_at(half_at, id.xy, tile, across, ground, z) : 1);\r
            if (n > 0 && all(mean == mean) && all(mean < 1e30)) result = uint2(e5(mean), (meta & 0xF0u) | (uint)best);\r
        }\r
    }\r
    words.Store2((id.y * width + id.x) * 8, result);\r
}\r
// Written back where it changed.\r
[numthreads(8, 8, 1)]\r
void back(uint3 id : SV_DispatchThreadID) {\r
    if (id.x >= width || id.y >= height) return;\r
    uint2 result = words.Load2((id.y * width + id.x) * 8);\r
    if (result.y != counts[id.xy]) { light[id.xy] = result.x; counts[id.xy] = result.y; }\r
}\r
";

struct Fill {
    fill: ID3D12PipelineState,
    back: ID3D12PipelineState,
    moved: ID3D12PipelineState,
}

fn pipelines(device: &ID3D12Device, pass: &Pass) -> Option<&'static Fill> {
    static MADE: OnceLock<Option<Fill>> = OnceLock::new();
    MADE.get_or_init(|| {
        use windows::core::s;
        let made = || -> windows::core::Result<Fill> {
            let codes = crate::ours::codes(SOURCE, &[s!("fill"), s!("back"), s!("moved")], s!("cs_5_1"))?;
            let pso = |code: &[u8]| crate::pipeline::ours_compute(device, &pass.root, &pass.root_bytes, code);
            Ok(Fill { fill: pso(&codes[0])?, back: pso(&codes[1])?, moved: pso(&codes[2])? })
        };
        match made() {
            Ok(f) => Some(f),
            Err(e) => {
                tracing::warn!(%e, "screen probes: the history fill's pipelines were not made; no fill");
                None
            }
        }
    })
    .as_ref()
}

/// The pixels' results between the two dispatches: 8 bytes a pixel, remade when the picture grows.
static SCRATCH: Mutex<Option<(u64, ID3D12Resource)>> = Mutex::new(None);

fn kind(format: DXGI_FORMAT, typeless: DXGI_FORMAT, typed: DXGI_FORMAT) -> bool {
    format == typeless || format == typed
}

/// After a dispatch of a resolve ([`after_wanted`]): the fill, on its resolved diffuse light (t1+22), its
/// history counts (t1+17) and its depth (t1+16); whether anything was recorded (the caller then sets the
/// title's pipeline and roots again).
pub(crate) fn dispatched(list: &HostList, views: &Views) -> bool {
    let _light = crate::lighting::hold();
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let Some(fill) = pipelines(&host.device, pass) else { return false };
    let found = (|| Some((texture(views, 1, 22)?.1, texture(views, 1, 17)?.1, texture(views, 1, 16)?.1)))();
    let Some((light, counts, depth)) = found else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("screen probes: a resolve without its light, counts or depth at t1+22, t1+17 and t1+16; no history fill there"));
        return false;
    };
    // SAFETY: live resources.
    let (a, b, c) = unsafe { (light.texture.GetDesc(), counts.texture.GetDesc(), depth.texture.GetDesc()) };
    let alike = [&b, &c].iter().all(|d| d.Width == a.Width && d.Height == a.Height)
        && [&a, &b, &c].iter().all(|d| {
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.SampleDesc.Count == 1 && d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
        })
        && kind(a.Format, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT)
        && kind(b.Format, DXGI_FORMAT_R8_TYPELESS, DXGI_FORMAT_R8_UINT)
        && kind(c.Format, DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_FLOAT);
    if !alike {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(light = a.Format.0, counts = b.Format.0, depth = c.Format.0, width = a.Width, height = a.Height, "screen probes: a resolve's images are not the ones the history fill reads; no fill there")
        });
        return false;
    }
    let (width, height) = (a.Width as u32, a.Height);
    let bytes = u64::from(width) * u64::from(height) * 8;
    let scratch = {
        let mut s = SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
        if s.as_ref().is_none_or(|(len, _)| *len < bytes) {
            match buffer(&host.device, bytes) {
                Ok(b) => *s = Some((bytes, b)),
                Err(_) => return false,
            }
        }
        s.as_ref().map(|(_, b)| b.clone())
    };
    let Some(scratch) = scratch else { return false };
    // The scene's depth the trace of this frame read, for its stencil plane: the rooms the far reach leaves out.
    let rooms = far()
        .then(|| {
            let copy = sky::depth_noted()?;
            // SAFETY: a live resource.
            let d = unsafe { copy.texture.GetDesc() };
            let stencil = depth_views(d.Format)?.1?;
            (d.SampleDesc.Count == 1 && d.Width == a.Width && d.Height >= a.Height).then_some((copy, stencil))
        })
        .flatten();
    // The vehicles' shade this frame's trace wrote, and the frame before's.
    let cars = carshade::halves();
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return false };
    let (cpu, table) = pass.table(&host.device);
    let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
    crate::cardzones::own(list, "layer: screen probes, history fill");
    if let Some((copy, _)) = &rooms {
        crate::list::reads_kept(list, copy);
    }
    let l = &list.list();
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: an open list; slots of our heap; the resolve's images, which it has just written as unordered
    // access and the list holds; our heap, root signature, pipelines and buffer, live for the process or held.
    unsafe {
        host.device.CreateUnorderedAccessView(&light.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
        host.device.CreateUnorderedAccessView(&counts.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R8_UINT)), at(4));
        host.device.CreateUnorderedAccessView(&depth.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16_FLOAT)), at(8));
        if let Some((copy, stencil)) = &rooms {
            host.device.CreateShaderResourceView(&copy.texture, Some(&srv(*stencil, 1)), at(1));
        }
        let mut views = vec![(P_WORDS, scratch.GetGPUVirtualAddress())];
        if let Some((halves, _)) = &cars {
            views.push((P_MEANS, halves.GetGPUVirtualAddress()));
            list.keep(halves);
        }
        bind(l, pass, table, &views);
        if let Some((_, half)) = &cars {
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 5, [width, height, GAP, 0, *half].as_ptr().cast(), 0);
            l.SetPipelineState(&fill.moved);
            l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        }
    }
    for round in 0..ROUNDS {
        if round > 0 {
            barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        }
        // SAFETY: as above.
        unsafe {
            let constants = [width, height, GAP, if far() && round == 0 { 1 + u32::from(rooms.is_some()) } else { 0 }, cars.as_ref().map_or(0, |c| c.1)];
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 5, constants.as_ptr().cast(), 0);
            l.SetPipelineState(&fill.fill);
            l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
        }
        barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        // SAFETY: as above.
        unsafe {
            l.SetPipelineState(&fill.back);
            l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
        }
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    list.keep(&light.texture);
    list.keep(&counts.texture);
    list.keep(&depth.texture);
    list.keep(&scratch);
    if let Some((copy, _)) = &rooms {
        list.keep(&copy.texture);
    }
    list.keep(&pass.spare);
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| tracing::info!(width, height, rooms = rooms.is_some(), "screen probes: history fill recorded behind the resolve"));
    true
}
