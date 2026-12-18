//! Screen probes without their rays, on a host without ray queries
//! (`LARP_SCREEN_PROBES=title` keeps the title's programs).
//!
//! On such a host every probe ray misses. The ray programs cost about 5.7 ms
//! a frame at 1920x1088, most of it the activation of rays. Here they are
//! left out (`crate::pipeline::make`, by entry name: [`LEFT_OUT`]), and the
//! two filters that turned their results into the probes' state, the inject
//! and the spatial filter, are not run: our pass writes, at each of their
//! dispatches, every output a later program reads.
//!
//! | program | view | bytes a probe | value |
//! |---|---|---|---|
//! | inject | t1+10 | 2 | 63 (read by both final gathers) |
//! | inject | t1+11 | 2 | 0 (flags; the responsiveness filters ping-pong it) |
//! | inject | t1+12 | 4 | 0 (means before the filter) |
//! | spatial filter | t1+10 | 2 | flags: x the samples / 8 of a traced probe, y 0 |
//! | spatial filter | t1+11 | 4 | the probe's mean light, R9G9B9E5 |
//! | spatial filter | t1+12 | 1 | 16 (ages) |
//! | spatial filter | t1+13 | image | the probes' light, 8 x 8 texels a probe |
//!
//! The light (`LARP_SCREEN_PROBES_TRACE`, on unless 0; with it the ambient
//! fill behind the combine is not drawn, its measures of the light, which
//! the holds read, still are) is traced in screen
//! space: each texel's direction is marched against the scene's depth, and
//! a hit takes the colour the upscaler was given last frame at that pixel
//! (kept at half size, [`lit`]). A ray that leaves the screen or reaches no
//! surface takes, outside a room, the sky where the camera saw it in that
//! direction, else the mean of the sky seen; inside a room (stencil bit 3 at
//! the probe's pixel, as the title marks it), the sky where the ray crossed it
//! on screen (out through a window or a door), else the mean of the probe's hits.
//! Before the trace the probes are placed as the activation of rays did:
//! to each 32 x 32 tile with a probe up to three more, at the centres of its
//! 16 x 16 quarters that the tile's probes do not represent (another plane
//! or a normal more than about 25 degrees away).
//!
//! The title's units: the light is stored x 1 / k (the 16-byte buffer the
//! filter reads at t0+23: k, 1 / k, 8, 1 / 8); the upscaler's colour is in
//! the same unit (pre-exposure 1), scaled from last frame's k (t0+38) to
//! this frame's. Records: word 0 pixel x in bits 0-12, y in 13-25 (as the
//! title's gathers read them), flags in 26-31 (bit 31: traced); word 1 the linear view depth (negative: none);
//! word 2 the world normal's bytes (255 x (n / 2 + 1 / 2)), z up. The camera
//! (ActivateProbes' t1+1, 288 bytes): A and B at 8 (depth = A / (B + 1 - d)),
//! the ray basis's rows at 16, 28 and 40 (camera-relative world direction of
//! a pixel = R (ndc, 1)), the render size at 68.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use windows::core::Interface;

/// Entry names of the ray programs left out.
pub(crate) const LEFT_OUT: [&str; 6] = [
    "CS_ScreenProbes_ActivateRays",
    "CS_ScreenProbes_EvaluateRayRequests",
    "CS_ScreenProbes_GenerateRayBins",
    "CS_ScreenProbes_TraceRays",
    "CS_ScreenProbes_GenerateShaderBins",
    "CS_ScreenProbe_RayMiss",
];

/// `CS_ScreenProbes_ActivateProbes`: the scene's depth and the camera are taken at its dispatch.
const ACTIVATE: &str = "b538852f58c99307";
/// `CS_ScreenProbes_Inject`.
const INJECT: &str = "6bb493a39685ddcc";
/// `CS_ScreenProbes_RadianceSpatialFilter`.
const FILTER: &str = "8cb27ccf2d50c606";

/// The value the inject writes a probe of t1+10 (both final gathers read it).
const MISSED: u32 = 0x003f_003f;
/// A probe's age byte after the spatial filter.
const AGES: u32 = 0x1010_1010;
/// Probes in a row of tiles' first slots: the activation's base probes come first, then three more sets.
const SETS: u64 = 4;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static TRACED: AtomicU64 = AtomicU64::new(0);
static UNTRACED: AtomicU64 = AtomicU64::new(0);

/// Whether the probes' rays are left out and our pass writes for their filters.
pub(crate) fn fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let kept = std::env::var("LARP_SCREEN_PROBES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("title"));
        let on = !kept && !larp_shader::emit::host_ray_queries();
        if on {
            tracing::info!(
                trace = trace(),
                "screen probes: rays left out, our pass writes their filters' outputs (LARP_SCREEN_PROBES=title keeps them)"
            );
        }
        on
    })
}

/// Whether our pass traces the probes' light (`LARP_SCREEN_PROBES_TRACE=0`: the light is left at zero).
fn trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_SCREEN_PROBES_TRACE").is_ok_and(|v| v.trim() == "0"))
}

/// Whether the probes' light is traced: the ambient fill behind the combine is then not drawn (`crate::ambient`).
pub(crate) fn lights() -> bool {
    fast() && trace()
}

/// Whether a dispatch of `hash` is one our pass writes for.
pub(crate) fn replaced(hash: &str) -> bool {
    fast() && (hash == INJECT || hash == FILTER)
}

/// Whether the views of a dispatch of `hash` are wanted ([`noted`]).
pub(crate) fn watched(hash: &str) -> bool {
    fast() && trace() && hash == ACTIVATE
}

/// A buffer a dispatch binds: its host copy, title address and bytes.
#[derive(Clone)]
struct Words {
    shadow: Arc<crate::shadow::Shadow>,
    address: u64,
    len: u64,
}

impl Words {
    fn gpu(&self) -> u64 {
        self.shadow.gpu(self.address)
    }
}

type Views = [(&'static str, u8, u32, View)];

fn view(views: &Views, slot: u8, entry: u32) -> Option<&View> {
    views.iter().find(|v| v.1 == slot && v.2 == entry).map(|v| &v.3)
}

/// The buffer at `slot`/`entry`; `unordered`: only an unordered access view.
fn words(views: &Views, slot: u8, entry: u32, unordered: bool) -> Option<Words> {
    let view = view(views, slot, entry)?;
    if unordered && !matches!(view, View::Unordered(..) | View::Placed(true, ..)) {
        return None;
    }
    let (copy, address, len) = crate::descriptor::host::buffer_copy(view)?;
    let shadow: Arc<crate::shadow::Shadow> = (*copy).clone();
    Some(Words { shadow, address, len })
}

/// The texture of the view at `slot`/`entry`: the title's resource and its host copy.
fn texture(views: &Views, slot: u8, entry: u32) -> Option<(This, Arc<crate::resource::HostTexture>)> {
    let view = view(views, slot, entry)?;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    let resource = match view {
        View::Unordered(r, _, _) | View::Shader(r, _) => *r as This,
        _ => return None,
    };
    if crate::resource::buffer_bytes(resource).is_some() {
        return None;
    }
    Some((resource, crate::resource::host_copy_made(resource)?))
}

fn image(views: &Views, slot: u8, entry: u32) -> Option<Arc<crate::resource::HostTexture>> {
    let (_, texture) = texture(views, slot, entry)?;
    // SAFETY: a live resource.
    let d = unsafe { texture.texture.GetDesc() };
    let ok = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.DepthOrArraySize == 1
        && matches!(d.Format, DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_UINT)
        && d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0;
    ok.then_some(texture)
}

/// What ActivateProbes' dispatch bound: the scene's depth and the camera. The filter after it in
/// the same stream takes it once; a present can land between the two, so they are not matched by frame.
struct Seen {
    depth: This,
    depth_copy: Arc<crate::resource::HostTexture>,
    camera: Words,
    /// The probe records as ActivateProbes writes them (its unordered view, t1+5), which the later programs read.
    records: Words,
}

// SAFETY: `This` is a title object's address, only compared and handed to the layer's lookups.
unsafe impl Send for Seen {}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// A dispatch of ActivateProbes ([`watched`]) with the views of its tables.
pub(crate) fn noted(views: &Views) {
    let depth = texture(views, 0, 58);
    let camera = words(views, 1, 1, false).filter(|w| w.len >= 96);
    let records = words(views, 1, 5, true);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    *seen = match (depth, camera, records) {
        (Some((depth, depth_copy)), Some(camera), Some(records)) => {
            Some(Seen { depth, depth_copy, camera, records })
        }
        _ => None,
    };
}

/// What one dispatch writes: buffers with a value, an image cleared, and for the filter the trace.
struct Plan {
    fills: Vec<(Words, u32)>,
    clear: Option<Arc<crate::resource::HostTexture>>,
    probes: u64,
    trace: Option<Trace>,
}

/// The trace's inputs and outputs.
struct Trace {
    records: Words,
    k_now: Words,
    k_before: Words,
    means: Words,
    flags: Words,
    camera: Words,
    depth: This,
    depth_copy: Arc<crate::resource::HostTexture>,
}

/// The plan for a dispatch of `hash` with `views`, or why there is none.
fn plan(hash: &str, views: &Views) -> Result<Plan, String> {
    let need = |entry: u32| words(views, 1, entry, true).ok_or_else(|| format!("no buffer at t1+{entry}"));
    let (a, b, c) = (need(10)?, need(11)?, need(12)?);
    let probes = a.len / 2;
    let (per_b, per_c, value_c) = if hash == INJECT { (2, 4, 0) } else { (4, 1, AGES) };
    let lens = [a.len, b.len, c.len];
    if probes == 0 || b.len != per_b * probes || c.len != per_c * probes || lens.iter().any(|l| l % 4 != 0) {
        return Err(format!("t1+10..12 hold {lens:?} bytes, not {probes} probes' 2, {per_b} and {per_c}"));
    }
    let value_a = if hash == INJECT { MISSED } else { 0 };
    let clear = if hash == FILTER { Some(image(views, 1, 13).ok_or("no 32-bit image at t1+13")?) } else { None };
    let trace = if hash == FILTER && trace() { traced(views, probes, &a, &b) } else { None };
    Ok(Plan { fills: vec![(a, value_a), (b, 0), (c, value_c)], clear, probes, trace })
}

/// The trace for the filter's dispatch, if the ActivateProbes before it was seen and every input is bound.
fn traced(views: &Views, probes: u64, flags: &Words, means: &Words) -> Option<Trace> {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    // The records the later programs read (Responsiveness, the radiance mips, both gathers: the activation's
    // unordered view, as recorded); the filter's own t1+4 is the pair's other buffer on some frames.
    let records = seen.records.clone();
    if records.len != probes * 12 {
        return None;
    }
    let k_now = words(views, 0, 23, false).filter(|w| w.len >= 16)?;
    let k_before = words(views, 0, 38, false).filter(|w| w.len >= 16)?;
    if probes % SETS != 0 {
        return None;
    }
    Some(Trace {
        records,
        k_now,
        k_before,
        means: means.clone(),
        flags: flags.clone(),
        camera: seen.camera.clone(),
        depth: seen.depth,
        depth_copy: seen.depth_copy.clone(),
    })
}

/// A dispatch of `hash` (one [`replaced`] answers for) with the views of its
/// tables: writes what it would have written and answers true, or answers
/// false and the title's program runs.
pub(crate) fn dispatched(list: &HostList, state: &mut crate::draw::State, hash: &str, views: &Views) -> bool {
    let plan = match plan(hash, views) {
        Ok(plan) => plan,
        Err(why) => {
            if REFUSED.fetch_add(1, Relaxed) < 4 {
                tracing::warn!(hash, why, "screen probes: our pass not run, the title's filter is (LARP_SCREEN_PROBES=title keeps them)");
            }
            return false;
        }
    };
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    if TAKEN.fetch_add(1, Relaxed) < 2 {
        tracing::info!(hash, probes = plan.probes, "screen probes: our pass writes the filter's outputs");
    }
    if hash == FILTER && trace() {
        let n = if plan.trace.is_some() { TRACED.fetch_add(1, Relaxed) } else { UNTRACED.fetch_add(1, Relaxed) };
        if plan.trace.is_none() && (n + 1).is_power_of_two() {
            tracing::info!(missed = n + 1, traced = TRACED.load(Relaxed), "screen probes: a filter without a trace (its probes left at zero)");
        }
        if n == 0 {
            tracing::info!(
                traced = plan.trace.is_some(),
                "screen probes: the probes' light traced in screen space (or left at zero: this frame's depth or \
                 camera was not seen)"
            );
        }
    }
    record(list, &host.device, pass, &plan);
    state.after_foreign(list);
    true
}

/// Our root signature, pipelines and views.
struct Pass {
    root: ID3D12RootSignature,
    fill: ID3D12PipelineState,
    clear: ID3D12PipelineState,
    lit: ID3D12PipelineState,
    sky: ID3D12PipelineState,
    place: ID3D12PipelineState,
    trace: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    /// A buffer of ours for the root views a pipeline does not use.
    spare: ID3D12Resource,
    /// The mean colour of the sky seen (three floats, then a count), carried from frame to frame.
    sky_mean: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// Last frame's lit colour at half size, ours: RGBA16F, always in the unordered access layout.
struct History {
    texture: ID3D12Resource,
    width: u32,
    height: u32,
    /// The frame it was last written in.
    frame: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for History {}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

/// Views a pass takes from our heap: t0 depth, t1 stencil, t5 colour, u1 image, u2 history.
const TABLE: u32 = 5;
/// Passes' views in our heap, used as a ring.
const SLOTS: u32 = 64;
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Root parameters: 0 constants, 1 table, then root views.
const P_CONSTANTS: u32 = 0;
const P_TABLE: u32 = 1;
const P_WORDS: u32 = 2; // u0
const P_CAMERA: u32 = 3; // t2
const P_K_NOW: u32 = 4; // t3
const P_K_BEFORE: u32 = 5; // t4
const P_RECORDS: u32 = 6; // u3
const P_MEANS: u32 = 7; // u4
const P_FLAGS: u32 = 8; // u5
const P_SKY: u32 = 9; // u6
const CONSTANTS: u32 = 16;

const SOURCE: &str = r"
cbuffer C : register(b0) {
    uint value; uint count; uint width; uint height;
    uint probes; uint tiles; uint have_history; uint has_stencil;
    uint steps; float reach; uint history_w; uint history_h;
    uint stencil_bits; uint exit_frame; uint exit_cap; uint pad2;
};
RWByteAddressBuffer words : register(u0);
RWTexture2D<uint> image : register(u1);
RWTexture2D<float4> history : register(u2);
RWByteAddressBuffer records : register(u3);
RWByteAddressBuffer means : register(u4);
RWByteAddressBuffer flags : register(u5);
RWByteAddressBuffer sky : register(u6);
Texture2D<float> depth : register(t0);
Texture2D<uint2> stencil : register(t1);
ByteAddressBuffer camera : register(t2);
ByteAddressBuffer k_now : register(t3);
ByteAddressBuffer k_before : register(t4);
Texture2D<float4> colour : register(t5);

[numthreads(64, 1, 1)]
void fill(uint3 id : SV_DispatchThreadID)
{
    if (id.x < count) words.Store(id.x * 4, value);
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
    history[id.xy] = float4(n > 0 ? sum / n : 0, 1);
}

// The camera (ActivateProbes' t1+1).
float lin_depth(float d) {
    float a = asfloat(camera.Load(8)), b = asfloat(camera.Load(12));
    return a / (b + 1 - d);
}
float2 render_size() { return float2(asfloat(camera.Load(68)), asfloat(camera.Load(72))); }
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
groupshared float4 sky_sum[256];
[numthreads(256, 1, 1)]
void sky_mean(uint3 tid : SV_GroupThreadID)
{
    float4 s = 0;
    if (have_history != 0) {
        for (uint k = 0; k < 16; k++) {
            uint i = tid.x * 16 + k;
            uint2 h = uint2((i % 64) * history_w / 64 + 2, (i / 64) * history_h / 64 + 2);
            if (h.x < history_w && h.y < history_h && depth[min(h * 2, uint2(width - 1, height - 1))] == 0) {
                s += float4(history[h].rgb, 1);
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
    if (tid.x == 0 && sky_sum[0].w >= 8 && k > 0 && k < 1e20) {
        float4 old = asfloat(sky.Load4(0));
        float3 now = sky_sum[0].rgb / sky_sum[0].w * k;
        float3 kept = old.w > 0 && all(old.rgb == old.rgb) ? lerp(old.rgb, now, 0.2) : now;
        sky.Store4(0, asuint(float4(kept, 1)));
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
// traced; up to three more (slots t + tiles x k) at the centres of the tile's quarters no probe of it represents.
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
    uint across = (uint(size.x) + 31) / 32;
    uint2 tile = uint2(t % across, t / across);
    float3 ps[4];
    float3 ns[4];
    ps[0] = position(r, float2(b.x & 0x1fff, (b.x >> 13) & 0x1fff), zb, size);
    ns[0] = unpack_normal(b.z);
    uint have = 1;
    for (uint k = 0; k < 4 && have < 4; k++) {
        int2 c = int2(tile * 32 + uint2(8 + (k & 1) * 16, 8 + (k >> 1) * 16));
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
float3 texel_direction(uint2 t, float3 n) {
    float u = (t.x + 0.5) * 0.25 - 1, v = (t.y + 0.5) * 0.25 - 1;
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

// The producer's float -> R9G9B9E5 (the filter's store: clamp to 65408, a shared exponent by adding a power of two).
uint e5(float3 c) {
    c = clamp(c, 0, 65408.0);
    float m = max(max(c.x, c.y), max(c.z, asfloat(0x37800000)));
    uint e = (asuint(m) + 0x07804000u) & 0x7f800000u;
    float ef = asfloat(e);
    return (asuint(c.z + ef) << 18) | ((e << 4) + 0x10000000u) | (asuint(c.y + ef) << 9) | (asuint(c.x + ef) & 0x1ffu);
}

groupshared float4 hits[64];
groupshared float2 logs[64];
groupshared float4 lights[64];

// The farthest surface within 32 pixels of a sky pixel, along the four axes (0: none, all sky).
float frame_depth(int2 at, int2 hi) {
    float far = 0;
    const int2 axes[4] = { int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1) };
    const int steps_out[3] = { 4, 12, 32 };
    [unroll] for (uint a = 0; a < 4; a++) {
        [unroll] for (uint k = 0; k < 3; k++) {
            float d = depth[clamp(at + axes[a] * steps_out[k], 0, hi)];
            if (d > 0) { far = max(far, lin_depth(d)); break; }
        }
    }
    return far;
}

// A group a probe slot, a thread a texel: the ray along the texel's direction marched against the depth.
[numthreads(8, 8, 1)]
void trace(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID, uint gi : SV_GroupIndex)
{
    // No return before the group's barriers: an inactive probe's threads march nothing and write nothing.
    uint p = gid.x;
    uint3 w = p < probes ? records.Load3(p * 12) : uint3(0, asuint(-1.0), 0);
    float z = asfloat(w.y);
    bool active = z >= 0;
    float2 size = render_size();
    float3x3 r = basis();
    float3x3 inv = inverse3(r);
    int2 pixel = int2(w.x & 0x1fff, (w.x >> 13) & 0x1fff);
    float3 n = unpack_normal(w.z);
    float3 dir = texel_direction(tid.xy, n);
    float3 origin = position(r, pixel, z, size) + n * (0.02 + 0.004 * z);
    float scale = asfloat(k_before.Load(0)) * asfloat(k_now.Load(4));
    scale = (scale > 0.25 && scale < 4) ? scale : 1;
    float2 hsize = float2(history_w, history_h);
    bool hit = false;
    float3 light = 0;
    int2 hi = int2(size) - 1;
    float last = 0;
    // The sky pixel the ray last crossed on screen (an opening it left through), and whether it crossed one.
    int2 sky_at = 0;
    bool sky_crossed = false;
    for (uint i = 1; i <= (active ? steps : 0); i++) {
        float f = float(i) / steps;
        float t = reach * f * f + 0.03;
        float3 q = project(inv, origin + dir * t, size);
        if (q.z <= 0.05 || any(q.xy < 0) || any(q.xy > size - 1)) break;
        float d = depth[int2(q.xy)];
        if (d <= 0) {
            // Over an opening in the picture. The ray leaves through it only once it is as deep as the
            // opening's frame (the farthest surface beside it): before that it only passes in front of it.
            if (exit_frame == 0 || q.z >= 0.9 * frame_depth(int2(q.xy), hi)) { sky_at = int2(q.xy); sky_crossed = true; }
            last = t;
            continue;
        }
        float zs = lin_depth(d);
        float thick = max(0.15, (t - last) * 1.5 + 0.02 * zs);
        if (q.z > zs + 0.01 && q.z < zs + thick) {
            hit = true;
            if (have_history != 0) light = history[min(int2(q.xy * 0.5), int2(hsize) - 1)].rgb * scale;
            break;
        }
        last = t;
    }
    // Inside, a ray that left through an opening takes the daylight seen there.
    bool inside = has_stencil != 0 && (stencil[clamp(pixel, 0, hi)].g & stencil_bits) != 0;
    bool exited = active && !hit && inside && sky_crossed && have_history != 0;
    float3 daylight = exited ? history[min(sky_at / 2, int2(hsize) - 1)].rgb * scale : 0;
    bool capped_exit = exited && exit_cap != 0;
    // A hit far brighter than the probe's others (a lamp, the sun on a small surface: a speck once gathered) is
    // brought to 8 x the geometric mean of the probe's hits, by luminance. With exit_cap, the rays that left
    // through an opening count with the hits and are held the same way: a probe that saw an opening with a
    // few rays only no longer takes the full daylight on them.
    float lum = dot(hit ? light : daylight, float3(0.2126, 0.7152, 0.0722));
    logs[gi] = (hit || capped_exit) ? float2(log2(max(lum, 1e-4)), 1) : 0;
    GroupMemoryBarrierWithGroupSync();
    for (uint a = 32; a > 0; a >>= 1) {
        if (active && gi < a) logs[gi] += logs[gi + a];
        GroupMemoryBarrierWithGroupSync();
    }
    float cap = logs[0].y > 0 ? 8 * exp2(logs[0].x / logs[0].y) : 0;
    if (hit && lum > cap) light *= cap / lum;
    if (capped_exit && lum > cap) daylight *= cap / lum;
    hits[gi] = hit ? float4(light, 1) : 0;
    GroupMemoryBarrierWithGroupSync();
    for (uint b = 32; b > 0; b >>= 1) {
        if (active && gi < b) hits[gi] += hits[gi + b];
        GroupMemoryBarrierWithGroupSync();
    }
    float4 own = hits[0];
    float3 hit_mean = own.w > 0 ? own.rgb / own.w : 0;
    if (active && !hit) {
        float4 seen_sky = asfloat(sky.Load4(0));
        float inv_k = asfloat(k_now.Load(4));
        bool sky_ok = seen_sky.w > 0 && all(seen_sky.rgb == seen_sky.rgb) && inv_k > 0 && inv_k < 1e20;
        float3 sky_mean = sky_ok ? seen_sky.rgb * inv_k : 0;
        if (exited) {
            // Out through a window or a door to the sky seen there: daylight comes in.
            light = daylight;
        } else if (inside) {
            light = hit_mean;
        } else if (dir.z > -0.05) {
            light = sky_mean;
            float3 far = project(inv, dir, size);
            if (have_history != 0 && far.z > 0 && all(far.xy >= 0) && all(far.xy <= size - 1) && depth[int2(far.xy)] == 0) {
                light = history[min(int2(far.xy * 0.5), int2(hsize) - 1)].rgb * scale;
            }
        } else {
            light = own.w > 0 ? hit_mean : sky_mean * 0.25;
        }
    }
    if (active) image[uint2((p & 255) * 8 + tid.x, (p >> 8) * 8 + tid.y)] = e5(light);
    lights[gi] = float4(light, 1);
    GroupMemoryBarrierWithGroupSync();
    for (uint c = 32; c > 1; c >>= 1) {
        if (active && gi < c) lights[gi] += lights[gi + c];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0 && active) {
        float3 s = lights[0].rgb + lights[1].rgb;
        means.Store(p * 4, e5(s / 64));
        uint shift = (p & 1) * 16;
        uint old;
        flags.InterlockedOr((p / 2) * 4, 8u << shift, old);
    }
}
";

/// Whether a probe ray over an opening in the picture leaves through it only once it is as deep as
/// the opening's frame (on; `LARP_PROBE_EXIT_FRAME=0` leaves it out). Otherwise a ray passing in front
/// of a gap in curtains took the daylight beyond it, and the room showed white spots.
fn exit_frame() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PROBE_EXIT_FRAME").is_ok_and(|v| v.trim() == "0"))
}

/// Whether rays that leave through an opening are held to 8 x the geometric mean of the probe's
/// rays, as bright hits are (on; `LARP_PROBE_EXIT_CAP=0` leaves it out): a probe that caught an
/// opening with a few rays only took its full daylight on them, a spot on the wall.
fn exit_cap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_PROBE_EXIT_CAP").is_ok_and(|v| v.trim() == "0"))
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        Pass::new(device)
            .map_err(|e| tracing::error!("screen probes: our pass could not be made ({e}); the title's filters run"))
            .ok()
    })
    .as_ref()
}

fn root_view(kind: D3D12_ROOT_PARAMETER_TYPE, register: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: register, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn buffer(device: &ID3D12Device, bytes: u64) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the out pointer is ours.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        use windows::core::s;
        let range = |kind, register, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: register,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 2, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 5, 1, 2),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 2, 3),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 2),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 3),
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 4),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 3),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 4),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 5),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 6),
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let code = |entry| crate::host::compile(SOURCE, entry, s!("cs_5_1"));
        let codes = [code(s!("fill"))?, code(s!("clear"))?, code(s!("lit"))?, code(s!("sky_mean"))?, code(s!("place"))?, code(s!("trace"))?];
        // SAFETY: the descriptions point at live parameters, ranges and code;
        // the blob's bytes are used before it is dropped; plain creations
        // and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let made = |code: &[u8]| {
                device.CreateComputePipelineState::<ID3D12PipelineState>(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            };
            let [fill, clear, lit, sky, place, trace] = [
                made(&codes[0])?,
                made(&codes[1])?,
                made(&codes[2])?,
                made(&codes[3])?,
                made(&codes[4])?,
                made(&codes[5])?,
            ];
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SLOTS * TABLE,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let cpu = views.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu = views.GetGPUDescriptorHandleForHeapStart().ptr;
            let spare = buffer(device, 256)?;
            let sky_mean = buffer(device, 256)?;
            Ok(Pass { root, fill, clear, lit, sky, place, trace, views, cpu, gpu, step, spare, sky_mean })
        }
    }

    /// The next table's slots, each made a null view of its kind.
    fn table(&self, device: &ID3D12Device) -> (usize, u64) {
        let slot = (NEXT.fetch_add(1, Relaxed) % u64::from(SLOTS)) as u32 * TABLE;
        let cpu = self.cpu + (slot * self.step) as usize;
        let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * self.step) as usize };
        // SAFETY: slots of our heap; null views.
        unsafe {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&srv(DXGI_FORMAT_R16G16B16A16_FLOAT, 0)), at(2));
            device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
            device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)),
                at(4),
            );
        }
        (cpu, self.gpu + u64::from(slot * self.step))
    }
}

fn srv(format: DXGI_FORMAT, plane: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: plane, ResourceMinLODClamp: 0.0 },
        },
    }
}

fn uav(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    }
}

/// The views of a depth texture of `format`: its depth as floats, and its stencil plane if it has one.
fn depth_views(format: DXGI_FORMAT) -> Option<(DXGI_FORMAT, Option<DXGI_FORMAT>)> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            Some((DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)))
        }
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => Some((DXGI_FORMAT_R32_FLOAT, None)),
        _ => None,
    }
}

/// A readable format of the upscaler's colour.
fn colour_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R11G11B10_FLOAT => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        _ => None,
    }
}

fn global(before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC) -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    }
}

fn barrier(list7: &ID3D12GraphicsCommandList7, before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC) {
    let g = global(before, after);
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &g } };
    // SAFETY: an open list; a group pointing at a live barrier.
    unsafe { list7.Barrier(&[group]) };
}

/// Binds our heap and root signature and sets every root view: `views` by parameter, the spare buffer elsewhere.
///
/// # Safety
/// An open list; live buffers.
unsafe fn bind(l: &ID3D12GraphicsCommandList, pass: &Pass, table: u64, views: &[(u32, u64)]) {
    // SAFETY: as the function's.
    unsafe {
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRootDescriptorTable(P_TABLE, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table });
        let spare = pass.spare.GetGPUVirtualAddress();
        for p in P_WORDS..=P_SKY {
            let at = views.iter().find(|v| v.0 == p).map_or(spare, |v| v.1);
            if matches!(p, P_CAMERA | P_K_NOW | P_K_BEFORE) {
                l.SetComputeRootShaderResourceView(p, at);
            } else {
                l.SetComputeRootUnorderedAccessView(p, at);
            }
        }
    }
}

/// Records `plan` into `list`, between global barriers.
fn record(list: &HostList, device: &ID3D12Device, pass: &Pass, plan: &Plan) {
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return };
    let (cpu, table) = pass.table(device);
    let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
    crate::cardzones::own(list, "layer: screen probes written");
    let l = &list.list();
    // The depth for the trace, readable by shaders.
    if let Some(t) = &plan.trace {
        crate::list::uses(list, t.depth, 0x40);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: an open list; slots of our heap; live buffers and textures the
    // list holds; our heap, root signature and pipelines, live for the
    // process.
    unsafe {
        if let Some(texture) = &plan.clear {
            device.CreateUnorderedAccessView(&texture.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
        }
        bind(l, pass, table, &[]);
        l.SetPipelineState(&pass.fill);
        for (words, value) in &plan.fills {
            let count = (words.len / 4) as u32;
            let constants = [*value, count, 0, 0];
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, constants.as_ptr().cast(), 0);
            l.SetComputeRootUnorderedAccessView(P_WORDS, words.gpu());
            l.Dispatch(count.div_ceil(64), 1, 1);
            list.hold_copy(&words.shadow);
        }
        if let Some(texture) = &plan.clear {
            let d = texture.texture.GetDesc();
            let (width, height) = (d.Width as u32, d.Height);
            let constants = [0u32, 0, width, height];
            l.SetPipelineState(&pass.clear);
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, constants.as_ptr().cast(), 0);
            l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.keep(&texture.texture);
        }
    }
    if let Some(t) = &plan.trace {
        barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        traced_pass(list, device, pass, &list7, t, plan.probes, table, at);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    list.keep(&pass.spare);
}

/// The placement and the trace, after the fills and the image's clear (the image's view is in the table's slot 3).
#[allow(clippy::too_many_arguments)]
fn traced_pass(
    list: &HostList,
    device: &ID3D12Device,
    pass: &Pass,
    list7: &ID3D12GraphicsCommandList7,
    t: &Trace,
    probes: u64,
    table: u64,
    at: impl Fn(u32) -> D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    // SAFETY: a live resource.
    let d = unsafe { t.depth_copy.texture.GetDesc() };
    let Some((depth_format, stencil_format)) = depth_views(d.Format) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(format = d.Format.0, "screen probes: the scene's depth is of a format not read; no trace"));
        return;
    };
    let (width, height) = (d.Width as u32, d.Height);
    let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let history = history.as_ref().filter(|h| h.width == width.div_ceil(2) && h.height == height.div_ceil(2));
    let have_history = history.is_some_and(|h| crate::queue::presented().saturating_sub(h.frame) <= 2);
    let (history_w, history_h) = history.map_or((0, 0), |h| (h.width, h.height));
    let tiles = (probes / SETS) as u32;
    let constants: [u32; CONSTANTS as usize] = [
        0,
        0,
        width,
        height,
        probes as u32,
        tiles,
        u32::from(have_history),
        u32::from(stencil_format.is_some()),
        STEPS,
        REACH.to_bits(),
        history_w,
        history_h,
        INTERIOR_BITS,
        u32::from(exit_frame()),
        u32::from(exit_cap()),
        0,
    ];
    // SAFETY: our live buffer.
    let sky = unsafe { pass.sky_mean.GetGPUVirtualAddress() };
    let views = [
        (P_CAMERA, t.camera.gpu()),
        (P_K_NOW, t.k_now.gpu()),
        (P_K_BEFORE, t.k_before.gpu()),
        (P_RECORDS, t.records.gpu()),
        (P_MEANS, t.means.gpu()),
        (P_FLAGS, t.flags.gpu()),
        (P_SKY, sky),
    ];
    // What the placement writes in the records reaches the title's readers after the list.
    t.records.shadow.gpu_writes(list, t.records.address, t.records.len);
    let l = &list.list();
    // SAFETY: an open list; slots of our heap; live buffers and textures the
    // list holds; our heap, root signature and pipelines.
    unsafe {
        device.CreateShaderResourceView(&t.depth_copy.texture, Some(&srv(depth_format, 0)), at(0));
        if let Some(stencil) = stencil_format {
            device.CreateShaderResourceView(&t.depth_copy.texture, Some(&srv(stencil, 1)), at(1));
        }
        if let Some(h) = history {
            device.CreateUnorderedAccessView(&h.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
            list.keep(&h.texture);
        }
        bind(l, pass, table, &views);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetPipelineState(&pass.sky);
        l.Dispatch(1, 1, 1);
        l.SetPipelineState(&pass.place);
        l.Dispatch(tiles.div_ceil(64), 1, 1);
    }
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: as above.
    unsafe {
        l.SetPipelineState(&pass.trace);
        l.Dispatch(probes as u32, 1, 1);
    }
    for w in [&t.camera, &t.k_now, &t.k_before, &t.records, &t.means, &t.flags] {
        list.hold_copy(&w.shadow);
    }
    list.keep(&t.depth_copy.texture);
    list.keep(&pass.sky_mean);
}

/// Steps of a ray, and how far it reaches in metres (the steps closer together near the probe).
const STEPS: u32 = 16;
const REACH: f32 = 6.0;
/// The stencil bit the title marks a pixel inside a room with.
const INTERIOR_BITS: u32 = 0x08;

/// The upscaler's colour this frame (`crate::dlss`, `crate::fsr`; the title's resource): kept at half size for
/// the next frame's trace.
pub(crate) fn lit(list: &HostList, state: &mut crate::draw::State, colour: This) {
    if !fast() || !trace() || colour.is_null() {
        return;
    }
    let Some(copy) = crate::resource::host_copy_made(colour) else { return };
    // SAFETY: a live resource.
    let d = unsafe { copy.texture.GetDesc() };
    let Some(format) = colour_view(d.Format).filter(|_| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(format = d.Format.0, "screen probes: the upscaler's colour is of a format not read; no bounce light"));
        return;
    };
    let Some(host) = crate::host::host() else { return };
    let Some(pass) = pass(&host.device) else { return };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return };
    let (width, height) = (d.Width as u32, d.Height);
    let (w, h) = (width.div_ceil(2), height.div_ceil(2));
    let mut kept = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if kept.as_ref().is_none_or(|k| k.width != w || k.height != h) {
        let Some(texture) = history_texture(&host.device, w, h) else { return };
        *kept = Some(History { texture, width: w, height: h, frame: 0 });
    }
    let Some(history) = kept.as_mut() else { return };
    crate::list::uses(list, colour, 0x40);
    let (cpu, table) = pass.table(&host.device);
    let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * pass.step) as usize };
    let mut constants = [0u32; CONSTANTS as usize];
    constants[2] = width;
    constants[3] = height;
    constants[10] = w;
    constants[11] = h;
    crate::cardzones::own(list, "layer: screen probes, the lit colour kept");
    let l = &list.list();
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    // SAFETY: an open list; slots of our heap; the title's live texture the
    // list holds and ours; our heap, root signature and pipeline.
    unsafe {
        host.device.CreateShaderResourceView(&copy.texture, Some(&srv(format, 0)), at(2));
        host.device.CreateUnorderedAccessView(&history.texture, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
        bind(l, pass, table, &[]);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetPipelineState(&pass.lit);
        l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
    }
    barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
    list.keep(&copy.texture);
    list.keep(&history.texture);
    list.keep(&pass.spare);
    history.frame = crate::queue::presented();
    state.after_foreign(list);
}

/// Our half-size colour, RGBA16F, made in the unordered access layout it stays in.
fn history_texture(device: &ID3D12Device, width: u32, height: u32) -> Option<ID3D12Resource> {
    let device: ID3D12Device10 = device.cast().ok()?;
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the out pointer is ours.
    let result = unsafe {
        device.CreateCommittedResource3(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            None,
            None::<&ID3D12ProtectedResourceSession>,
            None,
            &mut made,
        )
    };
    if let Err(e) = result {
        tracing::warn!(error = %e, "screen probes: the kept colour could not be made; no bounce light");
        return None;
    }
    made
}
