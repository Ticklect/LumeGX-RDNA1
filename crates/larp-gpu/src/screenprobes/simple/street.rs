//! The simple light on the card over a synthetic street under a low sun: the same places seen from one side facing the
//! sun and from the other facing away, against the trace of the lighting set over the same street.

use windows::core::s;

use super::super::worldcache::tests::{Card, bytes32, half_bits};
use super::super::*;

const W: u32 = 1920;
const H: u32 = 1072;
const TILE: u32 = 32;
const ACROSS: u32 = W / TILE;
const PROBES: u32 = ACROSS * H.div_ceil(TILE);
/// The depth's scale (depth = 1 - NEAR / z).
const NEAR: f32 = 0.05;
/// The scene's units to a unit of the probes' light, as the title's by day.
const K: f32 = 256.0;
const CUBE: u32 = 64;
const OCC_BYTES: usize = 64 * 64 * 64 * 4 + 16 + 1024;

type V3 = [f32; 3];
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn along(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|k| a[k] + b[k] * t)
}
fn unit(a: V3) -> V3 {
    a.map(|v| v / dot(a, a).sqrt())
}

/// A solid box of one colour.
struct Solid(V3, V3, f32);
/// A pavement, a building beside it with an awning, a wall across the street and a few things standing about.
fn scene() -> Vec<Solid> {
    vec![
        Solid([-300.0, -300.0, -1.0], [300.0, 300.0, 0.1], 0.3),
        Solid([2.7, 5.2, 0.0], [12.0, 14.0, 7.2], 0.25),
        Solid([2.7, 1.7, 2.6], [6.7, 5.2, 2.8], 0.15),
        Solid([6.7, -14.0, 0.0], [12.0, 5.2, 7.2], 0.4),
        Solid([-14.0, -20.0, 0.0], [-9.2, 20.0, 5.2], 0.5),
        Solid([-4.0, 16.0, 0.0], [-2.0, 18.0, 6.0], 0.1),
        Solid([-5.0, -18.0, 0.0], [-3.0, -16.0, 1.5], 0.1),
    ]
}
/// The first surface along a ray: how far, its normal, its colour.
fn hit(scene: &[Solid], o: V3, d: V3) -> Option<(f32, V3, f32)> {
    let mut best: Option<(f32, V3, f32)> = None;
    for Solid(lo, hi, rho) in scene {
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
            best = Some((t0, n, *rho));
        }
    }
    best
}

/// The sun, low, straight along +y.
fn sun() -> V3 {
    unit([0.0, 0.9, 0.45])
}
/// The sky and the distant ground that way (the scene's units), bright about the sun; `day` scales it.
fn sky_at(d: V3, day: f32) -> f32 {
    let glow = dot(d, sun()).max(0.0).powi(12);
    day * if d[2] >= 0.0 { 900.0 + 500.0 * (1.0 - d[2]) + 9000.0 * glow } else { 250.0 }
}
/// The sun's light on a surface facing it, as the radiance of a white one.
const SUN: f32 = 6000.0;

fn cube(card: &Card, day: f32) -> ID3D12Resource {
    // R11G11B10F: the 6-bit mantissas and the 5-bit one, exponent bias 15.
    let small = |v: f32, bits: u32| u32::from(half_bits(v)) >> (10 - bits);
    let word = |v: f32| small(v, 6) | small(v, 6) << 11 | small(v, 5) << 22;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creations and copies on an open list, run before the upload buffers go.
    unsafe {
        card.device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(CUBE),
                    Height: CUBE,
                    DepthOrArraySize: 6,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R11G11B10_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut made,
            )
            .expect("a cube");
        let t = made.expect("a cube");
        let mut held = Vec::new();
        for face in 0..6u32 {
            let mut words = Vec::new();
            for y in 0..CUBE {
                for x in 0..CUBE {
                    let (s, t) = (2.0 * (x as f32 + 0.5) / CUBE as f32 - 1.0, 2.0 * (y as f32 + 0.5) / CUBE as f32 - 1.0);
                    let d = match face {
                        0 => [1.0, -t, -s],
                        1 => [-1.0, -t, s],
                        2 => [s, 1.0, t],
                        3 => [s, -1.0, -t],
                        4 => [s, -t, 1.0],
                        _ => [-s, -t, -1.0],
                    };
                    words.push(word(sky_at(unit(d), day) / 8.0));
                }
            }
            let up = card.input(&bytes32(&words));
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
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R11G11B10_FLOAT, Width: CUBE, Height: CUBE, Depth: 1, RowPitch: CUBE * 4 },
                    },
                },
            };
            card.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            held.push(up);
        }
        card.list.ResourceBarrier(&[crate::host::transition(&t, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        card.run();
        t
    }
}

/// A camera's picture of the street.
struct Seen {
    depth: ID3D12Resource,
    albedo: ID3D12Resource,
    stencil: ID3D12Resource,
    camera: ID3D12Resource,
    globals: ID3D12Resource,
    records: Vec<u32>,
    /// A texel of the kept colour: its light but the probes', its colour, its probe.
    lit: Vec<(f32, f32, u32)>,
    /// Each probe's place and normal.
    at: Vec<Option<(V3, V3)>>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    Simple,
    Trace,
}

struct Bench {
    card: Card,
    way: Way,
    scene: Vec<Solid>,
    cube: ID3D12Resource,
    day: f32,
    /// How thick the haze between the camera and what it sees is (a metre's share).
    haze: f32,
    room: bool,
    /// The passes as in play, and whether the next waits for each.
    passes: Vec<(ID3D12PipelineState, [u32; 3], bool)>,
    sky: ID3D12Resource,
    occ: ID3D12Resource,
    frame: u32,
    /// The probes' light of the frame before (0 for the first).
    means: Vec<f32>,
    /// How many times a frame's passes are recorded, and the milliseconds they took on the card.
    repeat: u32,
    /// Probes a tile.
    sets: u32,
    took: f64,
}

impl Bench {
    fn new(way: Way, day: f32) -> Bench {
        let card = Card::new();
        let text = if way == Way::Simple { super::source() } else { source_with(true, false, &["OCC_OWN", "OCC_NO_BODIES"]) };
        let grid = [
            (card.pso(&text, s!("occ_scroll")), [16, 16, 16], true),
            (card.pso(&text, s!("occ_carve")), [W.div_ceil(64), H.div_ceil(64), 1], true),
            (card.pso(&text, s!("occ_solid")), [W.div_ceil(16), H.div_ceil(16), 1], true),
        ];
        let (mut passes, light) = match way {
            Way::Simple => (
                vec![(card.pso(&text, s!("simple_grid")), [super::CELLS.div_ceil(64), 1, 1], false)],
                vec![(card.pso(&text, s!("simple_mean")), [1, 1, 1], true), (card.pso(&text, s!("simple_probes")), [PROBES, 1, 1], true)],
            ),
            Way::Trace => (vec![(card.pso(&text, s!("sky_mean")), [1, 1, 1], true)], vec![(card.pso(&text, s!("trace")), [PROBES, 1, 1], true)]),
        };
        passes.extend(grid);
        passes.extend(light);
        let sky = card.buffer(&vec![0u8; SKY_BYTES as usize]);
        let occ = card.buffer(&vec![0u8; OCC_BYTES]);
        let cube = cube(&card, day);
        Bench { card, way, scene: scene(), cube, day, haze: 0.004, room: false, passes, sky, occ, frame: 1, means: vec![0.0; PROBES as usize], repeat: 1, sets: 1, took: 0.0 }
    }

    fn look(&self, eye: V3, yaw: f32) -> Seen {
        let (sn, cs) = yaw.to_radians().sin_cos();
        let (sp, cp) = 8f32.to_radians().sin_cos();
        let f = [cs * cp, sn * cp, -sp];
        let (right, up) = ([sn, -cs, 0.0], [cs * sp, sn * sp, cp]);
        let row = |k: usize| [0.7 * right[k], 0.4 * up[k], f[k]];
        let rows = [row(0), row(1), row(2)];
        let n8 = |n: V3| (0..3).fold(0u32, |w, k| w | (((n[k] * 0.5 + 0.5) * 255.0).round() as u32) << (8 * k));
        let (mut depth, mut albedo, mut stencil, mut lit) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut records = vec![0u32; (PROBES * 3) as usize];
        let mut at = vec![None; PROBES as usize];
        for y in 0..H {
            for x in 0..W {
                let ndc = [2.0 * (x as f32 + 0.5) / W as f32 - 1.0, 1.0 - 2.0 * (y as f32 + 0.5) / H as f32, 1.0];
                let d: V3 = std::array::from_fn(|k| dot(rows[k], ndc));
                let got = hit(&self.scene, eye, d);
                depth.extend(got.map_or(0.0, |h| 1.0 - NEAR / h.0).to_le_bytes());
                stencil.extend([0u32, if self.room { INTERIOR_BITS } else { 0 }]);
                let c = got.map_or(0, |h| (h.2.powf(1.0 / 2.2) * 255.0).round() as u8);
                albedo.extend([c, c, c, 255]);
                let probe = (y / TILE) * ACROSS + x / TILE;
                if x % 2 == 0 && y % 2 == 0 {
                    let air = sky_at(unit(d), self.day);
                    lit.push(match got {
                        None => (air, 0.0, 0),
                        Some((z, n, rho)) => {
                            let p = along(eye, d, z);
                            let facing = dot(n, sun()).max(0.0);
                            let open = facing > 0.0 && hit(&self.scene, along(p, n, 0.01), sun()).is_none();
                            let clear = (-self.haze * z).exp();
                            (if open { rho * SUN * self.day * facing * clear } else { 0.0 } + air * (1.0 - clear), rho * clear, probe)
                        }
                    });
                }
                if x % TILE == TILE / 2 && y % TILE == TILE / 2 {
                    let i = (probe * 3) as usize;
                    let (z, n, _) = got.unwrap_or((-1.0, [0.0, 0.0, 1.0], 0.0));
                    records[i..i + 3].copy_from_slice(&[x | y << 13 | 0x8000_0000, z.to_bits(), n8(n)]);
                    at[probe as usize] = got.map(|_| (along(eye, d, z), n));
                }
            }
        }
        let card = &self.card;
        let mut camera = vec![0u32; 72];
        camera[2] = NEAR.to_bits();
        for (i, v) in rows.iter().flatten().enumerate() {
            camera[4 + i] = v.to_bits();
        }
        (camera[17], camera[18]) = ((W as f32).to_bits(), (H as f32).to_bits());
        let mut globals = vec![0u32; 256];
        for k in 0..3 {
            globals[236 + k] = eye[k].to_bits();
        }
        Seen {
            depth: card.texture(W, H, DXGI_FORMAT_R32_FLOAT, 4, &depth, false),
            albedo: card.texture(W, H, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4, &albedo, false),
            stencil: card.texture(W, H, DXGI_FORMAT_R32G32_UINT, 8, &bytes32(&stencil), false),
            camera: card.input(&bytes32(&camera)),
            globals: card.input(&bytes32(&globals)),
            records,
            lit,
            at,
        }
    }

    /// One frame of `seen`: the picture lit by the frame before's probes is the kept colour.
    fn go(&mut self, seen: &Seen, cut: bool) {
        let card = &self.card;
        let lit: Vec<u8> = seen
            .lit
            .iter()
            .flat_map(|&(own, rho, probe)| {
                let l = half_bits(own / K + rho * self.means[probe as usize]).to_le_bytes();
                [l[0], l[1], l[0], l[1], l[0], l[1], 0, 0]
            })
            .collect();
        let lit = card.texture(W / 2, H / 2, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &lit, true);
        let image = card.texture(2048, 256, DXGI_FORMAT_R32_UINT, 4, &vec![0u8; 2048 * 256 * 4], true);
        let k = card.input(&bytes32(&[K.to_bits(), (1.0 / K).to_bits(), 0, 0]));
        let records = card.buffer(&bytes32(&seen.records));
        let means = card.buffer(&vec![0u8; (PROBES * self.sets * 4) as usize]);
        let flags = card.buffer(&vec![0u8; (PROBES * self.sets * 4) as usize]);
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
        (c[0], c[2], c[3], c[4], c[5], c[6], c[7]) = (self.frame, W, H, PROBES * self.sets, PROBES, 1, 1);
        (c[8], c[9], c[10], c[11], c[12]) = (STEPS, REACH.to_bits(), W / 2, H / 2, INTERIOR_BITS);
        (c[13], c[14], c[15], c[16], c[17], c[23]) = (1, 1, 1, TILE, 1, self.sets);
        let hygiene = if self.way == Way::Simple {
            HY_JITTER | HY_OCC_QUICK
        } else {
            HY_EXPIRE | HY_SUN | HY_SCRUB | HY_SCALE | HY_JITTER | HY_SKY_CUBE | HY_ROBUST | HY_REJECT_FILL | HY_OCC_QUICK | HY_LOCAL_CAP
        };
        (c[24], c[25], c[27]) = (hygiene | if cut { HY_RESET } else { 0 }, MEAN_LIFE, 1.0f32.to_bits());
        self.frame += 1;
        // The sky term, the cube, the occupancy grid.
        let mut g4 = [0u32; G4_CONSTANTS as usize];
        g4[0] = 1 | 4 | 8;
        // SAFETY: slots of our heap, live resources, an open list, our root signature and pipelines.
        unsafe {
            let d = &card.device;
            d.CreateShaderResourceView(&seen.depth, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
            d.CreateShaderResourceView(&seen.stencil, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
            d.CreateUnorderedAccessView(&image, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
            d.CreateUnorderedAccessView(&lit, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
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
            l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for _ in 0..self.repeat {
                for (pso, [x, y, z], wait) in &self.passes {
                    l.SetPipelineState(pso);
                    l.Dispatch(*x, *y, *z);
                    if *wait {
                        card.uav_barrier();
                    }
                }
                card.uav_barrier();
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
        let got = card.read(&means, 0, u64::from(PROBES) * 4);
        self.means = got
            .chunks_exact(4)
            .map(|b| {
                let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                (w >> 9 & 511) as f32 * 2f32.powi((w >> 27) as i32 - 24)
            })
            .collect();
    }

    /// `frames` of `seen`, and the light at each of the places over the last 16.
    fn stay(&mut self, seen: &Seen, frames: u32) -> [f32; 3] {
        let mut sum = [0.0; 3];
        for i in 0..frames {
            self.go(seen, false);
            if i + 16 >= frames {
                let now = places(seen, &self.means);
                sum = std::array::from_fn(|k| sum[k] + now[k] / 16.0);
            }
        }
        sum
    }
}

const PLACES: [&str; 3] = ["open pavement", "in the building's shade", "under the awning"];
/// The mean light of the probes on each of the places on the ground.
fn places(seen: &Seen, means: &[f32]) -> [f32; 3] {
    [([-2.0, -1.5], [0.5, 1.5]), ([3.0, -2.5], [5.0, -0.2]), ([3.2, 2.0], [5.2, 3.6])].map(|(lo, hi): ([f32; 2], [f32; 2])| {
        let on: Vec<f32> = seen
            .at
            .iter()
            .zip(means)
            .filter_map(|(a, m)| a.filter(|(p, n)| n[2] > 0.5 && (0..2).all(|k| (lo[k]..hi[k]).contains(&p[k]))).map(|_| *m))
            .collect();
        assert!(on.len() >= 3, "{} probes at {lo:?}", on.len());
        on.iter().sum::<f32>() / on.len() as f32
    })
}

/// The camera facing the sun and the one facing away, both with all three places in view.
const FACING: (V3, f32) = ([0.5, -7.5, 1.7], 80.0);
const AWAY: (V3, f32) = ([-1.0, 7.8, 1.7], -65.0);

/// Facing the sun, facing away and facing it again.
fn both_ways(b: &mut Bench) -> [[f32; 3]; 3] {
    let (facing, away) = (b.look(FACING.0, FACING.1), b.look(AWAY.0, AWAY.1));
    [b.stay(&facing, 80), b.stay(&away, 80), b.stay(&facing, 80)]
}

/// The probes' light at one place does not follow where the camera looks: facing a bright sun and facing away it stays
/// within 1.6 times (the trace's own is up to about 1.35 here: the occupancy grid holds what was seen, and each view has
/// its probes elsewhere on the place), within 1.25 times of what the lighting set's trace gives in the same view, and a
/// place under an awning stays well below the open pavement. (Lit from the sky and the surfaces on screen, the light was
/// 2.9 times brighter facing the sun, and up to 11 times the trace's under the awning.)
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn the_light_of_a_place_does_not_follow_the_view() {
    let simple = both_ways(&mut Bench::new(Way::Simple, 1.0));
    let trace = both_ways(&mut Bench::new(Way::Trace, 1.0));
    for (i, place) in PLACES.iter().enumerate() {
        let row = |v: &[[f32; 3]; 3]| format!("{:.2} / {:.2} / {:.2}", v[0][i], v[1][i], v[2][i]);
        println!("{place}: facing the sun / away / facing again: simple {}, trace {}", row(&simple), row(&trace));
    }
    let far = |a: f32, b: f32| (a / b).max(b / a);
    for (i, place) in PLACES.iter().enumerate() {
        let turn = far(simple[2][i], simple[1][i]);
        assert!(turn < 1.6, "{place}: {turn:.2} times between the two views");
        for v in [1, 2] {
            let level = far(simple[v][i], trace[v][i]);
            assert!(level < 1.25, "{place}, view {v}: {level:.2} times from the trace's");
        }
    }
    for v in [1, 2] {
        assert!(simple[v][2] < 0.6 * simple[v][0], "view {v}: the awning's shade is pale: {:?}", simple[v]);
    }
}

/// A camera cut leaves no frame dark, the light does not grow as our own comes round, a room takes nothing from the sky,
/// and by night the lit surfaces on screen still light the street.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn cuts_rooms_and_nights_keep_their_light() {
    let mut b = Bench::new(Way::Simple, 1.0);
    let (facing, away) = (b.look(FACING.0, FACING.1), b.look(AWAY.0, AWAY.1));
    let first = b.stay(&facing, 80);
    let later = b.stay(&facing, 120);
    println!("facing the sun after 80 frames {first:.2?}, after 200 {later:.2?}");
    for i in 0..3 {
        assert!((later[i] / first[i] - 1.0).abs() < 0.05, "{}: {first:?} then {later:?}", PLACES[i]);
    }
    b.go(&away, true);
    let cut = places(&away, &b.means);
    let settled = b.stay(&away, 80);
    println!("the frame of a cut {cut:.2?}, settled {settled:.2?}");
    for i in 0..3 {
        assert!(cut[i] > 0.6 * settled[i] && cut[i] < 1.6 * settled[i], "{}: {cut:?} then {settled:?}", PLACES[i]);
    }

    // The same picture inside a room, under two skies.
    let room = |day: f32| {
        let mut b = Bench::new(Way::Simple, 1.0);
        b.room = true;
        let seen = b.look(AWAY.0, AWAY.1);
        b.cube = cube(&b.card, day);
        b.stay(&seen, 40)
    };
    let (dim, bright) = (room(0.1), room(10.0));
    println!("inside, a dim sky {dim:.2?}, a bright one {bright:.2?}");
    assert_eq!(dim, bright, "a room lit by the sky");

    // Night: the sky gives next to nothing, the surfaces on screen are lit (by lamps) as by day.
    let night = |lit: f32| {
        let mut b = Bench::new(Way::Simple, 1.0);
        let mut seen = b.look(AWAY.0, AWAY.1);
        seen.lit.iter_mut().for_each(|l| l.0 *= lit);
        b.cube = cube(&b.card, 0.001);
        b.stay(&seen, 40)
    };
    let (dark, lamps) = (night(0.001), night(0.05));
    println!("by night, no lamps {dark:.4?}, lamps {lamps:.4?}");
    for i in 0..3 {
        assert!(lamps[i] > 10.0 * dark[i], "{}: the lamps give nothing: {dark:?}, {lamps:?}", PLACES[i]);
    }
}

/// The passes' time on the card, with every probe of the title's medium quality lit (four a tile): the least of a few goes,
/// the whole as in play and each pass alone.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn the_time_on_the_card() {
    for way in [Way::Simple, Way::Trace] {
        let mut b = Bench::new(way, 1.0);
        let mut seen = b.look(FACING.0, FACING.1);
        b.stay(&seen, 20);
        seen.records = seen.records.repeat(4);
        b.sets = 4;
        b.passes.last_mut().unwrap().1[0] = PROBES * 4;
        b.repeat = 400;
        // The camera stands: the occupancy grid's window does not move.
        b.passes.remove(1);
        let whole = std::mem::take(&mut b.passes);
        let mut passes: Vec<_> = whole.iter().map(|p| vec![p.clone()]).collect();
        passes.insert(0, whole);
        let least: Vec<f64> = passes
            .into_iter()
            .map(|p| {
                b.passes = p;
                (0..5).map(|_| (b.go(&seen, false), b.took).1).fold(f64::MAX, f64::min)
            })
            .collect();
        println!("{way:?}, {} probes: the whole, then each pass: {least:.4?} ms", PROBES * 4);
    }
}
