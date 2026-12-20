//! The light scorecard (`LARP_LIGHT_SCORE=1`, off when not set): once a second one log line with the quantities the
//! room's light is judged by, read from the title's own programs, so a look in the game gives numbers with no
//! capture. It hooks the title's programs only (not our probes' pass), so it reads the same with ray queries (the
//! title's traced light) as without (our lighting set):
//! - the lit scene: the first target of the tiled light's standard material (`TL_PS_PBR_MATERIAL_STANDARD`), read
//!   at the upscaler's dispatch, when the scene is lit whole;
//! - the final gather's diffuse light: t1+12 of `CS_FinalGather_1_1_1_0`, the second of the pair, which both write
//!   it, read after that dispatch;
//! - after `LightMixOutputCS_Scene_Emitters` (and, with the light store, after ours gives the adaptive emitters their
//!   W): the exposure texel it reads (t0+98, `PS_CalculateExposure`'s target),
//!   the 16-byte buffer of k (t0+21), its two sets of emitters (128-byte records at t1+2 and t1+4, their counts the
//!   two words of t1+3) and the tables it wrote for them (t1+6 and t1+5, 16 bytes an emitter, W in the fourth word).
//!
//! The two images are read at 64 x 36 points (luminance, Rec. 709 weights); the log says the medians of the left
//! third and of the whole. Each part is copied back at most once a second into one half of a readback buffer, and
//! that half is read two seconds later, before it is written again: no wait, no stall, nothing each frame.
//! Without the switch no program is watched and nothing is made, recorded or read back.

use super::*;

/// `TL_PS_PBR_MATERIAL_STANDARD`: its first target is the lit scene.
pub(crate) const LIT_PROGRAM: &str = "1cd9bc634417a981";
/// `CS_FinalGather_1_1_1_0` (the screen probes' module reads its G-buffer colour too).
const GATHER_LAST: &str = GATHER;

const ACROSS: u32 = 64;
const DOWN: u32 = 36;
const POINTS: u64 = (ACROSS * DOWN) as u64;
const RECORD: u64 = 128;
/// At most this many emitters of a set are read (the title's sets hold 14 and 55).
const MOST: u64 = 64;

// The parts, by bit.
const P_LIT: u32 = 1;
const P_GATHER: u32 = 2;
const P_EMITTERS: u32 = 4;
const ALL: u32 = 7;

// Where each part is in our buffer and in each half of the readback.
const AT_LIT: u64 = 0;
const AT_GATHER: u64 = AT_LIT + POINTS * 4;
const AT_EXPOSURE: u64 = AT_GATHER + POINTS * 4;
const AT_K: u64 = AT_EXPOSURE + 16;
const AT_COUNTS: u64 = AT_K + 16;
const AT_RECORDS: [u64; 2] = [AT_COUNTS + 16, AT_COUNTS + 16 + MOST * RECORD];
const AT_TABLES: [u64; 2] = [AT_RECORDS[1] + MOST * RECORD, AT_RECORDS[1] + MOST * RECORD + MOST * 16];
/// The light the light store gave each adaptive emitter (LARP_PROBE_WORLD_CACHE: `cache_emitters`), MOST floats a
/// set, from our probes' sky buffer.
const L_BYTES: u64 = 2 * MOST * 4;
const AT_L: u64 = AT_TABLES[1] + MOST * 16;
const BYTES: u64 = AT_L + L_BYTES;

/// Whether `value` turns the switch on.
fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_on(std::env::var("LARP_LIGHT_SCORE").ok().as_deref());
        if on {
            tracing::info!("light score: once a second, the lit scene, the final gather, the exposure, k and the adaptive emitters (LARP_LIGHT_SCORE)");
        }
        on
    })
}

/// Whether the score reads after a dispatch of `hash`, for `on`.
fn after_for(on: bool, hash: &str) -> bool {
    on && (hash == GATHER_LAST || hash == worldcache::EMITTERS)
}

/// Whether a dispatch of `hash` is read after it ([`dispatched`]).
pub(crate) fn after_wanted(hash: &str) -> bool {
    after_for(on(), hash)
}

/// The lit scene's texture, as the tiled light's draw last bound it (0: none seen).
static LIT_TARGET: AtomicU64 = AtomicU64::new(0);

/// A draw of the tiled light's standard material (the caller checks [`on`] and the program): its first target is
/// the lit scene.
pub(crate) fn drawn(target: Option<usize>) {
    if let Some(t) = target.filter(|t| *t != 0) {
        LIT_TARGET.store(t as u64, Relaxed);
    }
}

/// Our programs, heap, buffer and readback (made with the switch, once).
struct Score {
    root: ID3D12RootSignature,
    grid: ID3D12PipelineState,
    texel: ID3D12PipelineState,
    copy: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    out: ID3D12Resource,
    spare: ID3D12Resource,
    back: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Score {}
// SAFETY: as above.
unsafe impl Sync for Score {}

const SOURCE: &str = "cbuffer C : register(b0) { uint at; uint count; uint from; uint across; uint down; uint width; uint height; uint unused; };\r
Texture2D<float4> image : register(t0);\r
ByteAddressBuffer source : register(t1);\r
RWByteAddressBuffer out_words : register(u0);\r
// A point of a grid of across x down over the image: its luminance.\r
[numthreads(64, 1, 1)]\r
void grid(uint3 id : SV_DispatchThreadID)\r
{\r
    if (id.x >= across * down) return;\r
    float2 g = float2(id.x % across, id.x / across) + 0.5;\r
    uint2 p = min(uint2(g / float2(across, down) * float2(width, height)), uint2(width, height) - 1);\r
    float3 c = image.Load(int3(p, 0)).rgb;\r
    out_words.Store(at + id.x * 4, asuint(dot(c, float3(0.2126, 0.7152, 0.0722))));\r
}\r
// The image's first texel, whole.\r
[numthreads(1, 1, 1)]\r
void texel(uint3 id : SV_DispatchThreadID)\r
{\r
    out_words.Store4(at, asuint(image.Load(int3(0, 0, 0))));\r
}\r
// count words of the buffer from byte `from`.\r
[numthreads(64, 1, 1)]\r
void copy(uint3 id : SV_DispatchThreadID)\r
{\r
    if (id.x < count) out_words.Store(at + id.x * 4, source.Load(from + id.x * 4));\r
}\r
";

const P_C: u32 = 0;
const P_IMAGE: u32 = 1;
const P_SOURCE: u32 = 2;
const P_OUT: u32 = 3;
/// The heap's slots: the lit scene, the gather, the exposure, and a null view.
const SLOTS: u32 = 4;

impl Score {
    fn new(device: &ID3D12Device) -> windows::core::Result<Score> {
        use windows::core::s;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let params = [
            crate::host::root_param_constants(0, 8),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            root_view(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let codes = crate::ours::codes(SOURCE, &[s!("grid"), s!("texel"), s!("copy")], s!("cs_5_1"))?;
        // SAFETY: the descriptions point at live parameters, ranges and code; the blob's bytes are used before it
        // is dropped; plain creations and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let made = |code: &[u8]| crate::pipeline::ours_compute(device, &root, bytes, code);
            let (grid, texel, copy) = (made(&codes[0])?, made(&codes[1])?, made(&codes[2])?);
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SLOTS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let cpu = views.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu = views.GetGPUDescriptorHandleForHeapStart().ptr;
            device.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&srv(DXGI_FORMAT_R16G16B16A16_FLOAT, 0)),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + ((SLOTS - 1) * step) as usize },
            );
            let out = buffer(device, BYTES)?;
            let spare = buffer(device, 256)?;
            let back = readback(device, 2 * BYTES)?;
            Ok(Score { root, grid, texel, copy, views, cpu, gpu, step, out, spare, back })
        }
    }
}

fn readback(device: &ID3D12Device, bytes: u64) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the out pointer is ours.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

fn score(device: &ID3D12Device) -> Option<&'static Score> {
    static SCORE: OnceLock<Option<Score>> = OnceLock::new();
    SCORE
        .get_or_init(|| Score::new(device).map_err(|e| tracing::error!("light score: its programs could not be made ({e}); no score")).ok())
        .as_ref()
}

/// What the emitters' part copied: whether the exposure, k and the counts, and the bytes of each set's records and
/// tables.
#[derive(Clone, Copy, Default)]
struct Lens {
    exposure: bool,
    k: bool,
    counts: bool,
    records: [u64; 2],
    tables: [u64; 2],
    light: bool,
}

/// The second's parts: the half of the readback they go to, those still wanted and those taken, and what the
/// emitters' part copied; the half before, read when its turn comes again.
struct Clock {
    since: Option<std::time::Instant>,
    half: u64,
    wanted: u32,
    taken: [u32; 2],
    lens: [Lens; 2],
}

const NO_LENS: Lens = Lens { exposure: false, k: false, counts: false, records: [0; 2], tables: [0; 2], light: false };
static CLOCK: Mutex<Clock> = Mutex::new(Clock { since: None, half: 0, wanted: 0, taken: [0; 2], lens: [NO_LENS; 2] });

/// Whether part `bit` is to be recorded now, and into which half. A new second turns to the other half, read first:
/// its copies were recorded two seconds ago at the latest, one at the earliest.
fn take(score: &Score, bit: u32) -> Option<u64> {
    let mut c = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if c.since.is_none_or(|t| now.duration_since(t).as_secs_f32() >= 1.0) {
        let half = 1 - c.half;
        let h = half as usize;
        if c.taken[h] != 0 {
            said(score, half, c.taken[h], c.lens[h]);
        }
        c.since = Some(now);
        c.half = half;
        c.wanted = ALL;
        c.taken[h] = 0;
    }
    if c.wanted & bit == 0 {
        return None;
    }
    c.wanted &= !bit;
    let h = c.half as usize;
    c.taken[h] |= bit;
    Some(c.half)
}

/// Part `bit` recorded nothing after all.
fn untaken(half: u64, bit: u32) {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner()).taken[half as usize] &= !bit;
}

fn lens_of(half: u64, lens: Lens) {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner()).lens[half as usize] = lens;
}

/// A float view of a texture of `format` (the lit scene, the gather, the exposure), if it is one.
pub(super) fn float_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R11G11B10_FLOAT => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        _ => None,
    }
}

/// One job of ours: a grid or a texel of a title texture, or a copy of a title buffer's words, or of ours (from a
/// byte of it).
enum Job {
    Grid(This, u32, u64),
    Texel(This, u32, u64),
    Copy(Words, u64, u64),
    Ours(ID3D12Resource, u64, u64, u64),
}

/// Records `jobs` into `list` and the copy of `[at, at + bytes)` of our buffer into `half` of the readback;
/// whether anything was recorded.
fn record(list: &HostList, score: &Score, jobs: &[Job], spans: &[(u64, u64)], half: u64) -> bool {
    let Some(host) = crate::host::host() else { return false };
    let Ok(list7) = list.list().cast::<ID3D12GraphicsCommandList7>() else { return false };
    // The textures first: their state for a read, their views; a job whose texture is not a float one is left out.
    let mut ready = Vec::new();
    for job in jobs {
        match job {
            Job::Grid(t, slot, _) | Job::Texel(t, slot, _) => {
                let Some(copy) = crate::resource::host_copy_made(*t) else { continue };
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                let Some(format) = float_view(d.Format).filter(|_| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D) else { continue };
                crate::list::uses(list, *t, 0x40);
                // SAFETY: a slot of our heap; a live texture.
                unsafe {
                    host.device.CreateShaderResourceView(
                        &copy.texture,
                        Some(&srv(format, 0)),
                        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: score.cpu + (*slot * score.step) as usize },
                    );
                }
                list.keep(&copy.texture);
                ready.push((job, (d.Width as u32, d.Height)));
            }
            Job::Copy(w, _, _) => {
                list.hold_copy(&w.shadow);
                ready.push((job, (0, 0)));
            }
            Job::Ours(r, ..) => {
                list.keep(r);
                ready.push((job, (0, 0)));
            }
        }
    }
    if ready.is_empty() {
        return false;
    }
    crate::cardzones::own(list, "layer: light score");
    barrier(&list7, D3D12_BARRIER_SYNC_ALL_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    let l = &list.list();
    // SAFETY: an open list; our heap, root signature, pipelines and live buffers, which the list holds; the title's
    // buffers' host copies, held above.
    unsafe {
        l.SetDescriptorHeaps(&[Some(score.views.clone())]);
        l.SetComputeRootSignature(&score.root);
        l.SetComputeRootUnorderedAccessView(P_OUT, score.out.GetGPUVirtualAddress());
        for (job, (width, height)) in &ready {
            let table = |slot: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: score.gpu + u64::from(slot * score.step) };
            match job {
                Job::Grid(_, slot, at) | Job::Texel(_, slot, at) => {
                    let grid = matches!(job, Job::Grid(..));
                    let c = [*at as u32, 0, 0, ACROSS, DOWN, *width, *height, 0];
                    l.SetComputeRootDescriptorTable(P_IMAGE, table(*slot));
                    l.SetComputeRootShaderResourceView(P_SOURCE, score.spare.GetGPUVirtualAddress());
                    l.SetComputeRoot32BitConstants(P_C, 8, c.as_ptr().cast(), 0);
                    l.SetPipelineState(if grid { &score.grid } else { &score.texel });
                    l.Dispatch(if grid { (POINTS as u32).div_ceil(64) } else { 1 }, 1, 1);
                }
                Job::Copy(..) | Job::Ours(..) => {
                    let (source, from, at, bytes) = match job {
                        Job::Copy(w, at, bytes) => (w.gpu(), 0, *at, *bytes),
                        Job::Ours(r, from, at, bytes) => (r.GetGPUVirtualAddress(), *from as u32, *at, *bytes),
                        _ => continue,
                    };
                    let words = (bytes / 4) as u32;
                    let c = [at as u32, words, from, 0, 0, 0, 0, 0];
                    l.SetComputeRootDescriptorTable(P_IMAGE, table(SLOTS - 1));
                    l.SetComputeRootShaderResourceView(P_SOURCE, source);
                    l.SetComputeRoot32BitConstants(P_C, 8, c.as_ptr().cast(), 0);
                    l.SetPipelineState(&score.copy);
                    l.Dispatch(words.div_ceil(64), 1, 1);
                }
            }
        }
    }
    let group = |g: &D3D12_GLOBAL_BARRIER| D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: g } };
    let to_copy = D3D12_GLOBAL_BARRIER { AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE, ..global(D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COPY) };
    let back_again = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    };
    // SAFETY: an open list; our live buffers, which the list holds; groups pointing at live barriers.
    unsafe {
        list7.Barrier(&[group(&to_copy)]);
        for &(at, bytes) in spans {
            l.CopyBufferRegion(&score.back, half * BYTES + at, &score.out, at, bytes);
        }
        list7.Barrier(&[group(&back_again)]);
    }
    list.keep(&score.out);
    list.keep(&score.spare);
    list.keep(&score.back);
    true
}

/// After a dispatch of the final gather or the emitters ([`after_wanted`]): their part, if this second still wants
/// it; whether anything was recorded (the caller then sets the title's pipeline and roots again).
pub(crate) fn dispatched(list: &HostList, hash: &str, views: &Views) -> bool {
    let Some(host) = crate::host::host() else { return false };
    let Some(score) = score(&host.device) else { return false };
    let bit = if hash == GATHER_LAST { P_GATHER } else { P_EMITTERS };
    let Some(half) = take(score, bit) else { return false };
    let done = if bit == P_GATHER {
        match texture(views, 1, 12) {
            Some((t, _)) => record(list, score, &[Job::Grid(t, 1, AT_GATHER)], &[(AT_GATHER, POINTS * 4)], half),
            None => false,
        }
    } else {
        let mut jobs = Vec::new();
        let mut spans = Vec::new();
        let mut lens = Lens::default();
        if let Some((t, _)) = texture(views, 0, 98) {
            jobs.push(Job::Texel(t, 2, AT_EXPOSURE));
            spans.push((AT_EXPOSURE, 16));
            lens.exposure = true;
        }
        let mut words_of = |w: Option<Words>, at: u64, most: u64| -> u64 {
            let Some(w) = w else { return 0 };
            let bytes = (w.len.min(most) / 4) * 4;
            if bytes > 0 {
                jobs.push(Job::Copy(w, at, bytes));
                spans.push((at, bytes));
            }
            bytes
        };
        lens.k = words_of(words(views, 0, 21, false), AT_K, 16) >= 4;
        lens.counts = words_of(words(views, 1, 3, false), AT_COUNTS, 8) >= 8;
        lens.records[0] = words_of(words(views, 1, 2, false), AT_RECORDS[0], MOST * RECORD);
        lens.records[1] = words_of(words(views, 1, 4, false), AT_RECORDS[1], MOST * RECORD);
        lens.tables[0] = words_of(words(views, 1, 6, true), AT_TABLES[0], MOST * 16);
        lens.tables[1] = words_of(words(views, 1, 5, true), AT_TABLES[1], MOST * 16);
        // The light the store gave the adaptive emitters, written just before (`worldcache::emitters`).
        if worldcache::on()
            && let Some(pass) = pass(&host.device)
            && pass.cache.is_some()
        {
            jobs.push(Job::Ours(pass.sky_mean.clone(), worldcache::EMITTED_AT, AT_L, L_BYTES));
            spans.push((AT_L, L_BYTES));
            lens.light = true;
        }
        lens_of(half, lens);
        record(list, score, &jobs, &spans, half)
    };
    if !done {
        untaken(half, bit);
    }
    done
}

/// At the upscaler's dispatch: the lit scene's part, if this second still wants it.
pub(crate) fn upscaled(list: &HostList, state: &mut crate::draw::State) {
    if !on() {
        return;
    }
    let lit = LIT_TARGET.load(Relaxed);
    if lit == 0 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let Some(score) = score(&host.device) else { return };
    let Some(half) = take(score, P_LIT) else { return };
    if record(list, score, &[Job::Grid(lit as This, 0, AT_LIT)], &[(AT_LIT, POINTS * 4)], half) {
        state.after_foreign(list);
    } else {
        untaken(half, P_LIT);
    }
}

/// A median of the finite values (NaN: none).
fn median(mut v: Vec<f32>) -> f32 {
    v.retain(|x| x.is_finite());
    if v.is_empty() {
        return f32::NAN;
    }
    v.sort_by(f32::total_cmp);
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { 0.5 * (v[n / 2 - 1] + v[n / 2]) }
}

/// The medians of a grid's left third (the points whose centre is left of a third of the width) and of the whole.
fn medians(points: &[f32]) -> (f32, f32) {
    let left: Vec<f32> = points.iter().enumerate().filter(|(i, _)| (2 * (*i as u32 % ACROSS) + 1) * 3 < 2 * ACROSS).map(|(_, v)| *v).collect();
    (median(left), median(points.to_vec()))
}

/// An emitter of the adaptive path (mode bit 0x100 at +0x40): its set (0: t1+2, 1: t1+4), index, selector (+0x44,
/// -1: the direct cache form), base (+0x2c), its W after the pass (and, with the light store, after ours).
#[derive(Debug, PartialEq)]
struct Adaptive {
    set: usize,
    index: usize,
    selector: i32,
    base: f32,
    w: f32,
    /// The light the light store gave it (the scene's luminance at its curve's input; -1 outside, where the title's
    /// W stays), NaN without the store.
    light: f32,
}

fn adaptive(counts: [u32; 2], records: [&[u8]; 2], tables: [&[u8]; 2], light: &[u8]) -> Vec<Adaptive> {
    let word = |b: &[u8], at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
    let mut out = Vec::new();
    for set in 0..2 {
        let n = (counts[set] as usize).min(records[set].len() / RECORD as usize);
        for index in 0..n {
            let r = index * RECORD as usize;
            let Some(mode) = word(records[set], r + 0x40) else { continue };
            if mode & 0x100 == 0 {
                continue;
            }
            let selector = word(records[set], r + 0x44).unwrap_or(0) as i32;
            out.push(Adaptive {
                set,
                index,
                selector,
                base: f32::from_bits(word(records[set], r + 0x2c).unwrap_or(0)),
                w: word(tables[set], index * 16 + 12).map_or(f32::NAN, f32::from_bits),
                light: word(light, (set * MOST as usize + index) * 4).map_or(f32::NAN, f32::from_bits),
            });
        }
    }
    out
}

/// The line for `half` of the readback, its parts `taken`.
fn said(score: &Score, half: u64, taken: u32, lens: Lens) {
    let mut bytes = vec![0u8; BYTES as usize];
    // SAFETY: our readback buffer; this half's copies were recorded a second ago or more, and no copy into it is
    // recorded until this second's parts are taken, after this read.
    unsafe {
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: (half * BYTES) as usize, End: ((half + 1) * BYTES) as usize };
        if score.back.Map(0, Some(&range), Some(&mut data)).is_err() || data.is_null() {
            return;
        }
        std::ptr::copy_nonoverlapping(data.cast::<u8>().add((half * BYTES) as usize), bytes.as_mut_ptr(), bytes.len());
        score.back.Unmap(0, Some(&D3D12_RANGE::default()));
    }
    let floats = |at: u64, n: u64| -> Vec<f32> {
        bytes[at as usize..(at + n * 4) as usize].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    };
    let fmt = |v: f32| if v.is_finite() { format!("{v:.5}") } else { "-".to_owned() };
    let (lit_room, lit_all) = if taken & P_LIT != 0 { medians(&floats(AT_LIT, POINTS)) } else { (f32::NAN, f32::NAN) };
    let (gather_room, gather_all) = if taken & P_GATHER != 0 { medians(&floats(AT_GATHER, POINTS)) } else { (f32::NAN, f32::NAN) };
    let emitted = taken & P_EMITTERS != 0;
    let exposure = if emitted && lens.exposure { floats(AT_EXPOSURE, 4) } else { vec![f32::NAN; 4] };
    let k = if emitted && lens.k { floats(AT_K, 4) } else { vec![f32::NAN; 4] };
    let adaptive_text = if emitted && lens.counts {
        let counts = floats(AT_COUNTS, 2).iter().map(|f| f.to_bits()).collect::<Vec<u32>>();
        let span = |at: u64, n: u64| &bytes[at as usize..(at + n) as usize];
        let found = adaptive(
            [counts[0], counts[1]],
            [span(AT_RECORDS[0], lens.records[0]), span(AT_RECORDS[1], lens.records[1])],
            [span(AT_TABLES[0], lens.tables[0]), span(AT_TABLES[1], lens.tables[1])],
            span(AT_L, if lens.light { L_BYTES } else { 0 }),
        );
        if found.is_empty() {
            "none".to_owned()
        } else {
            found
                .iter()
                .map(|a| format!("{}{} sel {} base {} W {} L {}", if a.set == 0 { "a" } else { "b" }, a.index, a.selector, a.base, fmt(a.w), fmt(a.light)))
                .collect::<Vec<_>>()
                .join("; ")
        }
    } else {
        "-".to_owned()
    };
    tracing::info!(
        lit_room = %fmt(lit_room),
        lit_all = %fmt(lit_all),
        gather_room = %fmt(gather_room),
        gather_all = %fmt(gather_all),
        exposure = %fmt(exposure[0]),
        exposure_log2 = %fmt(exposure[1]),
        k = %fmt(k[0]),
        adaptive = %adaptive_text,
        "light score (LARP_LIGHT_SCORE): luminance medians of the lit scene and the final gather (left third, whole), \
         the exposure texel (x, y), k, and each adaptive emitter (set and index, selector, base, W, and the light the light store gave it, -1 outside, - without the store); reference, the \
         hotel room at 13:00 with ray tracing, phone up: lit room 0.0020, gather room 0.0087, exposure 0.0215, phone W 0.25246"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off (not set, empty, 0 or anything but 1): no dispatch is read after.
    #[test]
    fn off_reads_nothing() {
        for v in [None, Some(""), Some("0"), Some("2"), Some("on")] {
            assert!(!switch_on(v), "{v:?}");
        }
        assert!(switch_on(Some("1")) && switch_on(Some(" 1 ")));
        for hash in [GATHER_LAST, worldcache::EMITTERS, LIT_PROGRAM, ""] {
            assert!(!after_for(false, hash), "{hash} read while off");
        }
        assert!(after_for(true, GATHER_LAST) && after_for(true, worldcache::EMITTERS) && !after_for(true, LIT_PROGRAM));
        // The parts' places do not overlap and fit the buffer; the copies are of whole words at 16-byte places.
        let spans = [(AT_LIT, POINTS * 4), (AT_GATHER, POINTS * 4), (AT_EXPOSURE, 16), (AT_K, 16), (AT_COUNTS, 16)];
        for w in spans.windows(2) {
            assert_eq!(w[0].0 + w[0].1, w[1].0);
        }
        assert_eq!(AT_RECORDS[0], AT_COUNTS + 16);
        assert!(AT_L + L_BYTES == BYTES && AT_TABLES[1] + MOST * 16 == AT_L && [AT_RECORDS[0], AT_RECORDS[1], AT_TABLES[0], AT_TABLES[1], AT_L].iter().all(|a| a % 16 == 0));
        assert_eq!(L_BYTES, 2 * 256, "the store's emitters' light, 64 floats a set (`WC_EMITTED`)");
    }

    /// Our three programs compile.
    #[test]
    fn the_programs_compile() {
        use windows::core::s;
        for entry in [s!("grid"), s!("texel"), s!("copy")] {
            crate::host::compile(SOURCE, entry, s!("cs_5_1")).expect("the score's entry compiles");
        }
    }

    /// The medians: the left third is the first 21 of the 64 columns; NaNs are left out.
    #[test]
    fn medians_of_the_left_third_and_the_whole() {
        let mut points = vec![0f32; POINTS as usize];
        for (i, p) in points.iter_mut().enumerate() {
            *p = if (i as u32 % ACROSS) < 21 { 1.0 } else { 3.0 };
        }
        points[5] = f32::NAN;
        let (room, all) = medians(&points);
        assert_eq!(room, 1.0);
        assert_eq!(all, 3.0);
        assert!(median(vec![]).is_nan());
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), 2.5);
    }

    /// The adaptive emitters: the phone's record of the lab's dump (mode 0x320, selector -1, base 2750) is found
    /// with its W; the others (0x220, 0x086) are not; a set's count past its records is held to them.
    #[test]
    fn adaptive_emitters_read_from_their_records() {
        let mut a = vec![0u8; 8 * 128];
        let put = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        for (i, mode) in [0x086u32, 0x200, 0x200, 0x286, 0x220, 0x220, 0x320, 0x220].iter().enumerate() {
            put(&mut a, i * 128 + 0x40, *mode);
            put(&mut a, i * 128 + 0x44, u32::MAX);
            put(&mut a, i * 128 + 0x2c, 2750.0f32.to_bits());
        }
        let mut table = vec![0u8; 8 * 16];
        put(&mut table, 6 * 16 + 12, 0.25246f32.to_bits());
        let found = adaptive([8, 3], [&a, &[]], [&table, &[]], &[]);
        assert_eq!(found.len(), 1);
        assert!(found[0].set == 0 && found[0].index == 6 && found[0].selector == -1 && found[0].base == 2750.0 && found[0].w == 0.25246 && found[0].light.is_nan());
        assert!(adaptive([100, 0], [&a[..256], &[]], [&table, &[]], &[]).is_empty());
        // With the store: the light at the emitter's index of its set.
        let mut light = vec![0u8; L_BYTES as usize];
        light[24..28].copy_from_slice(&2.08f32.to_le_bytes());
        let found = adaptive([8, 0], [&a, &[]], [&table, &[]], &light);
        assert_eq!(found[0].light, 2.08, "{found:?}");
    }
}
