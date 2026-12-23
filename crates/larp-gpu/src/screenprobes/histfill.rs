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

pub(super) const SOURCE: &str = "cbuffer C : register(b0) { uint width; uint height; uint gap; uint far; };\r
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
    float z = meta < 64 && c + gap <= 15 ? abs(depth[id.xy]) : 0;\r
    if (z > 0) {\r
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
                if (lived[j] >= best - 1) { sum += d5(light[int2(id.xy) + int2(DIRS[j & 7] * (RINGS[j >> 3] * scale))]); n += 1; }\r
            }\r
            float3 mean = sum / n;\r
            if (all(mean == mean) && all(mean < 1e30)) result = uint2(e5(mean), (meta & 0xF0u) | (uint)best);\r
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
}

fn pipelines(device: &ID3D12Device, pass: &Pass) -> Option<&'static Fill> {
    static MADE: OnceLock<Option<Fill>> = OnceLock::new();
    MADE.get_or_init(|| {
        use windows::core::s;
        let made = || -> windows::core::Result<Fill> {
            let codes = crate::ours::codes(SOURCE, &[s!("fill"), s!("back")], s!("cs_5_1"))?;
            let pso = |code: &[u8]| crate::pipeline::ours_compute(device, &pass.root, &pass.root_bytes, code);
            Ok(Fill { fill: pso(&codes[0])?, back: pso(&codes[1])? })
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
        bind(l, pass, table, &[(P_WORDS, scratch.GetGPUVirtualAddress())]);
    }
    for round in 0..ROUNDS {
        if round > 0 {
            barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        }
        // SAFETY: as above.
        unsafe {
            let constants = [width, height, GAP, if far() && round == 0 { 1 + u32::from(rooms.is_some()) } else { 0 }];
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, constants.as_ptr().cast(), 0);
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
