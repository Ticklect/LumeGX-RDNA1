//! Whether what DLSS and FSR are given holds texels that are no numbers, or stand at their format's end: an upscaler
//! that blends such a texel into its history keeps it there, a black or coloured block that stays in the picture.
//! XeSS gets a cleaned copy (`crate::xess`); before the others get one, this counts, on the card, in one frame of
//! [`EVERY`] (`LARP_UPSCALER_CHECK=1`: as often as the last count is back, `0`: never). It changes nothing in the
//! picture; the log says what was found. (The question comes from the Ravana project.)

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{HostList, transition};
use crate::hostmem::Pool;

const EVERY: u64 = 64;

/// Per texture 16 bytes at `at` of the counts: texels with a channel that is no finite number, finite ones at 65,000
/// and over (a half float ends at 65,504, the 11-bit one at 65,024), and ones below zero.
const COUNT: &str = r"
cbuffer C : register(b0) { uint width; uint height; uint at; uint channels; };
Texture2D<float4> src : register(t0);
RWByteAddressBuffer counts : register(u0);
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    float4 v = src.Load(int3(id.xy, 0));
    bool4 used = channels > uint4(0u, 1u, 2u, 3u);
    bool4 odd = (asuint(v) & 0x7F800000u) == 0x7F800000u;
    if (any(odd && used)) { counts.InterlockedAdd(at, 1u); return; }
    if (any(abs(v) >= 65000.0 && used)) counts.InterlockedAdd(at + 4u, 1u);
    if (any(v < 0.0 && used)) counts.InterlockedAdd(at + 8u, 1u);
}
";

/// Bytes of the counts: colour, then motion vectors.
const BYTES: u64 = 32;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    step: u32,
    zeros: ID3D12Resource,
    counts: ID3D12Resource,
    back: ID3D12Resource,
    /// The mapping of `back`.
    data: usize,
    /// A list with a count recorded has not run yet.
    busy: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded; the mapping is read by the one holder of `busy`.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

impl Pass {
    fn new() -> Option<Pass> {
        use windows::core::s;
        let host = crate::host::host()?;
        let device = &host.device;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            ..Default::default()
        };
        let params = [
            crate::host::root_param_constants(0, 4),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ];
        let root = crate::host::root_signature_from_params(device, &params).ok()?;
        let code = crate::host::compile(COUNT, s!("main"), s!("cs_5_1")).ok()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let zeros = host.upload_buffer(Pool::Bind, BYTES)?;
        let back = host.read_back_buffer(Pool::Bind, BYTES)?;
        // SAFETY: plain object creation from values that live through the calls; the mappings are as long as the
        // buffers, which stay for the process.
        unsafe {
            std::ptr::write_bytes(zeros.1, 0, BYTES as usize);
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).ok()?;
            Some(Pass {
                pso: device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })
                    .ok()?,
                root,
                views: device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .ok()?,
                step: device.GetDescriptorHandleIncrementSize(kind),
                zeros: zeros.0,
                counts: host.uav_buffer(Pool::Bind, BYTES)?,
                back,
                data: data as usize,
                busy: AtomicBool::new(false),
            })
        }
    }

    /// Records the counts of `color` and `vectors`, both readable by a compute shader, over `render` texels: false
    /// for a texture no plain view shows. The list's heaps, root signature and pipeline are this pass's after it.
    fn record(&self, list: &HostList, color: &ID3D12Resource, vectors: &ID3D12Resource, render: [u32; 2]) -> bool {
        let Some(host) = crate::host::host() else { return false };
        let mut sizes = [[0u32; 2]; 2];
        for (i, texture) in [color, vectors].into_iter().enumerate() {
            // SAFETY: a live texture.
            let desc = unsafe { texture.GetDesc() };
            let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: desc.Format, ..Default::default() };
            // SAFETY: the structure the feature takes, of its size.
            let asked = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_FORMAT_SUPPORT,
                    (&raw mut support).cast(),
                    size_of_val(&support) as u32,
                )
            };
            if asked.is_err()
                || support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 == 0
                || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || desc.DepthOrArraySize != 1
                || desc.SampleDesc.Count != 1
            {
                return false;
            }
            sizes[i] = [render[0].min(desc.Width as u32), render[1].min(desc.Height)];
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: desc.Format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a slot of our heap, which no list still to run reads (`busy`).
            unsafe {
                let start = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * self.step as usize };
                host.device.CreateShaderResourceView(texture, Some(&view), at);
            }
        }
        let list = list.list();
        // SAFETY: an open list; our objects live as long as the process, the textures as long as the list's run.
        unsafe {
            let (copied, written) = (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            list.CopyBufferRegion(&self.counts, 0, &self.zeros, 0, BYTES);
            list.ResourceBarrier(&[transition(&self.counts, copied, written)]);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRootUnorderedAccessView(2, self.counts.GetGPUVirtualAddress());
            for (i, [width, height]) in sizes.into_iter().enumerate() {
                // (The colour's alpha is not looked at, nor what a motion vector's texture has past its two.)
                let constants = [width, height, 16 * i as u32, [3, 2][i]];
                list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                let start = self.views.GetGPUDescriptorHandleForHeapStart().ptr;
                list.SetComputeRootDescriptorTable(
                    1,
                    D3D12_GPU_DESCRIPTOR_HANDLE { ptr: start + i as u64 * u64::from(self.step) },
                );
                list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            }
            list.ResourceBarrier(&[transition(&self.counts, written, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&self.back, 0, &self.counts, 0, BYTES);
        }
        true
    }

    /// The counts of the last record whose list has run.
    fn counted(&self) -> [u32; 8] {
        // SAFETY: the mapping's bytes, which the card has written.
        unsafe { (self.data as *const [u32; 8]).read_volatile() }
    }
}

/// Held by the list a count is recorded in, let go once it has run: the count is read then.
struct Counting(&'static Pass);

impl Drop for Counting {
    fn drop(&mut self) {
        say(self.0.counted());
        self.0.busy.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Frames counted; those with a colour, and with a motion vector, that is no finite number; and those with a colour at
/// its format's end.
static FRAMES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn say(c: [u32; 8]) {
    let n = FRAMES[0].fetch_add(1, Relaxed) + 1;
    let mut first = false;
    for (i, bad) in [(1, c[0]), (2, c[4]), (3, c[1])] {
        if bad > 0 {
            // Named at the first, second, fourth, ... such frame.
            first |= (FRAMES[i].fetch_add(1, Relaxed) + 1).is_power_of_two();
        }
    }
    if first {
        tracing::info!(
            "upscaler input: a frame with texels no upscaler can blend: colour {} not finite, {} at 65,000 and over, {} \
             below zero; motion vectors {} not finite, {} at 65,000 and over",
            c[0],
            c[1],
            c[2],
            c[4],
            c[5],
        );
    }
    if n == 16 || n.is_multiple_of(512) {
        let f: [u64; 4] = std::array::from_fn(|i| FRAMES[i].load(Relaxed));
        tracing::info!(
            "upscaler input: {} frames looked at; colour not finite in {}, at 65,000 and over in {}, motion vectors not \
             finite in {}",
            f[0],
            f[1],
            f[3],
            f[2],
        );
    }
}

/// The upscaler is about to run on `list` with `color` and `vectors` (readable by a compute shader): counted if this
/// frame is one that is. The caller sets the list's own state again after the upscaler, as after its own.
pub(crate) fn look(list: &HostList, color: &ID3D12Resource, vectors: &ID3D12Resource, render: [u32; 2]) {
    static EACH: OnceLock<u64> = OnceLock::new();
    let each = *EACH.get_or_init(|| match std::env::var("LARP_UPSCALER_CHECK").as_deref().map(str::trim) {
        Ok("0" | "off") => 0,
        Ok("1") => 1,
        _ => EVERY,
    });
    static CALLS: AtomicU64 = AtomicU64::new(1);
    if each == 0 || !CALLS.fetch_add(1, Relaxed).is_multiple_of(each) {
        return;
    }
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    let Some(pass) = PASS.get_or_init(Pass::new) else { return };
    if pass.busy.swap(true, std::sync::atomic::Ordering::Acquire) {
        return;
    }
    if pass.record(list, color, vectors, render) {
        list.hold(Box::new(Counting(pass)));
    } else {
        pass.busy.store(false, std::sync::atomic::Ordering::Release);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!("upscaler input: not looked at, a texture has no plain view"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    /// On the card: each kind of texel is counted once, in the colour and in the motion vectors, inside the rendered
    /// part alone.
    #[test]
    fn odd_texels_are_counted_on_the_card() {
        let Some(host) = crate::host::host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let pass = Pass::new().expect("the pass");
        const SIZE: usize = 16;
        // Rows of 256 bytes: 16 texels of four floats.
        let picture = |odd: &[(usize, usize, [f32; 4])]| {
            let mut texels = vec![[0.5f32, 0.25, 1.0, 1.0]; SIZE * SIZE];
            for &(x, y, v) in odd {
                texels[y * SIZE + x] = v;
            }
            let bytes = SIZE * SIZE * 16;
            let (from, data) = host.upload_buffer(Pool::Bind, bytes as u64).unwrap();
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: SIZE as u64,
                Height: SIZE as u32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: plain creation; the mapped upload buffer holds as many bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(texels.as_ptr().cast::<u8>(), data, bytes);
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut texture,
                    )
                    .unwrap();
            }
            (from, texture.unwrap())
        };
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        let color = picture(&[
            (0, 0, [nan, 0.0, 0.0, 1.0]),
            (9, 3, [0.0, -inf, nan, 1.0]),
            (5, 7, [65504.0, 1.0, 1.0, 1.0]),
            (6, 7, [1.0, -0.5, 1.0, 1.0]),
            // Alpha alone, and outside the rendered part: not counted.
            (7, 7, [1.0, 1.0, 1.0, nan]),
            (15, 1, [nan; 4]),
        ]);
        let vectors = picture(&[(2, 2, [1.0, inf, 0.0, 0.0]), (3, 2, [0.0, 0.0, nan, nan])]);
        let list = host.new_list().unwrap();
        // SAFETY: an open list and live objects; the list is executed and waited for before the count is read.
        unsafe {
            for (from, texture) in [&color, &vectors] {
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(from),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                                Width: SIZE as u32,
                                Height: SIZE as u32,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                list.list().CopyTextureRegion(&to, 0, 0, 0, &source, None);
                let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
                list.list().ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
            }
        }
        assert!(pass.record(&list, &color.1, &vectors.1, [12, 16]));
        list.close();
        host.execute(&[&list]);
        list.release();
        assert_eq!(pass.counted(), [2, 1, 1, 0, 1, 0, 0, 0]);
    }
}
