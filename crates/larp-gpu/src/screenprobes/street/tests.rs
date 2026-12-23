//! The street's light by place, with the light kept by place, for the trace by night, on the card over a synthetic street by night: lamps on one side over the pavement, a dark
//! wall across from them, and a dark end far from both; against a reference that follows the light by brute force.

use windows::core::s;

use super::super::worldcache::tests::{Card, bytes32, half_bits};
use super::super::*;

/// The depth's scale (depth = 1 - NEAR / z), a tile's side.
const NEAR: f32 = 0.05;
const TILE: u32 = 32;
/// The scene's units to a unit of the probes' light.
const K: f32 = 0.25;
const OCC_BYTES: usize = 64 * 64 * 64 * 4 + 16 + 1024;
/// The sky's luminance by night and by day (the scene's units).
const NIGHT: f32 = 0.012;
const DAY: f32 = 6800.0;

type V3 = [f32; 3];
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn along(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|k| a[k] + b[k] * t)
}
fn times(a: V3, b: V3) -> V3 {
    std::array::from_fn(|k| a[k] * b[k])
}
fn unit(a: V3) -> V3 {
    a.map(|v| v / dot(a, a).sqrt())
}
fn lum(c: V3) -> f32 {
    dot(c, [0.2126, 0.7152, 0.0722])
}
fn ev(a: f32, b: f32) -> f32 {
    (a.max(1e-9) / b.max(1e-9)).log2()
}

/// A solid box of one colour, and the light it gives off.
struct Solid(V3, V3, V3, f32);
/// The lamps' heads over the east pavement, 5.5 m up, their light warm and downwards.
const LAMPS: [V3; 3] = [[4.0, -14.0, 5.5], [4.0, 0.0, 5.5], [4.0, 14.0, 5.5]];
const WARM: V3 = [1.0, 0.72, 0.4];

struct Scene {
    solids: Vec<Solid>,
    sky: f32,
}
impl Scene {
    fn new(sky: f32) -> Scene {
        let mut solids = vec![
            Solid([-200.0, -200.0, -1.0], [200.0, 200.0, 0.0], [0.2; 3], 0.0),
            // The dark wall across the street and the fronts beside the lamps.
            Solid([-12.0, -90.0, 0.0], [-7.0, 90.0, 9.0], [0.25, 0.22, 0.2], 0.0),
            Solid([7.0, -90.0, 0.0], [12.0, 90.0, 9.0], [0.35, 0.3, 0.25], 0.0),
        ];
        for l in LAMPS {
            solids.push(Solid(along(l, [-0.2, -0.2, 0.05], 1.0), along(l, [0.2, 0.2, 0.2], 1.0), [0.1; 3], 60.0));
        }
        Scene { solids, sky }
    }
    /// The first surface along a ray: how far, its normal, its number.
    fn hit(&self, o: V3, d: V3) -> Option<(f32, V3, usize)> {
        let mut best: Option<(f32, V3, usize)> = None;
        for (i, Solid(lo, hi, ..)) in self.solids.iter().enumerate() {
            let (mut t0, mut t1, mut axis) = (0.0f32, 1e9f32, 0usize);
            for k in 0..3 {
                let inv = 1.0 / if d[k].abs() < 1e-9 { 1e-9 } else { d[k] };
                let (a, b) = ((lo[k] - o[k]) * inv, (hi[k] - o[k]) * inv);
                if a.min(b) > t0 {
                    (t0, axis) = (a.min(b), k);
                }
                t1 = t1.min(a.max(b));
            }
            if t0 > 0.0 && t0 < t1 && best.is_none_or(|b| t0 < b.0) {
                let mut n = [0.0; 3];
                n[axis] = -d[axis].signum();
                best = Some((t0, n, i));
            }
        }
        best
    }
    /// The light a surface shows without the indirect: the lamps' on it and its own.
    fn direct(&self, p: V3, n: V3, i: usize) -> V3 {
        let Solid(_, _, rho, own) = &self.solids[i];
        let mut e = 0.0;
        if self.sky < 1.0 {
            for l in LAMPS {
                let v = along(l, p, -1.0);
                let far = dot(v, v).sqrt();
                let to = v.map(|c| c / far);
                let cone = ((to[2] - 0.45) / 0.35).clamp(0.0, 1.0);
                let facing = dot(n, to).max(0.0) * cone;
                if facing > 0.0 && self.hit(along(p, n, 0.01), to).is_none_or(|h| h.0 >= far - 0.3) {
                    e += 14.0 * facing / (far * far);
                }
            }
        } else {
            e = 0.3 * self.sky * n[2].max(0.0);
        }
        std::array::from_fn(|k| WARM[k] * (rho[k] * e + own))
    }
    /// The mean light that comes to a place, `bounces` more followed: `many` directions about the normal, the cosine's share.
    fn comes(&self, p: V3, n: V3, many: u32, bounces: u32, seed: &mut u32) -> V3 {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            (*seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let from = along(p, n, 0.01);
        let mut sum = [0.0; 3];
        let dirs: Vec<V3> = (0..many)
            .map(|i| {
                let (z, a) = (2.0 * (i as f32 + next()) / many as f32 - 1.0, std::f32::consts::TAU * next());
                let s = (1.0 - z * z).max(0.0).sqrt();
                unit(along(n, [s * a.cos(), s * a.sin(), z], 0.999))
            })
            .collect();
        for d in dirs {
            let l = match self.hit(from, d) {
                None => [self.sky; 3],
                Some((t, m, i)) => {
                    let at = along(from, d, t);
                    // (The lamps' own heads: small and bright, in the reference as lamps only.)
                    let own = if self.solids[i].3 > 0.0 { [0.0; 3] } else { self.direct(at, m, i) };
                    let more = if bounces > 0 { times(self.solids[i].2, self.comes(at, m, 24, bounces - 1, seed)) } else { [0.0; 3] };
                    along(own, more, 1.0)
                }
            };
            sum = along(sum, l, 1.0 / many as f32);
        }
        sum
    }
}

/// A camera's picture of the street.
struct Seen {
    size: (u32, u32),
    depth: ID3D12Resource,
    albedo: ID3D12Resource,
    stencil: ID3D12Resource,
    camera: ID3D12Resource,
    globals: ID3D12Resource,
    records: Vec<u32>,
    /// A texel of the kept colour: its light but the probes', its colour, its probe.
    lit: Vec<(V3, V3, u32)>,
    /// Each probe's place and normal.
    at: Vec<Option<(V3, V3)>>,
}

struct Bench {
    card: Card,
    scene: Scene,
    cube: ID3D12Resource,
    /// The kept light's passes and the trace: what is measured, and how many times it is recorded.
    passes: Vec<(ID3D12PipelineState, [u32; 3])>,
    grid: [ID3D12PipelineState; 3],
    sky: ID3D12Resource,
    occ: ID3D12Resource,
    on: bool,
    frame: u32,
    means: Vec<V3>,
    repeat: u32,
    sets: u32,
    took: f64,
}

fn cube(card: &Card, sky: f32) -> ID3D12Resource {
    let small = |v: f32, bits: u32| u32::from(half_bits(v)) >> (10 - bits);
    let word = small(sky / 8.0, 6) | small(sky / 8.0, 6) << 11 | small(sky / 8.0, 5) << 22;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creations and copies on an open list, run before the upload buffers go.
    unsafe {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 6,
            MipLevels: 1,
            Format: DXGI_FORMAT_R11G11B10_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        card.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut made).expect("a cube");
        let t = made.expect("a cube");
        let up = card.input(&bytes32(&vec![word; 64 * 64]));
        for face in 0..6u32 {
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&t),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: face },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&up),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R11G11B10_FLOAT, Width: 64, Height: 64, Depth: 1, RowPitch: 256 },
                    },
                },
            };
            card.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        card.list.ResourceBarrier(&[crate::host::transition(&t, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        card.run();
        t
    }
}

fn text(on: bool) -> String {
    let mut defined = vec!["OCC_OWN", "OCC_START", "OCC_THIN", "OCC_NO_BODIES"];
    if on {
        defined.extend(["KEPT_LIGHT", "STREET_LIGHT"]);
    }
    source_with(true, false, &defined)
}

impl Bench {
    fn new(on: bool, sky: f32) -> Bench {
        let card = Card::new();
        let text = text(on);
        let grid = [card.pso(&text, s!("occ_scroll")), card.pso(&text, s!("occ_carve")), card.pso(&text, s!("occ_solid"))];
        let mut passes = Vec::new();
        if on {
            passes.extend(super::STEPS.map(|(entry, groups)| (card.pso(&text, entry), [groups, 1, 1])));
            passes.extend(kept::tests::steps(&card, &text, FULL));
        }
        passes.push((card.pso(&text, s!("trace")), [0; 3]));
        let (sky_words, occ) = (card.buffer(&vec![0u8; SKY_BYTES as usize]), card.buffer(&vec![0u8; OCC_BYTES]));
        let cube = cube(&card, sky);
        Bench { card, scene: Scene::new(sky), cube, passes, grid, sky: sky_words, occ, on, frame: 1, means: Vec::new(), repeat: 1, sets: 1, took: 0.0 }
    }

    fn look(&self, (w, h): (u32, u32), eye: V3, yaw: f32) -> Seen {
        let (sn, cs) = yaw.to_radians().sin_cos();
        let (sp, cp) = 4f32.to_radians().sin_cos();
        let f = [cs * cp, sn * cp, -sp];
        let (right, up) = ([sn, -cs, 0.0], [cs * sp, sn * sp, cp]);
        let rows: [V3; 3] = std::array::from_fn(|k| [0.7 * right[k], 0.7 * h as f32 / w as f32 * up[k], f[k]]);
        let across = w.div_ceil(TILE);
        let probes = across * h.div_ceil(TILE);
        let scene = &self.scene;
        // A pixel's surface.
        let at = |x: u32, y: u32| {
            let d: V3 = std::array::from_fn(|k| dot(rows[k], [2.0 * (x as f32 + 0.5) / w as f32 - 1.0, 1.0 - 2.0 * (y as f32 + 0.5) / h as f32, 1.0]));
            scene.hit(eye, d).map(|(t, n, i)| (t, along(eye, d, t), n, i))
        };
        let n8 = |n: V3| (0..3).fold(0u32, |w, k| w | (((n[k] * 0.5 + 0.5) * 255.0).round() as u32) << (8 * k));
        let at = &at;
        // Rows of the picture on as many threads as there are.
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get() as u32).min(8);
        let band = h.div_ceil(threads).next_multiple_of(2);
        let bands: Vec<(Vec<u8>, Vec<u8>, Vec<(V3, V3, u32)>)> = std::thread::scope(|s| {
            let made: Vec<_> = (0..threads)
                .map(|b| {
                    s.spawn(move || {
                        let (mut depth, mut albedo, mut lit) = (Vec::new(), Vec::new(), Vec::new());
                        for y in (b * band).min(h)..((b + 1) * band).min(h) {
                            for x in 0..w {
                                let got = at(x, y);
                                depth.extend(got.map_or(0.0, |g| 1.0 - NEAR / g.0).to_le_bytes());
                                let rho = got.map_or([0.0; 3], |g| scene.solids[g.3].2);
                                albedo.extend(rho.map(|c| (c.powf(1.0 / 2.2) * 255.0).round() as u8));
                                albedo.push(255);
                                if x % 2 == 0 && y % 2 == 0 {
                                    let own = got.map_or([scene.sky; 3], |(_, p, n, i)| scene.direct(p, n, i));
                                    lit.push((own, rho, (y / TILE) * across + x / TILE));
                                }
                            }
                        }
                        (depth, albedo, lit)
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().expect("a band")).collect()
        });
        let (mut depth, mut albedo, mut lit) = (Vec::new(), Vec::new(), Vec::new());
        for (d, a, l) in bands {
            depth.extend(d);
            albedo.extend(a);
            lit.extend(l);
        }
        let mut records = vec![0u32; (probes * 3) as usize];
        let mut places = vec![None; probes as usize];
        for i in 0..probes {
            let (x, y) = (i % across * TILE + TILE / 2, (i / across * TILE + TILE / 2).min(h - 1));
            let got = at(x, y);
            let (z, n) = got.map_or((-1.0, [0.0, 0.0, 1.0]), |g| (g.0, g.2));
            records[(i * 3) as usize..(i * 3 + 3) as usize].copy_from_slice(&[x | y << 13 | 0x8000_0000, z.to_bits(), n8(n)]);
            places[i as usize] = got.map(|g| (g.1, g.2));
        }
        let card = &self.card;
        let mut camera = vec![0u32; 72];
        camera[2] = NEAR.to_bits();
        for (i, v) in rows.iter().flatten().enumerate() {
            camera[4 + i] = v.to_bits();
        }
        (camera[17], camera[18]) = ((w as f32).to_bits(), (h as f32).to_bits());
        let mut globals = vec![0u32; 256];
        for k in 0..3 {
            globals[236 + k] = eye[k].to_bits();
        }
        let stencil: Vec<u32> = (0..w * h).flat_map(|_| [0, 0]).collect();
        Seen {
            size: (w, h),
            depth: card.texture(w, h, DXGI_FORMAT_R32_FLOAT, 4, &depth, false),
            albedo: card.texture(w, h, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4, &albedo, false),
            stencil: card.texture(w, h, DXGI_FORMAT_R32G32_UINT, 8, &bytes32(&stencil), false),
            camera: card.input(&bytes32(&camera)),
            globals: card.input(&bytes32(&globals)),
            records,
            lit,
            at: places,
        }
    }

    /// `frames` of `seen`, each lit by the frame before's probes.
    fn stay(&mut self, seen: &Seen, frames: u32) {
        let (w, h) = seen.size;
        let card = &self.card;
        let probes = (seen.records.len() / 3) as u32 / self.sets;
        self.means.resize(probes as usize, [0.0; 3]);
        let image = card.texture(2048, 1024, DXGI_FORMAT_R32_UINT, 4, &vec![0u8; 2048 * 1024 * 4], true);
        let k = card.input(&bytes32(&[K.to_bits(), (1.0 / K).to_bits(), 0, 0]));
        let records = card.buffer(&bytes32(&seen.records));
        for _ in 0..frames {
            let kept: Vec<u8> = seen
                .lit
                .iter()
                .flat_map(|(own, rho, probe)| {
                    let m = self.means[*probe as usize];
                    let c: V3 = std::array::from_fn(|k| own[k] / K + rho[k] * m[k]);
                    let [r, g, b] = c.map(|v| half_bits(v).to_le_bytes());
                    [r[0], r[1], g[0], g[1], b[0], b[1], 0, 0]
                })
                .collect();
            let kept = card.texture(w.div_ceil(2), h.div_ceil(2), DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &kept, true);
            let means = card.buffer(&vec![0u8; (probes * self.sets * 4) as usize]);
            let flags = card.buffer(&vec![0u8; (probes * self.sets * 4) as usize]);
            let (cpu, table) = card.pass.table(&card.device);
            let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * card.pass.step) as usize };
            let raw = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: (OCC_BYTES / 4) as u32, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW },
                },
            };
            let mut c = [0u32; CONSTANTS as usize];
            (c[0], c[2], c[3], c[4], c[5], c[6], c[7]) = (self.frame, w, h, probes * self.sets, probes, 1, 1);
            (c[8], c[9], c[10], c[11], c[12]) = (STEPS, REACH.to_bits(), w.div_ceil(2), h.div_ceil(2), INTERIOR_BITS);
            (c[13], c[14], c[15], c[16], c[17], c[23]) = (1, 1, 1, TILE, 1, self.sets);
            let hygiene = HY_EXPIRE | HY_SUN | HY_SCRUB | HY_SCALE | HY_JITTER | HY_SKY_CUBE | HY_ROBUST | HY_REJECT_FILL | HY_OCC_QUICK | HY_LOCAL_CAP;
            (c[24], c[25], c[27]) = (hygiene | if self.on { kept::HY_KEPT | super::HY_STREET } else { 0 }, MEAN_LIFE, 1.0f32.to_bits());
            c[19] = 1;
            self.frame += 1;
            let mut g4 = [0u32; G4_CONSTANTS as usize];
            g4[0] = 1 | 4 | 8;
            // SAFETY: slots of our heap, live resources, an open list, our root signature and pipelines.
            unsafe {
                let d = &card.device;
                d.CreateShaderResourceView(&seen.depth, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
                d.CreateShaderResourceView(&seen.stencil, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
                d.CreateUnorderedAccessView(&image, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
                d.CreateUnorderedAccessView(&kept, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
                d.CreateShaderResourceView(&seen.albedo, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0)), at(5));
                d.CreateShaderResourceView(&self.cube, Some(&srv_faces(DXGI_FORMAT_R11G11B10_FLOAT)), at(7));
                d.CreateUnorderedAccessView(&self.occ, None::<&ID3D12Resource>, Some(&raw), at(8));
                let gpu = |r: &ID3D12Resource| r.GetGPUVirtualAddress();
                let views = [
                    (P_CAMERA, gpu(&seen.camera)),
                    (P_K_NOW, gpu(&k)),
                    (P_K_BEFORE, gpu(&k)),
                    (P_RECORDS, gpu(&records)),
                    (P_MEANS, gpu(&means)),
                    (P_FLAGS, gpu(&flags)),
                    (P_SKY, gpu(&self.sky)),
                    (P_GLOBALS, gpu(&seen.globals)),
                ];
                let mut made: Option<ID3D12QueryHeap> = None;
                d.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut made).expect("queries");
                let queries = made.expect("queries");
                let stamps = card.made(D3D12_HEAP_TYPE_READBACK, 16, false, D3D12_RESOURCE_STATE_COPY_DEST);
                let l = &card.list;
                bind(l, &card.pass, table, &views);
                l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.as_ptr().cast(), 0);
                for (pso, [x, y, z]) in self.grid.iter().zip([[16, 16, 16], [w.div_ceil(64), h.div_ceil(64), 1], [w.div_ceil(16), h.div_ceil(16), 1]]) {
                    l.SetPipelineState(pso);
                    l.Dispatch(x, y, z);
                    card.uav_barrier();
                }
                l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..self.repeat {
                    for (pso, [x, y, z]) in &self.passes {
                        l.SetPipelineState(pso);
                        l.Dispatch(if *x == 0 { probes * self.sets } else { *x }, (*y).max(1), (*z).max(1));
                        card.uav_barrier();
                    }
                }
                l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &stamps, 0);
                card.run();
                let mut p = std::ptr::null_mut();
                stamps.Map(0, None, Some(&mut p)).expect("mapped");
                let t = std::slice::from_raw_parts(p.cast::<u64>(), 2);
                self.took = t[1].wrapping_sub(t[0]) as f64 * 1000.0 / card.queue.GetTimestampFrequency().expect("a clock") as f64 / f64::from(self.repeat);
                stamps.Unmap(0, None);
            }
            self.means = card
                .read(&means, 0, u64::from(probes) * 4)
                .chunks_exact(4)
                .map(|b| {
                    let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    let s = 2f32.powi((w >> 27) as i32 - 24);
                    [0, 9, 18].map(|k| (w >> k & 511) as f32 * s)
                })
                .collect();
        }
    }

    /// The mean light of the probes on the places `on` takes, by colour.
    fn colour(&self, seen: &Seen, on: impl Fn(V3, V3) -> bool) -> V3 {
        let of: Vec<V3> = seen.at.iter().zip(&self.means).filter(|(at, _)| at.is_some_and(|(p, n)| on(p, n))).map(|(_, m)| *m).collect();
        assert!(of.len() >= 4, "{} probes there", of.len());
        of.iter().fold([0.0; 3], |a, m| along(a, *m, 1.0 / of.len() as f32))
    }

    /// The picture's brightness on the places `on` takes, the direct light with it.
    fn shown(&self, seen: &Seen, on: impl Fn(V3, V3) -> bool) -> f32 {
        let (w, h) = seen.size;
        let across = w.div_ceil(TILE);
        let of: Vec<f32> = (0..seen.at.len() as u32)
            .filter(|i| seen.at[*i as usize].is_some_and(|(p, n)| on(p, n)))
            .map(|i| {
                let (x, y) = (i % across * TILE + TILE / 2, (i / across * TILE + TILE / 2).min(h - 1));
                let (own, rho, _) = &seen.lit[(y / 2 * w.div_ceil(2) + x / 2) as usize];
                lum(*own) / K + lum(times(*rho, self.means[i as usize]))
            })
            .collect();
        assert!(of.len() >= 4, "{} probes there", of.len());
        of.iter().sum::<f32>() / of.len() as f32
    }

    /// The median EV of the probes' light over the reference's on the places `on` takes, and the medians themselves.
    fn against(&self, seen: &Seen, on: impl Fn(V3, V3) -> bool) -> (f32, f32, f32) {
        let mut seed = 0x9e37_79b9;
        let (mut off, mut ours, mut theirs) = (Vec::new(), Vec::new(), Vec::new());
        for (at, m) in seen.at.iter().zip(&self.means) {
            if let Some((p, n)) = at.filter(|(p, n)| on(*p, *n)) {
                let (a, b) = (lum(*m) * K, lum(self.scene.comes(p, n, 192, 1, &mut seed)));
                off.push(ev(a, b));
                ours.push(a);
                theirs.push(b);
            }
        }
        assert!(off.len() >= 6, "{} probes there", off.len());
        let middle = |v: &mut Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        };
        (middle(&mut off), middle(&mut ours), middle(&mut theirs))
    }
}

const FULL: (u32, u32) = (1920, 1072);
/// Along the street, the lamps' pavement and the dark wall both in view; and the dark wall alone, the lamps behind.
const STREET: (V3, f32) = ([-1.0, -9.0, 1.7], 95.0);
const WALL: (V3, f32) = ([1.0, 0.0, 1.7], 180.0);
fn dark_wall(p: V3, n: V3) -> bool {
    n[0] > 0.5 && p[0] < -6.9 && p[2] < 4.0 && p[1].abs() < 12.0
}

#[test]
fn on_unless_left_out_and_its_programs_compile() {
    assert!(!super::asked(Some("0")) && !super::asked(Some(" 0 ")));
    for v in [None, Some(""), Some("1")] {
        assert!(super::asked(v), "{v:?}");
    }
    let with = text(true);
    assert!(!text(false).contains("void street_find"));
    for (entry, _) in super::STEPS {
        crate::host::compile(&with, entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{e}"));
    }
    // Its words lie past the light kept by place.
    assert!(with.contains(&format!("SL_HEAD = LAMP_AT + 96 + {};", kept::BYTES)));
}

/// The dark wall across from the lamps gets the light the pavement throws at it, within 0.7 EV of the reference, in the
/// lamps' colour, and keeps it when the camera turns to the wall and nothing lit is on screen. Without the kept light
/// it is more than 1.2 EV dark there. The pavement right under a lamp is less than a tenth brighter for it.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::street"]
fn a_dark_wall_by_a_lit_pavement_keeps_its_light_through_a_turn() {
    let mut seen_by = Vec::new();
    for on in [false, true] {
        let mut b = Bench::new(on, NIGHT);
        let (street, wall) = (b.look(FULL, STREET.0, STREET.1), b.look(FULL, WALL.0, WALL.1));
        b.stay(&street, 60);
        let first = b.against(&street, dark_wall);
        let pavement = b.against(&street, |p, n| n[2] > 0.5 && (1.0..6.5).contains(&p[0]) && p[1] < 16.0);
        let under = b.shown(&street, |p, n| n[2] > 0.5 && LAMPS.iter().any(|l| (p[0] - l[0]).hypot(p[1] - l[1]) < 1.5));
        b.stay(&wall, 2);
        let turned = b.against(&wall, dark_wall);
        b.stay(&wall, 120);
        let later = b.against(&wall, dark_wall);
        println!("kept light {on}: EV against the reference (ours, reference): wall {first:.4?}, pavement {pavement:.4?}; turned to the wall {turned:.4?}, 4 s later {later:.4?}");
        if on {
            let level = b.colour(&wall, dark_wall);
            println!("the light at the wall {level:.4?}");
            assert!(level[0] > 1.2 * level[1] && level[1] > 1.4 * level[2], "without the lamps' colour: {level:?}");
        }
        println!("the picture under a lamp {under:.4}");
        seen_by.push((first, turned, later, under));
    }
    let ((_, _, bare, plain), (first, turned, later, under)) = (seen_by[0], seen_by[1]);
    assert!(under < 1.1 * plain, "the lit pavement is brighter: {under} against {plain}");
    assert!(bare.0 < -1.2, "without the kept light the wall is not dark: {bare:?}");
    for (what, v) in [("in view of the lamps", first), ("turned away", turned), ("4 s later", later)] {
        assert!(v.0.abs() < 0.7, "{what}: {v:?}");
    }
    assert!(ev(later.1, turned.1).abs() < 0.3, "the wall's light moves after the turn: {turned:?} then {later:?}");
}

/// A place far from every lamp has the night sky's light alone after the lit street was seen, one bright lamp's head or sign does not carry
/// the street, and the light at a place is the same at every render size.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::street"]
fn dark_places_stay_dark_at_every_render_size() {
    let mut full = 0.0;
    for size in [FULL, (1280, 720), (848, 480), (3840, 2160)] {
        let mut b = Bench::new(true, NIGHT);
        if size != FULL {
            for (p, g) in b.passes.iter_mut().skip(3).zip(kept::Kept::groups(size, false)) {
                p.1 = [g.0, g.1, 1];
            }
        }
        let seen = b.look(size, STREET.0, STREET.1);
        b.stay(&seen, 60);
        let lit = lum(b.colour(&seen, dark_wall));
        println!("{size:?}: the dark wall by the lamps {lit:.4}");
        if full == 0.0 {
            full = lit;
        }
        assert!(ev(lit, full).abs() < 0.35, "{size:?}: {lit} against {full} at full size");
        if size == FULL {
            // Down the street, 60 m past the last lamp: the night sky's light alone.
            let far = b.look(size, [-1.0, 75.0, 1.7], 95.0);
            b.stay(&far, 90);
            let there = b.against(&far, |_, _| true);
            println!("60 m past the last lamp, EV against the reference (ours, reference): {there:.4?}");
            assert!(there.0.abs() < 0.7, "the dark end has not the sky's light alone: {there:?}");
        }
    }
    let mut b = Bench::new(true, NIGHT);
    for s in &mut b.scene.solids {
        s.3 *= 100.0;
    }
    let seen = b.look(FULL, STREET.0, STREET.1);
    b.stay(&seen, 60);
    let bright = lum(b.colour(&seen, dark_wall));
    println!("with the lamps' heads 100 times as bright {bright:.4}");
    assert!(ev(bright, full).abs() < 0.5, "the lamps' heads carry the street: {bright} against {full}");
}

/// By day and at dusk the light outside is what it is without the light kept by place.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::street"]
fn days_are_as_without_it() {
    for sky in [DAY, 25.0] {
        let made = [false, true].map(|on| {
            let mut b = Bench::new(on, sky);
            let seen = b.look(FULL, STREET.0, STREET.1);
            b.stay(&seen, 12);
            b.means.iter().map(|m| lum(*m)).collect::<Vec<_>>()
        });
        let most = made[0].iter().zip(&made[1]).map(|(a, b)| ev(*a, *b).abs()).fold(0.0, f32::max);
        println!("sky {sky}: the most a probe differs {most:.4} EV");
        assert!(most < 0.02, "sky {sky}: {most} EV");
    }
}

/// The passes' time on the card with every probe of the title's medium quality lit (four a tile): each pass alone.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::street"]
fn the_time_on_the_card() {
    for (on, sky) in [(false, NIGHT), (true, NIGHT), (true, DAY)] {
        let mut b = Bench::new(on, sky);
        let mut seen = b.look(FULL, STREET.0, STREET.1);
        b.stay(&seen, 20);
        seen.records = seen.records.repeat(4);
        b.sets = 4;
        b.repeat = 200;
        let least: Vec<f64> = std::mem::take(&mut b.passes)
            .into_iter()
            .map(|p| {
                b.passes = vec![p];
                (0..4).map(|_| (b.stay(&seen, 1), b.took).1).fold(f64::MAX, f64::min)
            })
            .collect();
        println!("kept light {on}, sky {sky}, {} probes: each pass, the trace last: {least:.4?} ms", b.means.len() * 4);
    }
}
