//! The pass as the title's filter dispatches it, on host lists, over a made-up view: a floor, half of it marked as inside a
//! room, under a grey sky. The light is switched both ways with everything it could keep spoilt before.

use super::*;
use crate::hostmem::Pool;
use crate::lighting::{hold_to, prepare};
use crate::resource::HostTexture;
use crate::shadow::Shadow;

const W: u32 = 640;
const H: u32 = 352;
const TILE: u32 = 32;
const TILES: u32 = (W / TILE) * (H / TILE);
const PROBES: u32 = TILES * 4;
/// The probes' image: 32 probes across.
const IMAGE: [u32; 2] = [256, PROBES.div_ceil(32) * 8];
const NEAR: f32 = 0.05;
const K: f32 = 256.0;
const EYE: [f32; 3] = [10.3, 20.2, 2.1];

#[test]
fn only_a_change_after_the_first_trace_is_a_switch() {
    let slot = Mutex::new(None);
    let seen = [Light::Simple, Light::Simple, Light::Normal, Light::Normal, Light::Simple].map(|l| first(&slot, l));
    assert_eq!(seen, [(true, false), (false, false), (true, true), (false, false), (true, true)]);
}

/// One dispatch side holds 65,535 groups: each buffer's fill fits.
#[test]
fn every_kept_buffer_is_zeroed_in_one_dispatch() {
    for bytes in [SKY_BYTES, worldcache::STORE_BYTES] {
        assert_eq!(bytes % 4, 0);
        assert!((bytes / 4).div_ceil(64) <= 65_535, "{bytes} bytes");
    }
}

fn words32(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A buffer of the card's with `bytes`, as the layer's copy of title memory that holds the same.
struct Given {
    words: Words,
    buffer: ID3D12Resource,
    _title: Vec<u64>,
}

fn given(host: &'static crate::host::Host, bytes: &[u8]) -> Given {
    let mut title = vec![0u64; bytes.len().div_ceil(8)];
    // SAFETY: as many bytes as the words hold.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), title.as_mut_ptr().cast(), bytes.len()) };
    let buffer = buffer(&host.device, (bytes.len() as u64).next_multiple_of(4)).expect("a buffer");
    let (up, data) = host.upload_buffer(Pool::Bind, bytes.len() as u64).expect("an upload buffer");
    let list = host.new_list().expect("a list");
    // SAFETY: mapped memory of that size; an open list; the buffers live until it ran.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        list.list().CopyBufferRegion(&buffer, 0, &up, 0, bytes.len() as u64);
    }
    list.close();
    host.execute(&[&list]);
    list.release();
    let (address, len) = (title.as_ptr() as u64, bytes.len() as u64);
    let shadow = Arc::new(Shadow::placed_for_test(&buffer, address, len));
    Given { words: Words { shadow, address, len }, buffer, _title: title }
}

/// A texture of `layers` layers in the common layout, each plane's texels as given (a plane: a copy's format, its bytes a
/// texel, the texels).
fn texture(host: &crate::host::Host, size: [u32; 2], layers: u16, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, planes: &[(DXGI_FORMAT, u32, Vec<u8>)]) -> ID3D12Resource {
    let mut made: Option<ID3D12Resource> = None;
    let [w, h] = size;
    // SAFETY: plain creations and copies on a list that has run before the upload buffers go.
    unsafe {
        host.device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(w),
                    Height: h,
                    DepthOrArraySize: layers,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: flags,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut made,
            )
            .expect("a texture");
        let texture = made.expect("a texture");
        let list = host.new_list().expect("a list");
        let mut held = Vec::new();
        for (plane, (copy, texel, bytes)) in planes.iter().enumerate() {
            let pitch = (w * texel).next_multiple_of(256);
            let (up, data) = host.upload_buffer(Pool::Bind, u64::from(pitch * h)).expect("an upload buffer");
            for y in 0..h {
                std::ptr::copy_nonoverlapping(bytes.as_ptr().add((y * w * texel) as usize), data.add((y * pitch) as usize), (w * texel) as usize);
            }
            for layer in 0..u32::from(layers) {
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane as u32 * u32::from(layers) + layer },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&up),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: *copy, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                list.list().CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            }
            held.push(up);
        }
        list.list().ResourceBarrier(&[crate::host::transition(&texture, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        list.close();
        host.execute(&[&list]);
        list.release();
        texture
    }
}

struct Scene {
    host: &'static crate::host::Host,
    plan: Plan,
    means: ID3D12Resource,
    _held: (Vec<Given>, Vec<Arc<HostTexture>>),
}

fn scene(host: &'static crate::host::Host) -> Scene {
    // Looking along +y and 20 degrees down.
    let (sp, cp) = 20f32.to_radians().sin_cos();
    let rows = [[0.7, 0.0, 0.0], [0.0, 0.4 * sp, cp], [0.0, 0.4 * cp, -sp]];
    let (mut depth, mut stencil) = (Vec::new(), Vec::new());
    let mut records = vec![0u32; PROBES as usize * 3];
    for y in 0..H {
        for x in 0..W {
            let ndc = [2.0 * (x as f32 + 0.5) / W as f32 - 1.0, 1.0 - 2.0 * (y as f32 + 0.5) / H as f32, 1.0];
            let down: f32 = (0..3).map(|k| rows[2][k] * ndc[k]).sum();
            let z = if down < -0.01 { EYE[2] / -down } else { -1.0 };
            depth.extend(if z > 0.0 { 1.0 - NEAR / z } else { 0.0f32 }.to_le_bytes());
            stencil.push(if z > 0.0 && x < W / 2 { INTERIOR_BITS as u8 } else { 0 });
            if x % TILE == TILE / 2 && y % TILE == TILE / 2 {
                let at = ((y / TILE * (W / TILE) + x / TILE) * 3) as usize;
                // The normal straight up.
                records[at..at + 3].copy_from_slice(&[x | y << 13, z.to_bits(), 128 | 128 << 8 | 255 << 16]);
            }
        }
    }
    for p in TILES as usize..PROBES as usize {
        records[p * 3 + 1] = (-1.0f32).to_bits();
    }
    let mut camera = vec![0u32; 72];
    camera[2] = NEAR.to_bits();
    for (i, v) in rows.iter().flatten().enumerate() {
        camera[4 + i] = v.to_bits();
    }
    (camera[17], camera[18]) = ((W as f32).to_bits(), (H as f32).to_bits());
    let mut globals = vec![0u32; 256];
    for k in 0..3 {
        globals[236 + k] = EYE[k].to_bits();
    }
    let k = words32(&[K, 1.0 / K, 8.0, 0.125].map(f32::to_bits));
    let all: Vec<Given> = [
        words32(&records),
        k.clone(),
        k,
        vec![0u8; PROBES as usize * 4],
        vec![0u8; PROBES as usize * 2],
        words32(&camera),
        words32(&globals),
        vec![0u8; PROBES as usize],
    ]
    .iter()
    .map(|b| given(host, b))
    .collect();
    let kept = |t: ID3D12Resource| Arc::new(HostTexture::for_test(t));
    let none = D3D12_RESOURCE_FLAG_NONE;
    let texels = (W * H) as usize;
    let depth = kept(texture(
        host,
        [W, H],
        1,
        DXGI_FORMAT_R32G8X24_TYPELESS,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        &[(DXGI_FORMAT_R32_TYPELESS, 4, depth), (DXGI_FORMAT_R8_TYPELESS, 1, stencil)],
    ));
    let albedo = kept(texture(host, [W, H], 1, DXGI_FORMAT_R8G8B8A8_TYPELESS, none, &[(DXGI_FORMAT_R8G8B8A8_TYPELESS, 4, [150, 150, 150, 255].repeat(texels))]));
    let resolved = kept(texture(host, [W, H], 1, DXGI_FORMAT_R32_UINT, none, &[(DXGI_FORMAT_R32_UINT, 4, vec![0; texels * 4])]));
    // 0.5 (4 in the scene's units): R11G11B10F's exponent bias is 15.
    let half = 14u32 << 6;
    let grey = words32(&[half | half << 11 | (14 << 5) << 22; 16]);
    let cube = kept(texture(host, [4, 4], 6, DXGI_FORMAT_R11G11B10_FLOAT, none, &[(DXGI_FORMAT_R11G11B10_FLOAT, 4, grey)]));
    let image = kept(texture(host, IMAGE, 1, DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &[]));
    for (slot, t) in [(&ALBEDO, &albedo), (&RESOLVED, &resolved), (&SKY_CUBE, &cube)] {
        *slot.lock().unwrap() = Some(Held { copy: Arc::downgrade(t) });
    }
    let w = |i: usize| all[i].words.clone();
    let trace = Trace {
        grid: (TILE, 4),
        records: w(0),
        k_now: w(1),
        k_before: w(2),
        means: w(3),
        flags: w(4),
        camera: w(5),
        depth: std::ptr::null_mut(),
        depth_copy: depth.clone(),
        lamps: None,
        globals: Some(w(6)),
    };
    let plan = Plan { fills: vec![(w(4), 0), (w(3), 0), (w(7), AGES)], clear: Some(image.clone()), probes: u64::from(PROBES), trace: Some(Ok(trace)) };
    let means = all[3].buffer.clone();
    Scene { host, plan, means, _held: (all, vec![depth, albedo, resolved, cube, image]) }
}

impl Scene {
    /// Runs what `f` records, and the means after it (R9G9B9E5: the green of each probe, by its unit).
    fn run(&self, f: impl FnOnce(&HostList)) -> Vec<f32> {
        let bytes = u64::from(PROBES) * 4;
        let back = self.host.read_back_buffer(Pool::Bind, bytes).expect("a read-back buffer");
        let list = self.host.new_list().expect("a list");
        f(&list);
        // SAFETY: an open list; live buffers; read once it has run.
        unsafe {
            list.list().ResourceBarrier(&[crate::host::transition(&self.means, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list().CopyBufferRegion(&back, 0, &self.means, 0, bytes);
            list.close();
            self.host.execute(&[&list]);
            assert!(self.host.device.GetDeviceRemovedReason().is_ok(), "the device stays");
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).expect("mapped");
            let words = std::slice::from_raw_parts(p.cast::<u32>(), PROBES as usize).to_vec();
            back.Unmap(0, None);
            list.release();
            words.into_iter().map(|w| (w >> 9 & 511) as f32 * 2f32.powi((w >> 27) as i32 - 24)).collect()
        }
    }

    /// `frames` under `light`: the first frame's means and the last's.
    fn stay(&self, light: Light, frames: u32) -> [Vec<f32>; 2] {
        let _light = hold_to(light);
        let pass = pass(&self.host.device).expect("the pass");
        let mut all = (0..frames).map(|_| self.run(|list| record(list, &self.host.device, pass, &self.plan))).collect::<Vec<_>>();
        [all.swap_remove(0), all.pop().expect("more than one frame")]
    }

    /// Everything `light` keeps set to huge light, as something long gone by might be.
    fn spoil(&self, light: Light) {
        let _light = hold_to(light);
        let device = &self.host.device;
        let pass = pass(device).expect("the pass");
        self.run(|list| {
            let (_, table) = pass.table(device);
            let l = &list.list();
            for (buffer, bytes) in stale(device, pass) {
                // SAFETY: an open list; our live buffer and pipeline.
                unsafe {
                    bind(l, pass, table, &[(P_WORDS, buffer.GetGPUVirtualAddress())]);
                    l.SetPipelineState(&pass.fill);
                    l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, [1000f32.to_bits(), (bytes / 4) as u32, 0, 0].as_ptr().cast(), 0);
                    l.Dispatch(((bytes / 4) as u32).div_ceil(64), 1, 1);
                }
            }
            // The means' buffer is copied from an unordered access: something of it is.
            let list7: ID3D12GraphicsCommandList7 = l.cast().expect("enhanced barriers");
            barrier(&list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_ALL_SHADING);
        });
    }
}

fn mean(v: &[f32]) -> f32 {
    v.iter().sum::<f32>() / v.len() as f32
}
/// The mean difference as a share of the mean.
fn apart(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum::<f32>() / a.iter().sum::<f32>().max(1e-9)
}

/// From one light to the other and back, twice, with what each kept spoilt while the other was drawn: each comes to the
/// light it had the first time, from its first frame on nothing of the spoilt is in it, and the two are not the same.
#[test]
#[ignore = "needs a D3D12 device: LARP_RAY_QUERIES=0 cargo test --release -p larp-gpu --lib -- --ignored screenprobes::switch"]
fn the_light_switches_both_ways_and_starts_with_nothing_kept() {
    let host = crate::host::host().expect("a host device");
    assert!(lights(), "set LARP_RAY_QUERIES=0: with ray queries neither light is drawn");
    // (The host's start may be making them already.)
    prepare();
    let started = std::time::Instant::now();
    while Light::ALL.iter().any(|l| !crate::lighting::made(*l)) {
        assert!(started.elapsed().as_secs() < 300, "both lights' programs are made");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let scene = scene(host);
    let frames = 60;
    let mut before: [Option<[Vec<f32>; 2]>; 2] = [None, None];
    for (round, light) in [Light::Normal, Light::Simple, Light::Normal, Light::Simple, Light::Normal].into_iter().enumerate() {
        let got = scene.stay(light, frames);
        println!("{round} {light:?}: first {:.5}, settled {:.5}", mean(&got[0]), mean(&got[1]));
        assert!(got.iter().flatten().all(|v| v.is_finite()) && mean(&got[1]) > 0.0, "{light:?}: light");
        if let Some(was) = &before[light as usize] {
            assert!(mean(&got[0]) <= 1.5 * mean(&was[1]).max(mean(&was[0])), "{light:?}: old light in its first frame");
            let off = apart(&got[1], &was[1]);
            assert!(off < 0.02, "{light:?}: {off} from the light it had before");
        }
        before[light as usize] = Some(got);
        scene.spoil(light);
    }
    let [normal, simple] = before.map(|b| b.map(|[_, settled]| settled).expect("drawn"));
    assert!(apart(&normal, &simple) > 0.02, "two lights");
}
