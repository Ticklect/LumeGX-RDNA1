//! The simple light on the card over a synthetic street under a low sun: the same places seen from one side facing the
//! sun and from the other facing away, against the trace of the lighting set over the same street.

use windows::core::s;

use super::super::worldcache::tests::{CELLS, Card, bytes32, consts, half_bits};
use super::super::*;

mod normal;
mod rooms;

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
/// What the cameras look at.
#[derive(Default)]
struct Scene {
    solids: Vec<Solid>,
    /// The insides of its rooms, whose surfaces the title marks.
    rooms: Vec<(V3, V3)>,
    /// A small lamp and its light (the radiance of a white surface a metre from it, facing it).
    lamp: Option<(V3, f32)>,
    /// The solids that glow, and how brightly.
    glow: Vec<(usize, f32)>,
    /// The solid that is the player's figure.
    figure: Option<usize>,
    /// The light of the distant ground where it is over 250.
    ground: f32,
}
/// A pavement, a building beside it with an awning, a wall across the street and a few things standing about.
fn scene() -> Scene {
    let solids = vec![
        Solid([-300.0, -300.0, -1.0], [300.0, 300.0, 0.1], 0.3),
        Solid([2.7, 5.2, 0.0], [12.0, 14.0, 7.2], 0.25),
        Solid([2.7, 1.7, 2.6], [6.7, 5.2, 2.8], 0.15),
        Solid([6.7, -14.0, 0.0], [12.0, 5.2, 7.2], 0.4),
        Solid([-14.0, -20.0, 0.0], [-9.2, 20.0, 5.2], 0.5),
        Solid([-4.0, 16.0, 0.0], [-2.0, 18.0, 6.0], 0.1),
        Solid([-5.0, -18.0, 0.0], [-3.0, -16.0, 1.5], 0.1),
    ];
    Scene { solids, ..Default::default() }
}
/// A house on a sunlit street: a room with a window on the street's side, a room without one beside it, walls 0.15 m
/// thick, off the edges of the occupancy grid's cells.
fn house() -> Scene {
    const T: f32 = 0.15;
    let ([x0, y0], [x1, y1], x2, top) = ([0.13, -3.88], [6.2, 5.07], 10.3, 2.86);
    let solids = vec![
        // The ground, a wall across the street.
        Solid([-300.0, -300.0, -1.0], [300.0, 300.0, 0.1], 0.3),
        Solid([-20.0, 14.2, 0.0], [30.0, 15.0, 4.2], 0.5),
        // The outer walls but the street's, the one between the rooms, the roof.
        Solid([x0 - T, y0 - T, 0.0], [x0, y1 + T, 3.1], 0.6),
        Solid([x2, y0 - T, 0.0], [x2 + T, y1 + T, 3.1], 0.6),
        Solid([x0, y0 - T, 0.0], [x2, y0, 3.1], 0.6),
        Solid([x1, y0, 0.0], [x1 + T, y1, top], 0.6),
        Solid([x0 - T, y0 - T, top], [x2 + T, y1 + T, 3.1], 0.7),
        // The street's wall round the window.
        Solid([x0, y1, 0.0], [2.3, y1 + T, top], 0.6),
        Solid([4.4, y1, 0.0], [x2, y1 + T, top], 0.6),
        Solid([2.3, y1, 0.0], [4.4, y1 + T, 1.0], 0.6),
        Solid([2.3, y1, 2.3], [4.4, y1 + T, top], 0.6),
        // A table and a shelf.
        Solid([1.0, 0.4, 0.1], [2.0, 1.6, 0.8], 0.3),
        Solid([0.13, -2.5, 0.1], [0.5, -0.5, 1.9], 0.2),
    ];
    Scene { solids, rooms: vec![([x0, y0, 0.1], [x1, y1, top]), ([x1 + T, y0, 0.1], [x2, y1, top])], ..Default::default() }
}
/// The first surface along a ray: how far, its normal, its colour, which solid's.
fn hit(scene: &[Solid], o: V3, d: V3) -> Option<(f32, V3, f32, usize)> {
    let mut best: Option<(f32, V3, f32, usize)> = None;
    for (i, Solid(lo, hi, rho)) in scene.iter().enumerate() {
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
            best = Some((t0, n, *rho, i));
        }
    }
    best
}

/// The sun, low, straight along +y.
fn sun() -> V3 {
    unit([0.0, 0.9, 0.45])
}
/// The sky and the distant ground that way (the scene's units), bright about the sun; `day` scales it.
fn sky_at(d: V3, day: f32, ground: f32) -> f32 {
    let glow = dot(d, sun()).max(0.0).powi(12);
    day * if d[2] >= 0.0 { 900.0 + 500.0 * (1.0 - d[2]) + 9000.0 * glow } else { ground.max(250.0) }
}
/// The sun's light on a surface facing it, as the radiance of a white one.
const SUN: f32 = 6000.0;

impl Scene {
    /// The light on the surface at `p` straight from the sun and the lamp, as the radiance of a white one.
    fn direct(&self, p: V3, n: V3, day: f32) -> f32 {
        let from = along(p, n, 0.01);
        let facing = dot(n, sun()).max(0.0);
        let mut l = if facing > 0.0 && hit(&self.solids, from, sun()).is_none() { SUN * day * facing } else { 0.0 };
        if let Some((at, power)) = self.lamp {
            let v = along(at, from, -1.0);
            let d2 = dot(v, v);
            let facing = dot(n, unit(v));
            if facing > 0.0 && hit(&self.solids, from, unit(v)).is_none_or(|h| h.0 * h.0 > d2 || self.glow.iter().any(|g| g.0 == h.3)) {
                l += power * facing / d2.max(0.05);
            }
        }
        l
    }
    fn glows(&self, i: usize) -> f32 {
        self.glow.iter().find(|g| g.0 == i).map_or(0.0, |g| g.1)
    }
    /// The light on a surface at `p` (the probes' units, as a white one's radiance), followed for six bounces.
    fn truth(&self, p: V3, n: V3, day: f32) -> f32 {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut draw = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as f32 / (1u64 << 24) as f32
        };
        let rays = 6000;
        let mut sum = 0.0;
        for _ in 0..rays {
            let (mut o, mut n, mut part) = (along(p, n, 0.01), n, 1.0);
            for _ in 0..6 {
                let (z, a) = (2.0 * draw() - 1.0, draw() * std::f32::consts::TAU);
                let r = (1.0 - z * z).max(0.0).sqrt();
                let mut d = [r * a.cos(), r * a.sin(), z];
                if dot(d, n) < 0.0 {
                    d = d.map(|v| -v);
                }
                part *= 2.0 * dot(d, n);
                let Some((t, m, rho, i)) = hit(&self.solids, o, d) else {
                    sum += part * sky_at(d, day, self.ground);
                    break;
                };
                let at = along(o, d, t);
                sum += part * (rho * self.direct(at, m, day) + self.glows(i));
                part *= rho;
                (o, n) = (along(at, m, 0.01), m);
            }
        }
        sum / rays as f32 / K
    }
}

fn cube(card: &Card, day: f32, ground: f32) -> ID3D12Resource {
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
                    words.push(word(sky_at(unit(d), day, ground) / 8.0));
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
    /// A texel of the kept colour: its light but the probes', its colour, its probe, its depth.
    lit: std::rc::Rc<Vec<(f32, f32, u32, f32)>>,
    /// Each probe's place and normal.
    at: Vec<Option<(V3, V3)>>,
}

/// The normal light's parts as in play (but for the vehicles' shade).
const NOW: [&str; 7] = ["WORLD_CACHE", "OCC_OWN", "OCC_START", "OCC_THIN", "OCC_NO_BODIES", "KEPT_LIGHT", "STREET_LIGHT"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    Simple,
    Trace,
    /// The trace as in play, with the parts of the lighting set that keep light by its place.
    Now,
}

struct Bench {
    card: Card,
    way: Way,
    scene: Scene,
    cube: ID3D12Resource,
    day: f32,
    /// How thick the haze between the camera and what it sees is (a metre's share).
    haze: f32,
    /// The passes as in play, and whether the next waits for each.
    passes: Vec<(ID3D12PipelineState, [u32; 3], bool)>,
    sky: ID3D12Resource,
    occ: ID3D12Resource,
    frame: u32,
    /// The probes' light of the frame before (0 for the first).
    means: Vec<f32>,
    /// The picture of the frame before, but for its probes' light.
    before: Option<std::rc::Rc<Vec<(f32, f32, u32, f32)>>>,
    /// How many times a frame's passes are recorded, and the milliseconds they took on the card.
    repeat: u32,
    /// Probes a tile.
    sets: u32,
    /// The openings the trace of the lighting set takes light from, a quad each.
    openings: Vec<[V3; 4]>,
    /// The light store of the normal light, its fill's programs and the title's cache's constants.
    store: Option<(ID3D12Resource, [ID3D12PipelineState; 2], Vec<u8>)>,
    /// The probes' light of the frame before as the title's resolve has it.
    words: Vec<u32>,
    took: f64,
}

impl Bench {
    fn new(way: Way, day: f32) -> Bench {
        Bench::of(way, day, scene())
    }
    fn of(way: Way, day: f32, scene: Scene) -> Bench {
        let card = Card::new();
        let text = match way {
            Way::Simple => super::source(),
            Way::Trace => source_with(true, false, &["OCC_OWN", "OCC_START", "OCC_THIN", "OCC_NO_BODIES"]),
            Way::Now => source_with(true, false, &NOW),
        };
        let grid = [
            (card.pso(&text, s!("occ_scroll")), [16, 16, 16], true),
            (card.pso(&text, s!("occ_carve")), [W.div_ceil(64), H.div_ceil(64), 1], true),
            (card.pso(&text, s!("occ_solid")), [W.div_ceil(16), H.div_ceil(16), 1], true),
        ];
        let kept_steps = || kept::tests::steps(&card, &text, (W, H)).into_iter().map(|(p, g)| (p, g, true));
        let (mut passes, light) = match way {
            Way::Simple => (
                vec![],
                kept_steps()
                    .chain([(card.pso(&text, s!("simple_probes")), [PROBES, 1, 1], true), (card.pso(&text, s!("keep_view")), [W.div_ceil(16), H.div_ceil(16), 1], true)])
                    .collect::<Vec<_>>(),
            ),
            Way::Trace => (vec![(card.pso(&text, s!("sky_mean")), [1, 1, 1], true)], vec![(card.pso(&text, s!("trace")), [PROBES, 1, 1], true)]),
            Way::Now => {
                let own = |entry, groups: [u32; 3]| (card.pso(&text, entry), groups, true);
                let trace = [own(s!("trace"), [PROBES, 1, 1]), own(s!("keep_view"), [W.div_ceil(16), H.div_ceil(16), 1])];
                let street = [own(s!("street_find"), [64, 1, 1]), own(s!("street_cells"), [128, 1, 1]), own(s!("street_levels"), [4, 1, 1])];
                (vec![own(s!("sky_mean"), [1, 1, 1])], street.into_iter().chain(kept_steps()).chain(trace).collect())
            }
        };
        passes.extend(grid);
        passes.extend(light);
        let sky = card.buffer(&vec![0u8; SKY_BYTES as usize]);
        let occ = card.buffer(&vec![0u8; OCC_BYTES]);
        let cube = cube(&card, day, scene.ground);
        let store = (way == Way::Now).then(|| (card.buffer(&vec![0u8; 163_840 * 64 + 512]), [card.pso(&text, s!("cache_room")), card.pso(&text, s!("cache_fill"))], consts()));
        // (No haze in the house: lit by the sky, it would light a dark room.)
        let haze = if scene.rooms.is_empty() { 0.004 } else { 0.0 };
        Bench { card, way, scene, cube, day, haze, passes, sky, occ, frame: 1, means: vec![0.0; PROBES as usize], before: None, repeat: 1, sets: 1, openings: Vec::new(), store, words: vec![0; PROBES as usize], took: 0.0 }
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
        // Each pixel's ray, what it meets and the light straight on it (every second pixel of every second row), on a few
        // threads.
        let (scene, day) = (&self.scene, self.day);
        let ray = |x: u32, y: u32| -> V3 {
            let ndc = [2.0 * (x as f32 + 0.5) / W as f32 - 1.0, 1.0 - 2.0 * (y as f32 + 0.5) / H as f32, 1.0];
            std::array::from_fn(|k| dot(rows[k], ndc))
        };
        let row = |y: u32| {
            (0..W).map(move |x| {
                let d = ray(x, y);
                let got = hit(&scene.solids, eye, d);
                let own = got.filter(|_| x % 2 == 0 && y % 2 == 0).map_or(0.0, |(z, n, rho, i)| rho * scene.direct(along(eye, d, z), n, day) + scene.glows(i));
                (got, own)
            })
        };
        let met: Vec<_> = std::thread::scope(|s| {
            let parts: Vec<_> = (0..8).map(|t| s.spawn(move || (t * H / 8..(t + 1) * H / 8).flat_map(row).collect::<Vec<_>>())).collect();
            parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
        });
        for y in 0..H {
            for x in 0..W {
                let d = ray(x, y);
                let (got, own) = met[(y * W + x) as usize];
                depth.extend(got.map_or(0.0, |h| 1.0 - NEAR / h.0).to_le_bytes());
                let indoors = |(z, n, ..): (f32, V3, f32, usize)| {
                    let p = along(along(eye, d, z), n, 0.02);
                    self.scene.rooms.iter().any(|(lo, hi)| (0..3).all(|k| (lo[k]..hi[k]).contains(&p[k])))
                };
                let figure = got.is_some_and(|h| self.scene.figure == Some(h.3));
                stencil.extend([0u32, if got.is_some_and(indoors) { INTERIOR_BITS } else { 0 } | if figure { 0x41 } else { 0 }]);
                let c = got.map_or(0, |h| (h.2.powf(1.0 / 2.2) * 255.0).round() as u8);
                albedo.extend([c, c, c, 255]);
                let probe = (y / TILE) * ACROSS + x / TILE;
                if x % 2 == 0 && y % 2 == 0 {
                    let air = sky_at(unit(d), self.day, self.scene.ground);
                    lit.push(match got {
                        None => (air, 0.0, 0, 0.0),
                        Some((z, _, rho, _)) => {
                            let clear = (-self.haze * z).exp();
                            (own * clear + air * (1.0 - clear), rho * clear, probe, z)
                        }
                    });
                }
                if x % TILE == TILE / 2 && y % TILE == TILE / 2 {
                    let i = (probe * 3) as usize;
                    let (z, n, ..) = got.unwrap_or((-1.0, [0.0, 0.0, 1.0], 0.0, 0));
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
            lit: std::rc::Rc::new(lit),
            at,
        }
    }

    /// One frame of `seen`: the kept colour is the frame before's picture, lit by its probes. As in play, a cut's flag
    /// comes with the second frame of the new view.
    fn go(&mut self, seen: &Seen, cut: bool) {
        let card = &self.card;
        let had = self.before.replace(seen.lit.clone());
        let have_history = u32::from(had.is_some());
        let lit: Vec<u8> = had
            .unwrap_or_else(|| seen.lit.clone())
            .iter()
            .flat_map(|&(own, rho, probe, z)| {
                let l = half_bits(own / K + rho * self.means[probe as usize]).to_le_bytes();
                let z = half_bits(z).to_le_bytes();
                [l[0], l[1], l[0], l[1], l[0], l[1], z[0], z[1]]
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
        c[6] = have_history;
        (c[13], c[14], c[15], c[16], c[17], c[23]) = (1, 1, 1, TILE, 1, self.sets);
        let hygiene = if self.way == Way::Simple {
            HY_JITTER | HY_OCC_QUICK | HY_REPROJECT | HY_EYE
        } else {
            HY_EXPIRE | HY_SUN | HY_SCRUB | HY_SCALE | HY_JITTER | HY_SKY_CUBE | HY_ROBUST | HY_REJECT_FILL | HY_OCC_QUICK | HY_LOCAL_CAP | HY_OPEN_SOLID
        };
        c[19] = have_history;
        (c[24], c[25], c[27]) = (hygiene | kept::HY_KEPT | if cut { HY_RESET } else { 0 }, MEAN_LIFE, 1.0f32.to_bits());
        if self.way == Way::Now {
            c[24] |= HY_REPROJECT | HY_EYE | HY_CEIL | HY_STEADY | HY_LAMP_OUTLIER | HY_LOOP | lampterm::HY_ALBEDO | street::HY_STREET;
            (c[21], c[26]) = (worldcache::WC_READ, 1.0f32.to_bits());
        }
        let resolved = (self.way == Way::Now).then(|| {
            let words: Vec<u32> = (0..W * H).map(|i| self.words[((i / W / TILE) * ACROSS + i % W / TILE) as usize]).collect();
            card.texture(W, H, DXGI_FORMAT_R32_UINT, 4, &bytes32(&words), false)
        });
        self.frame += 1;
        // The sky term, the cube, the occupancy grid.
        let mut g4 = [0u32; G4_CONSTANTS as usize];
        g4[0] = 1 | 4 | 8;
        let quads: Vec<u32> = self.openings.iter().flatten().flat_map(|c| [c[0], c[1], c[2], 4.0].map(f32::to_bits)).collect();
        let portals = (!quads.is_empty()).then(|| card.buffer(&bytes32(&quads)));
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
            if let Some(t) = &resolved {
                d.CreateShaderResourceView(t, Some(&srv(DXGI_FORMAT_R32_UINT, 0)), at(6));
            }
            if let Some(p) = &portals {
                let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: quads.len() as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
                    },
                };
                d.CreateShaderResourceView(p, Some(&raw), at(9));
                g4[0] |= 2 | (self.openings.len() as u32) << 8;
            }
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
            if let Some((store, ..)) = &self.store {
                l.SetComputeRootUnorderedAccessView(worldcache::P_TARGET, gpu(store));
            }
            l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for _ in 0..self.repeat {
                for (pso, [x, y, z], wait) in &self.passes {
                    l.SetPipelineState(pso);
                    l.Dispatch(if cut && *x == kept::AIR_PLACES / kept::AIR_EVERY { kept::AIR_PLACES } else { *x }, *y, *z);
                    if *wait {
                        card.uav_barrier();
                    }
                }
                card.uav_barrier();
            }
            l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            let wide = self.store.as_ref().map(|s| card.input(&s.2));
            if let Some((store, [room, fill], _)) = &self.store {
                l.SetComputeRootUnorderedAccessView(P_WORDS, gpu(store));
                l.SetComputeRootShaderResourceView(P_COLOURS, gpu(wide.as_ref().expect("the constants")));
                l.SetPipelineState(room);
                l.Dispatch(1, 1, 1);
                card.uav_barrier();
                l.SetPipelineState(fill);
                l.Dispatch(CELLS.div_ceil(64), 1, 1);
                card.uav_barrier();
            }
            l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &stamps, 0);
            card.run();
            let mut p = std::ptr::null_mut();
            stamps.Map(0, None, Some(&mut p)).expect("mapped");
            let t = std::slice::from_raw_parts(p.cast::<u64>(), 2);
            self.took = t[1].wrapping_sub(t[0]) as f64 * 1000.0 / card.queue.GetTimestampFrequency().expect("a clock") as f64 / f64::from(self.repeat);
            stamps.Unmap(0, None);
        }
        let got = card.read(&means, 0, u64::from(PROBES) * 4);
        self.words = got.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        self.means = self.words.iter().map(|w| (w >> 9 & 511) as f32 * 2f32.powi((w >> 27) as i32 - 24)).collect();
    }

    /// `frames` of `seen`, and the light at each of the places over the last 16.
    fn stay(&mut self, seen: &Seen, frames: u32) -> [f32; 3] {
        self.stay_at(seen, frames, places)
    }
    fn stay_at<const N: usize>(&mut self, seen: &Seen, frames: u32, places: impl Fn(&Seen, &[f32]) -> [f32; N]) -> [f32; N] {
        let mut sum = [0.0; N];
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

/// A camera cut leaves no frame dark, the light does not grow as our own comes round, and
/// by night the lit surfaces on screen still light the street.
#[test]
#[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored simple::street"]
fn cuts_and_nights_keep_their_light() {
    let mut b = Bench::new(Way::Simple, 1.0);
    let (facing, away) = (b.look(FACING.0, FACING.1), b.look(AWAY.0, AWAY.1));
    let first = b.stay(&facing, 80);
    let later = b.stay(&facing, 120);
    println!("facing the sun after 80 frames {first:.2?}, after 200 {later:.2?}");
    for i in 0..3 {
        assert!((later[i] / first[i] - 1.0).abs() < 0.05, "{}: {first:?} then {later:?}", PLACES[i]);
    }
    b.go(&away, false);
    b.go(&away, true);
    let cut = places(&away, &b.means);
    let settled = b.stay(&away, 80);
    println!("the frame of a cut {cut:.2?}, settled {settled:.2?}");
    for i in 0..3 {
        assert!(cut[i] > 0.6 * settled[i] && cut[i] < 1.6 * settled[i], "{}: {cut:?} then {settled:?}", PLACES[i]);
    }

    // Night: the sky gives next to nothing, the surfaces on screen are lit (by lamps) as by day.
    let night = |lit: f32| {
        let mut b = Bench::new(Way::Simple, 1.0);
        let mut seen = b.look(AWAY.0, AWAY.1);
        std::rc::Rc::get_mut(&mut seen.lit).unwrap().iter_mut().for_each(|l| l.0 *= lit);
        b.cube = cube(&b.card, 0.001, 0.0);
        b.stay(&seen, 40)
    };
    let (dark, lamps) = (night(0.001), night(0.05));
    println!("by night, no lamps {dark:.4?}, lamps {lamps:.4?}");
    for i in 0..3 {
        assert!(lamps[i] > 2.5 * dark[i], "{}: the lamps give nothing: {dark:?}, {lamps:?}", PLACES[i]);
    }
}
