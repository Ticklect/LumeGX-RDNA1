//! The shade of vehicles on the ground, on cards without ray queries (`LARP_PROBE_CAR_SHADE=1`).
//!
//! In a building's shade a car darkens the road under and beside it by standing in the way of the sky. The probes' rays
//! are marched against the depth on screen, which holds the car's near side only, so most of the rays that should end
//! inside the car passed behind that side and took the sky; and where the car moves, the ground's light is made of the
//! frames before ([`super::histfill`]), so what shade there was came late or was filled over with the open road's.
//!
//! Three parts, one term. The trace's rays from the ground end on a vehicle to a car's depth behind what is seen of it
//! (`in_vehicle` in the trace; `behind_vehicle` where the simple light looks for the sky). `car_shade` keeps, a tile of the
//! probes' grid, how much of its light vehicles leave the ground, for this frame and the one before. The history fill then
//! moves the shade in the ground's kept light from where the vehicle was to where it is, and takes light from other ground
//! without that ground's shade.

use super::*;

/// `car_shade`'s head of a half (the shader's `CAR_HEAD`).
const HEAD: u64 = 80;
/// The simple light looks for vehicles where it looks for the sky (the shader's `HY_CAR_SKY`).
pub(super) const HY_CAR_SKY: u32 = 1 << 26;

fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// `LARP_PROBE_CAR_SHADE` (off; `1` turns it on), where our pass lights the ground from the sky: the shader's
/// `CAR_SHADE`, a `#define` of the pass's text.
pub(super) fn on() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = sky::sky_term() && asked(std::env::var("LARP_PROBE_CAR_SHADE").ok().as_deref());
        if on {
            tracing::info!("screen probes: vehicles shade the ground under and beside them (LARP_PROBE_CAR_SHADE)");
        }
        on
    })
}

/// The two halves and a half's bytes; remade when the probes' grid has more or fewer tiles.
static HALVES: Mutex<Option<(ID3D12Resource, u32)>> = Mutex::new(None);

/// What the last recorded [`record`] writes: the buffer and a half's bytes.
pub(super) fn halves() -> Option<(ID3D12Resource, u32)> {
    if !on() {
        return None;
    }
    HALVES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A half's bytes for `tiles` tiles.
pub(super) fn half_bytes(tiles: u32) -> u32 {
    HEAD as u32 + tiles * 8
}

pub(super) fn pipeline(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<ID3D12PipelineState> {
    if !on() {
        return None;
    }
    crate::ours::codes(source(), &[windows::core::s!("car_shade")], windows::core::s!("cs_5_1"))
        .and_then(|c| crate::pipeline::ours_compute(device, root, root_bytes, &c[0]))
        .map_err(|e| tracing::error!("screen probes: the vehicles' shade could not be made ({e})"))
        .ok()
}

/// The tiles' shade of this frame, after the placement, with the pass's views and constants bound; u0 is left on its
/// buffer. `constants`: the trace's.
pub(super) fn record(list: &HostList, device: &ID3D12Device, pipe: &ID3D12PipelineState, constants: &[u32; CONSTANTS as usize]) {
    let half = half_bytes(constants[5]);
    let buffer = {
        let mut held = HALVES.lock().unwrap_or_else(|e| e.into_inner());
        if held.as_ref().is_none_or(|(_, have)| *have != half) {
            let Ok(made) = buffer(device, u64::from(half) * 2) else { return };
            *held = Some((made, half));
        }
        held.as_ref().map(|(b, _)| b.clone())
    };
    let Some(buffer) = buffer else { return };
    crate::cardzones::own(list, "layer: screen probes, vehicles' shade");
    let l = &list.list();
    // SAFETY: an open list with our root signature, views and constants bound; our live buffer, held by the list.
    unsafe {
        l.SetComputeRootUnorderedAccessView(P_WORDS, buffer.GetGPUVirtualAddress());
        // The half the frame before did not write.
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 1, [half_of(constants[0], half)].as_ptr().cast(), 1);
        l.SetPipelineState(pipe);
        let (x, y) = probe_groups(u64::from(constants[5]));
        l.Dispatch(x, y, 1);
        l.SetComputeRoot32BitConstants(P_CONSTANTS, 1, constants[1..].as_ptr().cast(), 1);
    }
    list.keep(&buffer);
}

/// Where the half of `frame` begins.
pub(super) fn half_of(frame: u32, half: u32) -> u32 {
    (frame & 1) * half
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use windows::core::s;

    use super::super::worldcache::tests::{Card, bytes32, half_bits};
    use super::super::*;
    use super::{half_bytes, half_of};

    /// The render size, the probes' tile and the probes a tile: the tests take turns ([`sized`]).
    static SIZE: [AtomicU32; 4] = [AtomicU32::new(1280), AtomicU32::new(720), AtomicU32::new(32), AtomicU32::new(4)];
    fn wide() -> u32 {
        SIZE[0].load(Relaxed)
    }
    fn high() -> u32 {
        SIZE[1].load(Relaxed)
    }
    fn tile() -> u32 {
        SIZE[2].load(Relaxed)
    }
    fn sets() -> u32 {
        SIZE[3].load(Relaxed)
    }
    fn across() -> u32 {
        wide().div_ceil(tile())
    }
    fn tiles() -> u32 {
        across() * high().div_ceil(tile())
    }
    fn probes() -> u32 {
        tiles() * sets()
    }
    /// The size set for as long as the guard is held.
    fn sized(size: [u32; 4]) -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        for (s, v) in SIZE.iter().zip(size) {
            s.store(v, Relaxed);
        }
        turn
    }
    const NEAR: f32 = 0.05;
    const K: f32 = 256.0;
    const OCC_BYTES: usize = 64 * 64 * 64 * 4 + 16;
    /// The sun's light on the road where it reaches it, to the scene's units.
    const SUN: f32 = 3000.0;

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

    /// A box, its colour and whether it is of a vehicle.
    #[derive(Clone)]
    struct Solid(V3, V3, f32, bool);

    /// A street between two rows of houses along y: its road lies in their shade. With `car`, a car whose middle is there,
    /// along the street.
    fn street(car: Option<[f32; 2]>) -> Vec<Solid> {
        let mut s = vec![
            Solid([-300.0, -300.0, -1.0], [300.0, 300.0, 0.1], 0.2, false),
            Solid([-30.0, -300.0, 0.0], [-9.0, 300.0, 9.0], 0.4, false),
            Solid([9.0, -300.0, 0.0], [30.0, 300.0, 12.0], 0.3, false),
        ];
        if let Some([x, y]) = car {
            let mut part = |lo: V3, hi: V3| s.push(Solid([x + lo[0], y + lo[1], 0.1 + lo[2]], [x + hi[0], y + hi[1], 0.1 + hi[2]], 0.3, true));
            part([-0.9, -2.25, 0.2], [0.9, 2.25, 0.85]);
            part([-0.75, -1.6, 0.85], [0.75, 1.0, 1.4]);
            for (wx, wy) in [(-0.9, -1.5), (0.7, -1.5), (-0.9, 1.4), (0.7, 1.4)] {
                part([wx, wy - 0.3, 0.0], [wx + 0.2, wy + 0.3, 0.6]);
            }
        }
        s
    }
    /// The first surface along a ray: how far, its normal, which.
    fn hit(scene: &[Solid], o: V3, d: V3) -> Option<(f32, V3, usize)> {
        let mut best: Option<(f32, V3, usize)> = None;
        for (i, Solid(lo, hi, ..)) in scene.iter().enumerate() {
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

    fn sky_at(d: V3) -> f32 {
        if d[2] >= 0.0 { 900.0 + 400.0 * (1.0 - d[2]) } else { 250.0 }
    }
    /// The light the ground at (x, y) gets from round it (the scene's units), ray by ray: the sky, or a dim surface.
    fn truth(scene: &[Solid], x: f32, y: f32) -> f32 {
        let n = 400;
        (0..n)
            .map(|i| {
                let (u, v) = ((i as f32 + 0.5) / n as f32, (i as f32 * 0.754_877_7).fract());
                let (sn, cs) = (v * std::f32::consts::TAU).sin_cos();
                let d = [u.sqrt() * cs, u.sqrt() * sn, (1.0 - u).sqrt()];
                if hit(scene, [x, y, 0.105], d).is_some() { 60.0 } else { sky_at(d) }
            })
            .sum::<f32>()
            / n as f32
    }

    #[derive(Clone, Copy)]
    struct Camera {
        eye: V3,
        rows: [V3; 3],
    }
    impl Camera {
        fn new(eye: V3, yaw: f32, pitch: f32) -> Camera {
            let (sn, cs) = yaw.to_radians().sin_cos();
            let (sp, cp) = pitch.to_radians().sin_cos();
            let f = [cs * cp, sn * cp, -sp];
            let (right, up) = ([sn, -cs, 0.0], [cs * sp, sn * sp, cp]);
            Camera { eye, rows: std::array::from_fn(|k| [0.7 * right[k], 0.4 * up[k], f[k]]) }
        }
        fn ray(&self, x: f32, y: f32) -> V3 {
            let ndc = [2.0 * (x + 0.5) / wide() as f32 - 1.0, 1.0 - 2.0 * (y + 0.5) / high() as f32, 1.0];
            std::array::from_fn(|k| dot(self.rows[k], ndc))
        }
        /// The pixel and depth of a place.
        fn pixel(&self, p: V3) -> (f32, f32, f32) {
            // The basis's columns are at right angles.
            let v: V3 = std::array::from_fn(|k| p[k] - self.eye[k]);
            let c: V3 = std::array::from_fn(|j| {
                let col: V3 = std::array::from_fn(|k| self.rows[k][j]);
                dot(v, col) / dot(col, col)
            });
            ((c[0] / c[2] + 1.0) * 0.5 * wide() as f32 - 0.5, (1.0 - c[1] / c[2]) * 0.5 * high() as f32 - 0.5, c[2])
        }
    }

    /// What a camera sees: a pixel's depth (0: the sky), normal and solid.
    struct Seen {
        camera: Camera,
        at: Vec<(f32, V3, usize)>,
    }
    /// `f` for every pixel, over a few threads.
    fn pixels<T: Send + Clone + Default>(f: impl Fn(u32, u32) -> T + Sync) -> Vec<T> {
        let mut out = vec![T::default(); (wide() * high()) as usize];
        std::thread::scope(|s| {
            for (i, part) in out.chunks_mut((wide() * 40) as usize).enumerate() {
                let f = &f;
                s.spawn(move || {
                    for (j, o) in part.iter_mut().enumerate() {
                        *o = f(j as u32 % wide(), i as u32 * 40 + j as u32 / wide());
                    }
                });
            }
        });
        out
    }
    fn look(scene: &[Solid], camera: Camera) -> Seen {
        Seen { camera, at: pixels(|x, y| hit(scene, camera.eye, camera.ray(x as f32, y as f32)).unwrap_or((0.0, [0.0; 3], 0))) }
    }

    /// Light as R9G9B9E5, grey.
    fn e5(v: f32) -> u32 {
        let v = v.clamp(1e-6, 60000.0);
        let e = ((v.log2().floor() as i32).max(-16) + 16) as u32;
        let q = ((v * 2f32.powi(24 - e as i32)).round() as u32).min(511);
        q | q << 9 | q << 18 | e << 27
    }

    /// Each probe's light on its surface (by the cosine), into `means`.
    const GATHERED: &str = "
        [numthreads(64, 1, 1)]
        void gathered(uint3 id : SV_DispatchThreadID) {
            uint p = id.x;
            if (p >= probes) return;
            float3 n = unpack_normal(records.Load(p * 12 + 8));
            float3 sum = 0;
            float all = 0;
            for (uint i = 0; i < 64; i++) {
                uint2 at;
                if (!atlas_at(p, uint2(i & 7, i >> 3), at)) continue;
                float c = dot(texel_direction(uint2(i & 7, i >> 3), n), n);
                sum += un_e5(image[at]) * c;
                all += c;
            }
            means.Store(p * 4, asfloat(records.Load(p * 12 + 4)) >= 0 ? asuint(sum.y / max(all, 1e-6)) : 0);
        }";

    /// The card's time between two places of a list.
    struct Clock(ID3D12QueryHeap, ID3D12Resource, std::cell::Cell<u32>);
    impl Clock {
        fn new(card: &Card) -> Clock {
            let mut made: Option<ID3D12QueryHeap> = None;
            // SAFETY: a plain creation.
            unsafe { card.device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut made) }.expect("queries");
            Clock(made.expect("queries"), card.made(D3D12_HEAP_TYPE_READBACK, 16, false, D3D12_RESOURCE_STATE_COPY_DEST), std::cell::Cell::new(0))
        }
        fn free(&self) -> bool {
            self.2.get() < 2
        }
        fn tick(&self, l: &ID3D12GraphicsCommandList, k: u32) {
            self.2.set(self.2.get() + 1);
            // SAFETY: an open list; our queries and buffer, live through the run.
            unsafe {
                l.EndQuery(&self.0, D3D12_QUERY_TYPE_TIMESTAMP, k);
                if k == 1 {
                    l.ResolveQueryData(&self.0, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.1, 0);
                }
            }
        }
        /// After the run.
        fn ms(&self, card: &Card) -> f64 {
            // SAFETY: our readback buffer of 16 bytes, written by the run before.
            unsafe {
                let mut p = std::ptr::null_mut();
                self.1.Map(0, None, Some(&mut p)).expect("mapped");
                let t = *p.cast::<[u64; 2]>();
                self.1.Unmap(0, None);
                t[1].wrapping_sub(t[0]) as f64 * 1000.0 / card.queue.GetTimestampFrequency().expect("a clock") as f64
            }
        }
    }

    /// The sky as the title's cube holds it (an eighth of the scene's units).
    fn cube(card: &Card) -> ID3D12Resource {
        const SIDE: u32 = 32;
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
                        Width: u64::from(SIDE),
                        Height: SIDE,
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
                for i in 0..SIDE * SIDE {
                    let (s, t) = (2.0 * ((i % SIDE) as f32 + 0.5) / SIDE as f32 - 1.0, 2.0 * ((i / SIDE) as f32 + 0.5) / SIDE as f32 - 1.0);
                    let d = [[1.0, -t, -s], [-1.0, -t, s], [s, 1.0, t], [s, -1.0, -t], [s, -t, 1.0], [-s, -t, -1.0]][face as usize];
                    words.push(word(sky_at(unit(d)) / 8.0));
                }
                // A row of 32 texels of 4 bytes, padded to 256.
                let rows: Vec<u32> = words.chunks_exact(SIDE as usize).flat_map(|r| r.iter().copied().chain([0; 32])).collect();
                let up = card.input(&bytes32(&rows));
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
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R11G11B10_FLOAT, Width: SIDE, Height: SIDE, Depth: 1, RowPitch: 256 },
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

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Way {
        Trace,
        Simple,
    }

    /// The sun on a place of the road: off, or with a car's shadow to its right.
    fn sun(sunny: bool, scene: &[Solid], p: V3, n: V3) -> f32 {
        let to = unit([-0.4, 0.2, 0.9]);
        if sunny && n[2] > 0.5 && !scene.iter().any(|s| s.3 && hit(std::slice::from_ref(s), along(p, n, 0.01), to).is_some()) { SUN * to[2] / K } else { 0.0 }
    }

    /// The light a pixel's gather makes of the probes about it.
    fn gathered(lit: &[Option<(V3, V3, f32)>], p: V3, n: V3, x: u32, y: u32) -> f32 {
        let (fx, fy) = ((x as f32 + 0.5) / tile() as f32 - 0.5, (y as f32 + 0.5) / tile() as f32 - 0.5);
        let (mut sum, mut all) = (0.0, 1e-9);
        for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let (tx, ty) = (fx.floor() as i32 + i, fy.floor() as i32 + j);
            if tx < 0 || ty < 0 || tx >= across() as i32 || ty >= (tiles() / across()) as i32 {
                continue;
            }
            let w = (1.0 - (fx - tx as f32).abs()).max(0.0) * (1.0 - (fy - ty as f32).abs()).max(0.0) + 0.001;
            for k in 0..sets() {
                if let Some((q, m, l)) = lit[(ty as u32 * across() + tx as u32 + k * tiles()) as usize]
                    && dot(m, n) > 0.8
                    && dot(along(q, p, -1.0), n).abs() < 0.1
                {
                    sum += w * l;
                    all += w;
                }
            }
        }
        sum / all
    }

    /// The light of the ground as the title's resolve keeps it: a pixel's light (the probes' units), frames held, and class.
    #[derive(Clone)]
    struct Kept {
        light: Vec<f32>,
        counts: Vec<u8>,
        camera: Camera,
        depth: Vec<f32>,
    }

    struct Bench {
        card: Card,
        way: Way,
        shade: bool,
        sunny: bool,
        /// The most frames the resolve holds within 32 pixels of the vehicle (15: it stands).
        beside: u8,
        cube: ID3D12Resource,
        passes: Vec<(ID3D12PipelineState, [u32; 3])>,
        car_shade: ID3D12PipelineState,
        moved: ID3D12PipelineState,
        fill: ID3D12PipelineState,
        back: ID3D12PipelineState,
        inspect: ID3D12PipelineState,
        sky: ID3D12Resource,
        occ: ID3D12Resource,
        halves: ID3D12Resource,
        frame: u32,
        /// Last frame's picture (half size, its light over K) and depth.
        lit: Vec<u8>,
        /// The probes: place, normal and light, by slot.
        probes: Vec<Option<(V3, V3, f32)>>,
        kept: Option<Kept>,
        /// How often the timed passes run, and the milliseconds of the vehicles' shade, the trace (or the simple light) and
        /// the fill on the card.
        repeat: u32,
        took: [f64; 4],
    }

    impl Bench {
        fn new(way: Way, shade: bool, sunny: bool) -> Bench {
            let card = Card::new();
            let defined: Vec<&str> = [(true, "OCC_OWN"), (true, "OCC_NO_BODIES"), (shade, "CAR_SHADE"), (way == Way::Simple, "KEPT_LIGHT")].into_iter().filter_map(|(on, n)| on.then_some(n)).collect();
            let mut text = source_with(true, false, &defined);
            if way == Way::Simple {
                text += include_str!("../screenprobes_simple.hlsl");
            }
            text += GATHERED;
            let mut passes = vec![(card.pso(&text, s!("place")), [tiles().div_ceil(64), 1, 1])];
            if way == Way::Trace {
                passes.push((card.pso(&text, s!("sky_mean")), [1, 1, 1]));
            }
            passes.push((card.pso(&text, s!("occ_scroll")), [16, 16, 16]));
            passes.push((card.pso(&text, s!("occ_carve")), [wide().div_ceil(64), high().div_ceil(64), 1]));
            passes.push((card.pso(&text, s!("occ_solid")), [wide().div_ceil(16), high().div_ceil(16), 1]));
            if way == Way::Simple {
                passes.extend(kept::tests::steps(&card, &text, (wide(), high())));
                passes.push((card.pso(&text, s!("simple_probes")), [0, 0, 1]));
            } else {
                passes.push((card.pso(&text, s!("trace")), [0, 0, 1]));
                passes.push((card.pso(&text, s!("filter")), [0, 0, 1]));
            }
            passes.push((card.pso(&text, s!("keep_view")), [wide().div_ceil(16), high().div_ceil(16), 1]));
            passes.push((card.pso(&text, s!("gathered")), [probes().div_ceil(64), 1, 1]));
            let shaded = source_with(true, false, &["OCC_OWN", "OCC_NO_BODIES", "CAR_SHADE"]);
            let hist = format!("{}\n{}", super::super::histfill::SOURCE, r#"
                [numthreads(8, 8, 1)]
                void inspect(uint3 id : SV_DispatchThreadID) {
                    if (id.x < width && id.y < height) words.Store2((id.y * width + id.x) * 8, uint2(light[id.xy], counts[id.xy]));
                }"#);
            let cube = cube(&card);
            Bench {
                car_shade: card.pso(&shaded, s!("car_shade")),
                moved: card.pso(&hist, s!("moved")),
                fill: card.pso(&hist, s!("fill")),
                back: card.pso(&hist, s!("back")),
                inspect: card.pso(&hist, s!("inspect")),
                sky: card.buffer(&vec![0u8; SKY_BYTES as usize]),
                occ: card.buffer(&vec![0u8; OCC_BYTES]),
                halves: card.buffer(&vec![0u8; half_bytes(tiles()) as usize * 2]),
                card,
                way,
                shade,
                sunny,
                beside: 15,
                cube,
                passes,
                frame: 1,
                lit: Vec::new(),
                probes: Vec::new(),
                kept: None,
                repeat: 1,
                took: [0.0; 4],
            }
        }

        /// As new: nothing kept of the frames before.
        fn afresh(&mut self) {
            self.sky = self.card.buffer(&vec![0u8; SKY_BYTES as usize]);
            self.occ = self.card.buffer(&vec![0u8; OCC_BYTES]);
            self.halves = self.card.buffer(&vec![0u8; half_bytes(tiles()) as usize * 2]);
            (self.frame, self.kept) = (1, None);
            self.lit.clear();
        }

        /// The probes' light of a frame.
        fn trace(&mut self, scene: &[Solid], seen: &Seen) {
            let card = &self.card;
            let n8 = |n: V3| (0..3).fold(0u32, |w, k| w | (((n[k] * 0.5 + 0.5) * 255.0).round() as u32) << (8 * k));
            let mut records = Vec::with_capacity((probes() * 3) as usize);
            for t in 0..probes() {
                let (x, y) = ((t % across()) * tile() + tile() / 2, (t / across()) * tile() + tile() / 2);
                let (z, n, _) = if t < tiles() && y < high() { seen.at[(y * wide() + x) as usize] } else { (0.0, [0.0, 0.0, 1.0], 0) };
                records.extend([x | (y & 0x1fff) << 13, if z > 0.0 { z } else { -1.0 }.to_bits(), n8(n)]);
            }
            let bytes = |f: &dyn Fn(&(f32, V3, usize)) -> [u8; 4]| seen.at.iter().flat_map(f).collect::<Vec<u8>>();
            let depth = bytes(&|s| if s.0 > 0.0 { 1.0 - NEAR / s.0 } else { 0.0f32 }.to_le_bytes());
            let depth = card.texture(wide(), high(), DXGI_FORMAT_R32_FLOAT, 4, &depth, false);
            let albedo = bytes(&|s| {
                let c = if s.0 > 0.0 { (scene[s.2].2.powf(1.0 / 2.2) * 255.0).round() as u8 } else { 0 };
                [c, c, c, 255]
            });
            let albedo = card.texture(wide(), high(), DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4, &albedo, false);
            let stencil: Vec<u8> = seen.at.iter().flat_map(|s| [0, 0, 0, 0, if s.0 > 0.0 && scene[s.2].3 { 0x42 } else { 0 }, 0, 0, 0]).collect();
            let stencil = card.texture(wide(), high(), DXGI_FORMAT_R32G32_UINT, 8, &stencil, false);
            let history = !self.lit.is_empty();
            let none = vec![0u8; (wide() / 2 * (high() / 2) * 8) as usize];
            let lit = card.texture(wide() / 2, high() / 2, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, if history { &self.lit } else { &none }, true);
            let image = card.texture(2048, 1024, DXGI_FORMAT_R32_UINT, 4, &vec![0u8; 2048 * 1024 * 4], true);
            let mut camera = vec![0u32; 72];
            camera[2] = NEAR.to_bits();
            for (i, v) in seen.camera.rows.iter().flatten().enumerate() {
                camera[4 + i] = v.to_bits();
            }
            (camera[17], camera[18]) = ((wide() as f32).to_bits(), (high() as f32).to_bits());
            let mut globals = vec![0u32; 256];
            for k in 0..3 {
                globals[236 + k] = seen.camera.eye[k].to_bits();
            }
            let (camera, globals) = (card.input(&bytes32(&camera)), card.input(&bytes32(&globals)));
            let k = card.input(&bytes32(&[K.to_bits(), (1.0 / K).to_bits(), 0, 0]));
            let records = card.buffer(&bytes32(&records));
            let means = card.buffer(&vec![0u8; (probes() * 4) as usize]);
            let flags = card.buffer(&vec![0u8; (probes() * 4) as usize]);
            let words = card.buffer(&vec![0u8; (probes() * 64 * 8) as usize]);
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
            (c[0], c[2], c[3], c[4], c[5], c[6], c[7]) = (self.frame, wide(), high(), probes(), tiles(), u32::from(history), 1);
            (c[8], c[9], c[10], c[11], c[12]) = (STEPS, REACH.to_bits(), wide() / 2, high() / 2, INTERIOR_BITS);
            (c[13], c[14], c[15], c[16], c[17], c[23]) = (1, 1, 1, tile(), 1, sets());
            c[24] = HY_EXPIRE | HY_SUN | HY_SCRUB | HY_SCALE | HY_JITTER | HY_SKY_CUBE | HY_ROBUST | HY_REJECT_FILL | HY_OCC_QUICK | HY_LOCAL_CAP | HY_REPROJECT | HY_EYE;
            c[24] |= if self.way == Way::Simple { super::HY_CAR_SKY } else { HY_FILTER1 };
            (c[19], c[25], c[27]) = (u32::from(history), MEAN_LIFE, 1.0f32.to_bits());
            let mut g4 = [0u32; G4_CONSTANTS as usize];
            g4[0] = 1 | 4 | 8;
            // SAFETY: slots of our heap, live resources, an open list, our root signature and pipelines.
            unsafe {
                let d = &card.device;
                d.CreateShaderResourceView(&depth, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
                d.CreateShaderResourceView(&stencil, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
                d.CreateUnorderedAccessView(&image, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
                d.CreateUnorderedAccessView(&lit, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
                d.CreateShaderResourceView(&albedo, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0)), at(5));
                d.CreateShaderResourceView(&self.cube, Some(&srv_faces(DXGI_FORMAT_R11G11B10_FLOAT)), at(7));
                d.CreateUnorderedAccessView(&self.occ, None::<&ID3D12Resource>, Some(&raw), at(8));
                let gpu = |r: &ID3D12Resource| r.GetGPUVirtualAddress();
                let views = [
                    (P_WORDS, gpu(&words)),
                    (P_CAMERA, gpu(&camera)),
                    (P_K_NOW, gpu(&k)),
                    (P_K_BEFORE, gpu(&k)),
                    (P_RECORDS, gpu(&records)),
                    (P_MEANS, gpu(&means)),
                    (P_FLAGS, gpu(&flags)),
                    (P_SKY, gpu(&self.sky)),
                    (P_GLOBALS, gpu(&globals)),
                ];
                let l = &card.list;
                let clocks = [Clock::new(card), Clock::new(card)];
                bind(l, &card.pass, table, &views);
                l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.as_ptr().cast(), 0);
                for (i, (pso, [x, y, z])) in self.passes.iter().enumerate() {
                    l.SetPipelineState(pso);
                    // A group a probe: the trace or the simple light, and the filter.
                    let timed = *x == 0;
                    let (x, y) = if timed { probe_groups(u64::from(probes())) } else { (*x, *y) };
                    if timed && clocks[1].free() {
                        clocks[1].tick(l, 0);
                    }
                    for _ in 0..if timed { self.repeat } else { 1 } {
                        l.Dispatch(x, y, *z);
                        card.uav_barrier();
                    }
                    if timed && clocks[1].free() {
                        clocks[1].tick(l, 1);
                    }
                    if i == 0 && self.shade {
                        l.SetComputeRootUnorderedAccessView(P_WORDS, gpu(&self.halves));
                        l.SetComputeRoot32BitConstants(P_CONSTANTS, 1, [half_of(self.frame, half_bytes(tiles()))].as_ptr().cast(), 1);
                        l.SetPipelineState(&self.car_shade);
                        clocks[0].tick(l, 0);
                        for _ in 0..self.repeat {
                            let (x, y) = probe_groups(u64::from(tiles()));
                            l.Dispatch(x, y, 1);
                            card.uav_barrier();
                        }
                        clocks[0].tick(l, 1);
                        bind(l, &card.pass, table, &views);
                        l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                        l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.as_ptr().cast(), 0);
                    }
                }
                card.run();
                if self.shade {
                    self.took[0] = clocks[0].ms(card) / f64::from(self.repeat);
                }
                self.took[1] = clocks[1].ms(card) / f64::from(self.repeat);
            }
            let word = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
            let got = card.read(&means, 0, u64::from(probes()) * 4);
            let placed = card.read(&records, 0, u64::from(probes()) * 12);
            self.probes = placed
                .chunks_exact(12)
                .zip(got.chunks_exact(4))
                .map(|(r, m)| {
                    let (at, z, n) = (word(&r[..4]), f32::from_bits(word(&r[4..8])), word(&r[8..]));
                    let n: V3 = std::array::from_fn(|k| (n >> (8 * k) & 255) as f32 / 127.5 - 1.0);
                    (z >= 0.0).then(|| (along(seen.camera.eye, seen.camera.ray((at & 0x1fff) as f32, (at >> 13 & 0x1fff) as f32), z), n, f32::from_bits(word(m))))
                })
                .collect();
            self.frame += 1;
        }

        /// A frame: the probes, a resolve after the title's (up to 15 frames held, less within 32 pixels of a vehicle, none
        /// where the ground was hidden), the history fill, and the picture the next frame reads.
        fn go(&mut self, scene: &[Solid], camera: Camera) {
            let seen = look(scene, camera);
            self.trace(scene, &seen);
            let is_car = |x: i32, y: i32| {
                let s = &seen.at[(y.clamp(0, high() as i32 - 1) as u32 * wide() + x.clamp(0, wide() as i32 - 1) as u32) as usize];
                s.0 > 0.0 && scene[s.2].3
            };
            let (lit, kept, beside, sunny) = (&self.probes, &self.kept, self.beside, self.sunny);
            let now: Vec<(f32, u8)> = pixels(|x, y| {
                let (z, n, i) = seen.at[(y * wide() + x) as usize];
                if z <= 0.0 {
                    return (0.0, 15);
                }
                let p = along(camera.eye, camera.ray(x as f32, y as f32), z);
                let new = gathered(lit, p, n, x, y);
                if scene[i].3 {
                    return (new, 0x80 | 1);
                }
                let mut held = 1;
                let mut light = new;
                if let Some(k) = kept {
                    let (px, py, pz) = k.camera.pixel(p);
                    if pz > 0.1 && px >= 0.0 && py >= 0.0 && px < wide() as f32 - 1.5 && py < high() as f32 - 1.5 {
                        let (x0, y0) = (px as usize, py as usize);
                        let (fx, fy) = (px - x0 as f32, py - y0 as f32);
                        let (mut sum, mut all, mut least) = (0.0, 0.0, 15u8);
                        for (i, j, w) in [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)] {
                            let at = (y0 + j) * wide() as usize + x0 + i;
                            if k.counts[at] < 64 && (k.depth[at] - pz).abs() < 0.05 * pz {
                                sum += w * k.light[at];
                                all += w;
                                least = least.min(k.counts[at] & 15);
                            }
                        }
                        if all > 0.3 {
                            let near = [(0, 0), (32, 0), (-32, 0), (0, 32), (0, -32), (22, 22), (-22, 22), (22, -22), (-22, -22)].iter().any(|(i, j)| is_car(x as i32 + i, y as i32 + j));
                            held = (least + 1).min(if near { beside } else { 15 });
                            light = sum / all + (new - sum / all) / f32::from(held);
                        }
                    }
                }
                (light, held)
            });
            let light: Vec<u8> = now.iter().flat_map(|l| e5(l.0).to_le_bytes()).collect();
            let counts: Vec<u8> = now.iter().map(|l| l.1).collect();
            let depth: Vec<u8> = seen.at.iter().flat_map(|s| half_bits(s.0).to_le_bytes()).collect();
            let after = self.filled(&light, &counts, &depth);
            let (light, counts): (Vec<f32>, Vec<u8>) = after
                .chunks_exact(8)
                .map(|b| {
                    let w = u32::from_le_bytes(b[..4].try_into().unwrap());
                    ((w >> 9 & 511) as f32 * 2f32.powi((w >> 27) as i32 - 24), b[4])
                })
                .unzip();
            let lit: Vec<[u8; 8]> = pixels(|x, y| {
                if x % 2 != 0 || y % 2 != 0 {
                    return [0; 8];
                }
                let at = (y * wide() + x) as usize;
                let (z, n, i) = seen.at[at];
                let d = camera.ray(x as f32, y as f32);
                let l = if z > 0.0 { scene[i].2 * (light[at] + sun(sunny, scene, along(camera.eye, d, z), n)) } else { sky_at(unit(d)) / K };
                let (l, z) = (half_bits(l).to_le_bytes(), half_bits(z).to_le_bytes());
                [l[0], l[1], l[0], l[1], l[0], l[1], z[0], z[1]]
            });
            self.lit = lit.chunks_exact(wide() as usize).step_by(2).flat_map(|row| row.iter().step_by(2).flatten().copied()).collect();
            self.kept = Some(Kept { light, counts, camera, depth: seen.at.iter().map(|s| s.0).collect() });
        }

        /// The history fill over a resolve's images, as in play.
        fn filled(&mut self, light: &[u8], counts: &[u8], depth: &[u8]) -> Vec<u8> {
            let card = &self.card;
            let light = card.texture(wide(), high(), DXGI_FORMAT_R32_UINT, 4, light, true);
            let counts = card.texture(wide(), high(), DXGI_FORMAT_R8_UINT, 1, counts, true);
            let depth = card.texture(wide(), high(), DXGI_FORMAT_R16_FLOAT, 2, depth, true);
            let bytes = (wide() * high() * 8) as usize;
            let worked = card.buffer(&vec![0; bytes]);
            let (cpu, table) = card.pass.table(&card.device);
            let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * card.pass.step) as usize };
            let half = if self.shade { half_bytes(tiles()) } else { 0 };
            // SAFETY: slots of the test's heap; textures and buffers live through the readback; an open list.
            unsafe {
                card.device.CreateUnorderedAccessView(&light, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
                card.device.CreateUnorderedAccessView(&counts, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R8_UINT)), at(4));
                card.device.CreateUnorderedAccessView(&depth, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16_FLOAT)), at(8));
                bind(&card.list, &card.pass, table, &[(P_WORDS, worked.GetGPUVirtualAddress()), (P_MEANS, self.halves.GetGPUVirtualAddress())]);
                let clock = Clock::new(card);
                let alone = Clock::new(card);
                if self.repeat > 1 {
                    // For the time: the shade's move alone, before the fill marks the shade used.
                    card.list.SetComputeRoot32BitConstants(P_CONSTANTS, 5, [wide(), high(), 3, 0, half].as_ptr().cast(), 0);
                    card.list.SetPipelineState(if self.shade { &self.moved } else { &self.inspect });
                    alone.tick(&card.list, 0);
                    for _ in 0..self.repeat {
                        card.list.Dispatch(wide().div_ceil(8), high().div_ceil(8), 1);
                        card.uav_barrier();
                    }
                    alone.tick(&card.list, 1);
                }
                clock.tick(&card.list, 0);
                let rounds = (0..super::super::histfill::ROUNDS).flat_map(|i| [(&self.fill, u32::from(i == 0)), (&self.back, 0)]);
                for (pso, far) in self.shade.then_some((&self.moved, 0)).into_iter().chain(rounds) {
                    card.list.SetComputeRoot32BitConstants(P_CONSTANTS, 5, [wide(), high(), 3, far, half].as_ptr().cast(), 0);
                    card.list.SetPipelineState(pso);
                    card.list.Dispatch(wide().div_ceil(8), high().div_ceil(8), 1);
                    card.uav_barrier();
                }
                clock.tick(&card.list, 1);
                card.list.SetPipelineState(&self.inspect);
                card.list.Dispatch(wide().div_ceil(8), high().div_ceil(8), 1);
                card.uav_barrier();
                card.run();
                self.took[2] = clock.ms(card);
                if self.repeat > 1 {
                    self.took[3] = alone.ms(card) / f64::from(self.repeat);
                }
            }
            card.read(&worked, 0, bytes as u64)
        }

        /// The light of the road at (x, y), a mean about it (none where it is not in view).
        fn at(&self, x: f32, y: f32) -> Option<f32> {
            let k = self.kept.as_ref()?;
            let (px, py, z) = k.camera.pixel([x, y, 0.1]);
            if z < 0.2 || px < 0.0 || py < 0.0 || px >= wide() as f32 || py >= high() as f32 {
                return None;
            }
            let at = py as usize * wide() as usize + px as usize;
            (k.counts[at] < 64 && (k.depth[at] - z).abs() < 0.02 * z).then(|| k.light[at])
        }
    }

    /// A place on the road by a car's middle: how far to its right, how far ahead (its side is at 0.9, its rear at -2.25).
    type Place = (&'static str, [f32; 2]);
    const ROUND: [Place; 8] = [
        ("under the rear", [0.0, -2.1]),
        ("0.2 m behind", [0.0, -2.45]),
        ("0.5 m behind", [0.3, -2.75]),
        ("1 m behind", [-0.3, -3.25]),
        ("0.2 m beside", [1.1, -1.0]),
        ("0.5 m beside", [1.4, -0.5]),
        ("1 m beside", [-1.9, -1.2]),
        ("2 m beside", [2.9, -1.0]),
    ];
    /// By the side of a car that drives past a standing camera.
    const PAST: [Place; 7] = [
        ("0.2 m beside", [-1.1, 0.0]),
        ("0.5 m beside", [-1.4, 0.5]),
        ("1.5 m beside", [-2.4, 0.0]),
        ("0.3 m behind", [-0.3, -2.55]),
        ("1 m behind", [0.0, -3.25]),
        ("2 m behind", [0.0, -4.25]),
        ("3 m behind", [0.0, -5.25]),
    ];

    /// The light of a place to that of the same place without the car, the truth of it, and its largest step from frame to
    /// frame.
    struct Got {
        name: &'static str,
        light: f32,
        real: f32,
        step: f32,
    }

    /// Over some frames of a car driven at `speed` metres a frame, the camera behind it or, `past`, standing by the road.
    /// Places not in view are left out.
    fn drive(b: &mut Bench, speed: f32, past: bool, beside: u8) -> Vec<Got> {
        let n = 26;
        let at: &[Place] = if past { &PAST } else { &ROUND };
        let begin = if past { -speed * (n - 4) as f32 } else { 0.0 };
        let mut run = |car: bool| {
            b.afresh();
            b.beside = beside;
            // The street as a player's camera has seen it: its sky and its walls too.
            for i in 0..3 {
                for (yaw, pitch) in [(90.0, -25.0), (90.0, -70.0), (0.0, -35.0), (180.0, -35.0), (270.0, -25.0)] {
                    for _ in 0..4 {
                        b.trace(&street(None), &look(&street(None), Camera::new([0.0, -8.0 + 7.0 * i as f32, 2.0], yaw, pitch)));
                    }
                }
            }
            let mut got: Vec<Vec<f32>> = vec![Vec::new(); at.len()];
            for i in 0..n {
                let y = begin + i as f32 * speed;
                let scene = street(car.then_some([0.0, y]));
                b.go(&scene, if past { Camera::new([-7.0, -1.5, 2.4], 0.0, 14.0) } else { Camera::new([0.0, y - 9.0, 3.6], 90.0, 12.0) });
                if i + 8 >= n {
                    for (g, (_, at)) in got.iter_mut().zip(at) {
                        // (The sun with it, where there is one: what the eye sees of the road.)
                        g.extend(b.at(at[0], y + at[1]).map(|l| l + sun(b.sunny, &scene, [at[0], y + at[1], 0.1], [0.0, 0.0, 1.0])));
                    }
                }
            }
            got
        };
        let with = run(true);
        let without = run(false);
        let add = if b.sunny { SUN * unit([-0.4, 0.2, 0.9])[2] } else { 0.0 };
        let (car, none) = (street(Some([0.0, 0.0])), street(None));
        with.iter()
            .zip(&without)
            .zip(at)
            .filter(|((a, b), _)| a.len() >= 6 && b.len() >= 6)
            .map(|((a, w), (name, at))| {
                let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
                let direct = sun(b.sunny, &car, [at[0], at[1], 0.1], [0.0, 0.0, 1.0]) * K;
                let real = (truth(&car, at[0], at[1]) + direct) / (truth(&none, at[0], at[1]) + add);
                Got { name, light: mean(a) / mean(w), real, step: a.windows(2).map(|s| (s[1] - s[0]).abs()).fold(0.0, f32::max) / mean(w) }
            })
            .collect()
    }

    /// The mean distance from the truth.
    fn error(got: &[Got]) -> f32 {
        got.iter().map(|g| (g.light - g.real).abs()).sum::<f32>() / got.len() as f32
    }
    fn table(what: &str, new: &[Got], old: &[Got]) {
        println!("{what}: truth | with the shade (largest step) | without; mean error {:.3} and {:.3}", error(new), error(old));
        for (a, b) in new.iter().zip(old) {
            println!("  {:16} {:.2} | {:.2} ({:.3}) | {:.2} ({:.3})", a.name, a.real, a.light, a.step, b.light, b.step);
        }
    }
    /// What holds of a car's shade wherever it is: near the truth, no darker patch about the car than there is, none left
    /// behind it, steady.
    /// Close to the truth at every place; where the trace was already further off without the shade, at least nearer.
    fn good(what: &str, new: &[Got], old: &[Got]) {
        assert!(new.len() >= 5, "{what}: {} places in view", new.len());
        assert!(error(new) < 0.12, "{what}: {:.3} from the truth", error(new));
        for (g, o) in new.iter().zip(old) {
            let off = (g.light - g.real).abs();
            assert!(off < 0.25 || off < (o.light - o.real).abs(), "{what}, {}: {:.2}, not {:.2}", g.name, g.light, g.real);
            assert!(g.real < 0.95 || g.light > 0.85 || g.light > o.light - 0.03, "{what}, {}: a dark patch, {:.2}", g.name, g.light);
        }
    }

    /// A car in the shade of houses: the road under and beside it is darker by about as much of the sky and the street as
    /// the car hides, standing, driven with the camera behind it and driving past, and is as before a metre or two away.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored carshade"]
    fn a_car_darkens_the_road_in_shade_and_takes_it_along() {
        let _size = sized([1280, 720, 32, 4]);
        let (mut new, mut old) = (Bench::new(Way::Trace, true, false), Bench::new(Way::Trace, false, false));
        let mut sums = [0.0, 0.0];
        for (what, speed, past, beside) in [
            ("standing", 0.0, false, 15),
            ("driven", 0.47, false, 6),
            ("driven, the frames beside it dropped", 0.47, false, 2),
            ("driving past", 0.35, true, 6),
            ("driving past, the frames beside it dropped", 0.35, true, 2),
            ("standing, from its side", 0.0, true, 15),
        ] {
            let (a, b) = (drive(&mut new, speed, past, beside), drive(&mut old, speed, past, beside));
            table(what, &a, &b);
            good(what, &a, &b);
            sums = [sums[0] + error(&a), sums[1] + error(&b)];
        }
        assert!(sums[0] < 0.7 * sums[1], "no better than without: {sums:?}");
    }

    /// The simple light, which found no vehicle at all: the road was as light under a car as beside it.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored carshade"]
    fn a_car_darkens_the_road_under_the_simple_light_too() {
        let _size = sized([1280, 720, 32, 4]);
        let (mut new, mut old) = (Bench::new(Way::Simple, true, false), Bench::new(Way::Simple, false, false));
        for (what, speed, past) in [("driven", 0.47, false), ("driving past", 0.35, true)] {
            let (a, b) = (drive(&mut new, speed, past, 2), drive(&mut old, speed, past, 2));
            table(what, &a, &b);
            good(what, &a, &b);
            assert!(error(&a) < 0.7 * error(&b), "{what}: no better than without");
        }
    }

    /// At other render sizes and qualities of the title's grid.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored carshade"]
    fn a_car_darkens_the_road_at_every_size_and_quality() {
        for size in [[1920, 1072, 32, 4], [848, 480, 32, 2], [1280, 720, 8, 1]] {
            let _size = sized(size);
            let (mut new, mut old) = (Bench::new(Way::Trace, true, false), Bench::new(Way::Trace, false, false));
            let (a, b) = (drive(&mut new, 0.47, false, 2), drive(&mut old, 0.47, false, 2));
            let what = format!("driven at {size:?}");
            table(&what, &a, &b);
            good(&what, &a, &b);
        }
    }

    /// In the sun the road is as it was: its light is the sun's.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored carshade"]
    fn a_car_in_the_sun_is_as_before() {
        let _size = sized([1280, 720, 32, 4]);
        let (mut new, mut old) = (Bench::new(Way::Trace, true, true), Bench::new(Way::Trace, false, true));
        for (what, speed, past) in [("driven in the sun", 0.47, false), ("driving past in the sun", 0.35, true)] {
            let (a, b) = (drive(&mut new, speed, past, 2), drive(&mut old, speed, past, 2));
            table(what, &a, &b);
            for (a, b) in a.iter().zip(&b).filter(|(a, _)| a.real > 0.8) {
                assert!((a.light - b.light).abs() < 0.08 && a.light > 0.88, "{what}, {}: {:.2}, before {:.2}", a.name, a.light, b.light);
            }
        }
    }

    /// The passes' time on the card with the shade and without: its own pass, the trace and its filter, the history fill.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored carshade"]
    fn the_time_on_the_card() {
        for (way, size) in [(Way::Trace, [1280, 720, 32, 4]), (Way::Trace, [1920, 1072, 32, 4]), (Way::Trace, [1280, 720, 8, 1]), (Way::Simple, [1920, 1072, 32, 4])] {
            let _size = sized(size);
            let mut both = [Bench::new(way, false, false), Bench::new(way, true, false)];
            let mut least = [[f64::MAX; 4]; 2];
            // In turn, so that the card's clock is the same for both.
            for i in 0..24 {
                for (b, least) in both.iter_mut().zip(&mut least) {
                    b.beside = 6;
                    b.repeat = if i < 8 { 1 } else { 50 };
                    let y = i as f32 * 0.47;
                    b.go(&street(Some([0.0, y])), Camera::new([0.0, y - 7.0, 2.6], 90.0, 12.0));
                    if i >= 8 {
                        *least = std::array::from_fn(|k| least[k].min(b.took[k]));
                    }
                }
            }
            for (l, what) in least.iter().zip(["without", "with"]) {
                println!("{way:?} at {size:?}, {what}: its pass {:.4}, the light {:.4}, the fill {:.4}, the shade's move in it {:.4} ms", if what == "with" { l[0] } else { 0.0 }, l[1], l[2], if what == "with" { l[3] } else { 0.0 });
            }
        }
    }

    /// The parts compile with every other part the pass's text can have.
    #[test]
    fn the_shades_parts_compile() {
        let compile = |text: &str, entry| crate::host::compile(text, entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{e}"));
        let text = source_with(true, false, &["OCC_OWN", "OCC_NO_BODIES", "KEPT_LIGHT", "WORLD_CACHE", "PROBE_TERMS", "CAR_SHADE"]);
        compile(&text, s!("car_shade"));
        compile(&text, s!("trace"));
        for entry in [s!("moved"), s!("fill"), s!("back")] {
            compile(super::super::histfill::SOURCE, entry);
        }
        assert!(!super::asked(None) && !super::asked(Some("0")) && super::asked(Some("1")));
    }
}
