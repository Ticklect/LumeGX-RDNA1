//! The display planes of a present, drawn into the window's back buffer.
//!
//! The title hands the display one or two planes with each present
//! (`frame_end`): its back buffer, and, where its video settings ask for a
//! user interface of its own size (its Series S preset does), a second
//! back buffer that its HUD phase draws the whole interface into: start
//! screen, menus, map, HUD (`pass_rphase_hud_postfx_q`; with one plane it
//! draws the interface into a target of its own and lays that over its
//! back buffer itself). Each plane covers the whole screen (the placement
//! it passes is the constant 0, 0, 1, 1) whatever its size, and the
//! console's display lays them over each other.
//!
//! Here the window's back buffer is the screen: every plane is drawn over
//! all of it, stretched if it is of another size, in the order the title
//! gives them, the first as it is and each later one blended over what is
//! there by its alpha. The blend takes the plane's colours as already
//! weighted by its alpha (one, one minus alpha): that is what blending
//! interface elements into a cleared target leaves in it.
//!
//! Not read in the title: the blend its own one-plane path uses for the
//! same picture, and the order under an HDR output mode, where `frame_end`
//! gives the interface first (the layer reports no such mode).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float exposure_mul;
    float paper_white_nits;
    uint flags;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float4 texel(Corner c) : SV_Target {
    float4 col = plane.Sample(stretch, c.uv);
    // flags & 2: SDR UI plane over HDR10 PQ back buffer
    if ((flags & 2u) != 0u) {
        float3 lin709 = pow(saturate(col.rgb), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits);
        return col;
    }
    if (exposure_mul != 1.0) {
        if ((flags & 1u) != 0u) {
            col.rgb = linear_to_pq(pq_to_linear(col.rgb) * exposure_mul);
        } else {
            float3 lin = pow(max(col.rgb, 0.0), 2.2) * exposure_mul;
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
    }
    return col;
}
"#;

/// The fused composite ([`record_fused`]): the first plane and the first
/// plane over it in one draw, where [`record`] would draw the first
/// (stretched, exposure or letterbox) and then blend the second over the
/// back buffer it just wrote. One full-screen write of the back buffer and
/// its blend read-back are saved (at 3840x2160 in a 4-byte format, about
/// 66 MB of traffic a present; see [`traffic_bytes`]).
///
/// The shader replicates the two passes it replaces: the first plane's
/// texel (exposure/HDR as `blend = false`), rounded to the back buffer
/// format's stored precision exactly as the first pass's render-target
/// write rounded it ([`quant_kind`]), then the second plane's texel
/// (SDR-over-HDR conversion as `blend = true`) composited with the blend
/// unit's arithmetic, `src + dst * (1 - src.a)` for colour and alpha
/// alike. What cannot be proven without the card is that the blend unit's
/// rounding of that arithmetic matches the shader's to the last bit, so
/// the fused path is opt-in (`LARP_FUSED_PRESENT=1`) until a 1:1
/// screenshot diff on RDNA1 passes; the counters below itemise what it
/// would save either way. It is never used where the picture before the
/// interface is taken from the back buffer (XeSS frame generation's
/// HUD-less tag, `crate::host`): the fused draw writes the interface in.
const FUSED_SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
Texture2D<float4> over : register(t1);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float exposure_mul;
    float paper_white_nits;
    uint flags;
    uint quant;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
// The first plane's texel, as the unfused draw's `texel` with blend off.
float4 first_texel(float2 uv) {
    float4 col = plane.Sample(stretch, uv);
    if (exposure_mul != 1.0) {
        if ((flags & 1u) != 0u) {
            col.rgb = linear_to_pq(pq_to_linear(col.rgb) * exposure_mul);
        } else {
            float3 lin = pow(max(col.rgb, 0.0), 2.2) * exposure_mul;
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
    }
    return col;
}
// The plane over it, as the unfused draw's `texel` with blend on
// (exposure never applies to it).
float4 over_texel(float2 uv) {
    float4 col = over.Sample(stretch, uv);
    if ((flags & 2u) != 0u) {
        float3 lin709 = pow(saturate(col.rgb), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits);
    }
    return col;
}
// Rounded as a render-target write to the back buffer's format rounds:
// 1: 8-bit UNORM, 2: R10G10B10A2 UNORM, 3: FP16.
float4 stored(float4 col) {
    if (quant == 1u) {
        return round(saturate(col) * 255.0) / 255.0;
    }
    if (quant == 2u) {
        return float4(round(saturate(col.rgb) * 1023.0) / 1023.0, round(saturate(col.a) * 3.0) / 3.0);
    }
    if (quant == 3u) {
        return float4(f16tof32(f32tof16(col.r)), f16tof32(f32tof16(col.g)),
                      f16tof32(f32tof16(col.b)), f16tof32(f32tof16(col.a)));
    }
    return col;
}
float4 texel(Corner c) : SV_Target {
    float4 dst = stored(first_texel(c.uv));
    float4 src = over_texel(c.uv);
    // The blend unit's (ONE, INV_SRC_ALPHA), colour and alpha alike.
    return src + dst * (1.0 - src.a);
}
"#;

/// Whether the fused composite is asked for (`LARP_FUSED_PRESENT=1`;
/// [`FUSED_SOURCE`] for why it is not the default yet).
pub(crate) fn fused_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_FUSED_PRESENT").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"))
    })
}

/// How a back buffer of `format` stores a texel, for [`FUSED_SOURCE`]'s
/// `stored`; `None` where the fused draw must not stand in (the caller
/// falls back to the two draws). The swap chain's formats are exactly
/// these (`crate::host::swap_format`).
fn quant_kind(format: DXGI_FORMAT) -> Option<u32> {
    Some(match format.0 {
        // R8G8B8A8_UNORM, B8G8R8A8_UNORM.
        28 | 87 => 1,
        // R10G10B10A2_UNORM.
        24 => 2,
        // R16G16B16A16_FLOAT.
        10 => 3,
        _ => return None,
    })
}

/// Bytes a texel of a swap chain format takes (the traffic model's unit).
fn bytes_per_texel(format: DXGI_FORMAT) -> u64 {
    if format.0 == 10 { 8 } else { 4 }
}

/// How a present's picture reached the back buffer ([`count_present`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PresentPath {
    /// Copied whole, nothing over it.
    Copy,
    /// Copied whole, planes blended over it.
    CopyBlend,
    /// Drawn (stretched/exposure/letterbox), nothing over it.
    Draw,
    /// Drawn, planes blended over it: two full-screen passes.
    DrawBlend,
    /// Drawn and the first plane over it in the one fused draw; any
    /// further planes blended as usual.
    Fused,
}

const PATHS: usize = 5;

/// Modelled back-buffer traffic of one present, in bytes: every pass's
/// reads and writes at the planes' sizes in the back buffer's format.
/// A copy reads and writes the back buffer; a draw reads its plane and
/// writes the back buffer; a blend reads its plane and the back buffer
/// and writes it back. Cache and delta colour compression make the
/// card's real traffic less, by an amount only the card can say; the
/// model is for comparing paths and sizes, not a measurement.
fn traffic_bytes(path: PresentPath, scene: u64, over: &[u64], back: u64, bpp: u64) -> u64 {
    let blends: u64 = over.iter().map(|plane| plane + 2 * back).sum();
    let pixels = match path {
        PresentPath::Copy => 2 * back,
        PresentPath::CopyBlend => 2 * back + blends,
        PresentPath::Draw => scene + back,
        PresentPath::DrawBlend => scene + back + blends,
        PresentPath::Fused => {
            let rest: u64 = over.iter().skip(1).map(|plane| plane + 2 * back).sum();
            scene + over.first().copied().unwrap_or(0) + back + rest
        }
    };
    pixels * bpp
}

/// Since the last [`report`]: presents by path, and the modelled traffic
/// of the presents recorded and of the fused draw's saving (taken, or
/// left on the table where it was not asked for / could not stand in).
static PRESENT_PATHS: [AtomicU64; PATHS] = [const { AtomicU64::new(0) }; PATHS];
static PRESENT_TRAFFIC: AtomicU64 = AtomicU64::new(0);
static FUSED_SAVED: AtomicU64 = AtomicU64::new(0);
static FUSED_LEFT: AtomicU64 = AtomicU64::new(0);

/// A present was recorded by `path`: `scene` and `over` are its planes'
/// pixel counts, `back` the back buffer's, `format` the back buffer's.
pub(crate) fn count_present(path: PresentPath, scene: u64, over: &[u64], back: u64, format: DXGI_FORMAT) {
    PRESENT_PATHS[path as usize].fetch_add(1, Ordering::Relaxed);
    let bpp = bytes_per_texel(format);
    PRESENT_TRAFFIC.fetch_add(traffic_bytes(path, scene, over, back, bpp), Ordering::Relaxed);
    if path == PresentPath::DrawBlend {
        // What the fused draw would have saved on this present.
        let saved = traffic_bytes(path, scene, over, back, bpp)
            - traffic_bytes(PresentPath::Fused, scene, over, back, bpp);
        FUSED_LEFT.fetch_add(saved, Ordering::Relaxed);
    } else if path == PresentPath::Fused {
        let saved = traffic_bytes(PresentPath::DrawBlend, scene, over, back, bpp)
            - traffic_bytes(path, scene, over, back, bpp);
        FUSED_SAVED.fetch_add(saved, Ordering::Relaxed);
    }
}

/// The present paths' line, with the frame report: how the picture
/// reached the back buffer and the modelled traffic a frame, so a 4K
/// composite under a smaller output is itemised in every log instead of
/// hiding in the frame time. The card-time split itself is
/// `LARP_CARD_TIMES`' zones (`crate::cardzones::layer_mark`).
pub(crate) fn report(frames: f64) {
    let paths: [u64; PATHS] = std::array::from_fn(|i| PRESENT_PATHS[i].swap(0, Ordering::Relaxed));
    let traffic = PRESENT_TRAFFIC.swap(0, Ordering::Relaxed);
    let saved = FUSED_SAVED.swap(0, Ordering::Relaxed);
    let left = FUSED_LEFT.swap(0, Ordering::Relaxed);
    let presents: u64 = paths.iter().sum();
    if presents == 0 || frames <= 0.0 {
        return;
    }
    let per = |bytes: u64| bytes as f64 / 1e6 / frames;
    tracing::info!(
        "present composite: {:.2} presents a frame (copy {:.2}, copy+interface {:.2}, drawn {:.2}, \
         drawn+interface {:.2}, fused {:.2}); modelled back-buffer traffic {:.1} MB a frame; \
         fused draw saved {:.1} MB a frame, {:.1} MB a frame left (LARP_FUSED_PRESENT=1 takes it, \
         pending a 1:1 screenshot diff)",
        presents as f64 / frames,
        paths[0] as f64 / frames,
        paths[1] as f64 / frames,
        paths[2] as f64 / frames,
        paths[3] as f64 / frames,
        paths[4] as f64 / frames,
        per(traffic),
        per(saved),
        per(left),
    );
}

/// Live exposure offset in EV (`LARP_EXPOSURE`, -2.0 to +2.0, 0.0 = off), stored as f32 bits.
static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);

/// Sets the live exposure offset in EV (clamped to `-2.0..=2.0`, 0.0 = off).
pub fn ask_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Current exposure offset in EV.
pub fn exposure_ev() -> f32 {
    f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed))
}

/// Whether a non-zero exposure offset is currently active.
pub(crate) fn exposure_active() -> bool {
    exposure_ev().abs() > 1e-4
}

/// Status string for the F10 settings menu.
pub fn exposure_status() -> String {
    let ev = exposure_ev();
    if ev.abs() <= 1e-4 {
        String::new()
    } else {
        let sign_ev = format!("{ev:+.2}");
        let mul = format!("{:.2}", ev.exp2());
        larp_core::i18n::format("status.exposure_active", &[&sign_ev, &mul])
    }
}

/// Views of planes, in a heap of ours used as a ring: a view lasts until
/// its list has run, and a present records one for each plane it draws.
const VIEWS: u32 = 64;

/// Reserve two adjacent views from the shared cursor. No even alignment is
/// needed. Only skip the final slot if the pair would cross the heap end.
fn reserve_view_pair(next: &AtomicU32) -> u32 {
    let advance = |n: u32| if n % VIEWS == VIEWS - 1 { 3 } else { 2 };
    let old = next.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        Some(n.wrapping_add(advance(n)))
    }).expect("always updates");
    old.wrapping_add(advance(old) - 2) % VIEWS
}

/// What the planes are drawn with: the heap of their views, the root
/// signature, and a pipeline for each back buffer format, blending or not
/// (`None`: the host refused).
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, Option<ID3D12PipelineState>)>>,
    /// The fused draw's ([`FUSED_SOURCE`]): two plane views and a fourth
    /// constant, so a root signature of its own, and a pipeline for each
    /// back buffer format (it never blends).
    fused_root: Option<ID3D12RootSignature>,
    fused_made: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "present planes: nothing to draw them with, only the first is shown, if it has the window's size");
            None
        }
    })
    .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // A root signature of `views` plane views (t0..) and `constants`
        // 32-bit constants (b0), with the stretch sampler (s0): the one
        // plane draw's (1 view, 3 constants) and the fused draw's (2, 4).
        let root_signature = |views: u32, constants: u32| -> windows::core::Result<ID3D12RootSignature> {
            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: views,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
            };
            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: constants,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
                },
            ];
            let sampler = D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
                MaxLOD: f32::MAX,
                ShaderRegister: 0,
                RegisterSpace: 0,
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
                ..Default::default()
            };
            let desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            };
            // SAFETY: the description points at the live parameters, range
            // and sampler; the blob's bytes are used before it is dropped.
            unsafe {
                let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
                let blob = blob.ok_or_else(windows::core::Error::empty)?;
                let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                device.CreateRootSignature(0, bytes)
            }
        };
        let root = root_signature(1, 3)?;
        // An opt-in shader must not disable the stock present pass,
        // even if the driver refuses its extra root signature.
        let fused_root = fused_asked().then(|| root_signature(2, 4)).and_then(|r| match r {
            Ok(root) => Some(root),
            Err(error) => {
                tracing::warn!(%error, "present planes: no fused root signature; using the two draws");
                None
            }
        });
        // SAFETY: plain heap creation and queries.
        unsafe {
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
                fused_root,
                fused_made: Mutex::default(),
            })
        }
    }

    /// The pipeline that draws into a target of `format`, blending over it
    /// (`blend`) or not.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (format.0, blend)) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, SOURCE, &self.root, format, blend) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, blend, "present planes: no pipeline to draw one, it is not shown");
                None
            }
        };
        made.push((format.0, blend, pipeline.clone()));
        pipeline
    }

    /// The fused draw's pipeline for a target of `format` (never blends:
    /// the composite is in its shader).
    fn fused_pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut made = self.fused_made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pipeline)) = made.iter().find(|m| m.0 == format.0) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, FUSED_SOURCE, self.fused_root.as_ref()?, format, false) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, "present planes: no fused pipeline; the two draws stand");
                None
            }
        };
        made.push((format.0, pipeline.clone()));
        pipeline
    }

    fn make(
        &self,
        device: &ID3D12Device,
        source: &str,
        root: &ID3D12RootSignature,
        format: DXGI_FORMAT,
        blend: bool,
    ) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(source, s!("corner"), s!("vs_5_1"))?;
        let ps = crate::host::compile(source, s!("texel"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

/// Records into `list`, a list of the layer's own, the draw of `plane`
/// over all of `back`: `back` a render target of `size` and `format`,
/// `plane` readable by pixel shaders and viewed as `viewed`; blended over
/// what `back` holds (`blend`) or in place of it. The draw sets the list's
/// descriptor heap, root signature, pipeline, target, viewport, scissor
/// and topology and puts none of them back. False if nothing was drawn.
/// Computes an aspect-preserving viewport inside `buf` (`[buf_w, buf_h]`) for a window
/// client size `win` (`[win_w, win_h]`) so DWM's stretch onto 16:10 (`1920x1200`),
/// 21:9 (`3440x1440`), or 32:9 (`5120x1440`) monitors produces unstretched square pixels
/// with black letterbox/pillarbox bars (Issue #22). Returns `None` when the aspect ratio
/// already matches within 1% (all 16:9 monitors) or when `LARP_STRETCH=1` is set.
fn aspect_viewport_for(buf: [u32; 2], win: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || win[0] == 0 || win[1] == 0 {
        return None;
    }
    let buf_ar = buf[0] as f32 / buf[1] as f32;
    let win_ar = win[0] as f32 / win[1] as f32;
    if (win_ar - buf_ar).abs() / buf_ar < 0.01 {
        return None;
    }
    let (bw, bh) = (buf[0] as f32, buf[1] as f32);
    let (x, y, w, h) = if win_ar < buf_ar {
        // Taller monitor (e.g. 1920x1200 16:10): letterbox top & bottom.
        let h = bh * (win_ar / buf_ar);
        (0.0, (bh - h) * 0.5, bw, h)
    } else {
        // Wider monitor (e.g. 3440x1440 21:9, 5120x1440 32:9): pillarbox left & right.
        let w = bw * (buf_ar / win_ar);
        ((bw - w) * 0.5, 0.0, w, bh)
    };
    Some(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

pub(crate) fn aspect_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    static STRETCH: OnceLock<bool> = OnceLock::new();
    if *STRETCH.get_or_init(|| std::env::var("LARP_STRETCH").is_ok_and(|v| v.trim() == "1")) {
        return None;
    }
    let win = crate::host::shown_client_size()?;
    aspect_viewport_for(buf, win)
}

pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
) -> bool {
    let target = host.rtv(0, Some(back), None);
    record_to(host, list, target, size, format, plane, viewed, blend)
}

/// As [`record`], into a render target view the caller made of the back
/// buffer: for a list of another thread's (AMD's swap chain's present
/// callback, `crate::fsrfg`), which must not share the host's views.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_to(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    target: D3D12_CPU_DESCRIPTOR_HANDLE,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
) -> bool {
    let Some(pass) = pass(&host.device) else { return false };
    let Some(pipeline) = pass.pipeline(&host.device, format, blend) else { return false };
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS;
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    // SAFETY: an open list; a slot of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        let hdr = crate::hdr::hdr_active();
        let exposure_mul = if blend { 1.0f32 } else { exposure_ev().exp2() };
        let paper_white = crate::hdr::paper_white();
        let flags: u32 = if hdr && blend {
            2
        } else if hdr {
            1
        } else {
            0
        };
        let constants = [exposure_mul.to_bits(), paper_white.to_bits(), flags];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        let aspect = aspect_viewport(size);
        let vp = aspect.unwrap_or(D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        });
        if !blend && aspect.is_some() {
            list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
        }
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

/// Records into `list` the one fused draw of `plane` and the first plane
/// over it, `over`, into `back` ([`FUSED_SOURCE`]): what [`record`] of
/// `plane` unblended and then of `over` blended would leave there, in one
/// full-screen pass. `back` a render target of `size` and `format`, both
/// planes readable by pixel shaders and viewed as named. Sets the list's
/// state as [`record`] does. False if nothing was drawn (no pass, no
/// pipeline, or a format [`quant_kind`] does not cover): the caller then
/// records the two draws as before.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_fused(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    over: &ID3D12Resource,
    over_viewed: DXGI_FORMAT,
) -> bool {
    let Some(quant) = quant_kind(format) else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let Some(root) = pass.fused_root.as_ref() else { return false };
    let Some(pipeline) = pass.fused_pipeline(&host.device, format) else { return false };
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::info!(
            width = size[0],
            height = size[1],
            format = format.0,
            "present composite: fused scene+interface draw on (LARP_FUSED_PRESENT);              one full-screen pass in place of two"
        );
    }
    // Two neighbouring slots of the ring, for the descriptor table.
    let slot = reserve_view_pair(&pass.next);
    let view = |viewed: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    let target = host.rtv(0, Some(back), None);
    // SAFETY: an open list; slots of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view(viewed)), cpu(0));
        crate::shows::wrote(cpu(0), Some(plane), "as a fused pass's view of a plane");
        host.device.CreateShaderResourceView(over, Some(&view(over_viewed)), cpu(1));
        crate::shows::wrote(cpu(1), Some(over), "as a fused pass's view of the plane over it");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        let hdr = crate::hdr::hdr_active();
        // As the two draws set them: the first plane's exposure (and its
        // HDR flag), the over plane's SDR-over-HDR flag, never exposure.
        let flags: u32 = if hdr { 1 | 2 } else { 0 };
        let constants = [exposure_ev().exp2().to_bits(), crate::hdr::paper_white().to_bits(), flags, quant];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        let aspect = aspect_viewport(size);
        let vp = aspect.unwrap_or(D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        });
        if aspect.is_some() {
            list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
        }
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_viewport_matches_16_9_and_letterboxes_16_10_and_21_9() {
        assert!(aspect_viewport_for([3840, 2160], [1920, 1080]).is_none());
        assert!(aspect_viewport_for([3840, 2160], [2560, 1440]).is_none());
        // 1920x1200 (16:10): letterboxed vertically so displayed image is 1920x1080
        let vp = aspect_viewport_for([3840, 2160], [1920, 1200]).unwrap();
        assert_eq!(vp.TopLeftX, 0.0);
        assert!((vp.Height - 1944.0).abs() < 0.5);
        assert!((vp.TopLeftY - 108.0).abs() < 0.5);
        // 3440x1440 (21:9): pillarboxed horizontally so displayed image is 2560x1440
        let uw = aspect_viewport_for([3840, 2160], [3440, 1440]).unwrap();
        assert_eq!(uw.TopLeftY, 0.0);
        assert!((uw.Width - 2857.67).abs() < 1.0);
    }

    #[test]
    fn pair_reservation_cannot_overwrite_the_immediately_preceding_single() {
        for seed in [0, 1, VIEWS - 3, VIEWS - 2, VIEWS - 1, u32::MAX - 1, u32::MAX] {
            let next = AtomicU32::new(seed);
            let single = next.fetch_add(1, Ordering::Relaxed) % VIEWS;
            let pair = reserve_view_pair(&next);
            assert!(pair + 1 < VIEWS);
            assert!(single != pair && single != pair + 1);
            assert_eq!(next.load(Ordering::Relaxed) % VIEWS, (pair + 2) % VIEWS);
        }
    }

    #[test]
    fn fused_saves_one_back_buffer_write_and_read() {
        // 2560x1440 scene under a 3840x2160 interface, 4-byte format:
        // the saving is the back buffer written by the scene draw and
        // read back by the blend, whatever the planes' sizes.
        let scene = 2560 * 1440;
        let back = 3840 * 2160;
        let over = [back];
        let two = traffic_bytes(PresentPath::DrawBlend, scene, &over, back, 4);
        let fused = traffic_bytes(PresentPath::Fused, scene, &over, back, 4);
        assert_eq!(two - fused, 2 * back * 4);
        assert_eq!(two, (scene + 4 * back) * 4);
        assert_eq!(fused, (scene + 2 * back) * 4);
        // A second plane over it blends as before in both paths.
        let over = [back, back];
        assert_eq!(
            traffic_bytes(PresentPath::DrawBlend, scene, &over, back, 4)
                - traffic_bytes(PresentPath::Fused, scene, &over, back, 4),
            2 * back * 4
        );
        // Copy paths: the copy is read+write, each blend plane+2x back.
        assert_eq!(traffic_bytes(PresentPath::Copy, back, &[], back, 4), 2 * back * 4);
        assert_eq!(traffic_bytes(PresentPath::CopyBlend, back, &[back], back, 4), 5 * back * 4);
        assert_eq!(traffic_bytes(PresentPath::Draw, scene, &[], back, 8), (scene + back) * 8);
    }

    #[test]
    fn quant_kind_covers_exactly_the_swap_chain_formats() {
        // R8G8B8A8_UNORM, B8G8R8A8_UNORM, R10G10B10A2_UNORM,
        // R16G16B16A16_FLOAT: `crate::host::swap_format`'s outputs.
        assert_eq!(quant_kind(DXGI_FORMAT(28)), Some(1));
        assert_eq!(quant_kind(DXGI_FORMAT(87)), Some(1));
        assert_eq!(quant_kind(DXGI_FORMAT(24)), Some(2));
        assert_eq!(quant_kind(DXGI_FORMAT(10)), Some(3));
        assert_eq!(quant_kind(DXGI_FORMAT(0)), None);
        assert_eq!(bytes_per_texel(DXGI_FORMAT(10)), 8);
        assert_eq!(bytes_per_texel(DXGI_FORMAT(24)), 4);
    }
}
