//! The room's level from places in the world (with the lighting set; `LARP_PROBE_ROOM_PLACES=0` leaves it out).
//!
//! The light a probe's ray inside takes where it reaches nothing on screen, and the least it takes where it does, is one
//! level of the room (`lamp_term_miss`). It was a mean over the probes on screen, so it changed with the way the camera
//! looked, and easing it only traded the change for a lag. Here the surfaces of the room are remembered as
//! places (`screenprobes_room.hlsli`): points of the world, one for each cell and way it faces, whose light is worked out
//! at the same point whatever the view, and the level is the mean over those about the player.

use super::*;

pub(super) const HY_PLACES: u32 = 1 << 27;
/// Places, their bytes, the groups' sums and the head after them (`RP_*` of the shader).
const SLOTS: u64 = 32768;
const STORE_BYTES: u64 = SLOTS * 64 + 512 * 80 + 144;

/// Whether `value` of the switch leaves it on: all but `0`.
fn asked(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = light_set() && asked(std::env::var("LARP_PROBE_ROOM_PLACES").ok().as_deref());
        if on {
            tracing::info!("screen probes: the room's level from places in the world, not from the view (LARP_PROBE_ROOM_PLACES=0 leaves it out)");
        }
        on
    })
}

/// The store of the places and its programs.
pub(super) struct Places {
    pub(super) store: ID3D12Resource,
    /// New places and the player's, every place, the level.
    steps: [ID3D12PipelineState; 3],
}

impl Places {
    fn made(device: &ID3D12Device, make: impl Fn(windows::core::PCSTR) -> windows::core::Result<ID3D12PipelineState>) -> windows::core::Result<Places> {
        use windows::core::s;
        Ok(Places { store: buffer(device, STORE_BYTES)?, steps: [make(s!("room_find"))?, make(s!("room_places"))?, make(s!("room_level"))?] })
    }

    /// The passes, after the grid's fill and before the trace, with the trace's bindings set; a barrier after each. The
    /// store stays bound at u0.
    pub(super) fn record(&self, l: &ID3D12GraphicsCommandList, barrier: impl Fn()) {
        for (step, groups) in self.steps.iter().zip([1, (SLOTS / 64) as u32, 1]) {
            // SAFETY: an open list with our root signature and views bound; our live buffer and pipelines.
            unsafe {
                l.SetComputeRootUnorderedAccessView(P_WORDS, self.store.GetGPUVirtualAddress());
                l.SetPipelineState(step);
                l.Dispatch(groups, 1, 1);
            }
            barrier();
        }
    }
}

/// The places, made with the switch.
pub(super) fn places(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<Places> {
    if !on() {
        return None;
    }
    Places::made(device, |entry| {
        let codes = crate::ours::codes(source(), &[entry], windows::core::s!("cs_5_1"))?;
        crate::pipeline::ours_compute(device, root, root_bytes, &codes[0])
    })
    .map_err(|e| tracing::error!("screen probes: the room's places could not be made ({e}); the level is the view's"))
    .ok()
}

#[cfg(test)]
mod tests {
    use super::super::worldcache::tests::{CELLS, Card, bytes32, consts, half_bits};
    use super::*;
    use windows::core::s;

    const W: u32 = 256;
    const H: u32 = 128;
    const TILE: u32 = 8;
    const PROBES: u32 = (W / TILE) * (H / TILE);
    /// The depth's scale (depth = 1 - NEAR / z).
    const NEAR: f32 = 0.05;
    type V3 = [f32; 3];
    fn dot(a: V3, b: V3) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }
    fn add(a: V3, b: V3, t: f32) -> V3 {
        std::array::from_fn(|k| a[k] + b[k] * t)
    }
    fn lum(c: V3) -> f32 {
        dot(c, [0.2126, 0.7152, 0.0722])
    }

    #[test]
    fn on_unless_left_out_and_leaves_the_pass_alone() {
        assert!(!asked(Some("0")) && !asked(Some(" 0 ")));
        for v in [None, Some(""), Some("1"), Some("on")] {
            assert!(asked(v), "{v:?}");
        }
        let off = source_with(true, false, &["WORLD_CACHE"]);
        let on = source_with(true, false, &["WORLD_CACHE", "ROOM_PLACES"]);
        assert!(!off.contains("void room_places") && on.contains("void room_places"));
        for entry in [s!("room_find"), s!("room_places"), s!("room_level")] {
            crate::host::compile(&on, entry, s!("cs_5_1")).expect("the places' entry compiles");
        }
        let code = |text: &str, entry| crate::host::compile(text, entry, s!("cs_5_1")).expect("compiles");
        // (The trace too reads nothing new, but the compiler orders so large a program by the rest of the text.)
        for entry in [s!("filter"), s!("place"), s!("sky_mean")] {
            // SAFETY: a static string.
            let name = unsafe { entry.to_string() }.unwrap_or_default();
            let (a, b) = (code(&off, entry), code(&on, entry));
            assert!(a == b, "{name}: a program that does not change changed");
        }
        assert!(code(&off, s!("lamp_level")) != code(&on, s!("lamp_level")));
    }

    /// A camera that is no camera (a block of zeros, a place that is no number or has no end) neither keeps the card in
    /// the walk to the player's place for ever nor stays in the store as that place.
    #[test]
    fn a_broken_camera_ends_and_is_not_kept() {
        let card = Card::software();
        let text = source_with(true, false, &["WORLD_CACHE", "OCC_OWN", "OCC_NO_BODIES", "ROOM_PLACES"]);
        let places = Places::made(&card.device, |entry| Ok(card.pso(&text, entry))).expect("the places");
        // SAFETY: our live buffer.
        let gpu = |r: &ID3D12Resource| unsafe { r.GetGPUVirtualAddress() };
        let head = SLOTS * 64 + 512 * 80;
        let player = [3.0f32, 2.0, 1.0, 1.0];
        let camera_of = |rows: [f32; 9]| {
            let mut c = vec![0u32; 72];
            c[4..13].copy_from_slice(&rows.map(f32::to_bits));
            (c[17], c[18]) = ((W as f32).to_bits(), (H as f32).to_bits());
            card.input(&bytes32(&c))
        };
        let whole = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0];
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        let cases = [
            ("zeros", [0.0; 9], [3.0, 2.0, 1.5]),
            ("rows without a number", [nan; 9], [3.0, 2.0, 1.5]),
            ("a place without a number", whole, [nan; 3]),
            ("a place without an end", whole, [inf, 2.0, 1.5]),
            ("rows without an end", [inf; 9], [3.0, 2.0, 1.5]),
            ("a camera", whole, [3.0, 2.0, 1.5]),
        ];
        for (what, rows, eye) in cases {
            // The place kept before: whole, and broken as an earlier frame may have left it.
            for kept in [player, [nan, nan, nan, 1.0]] {
                let mut store = vec![0u8; STORE_BYTES as usize];
                store[head as usize + 64..head as usize + 80].copy_from_slice(&bytes32(&kept.map(f32::to_bits)));
                let words = card.buffer(&store);
                // (The places write their own store, whatever is bound.)
                // SAFETY: an open list; live buffers of at least the bytes copied.
                unsafe { card.list.CopyBufferRegion(&places.store, 0, &words, 0, STORE_BYTES) };
                card.run();
                let mut g = vec![0u32; 256];
                g[236..239].copy_from_slice(&eye.map(f32::to_bits));
                let (camera, globals, zeros) = (camera_of(rows), card.input(&bytes32(&g)), card.buffer(&[0u8; 4096]));
                let sky = card.buffer(&vec![0u8; SKY_BYTES as usize]);
                let occ = card.buffer(&vec![0u8; 64 * 64 * 64 * 4 + 16]);
                let (cpu, table) = card.pass.table(&card.device);
                let raw = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 64 * 64 * 64 + 4, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW },
                    },
                };
                let mut c = [0u32; CONSTANTS as usize];
                (c[2], c[3], c[23], c[24], c[27]) = (W, H, 1, HY_PLACES, 1.0f32.to_bits());
                // SAFETY: a slot of our heap; live buffers; an open list; our heap, root signature and pipelines.
                unsafe {
                    card.device.CreateUnorderedAccessView(&occ, None::<&ID3D12Resource>, Some(&raw), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (8 * card.pass.step) as usize });
                    let l = &card.list;
                    let zero = gpu(&zeros);
                    bind(
                        l,
                        &card.pass,
                        table,
                        &[(P_WORDS, gpu(&words)), (P_CAMERA, gpu(&camera)), (P_RECORDS, zero), (P_MEANS, zero), (P_FLAGS, zero), (P_SKY, gpu(&sky)), (P_GLOBALS, gpu(&globals))],
                    );
                    l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                    // (The occupancy grid is bound.)
                    let g4 = [8u32, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                    l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.as_ptr().cast(), 0);
                    places.record(l, || card.uav_barrier());
                }
                assert!(card.run_within(std::time::Duration::from_secs(20)), "{what}: the pass ends");
                let at: Vec<f32> = card.read(&places.store, head + 64, 16).chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
                assert!(at.iter().all(|v| v.is_finite()), "{what}, {kept:?} kept: the player's place is {at:?}");
                let real = what == "a camera" || kept == player;
                assert_eq!(at[..3] != [0.0; 3], real, "{what}, {kept:?} kept: a place there is, or none: {at:?}");
            }
        }
    }

    /// A solid box of one colour.
    struct Solid(V3, V3, f32);
    /// Two rooms: a lit one (x 0..6, y 0..5) with a dark wall, a bright one, a couch and a window in its west wall, and a
    /// darker one (x 6.3..11) through a doorway.
    fn scene() -> Vec<Solid> {
        vec![
            Solid([-1.0, -1.0, -1.0], [12.0, 6.0, 0.0], 0.25),
            Solid([-1.0, -1.0, 2.7], [12.0, 6.0, 3.7], 0.6),
            Solid([-1.0, -1.0, 0.0], [0.0, 1.8, 2.7], 0.45),
            Solid([-1.0, 3.2, 0.0], [0.0, 6.0, 2.7], 0.45),
            Solid([-1.0, 1.8, 0.0], [0.0, 3.2, 0.9], 0.45),
            Solid([-1.0, 1.8, 2.1], [0.0, 3.2, 2.7], 0.45),
            Solid([0.0, -1.0, 0.0], [12.0, 0.0, 2.7], 0.08),
            Solid([0.0, 5.0, 0.0], [12.0, 6.0, 2.7], 0.7),
            Solid([11.0, 0.0, 0.0], [12.0, 5.0, 2.7], 0.4),
            Solid([6.0, 0.0, 0.0], [6.3, 2.0, 2.7], 0.45),
            Solid([6.0, 3.0, 0.0], [6.3, 5.0, 2.7], 0.45),
            Solid([6.0, 2.0, 2.1], [6.3, 3.0, 2.7], 0.45),
            Solid([4.0, 3.9, 0.0], [5.8, 4.8, 0.8], 0.15),
        ]
    }
    /// The first surface along a ray: how far, its normal, its colour.
    fn hit(scene: &[Solid], o: V3, d: V3) -> (f32, V3, f32) {
        let mut best = (1e4, [0.0, 0.0, 1.0], 0.0);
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
            if t0 > 0.0 && t0 < t1 && t0 < best.0 {
                let mut n = [0.0; 3];
                n[axis] = -d[axis].signum();
                best = (t0, n, *rho);
            }
        }
        best
    }
    /// A lamp: where, how strong; round, reaching 5 m, as the title's records hold them.
    #[derive(Clone, Copy)]
    struct Lamp(V3, f32);
    const RANGE: f32 = 5.0;
    fn direct(lamps: &[Lamp], p: V3, n: V3) -> f32 {
        lamps
            .iter()
            .map(|l| {
                let v = add(l.0, p, -1.0);
                let d2 = dot(v, v);
                let win = (1.0 - (d2 / (RANGE * RANGE)).powi(2)).clamp(0.0, 1.0);
                l.1 * 0.01 / d2 * win * win * (dot(v, n) / d2.sqrt()).max(0.0) * 0.2766
            })
            .sum()
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Way {
        /// The mean over the probes on screen, eased by 0.08 a frame (without the switch).
        Steady,
        Places,
    }

    struct Bench {
        card: Card,
        way: Way,
        steps: Vec<(ID3D12PipelineState, [u32; 3])>,
        trace: ID3D12PipelineState,
        places: Option<Places>,
        sky: ID3D12Resource,
        occ: ID3D12Resource,
        cube: ID3D12Resource,
        list: ID3D12Resource,
        portals: ID3D12Resource,
        scene: Vec<Solid>,
        /// Hits read last frame's colour where last frame showed them (as in play), and the texels are filtered.
        past: Option<Past>,
        reproject: bool,
        /// The light store (`LARP_PROBE_WORLD_CACHE`), its fill's programs.
        cache: Option<(ID3D12Resource, [ID3D12PipelineState; 2])>,
        after: [ID3D12PipelineState; 2],
        texels: ID3D12Resource,
        /// What the last frame gave each probe that lies on a surface.
        given: Vec<Given>,
        frame: u32,
        /// How many times a frame records the places' passes, and the milliseconds they took on the card.
        repeat: u32,
        took: f64,
    }

    /// The frame before: its colour at half size with the depth in the alpha, and its camera.
    struct Past {
        lit: Vec<u8>,
        eye: V3,
        right: V3,
        up: V3,
        f: V3,
    }
    /// A probe's light: whether the frame before showed its place, its mean, and what its rays brought by how they ended
    /// (a surface read, a surface last frame did not show, nothing), light over 64 and rays.
    #[derive(Clone, Default)]
    struct Given {
        slot: usize,
        shown: bool,
        mean: f32,
        light: [f32; 3],
        rays: [u32; 3],
    }

    /// Layers of a 2D texture, readable by shaders.
    fn layers(card: &Card, w: u32, h: u32, format: DXGI_FORMAT, words: &[u32]) -> ID3D12Resource {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creations and copies on an open list, run before the upload buffers go.
        unsafe {
            card.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(w),
                        Height: h,
                        DepthOrArraySize: words.len() as u16,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut made,
                )
                .expect("a texture");
            let t = made.expect("a texture");
            let pitch = (w * 4).div_ceil(256) * 256;
            let mut held = Vec::new();
            for (k, word) in words.iter().enumerate() {
                let up = card.input(&bytes32(&vec![*word; (pitch * h / 4) as usize]));
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&t),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: k as u32 },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&up),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: w, Height: h, Depth: 1, RowPitch: pitch },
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

    const OCC_BYTES: u64 = 64 * 64 * 64 * 4 + 16 + 1024;

    impl Bench {
        fn new(way: Way) -> Bench {
            Bench::with(way, false, false)
        }

        fn with(way: Way, reproject: bool, cache: bool) -> Bench {
            let card = Card::new();
            let defined: Vec<&str> = [(cache, "WORLD_CACHE"), (way == Way::Places, "ROOM_PLACES")].into_iter().filter_map(|(on, n)| on.then_some(n)).collect();
            let text = source_with(true, false, &defined);
            let after = [card.pso(&text, s!("filter")), card.pso(&text, s!("keep_view"))];
            let texels = card.buffer(&vec![0u8; PROBES as usize * 512]);
            let cache = cache.then(|| {
                (card.buffer(&vec![0u8; 163_840 * 64 + 512]), [card.pso(&text, s!("cache_room")), card.pso(&text, s!("cache_fill"))])
            });
            let steps = vec![
                (card.pso(&text, s!("lamp_level")), [1, 1, 1]),
                (card.pso(&text, s!("occ_scroll")), [16, 16, 16]),
                (card.pso(&text, s!("occ_carve")), [W.div_ceil(32), H.div_ceil(32), 1]),
                (card.pso(&text, s!("occ_solid")), [W.div_ceil(16), H.div_ceil(16), 1]),
            ];
            let trace = card.pso(&text, s!("trace"));
            let places = (way == Way::Places).then(|| Places::made(&card.device, |e| Ok(card.pso(&text, e))).expect("the places"));
            if let Some(p) = &places {
                // Zeroed (a new resource of the card's own is, but the test does not lean on it).
                let zero = card.input(&vec![0u8; STORE_BYTES as usize]);
                // SAFETY: an open list; live buffers of that size.
                unsafe { card.list.CopyBufferRegion(&p.store, 0, &zero, 0, STORE_BYTES) };
                card.run();
            }
            let sky = card.buffer(&vec![0u8; SKY_BYTES as usize]);
            let occ = card.buffer(&vec![0u8; OCC_BYTES as usize]);
            // The sky cube: 0.5 everywhere (R11G11B10F), 4 in the scene's units.
            let half = 14u32 << 6;
            let cube = layers(&card, 4, 4, DXGI_FORMAT_R11G11B10_FLOAT, &[half | half << 11 | (14 << 5) << 22; 6]);
            // Every lamp of the first 32 in every tile's list.
            let mut list_words = [0u32; 13];
            list_words[1] = 0b11;
            let list = layers(&card, W / 8, H / 8, DXGI_FORMAT_R32_UINT, &list_words);
            // The window: in the west wall, 1.4 m wide and 1.2 high.
            let corners = [[0.0f32, 1.8, 0.9], [0.0, 3.2, 0.9], [0.0, 3.2, 2.1], [0.0, 1.8, 2.1]];
            let portals = card.input(&bytes32(&corners.iter().flat_map(|c| [c[0].to_bits(), c[1].to_bits(), c[2].to_bits(), 4.0f32.to_bits()]).collect::<Vec<u32>>()));
            Bench { card, way, steps, trace, places, sky, occ, cube, list, portals, scene: scene(), past: None, reproject, cache, after, texels, given: Vec::new(), frame: 1, repeat: 1, took: 0.0 }
        }

        /// One frame from `eye` looking `yaw` degrees round and `pitch` down: the level (the light a ray that reaches
        /// nothing takes, luminance), and the mean light of the probes on a fixed piece of the bright wall, where seen.
        fn go(&mut self, eye: V3, yaw: f32, lamps: &[Lamp; 2]) -> (f32, Option<f32>) {
            let (sn, cs) = yaw.to_radians().sin_cos();
            let (sp, cp) = 10f32.to_radians().sin_cos();
            let f = [cs * cp, sn * cp, -sp];
            let right = [sn, -cs, 0.0];
            let up = [cs * sp, sn * sp, cp];
            let row = |k: usize| [0.7 * right[k], 0.4 * up[k], f[k]];
            let rows = [row(0), row(1), row(2)];
            let ray = |x: u32, y: u32| -> V3 {
                let ndc = [2.0 * (x as f32 + 0.5) / W as f32 - 1.0, 1.0 - 2.0 * (y as f32 + 0.5) / H as f32, 1.0];
                std::array::from_fn(|k| dot(rows[k], ndc))
            };
            let n8 = |n: V3| (0..3).fold(0u32, |w, k| w | (((n[k] * 0.5 + 0.5) * 255.0).round() as u32) << (8 * k));
            let (mut depth, mut albedo, mut lit) = (Vec::new(), Vec::new(), Vec::new());
            let mut records = vec![0u32; (PROBES * 3) as usize];
            let mut wall = Vec::new();
            let mut stencil = Vec::new();
            let mut places_of: Vec<(usize, V3)> = Vec::new();
            for y in 0..H {
                for x in 0..W {
                    let d = ray(x, y);
                    let (z, n, rho) = hit(&self.scene, eye, d);
                    let p = add(eye, d, z);
                    let out = z > 1e3;
                    depth.extend(if out { 0.0 } else { 1.0 - NEAR / z }.to_le_bytes());
                    stencil.extend([0u32, if out { 0 } else { INTERIOR_BITS }]);
                    let c = (rho.powf(1.0 / 2.2) * 255.0).round() as u8;
                    albedo.extend([c, c, c, 255]);
                    if x % 2 == 0 && y % 2 == 0 {
                        let l = half_bits(if out { 2.0 } else { (rho * (direct(lamps, p, n) + 0.05)).max(1e-3) });
                        lit.extend([l, l, l, half_bits(if out { 0.0 } else { z })].iter().flat_map(|h| h.to_le_bytes()));
                    }
                    if x % TILE == TILE / 2 && y % TILE == TILE / 2 {
                        let i = (y / TILE) * (W / TILE) + x / TILE;
                        let at = (i * 3) as usize;
                        records[at..at + 3].copy_from_slice(&[x | y << 13 | 0x8000_0000, if out { -1.0f32 } else { z }.to_bits(), n8(n)]);
                        if !out {
                            places_of.push((i as usize, p));
                        }
                        if n[1] < -0.5 && (1.0..3.0).contains(&p[0]) && (1.0..2.0).contains(&p[2]) && p[1] > 4.9 {
                            wall.push(i);
                        }
                    }
                }
            }
            // Last frame's colour is what a ray reads, where the frames before are kept.
            let before = self.past.replace(Past { lit: lit.clone(), eye, right, up, f });
            let before = before.filter(|_| self.reproject);
            let lit = before.as_ref().map_or(lit, |b| b.lit.clone());
            let card = &self.card;
            let up32 = |w: &[u32]| card.input(&bytes32(w));
            let depth_t = card.texture(W, H, DXGI_FORMAT_R32_FLOAT, 4, &depth, false);
            let albedo_t = card.texture(W, H, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 4, &albedo, false);
            let lit_t = card.texture(W / 2, H / 2, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &lit, true);
            let stencil_t = card.texture(W, H, DXGI_FORMAT_R32G32_UINT, 8, &bytes32(&stencil), false);
            let image_t = card.texture(256, PROBES / 32 * 8, DXGI_FORMAT_R32_UINT, 4, &vec![0u8; (256 * PROBES / 32 * 8 * 4) as usize], true);
            let mut camera = vec![0u32; 72];
            // depth = 1 - NEAR / z.
            camera[2] = NEAR.to_bits();
            for (i, v) in rows.iter().flatten().enumerate() {
                camera[4 + i] = v.to_bits();
            }
            camera[17] = (W as f32).to_bits();
            camera[18] = (H as f32).to_bits();
            let camera = up32(&camera);
            let mut globals = vec![0u32; 256];
            for k in 0..3 {
                globals[236 + k] = eye[k].to_bits();
            }
            let globals = up32(&globals);
            let one = up32(&[1.0f32.to_bits(), 1.0f32.to_bits(), 8.0f32.to_bits(), 0.125f32.to_bits()]);
            let mut lamp = vec![0u32; 64 * 128];
            for (i, l) in lamps.iter().cycle().take(64).enumerate() {
                let r = &mut lamp[i * 128..i * 128 + 128];
                for k in 0..3 {
                    r[k] = (l.0[k] - eye[k]).to_bits();
                }
                r[3] = u32::from(half_bits(1.0 / (RANGE * RANGE)));
                r[4] = i as u32 % 2;
                r[11] = u32::from(half_bits(0.1));
                r[14] = 1.0f32.to_bits();
                r[21] = 0x1ff;
                r[22] = l.1.to_bits();
            }
            let lamp = up32(&lamp);
            let store_consts = card.input(&consts());
            let colours = up32(&[1.0f32.to_bits(); 8]);
            let records = card.buffer(&bytes32(&records));
            let means = card.buffer(&vec![0u8; (PROBES * 4) as usize]);
            let flags = card.buffer(&vec![0u8; (PROBES * 4) as usize]);
            let (cpu, table) = card.pass.table(&card.device);
            let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + (k * card.pass.step) as usize };
            let raw = |words: u32| (
                D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: words, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
                    },
                },
                D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: words, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW },
                    },
                },
            );
            let mut list_view = srv_faces(DXGI_FORMAT_R32_UINT);
            list_view.Anonymous.Texture2DArray.ArraySize = 13;
            // SAFETY: slots of our heap; live resources.
            unsafe {
                let d = &card.device;
                d.CreateShaderResourceView(&depth_t, Some(&srv(DXGI_FORMAT_R32_FLOAT, 0)), at(0));
                d.CreateShaderResourceView(&stencil_t, Some(&srv(DXGI_FORMAT_R32G32_UINT, 0)), at(1));
                d.CreateUnorderedAccessView(&image_t, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R32_UINT)), at(3));
                d.CreateUnorderedAccessView(&lit_t, None::<&ID3D12Resource>, Some(&uav(DXGI_FORMAT_R16G16B16A16_FLOAT)), at(4));
                d.CreateShaderResourceView(&albedo_t, Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0)), at(5));
                d.CreateShaderResourceView(&self.cube, Some(&srv_faces(DXGI_FORMAT_R11G11B10_FLOAT)), at(7));
                d.CreateUnorderedAccessView(&self.occ, None::<&ID3D12Resource>, Some(&raw((OCC_BYTES / 4) as u32).1), at(8));
                d.CreateShaderResourceView(&self.portals, Some(&raw(64 / 4).0), at(9));
                d.CreateShaderResourceView(&self.list, Some(&list_view), at(10));
            }
            let mut hygiene = HY_EXPIRE | HY_SCRUB | HY_JITTER | HY_ROBUST | HY_OPEN_SOLID | HY_CEIL | HY_STEADY | HY_LAMP_OUTLIER | 1 << 16 | lampterm::HY_ALBEDO;
            if self.way == Way::Places {
                hygiene |= HY_PLACES;
            }
            if self.reproject {
                hygiene |= HY_REPROJECT | HY_EYE | HY_REJECT_FILL | HY_FILTER1 | HY_FIREFLY;
            }
            let mut c = [0u32; CONSTANTS as usize];
            (c[0], c[2], c[3], c[4], c[5], c[6], c[7]) = (self.frame, W, H, PROBES, PROBES, 1, 1);
            (c[8], c[9], c[10], c[11], c[12]) = (STEPS, REACH.to_bits(), W / 2, H / 2, INTERIOR_BITS);
            (c[13], c[14], c[15], c[16], c[17], c[23]) = (1, 1, 1, TILE, 1, 1);
            (c[24], c[25], c[27]) = (hygiene, MEAN_LIFE, 1.0f32.to_bits());
            c[21] = if self.cache.is_some() { worldcache::WC_READ } else { 0 };
            self.frame += 1;
            // The openings, the cube, the grid; one opening.
            let g4 = [2 | 4 | 8 | 1 << 8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            // SAFETY: a plain creation.
            let queries: ID3D12QueryHeap = unsafe {
                let mut made: Option<ID3D12QueryHeap> = None;
                card.device
                    .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut made)
                    .expect("queries");
                made.expect("queries")
            };
            let stamps = card.made(D3D12_HEAP_TYPE_READBACK, 16, false, D3D12_RESOURCE_STATE_COPY_DEST);
            // SAFETY: live buffers; an open list; our heap, root signature and pipelines.
            unsafe {
                let gpu = |r: &ID3D12Resource| r.GetGPUVirtualAddress();
                let words = self.places.as_ref().map_or(&card.pass.spare, |p| &p.store);
                let views = [
                    (P_WORDS, gpu(words)),
                    (P_CAMERA, gpu(&camera)),
                    (P_K_NOW, gpu(&one)),
                    (P_K_BEFORE, gpu(&one)),
                    (P_RECORDS, gpu(&records)),
                    (P_MEANS, gpu(&means)),
                    (P_FLAGS, gpu(&flags)),
                    (P_SKY, gpu(&self.sky)),
                    (P_LAMPS, gpu(&lamp)),
                    (P_COLOURS, gpu(&colours)),
                    (P_GLOBALS, gpu(&globals)),
                ];
                let l = &card.list;
                bind(l, &card.pass, table, &views);
                l.SetComputeRoot32BitConstants(P_CONSTANTS, CONSTANTS, c.as_ptr().cast(), 0);
                l.SetComputeRoot32BitConstants(P_G4, G4_CONSTANTS, g4.as_ptr().cast(), 0);
                for (pso, [x, y, z]) in &self.steps {
                    l.SetPipelineState(pso);
                    l.Dispatch(*x, *y, *z);
                    card.uav_barrier();
                }
                if let Some(p) = &self.places {
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    for _ in 0..self.repeat {
                        p.record(l, || card.uav_barrier());
                    }
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                }
                l.SetComputeRootUnorderedAccessView(P_WORDS, gpu(&self.texels));
                if let Some((store, _)) = &self.cache {
                    l.SetComputeRootUnorderedAccessView(worldcache::P_TARGET, gpu(store));
                }
                l.SetPipelineState(&self.trace);
                l.Dispatch(PROBES, 1, 1);
                card.uav_barrier();
                if self.reproject {
                    l.SetPipelineState(&self.after[0]);
                    l.Dispatch(PROBES, 1, 1);
                    card.uav_barrier();
                    l.SetPipelineState(&self.after[1]);
                    l.Dispatch((W / 2).div_ceil(8), (H / 2).div_ceil(8), 1);
                    card.uav_barrier();
                }
                if let Some((store, [room, fill])) = &self.cache {
                    l.SetComputeRootUnorderedAccessView(P_WORDS, gpu(store));
                    l.SetComputeRootShaderResourceView(P_COLOURS, gpu(&store_consts));
                    l.SetPipelineState(room);
                    l.Dispatch(1, 1, 1);
                    card.uav_barrier();
                    l.SetPipelineState(fill);
                    l.Dispatch(CELLS.div_ceil(64), 1, 1);
                    card.uav_barrier();
                }
            }
            // SAFETY: a readback buffer of two stamps; read after the run.
            unsafe {
                if self.places.is_some() {
                    card.list.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &stamps, 0);
                }
                card.run();
                let mut p = std::ptr::null_mut();
                stamps.Map(0, None, Some(&mut p)).expect("mapped");
                let t = std::slice::from_raw_parts(p.cast::<u64>(), 2);
                self.took = t[1].wrapping_sub(t[0]) as f64 * 1000.0 / card.queue.GetTimestampFrequency().expect("a clock") as f64;
                stamps.Unmap(0, None);
            }
            let floats = |b: Vec<u8>| b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect::<Vec<f32>>();
            let m = floats(card.read(&self.sky, 256 + 64 * 64 * 16, 64));
            // As `lamp_term_miss`: the cube's ground level is 4 here.
            let open = 4.0 * lum([m[12], m[13], m[14]]);
            let fill = if m[15] > 0.0 && open > 0.0 { 1.4252 * open * (open / 6.3f32).powf(-0.2) } else { 0.0 };
            let level = 0.7 * m[3] / (1.0 - m[3]) * lum([m[0], m[1], m[2]]) + fill;
            let got = card.read(&means, 0, u64::from(PROBES) * 4);
            let light = |i: &u32| {
                let at = *i as usize * 4;
                let w = u32::from_le_bytes(got[at..at + 4].try_into().unwrap());
                let e = 2f32.powi((w >> 27) as i32 - 24);
                lum([(w & 511) as f32 * e, (w >> 9 & 511) as f32 * e, (w >> 18 & 511) as f32 * e])
            };
            if self.reproject {
                let texels = card.read(&self.texels, 0, u64::from(PROBES) * 512);
                let word = |at: usize| u32::from_le_bytes(texels[at..at + 4].try_into().unwrap());
                self.given = places_of
                    .iter()
                    .map(|&(slot, p)| {
                        let shown = before.as_ref().is_some_and(|b| {
                            let v = add(p, b.eye, -1.0);
                            let z = dot(v, b.f);
                            z > 0.05 && (dot(v, b.right) / (0.7 * z)).abs() < 1.0 && (dot(v, b.up) / (0.4 * z)).abs() < 1.0
                        });
                        let mut g = Given { slot, shown, mean: light(&(slot as u32)), ..Default::default() };
                        for t in 0..64 {
                            let (w, far) = (word(slot * 512 + t * 8), f32::from_bits(word(slot * 512 + t * 8 + 4)));
                            let e = 2f32.powi((w >> 27) as i32 - 24);
                            let l = lum([(w & 511) as f32 * e, (w >> 9 & 511) as f32 * e, (w >> 18 & 511) as f32 * e]);
                            let k = if far < 0.0 { 1 } else if far < 999.0 { 0 } else { 2 };
                            g.light[k] += l / 64.0;
                            g.rays[k] += 1;
                        }
                        g
                    })
                    .collect();
            }
            let seen = (wall.len() >= 6).then(|| wall.iter().map(light).sum::<f32>() / wall.len() as f32);
            (level, seen)
        }
    }

    const LAMPS: [Lamp; 2] = [Lamp([1.6, 1.4, 2.2], 18000.0), Lamp([9.0, 2.5, 2.2], 1200.0)];
    fn spread(v: &[f32]) -> f32 {
        let (lo, hi) = v.iter().fold((f32::MAX, 0f32), |(a, b), x| (a.min(*x), b.max(*x)));
        (hi / lo).log2()
    }
    /// The camera `behind` metres behind a player at (x, y), at eye height.
    fn about(x: f32, y: f32, behind: f32, yaw: f32) -> V3 {
        let (s, c) = yaw.to_radians().sin_cos();
        [x - behind * c, y - behind * s, 1.7]
    }

    /// The view does not matter: the camera goes round a standing player, twice, in 4 seconds each, then looks each of
    /// four ways for 3 seconds. The level's spread (EV) over the second turn and over the four ways, and the spread of the
    /// light on a fixed piece of a wall while it is in view.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::room"]
    fn a_turn_does_not_change_the_room() {
        for behind in [1.2f32, 0.0] {
            let mut got = Vec::new();
            for way in [Way::Steady, Way::Places] {
                let mut b = Bench::new(way);
                let mut at = |yaw: f32| b.go(about(3.0, 2.4, behind, yaw), yaw, &LAMPS);
                for _ in 0..110 {
                    at(0.0);
                }
                let mut turn = |_: u32| (0..120).map(|i| at(3.0 * i as f32)).collect::<Vec<_>>();
                let (first, second) = (turn(1), turn(2));
                let level = |t: &[(f32, Option<f32>)]| spread(&t.iter().map(|v| v.0).collect::<Vec<_>>());
                let wall = |t: &[(f32, Option<f32>)]| spread(&t.iter().filter_map(|v| v.1).collect::<Vec<_>>());
                let ways: Vec<f32> = [0.0, 90.0, 180.0, 270.0].iter().map(|yaw| (0..90).map(|_| at(*yaw).0).last().unwrap()).collect();
                println!(
                    "{behind} m behind, {way:?}: level over turn 1 {:.3} EV, turn 2 {:.3} EV, looking four ways 3 s {:.3} EV {ways:.3?}; the wall's light over turn 2 {:.3} EV",
                    level(&first), level(&second), spread(&ways), wall(&second)
                );
                got.push((level(&second), spread(&ways)));
            }
            let places = got[1];
            assert!(places.0 < 0.1 && places.1 < 0.1, "the level follows the view: {places:?}");
            assert!(places.1 < 0.2 * got[0].1, "no better than before: {got:?}");
        }
    }

    /// A fast swing (180 degrees in 0.4 seconds) in a room looked round before, and in one of which only one side was seen:
    /// how far the level gets from where it was, and how far from where it settles half a second after the swing.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::room"]
    fn a_swing_neither_jumps_nor_drifts() {
        for way in [Way::Steady, Way::Places] {
            for known in [true, false] {
                let mut b = Bench::new(way);
                let mut at = |yaw: f32| b.go(about(3.0, 2.4, 1.2, yaw), yaw, &LAMPS).0;
                for i in 0..240 {
                    at(if known { 3.0 * i as f32 } else { 0.0 });
                }
                let before = (0..30).map(|_| at(0.0)).last().unwrap();
                let swing: Vec<f32> = (1..=102).map(|i| at(15.0 * i.min(12) as f32)).collect();
                let end = *swing.last().unwrap();
                let far = |x: f32, y: f32| (x / y).log2().abs();
                let most = swing.iter().map(|v| far(*v, before)).fold(0.0, f32::max);
                let step = swing.windows(2).map(|w| far(w[1], w[0])).fold(0.0, f32::max);
                let left: Vec<f32> = [12, 27, 42].iter().map(|i| far(swing[*i], end)).collect();
                println!(
                    "{way:?}, room {}: before {before:.3}, most away {most:.3} EV, largest step {step:.3} EV a frame, from its end at 0, 0.5 and 1 s after the swing {left:.3?} EV",
                    if known { "known" } else { "half seen" }
                );
                if way == Way::Places && known {
                    assert!(most < 0.1 && left[1] < 0.03, "the level moved: {most} EV, {left:?}");
                }
            }
        }
    }

    /// What a swing brings into view, as in play (last frame's colour read where it was shown, the filter, the light
    /// store): the light of the probes on it in the frame it appears and after, against what it settles to, and which of
    /// their rays make the difference.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::room"]
    fn what_a_swing_brings_into_view() {
        for way in [Way::Steady, Way::Places] {
            for cache in [false, true] {
                let mut b = Bench::with(way, true, cache);
                for i in 0..240 {
                    let yaw = 3.0 * i as f32;
                    b.go(about(3.0, 2.4, 1.2, yaw), yaw, &LAMPS);
                }
                let mut held = Vec::new();
                for i in 1..=44 {
                    let yaw = 15.0 * i.min(12) as f32;
                    b.go(about(3.0, 2.4, 1.2, yaw), yaw, &LAMPS);
                    if i >= 12 {
                        held.push(b.given.clone());
                    }
                }
                for shown in [false, true] {
                    let slots: Vec<usize> = held[0].iter().enumerate().filter(|(_, g)| g.shown == shown).map(|(i, _)| i).collect();
                    let n = slots.len() as f32;
                    assert!(n > 20.0 && held[0][slots[0]].slot == held[32][slots[0]].slot);
                    let settled = |i: usize| held[26..].iter().map(|h| h[i].mean).sum::<f32>() / (held.len() - 26) as f32;
                    let total: f32 = slots.iter().map(|i| settled(*i)).sum();
                    let line: Vec<String> = [0usize, 1, 2, 4, 8, 15, 25]
                        .iter()
                        .map(|k| {
                            let ev = (slots.iter().map(|i| held[*k][*i].mean).sum::<f32>() / total).log2();
                            let mut each: Vec<f32> = slots.iter().map(|i| (held[*k][*i].mean / settled(*i)).log2().abs()).collect();
                            each.sort_by(f32::total_cmp);
                            format!("{k}: {ev:+.3} ({:.3})", each[each.len() / 2])
                        })
                        .collect();
                    println!("{way:?}, store {cache}, {} probes {}: frame: EV of their mean (median of each one's): {}", slots.len(), if shown { "shown before" } else { "just come into view" }, line.join(", "));
                    for k in [0usize, 1, 30] {
                        let by: Vec<String> = (0..3)
                            .map(|c| {
                                let l = slots.iter().map(|i| held[k][*i].light[c]).sum::<f32>() / n;
                                let r = slots.iter().map(|i| held[k][*i].rays[c]).sum::<u32>() as f32 / n / 64.0;
                                format!("{} {:.0} % of rays, light {l:.4}", ["read", "not shown before", "nothing"][c], 100.0 * r)
                            })
                            .collect();
                        println!("    frame {k}: {}", by.join("; "));
                    }
                }
            }
        }
    }

    /// Into the darker room next door, at a walk: the level there follows, and is that room's.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::room"]
    fn a_walk_into_a_darker_room_is_followed() {
        for way in [Way::Steady, Way::Places] {
            let mut b = Bench::new(way);
            // The dark room's own level, never having seen the other.
            let mut alone = Bench::new(way);
            for i in 0..240 {
                let yaw = 3.0 * i as f32;
                alone.go(about(8.7, 2.5, 0.5, yaw), yaw, &LAMPS);
            }
            let own = (0..60).map(|_| alone.go(about(8.7, 2.5, 0.5, 0.0), 0.0, &LAMPS).0).last().unwrap();
            for i in 0..240 {
                b.go(about(3.0, 2.5, 0.5, 1.5 * i as f32), 1.5 * i as f32, &LAMPS);
            }
            let start = b.go(about(3.0, 2.5, 0.5, 0.0), 0.0, &LAMPS).0;
            // 1.5 m a second from x 3 to 8.7; the player is through the door at 6.3.
            let mut walk = Vec::new();
            for i in 0..300 {
                let x = (3.0 + 0.05 * i as f32).min(8.7);
                walk.push((x, b.go(about(x, 2.5, 0.5, 0.0), 0.0, &LAMPS).0));
            }
            let door = walk.iter().position(|w| w.0 >= 6.3).unwrap();
            // Then a look round, as the other had.
            for i in 0..150 {
                let yaw = 3.0 * i.min(120) as f32;
                b.go(about(8.7, 2.5, 0.5, yaw), yaw, &LAMPS);
            }
            let end = b.go(about(8.7, 2.5, 0.5, 0.0), 0.0, &LAMPS).0;
            let last = walk.last().unwrap().1;
            let there = walk.iter().skip(door).position(|w| (w.1 / end).log2().abs() < 0.5);
            println!("{way:?}: lit room {start:.3}, at the door {:.3}, dark room {last:.3}, after a look round {end:.3} (alone {own:.3}); within 0.5 EV of the end {:?} frames after the door", walk[door].1, there);
            if way == Way::Places {
                assert!(there.is_some_and(|n| n <= 90), "the walk is not followed: {there:?}");
                assert!((end / own).log2().abs() < 0.5, "the lit room's light stays: {end} against {own}");
            }
        }
    }

    /// The lamp switched off and on while the camera stands: followed within a second, and what is behind the camera
    /// follows too (turning round after it changes nothing much).
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::room"]
    fn a_lamp_switched_is_followed() {
        for way in [Way::Steady, Way::Places] {
            let mut b = Bench::new(way);
            for i in 0..240 {
                let yaw = 3.0 * i as f32;
                b.go(about(3.0, 2.4, 1.2, yaw), yaw, &LAMPS);
            }
            let mut stay = |lamps: &[Lamp; 2], n: usize, yaw: f32| (0..n).map(|_| b.go(about(3.0, 2.4, 1.2, yaw), yaw, lamps).0).collect::<Vec<_>>();
            let dim = [Lamp(LAMPS[0].0, 0.0), LAMPS[1]];
            let before = *stay(&LAMPS, 60, 0.0).last().unwrap();
            let off = stay(&dim, 120, 0.0);
            let turned = *stay(&dim, 120, 180.0).last().unwrap();
            let back = stay(&LAMPS, 120, 180.0);
            let round = *stay(&LAMPS, 120, 0.0).last().unwrap();
            let reach = |v: &[f32], from: f32| {
                let to = *v.last().unwrap();
                v.iter().position(|x| ((x - from) / (to - from)) > 0.9)
            };
            println!(
                "{way:?}: before {before:.3}; off: after 1 s {:.3}, 4 s {:.3} (90 % in {:?} frames), turned round {turned:.3}; back on: after 1 s {:.3}, 4 s {:.3} (90 % in {:?} frames), turned back {round:.3}",
                off[29], off[119], reach(&off, before), back[29], back[119], reach(&back, turned)
            );
            if way == Way::Places {
                assert!(reach(&off, before).is_some_and(|n| n <= 30) && reach(&back, turned).is_some_and(|n| n <= 30), "too slow");
                assert!((off[119] / turned).log2().abs() < 0.8, "behind the camera the light stayed: {} then {turned}", off[119]);
                assert!((round / before).log2().abs() < 0.1, "not the same light after: {round} against {before}");
            }
        }
    }

    /// The places' passes alone, 400 times over with the room held: the time on the card.
    #[test]
    #[ignore = "needs a D3D12 device: cargo test --release -p larp-gpu --lib -- --ignored screenprobes::room"]
    fn the_time_on_the_card() {
        let mut b = Bench::new(Way::Places);
        for i in 0..120 {
            b.go(about(3.0, 2.4, 1.2, 3.0 * i as f32), 3.0 * i as f32, &LAMPS);
        }
        let slots = b.card.read(&b.places.as_ref().unwrap().store, 0, SLOTS * 64);
        let held = slots.chunks_exact(64).filter(|s| s[3] & 0x80 != 0).count();
        println!("{held} places held; the store {} KB", STORE_BYTES / 1024);
        assert!(held > 100);
        b.repeat = 200;
        b.go(about(3.0, 2.4, 1.2, 0.0), 0.0, &LAMPS);
        println!("the places' three passes, 2 lamps a tile: {:.4} ms", b.took / 200.0);
        let mut words = [0u32; 13];
        (words[1], words[2]) = (u32::MAX, u32::MAX);
        b.list = layers(&b.card, W / 8, H / 8, DXGI_FORMAT_R32_UINT, &words);
        b.go(about(3.0, 2.4, 1.2, 0.0), 0.0, &LAMPS);
        println!("64 lamps a tile: {:.4} ms", b.took / 200.0);
    }
}
