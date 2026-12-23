//! The fixes on a card, through AMD's runtime, on a made-up scene: a road that
//! streams down the picture, a car that stands still on it, and the car's
//! shadow, which stands still too while its motion vectors are the road's.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use super::swap::Wanted;
use crate::host::transition;

/// The scene is laid out in a picture of this size.
const SCENE: [f32; 2] = [1280.0, 720.0];
const CAR: [f32; 4] = [540.0, 430.0, 740.0, 600.0];
const SHADOW: [f32; 4] = [500.0, 560.0, 780.0, 632.0];
/// How far the road moves down between two real frames.
const ROAD_STEP: f32 = 30.0;

/// Generations timed after the one looked at.
const TIMED: usize = 120;

/// The shade of something beside the road (buildings, trees), which lies on the
/// road and moves with it, unlike the car's own.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shade {
    None,
    /// The car comes out of it: its edge, here down the picture in the true frame.
    Edge(f32),
    /// A tree's: spots of sun and shade, all over the road.
    Leaves,
}

/// The share of the sun the car's shadow and the other shade leave.
const IN_SHADE: f32 = 0.35;

fn inside(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
}

/// The scene's colour at a place, at `time` in real frames: what a true frame
/// between two real ones shows at a half.
fn colour(x: f32, y: f32, time: f32, other: Shade) -> [f32; 3] {
    if inside(CAR, x, y) {
        let stripe = ((x / 20.0) as i32 + (y / 20.0) as i32) & 1;
        return if stripe == 0 { [40.0, 60.0, 200.0] } else { [70.0, 90.0, 230.0] };
    }
    // The road: grain in blocks of 16, smooth between them.
    let down = y - ROAD_STEP * time + 10_000.0;
    let grain = |i: i32, j: i32| {
        let h = (i.wrapping_mul(374_761_393) ^ j.wrapping_mul(668_265_263)).wrapping_mul(1_274_126_177);
        ((h >> 13) & 63) as f32
    };
    let (u, v) = (x / 16.0, down / 16.0);
    let (i, j) = (u.floor(), v.floor());
    let (fu, fv) = (u - i, v - j);
    let (i, j) = (i as i32, j as i32);
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let g = mix(mix(grain(i, j), grain(i + 1, j), fu), mix(grain(i, j + 1), grain(i + 1, j + 1), fu), fv);
    let lit = 130.0 + g;
    // The sun is gone once: where both fall it is no darker than in one.
    let past = |v: f32, edge: f32| ((v - edge) / 3.0 + 0.5).clamp(0.0, 1.0);
    let other = match other {
        Shade::None => 0.0,
        Shade::Edge(at) => past(y - ROAD_STEP * (time - 4.5), at),
        Shade::Leaves => {
            let (u, v) = (x / 34.0, down / 34.0);
            let (i, j) = (u.floor(), v.floor());
            let (fu, fv) = (u - i, v - j);
            let (i, j) = (i as i32 + 977, j as i32 + 331);
            let n = mix(mix(grain(i, j), grain(i + 1, j), fu), mix(grain(i, j + 1), grain(i + 1, j + 1), fu), fv);
            past(n, 31.0)
        }
    };
    let gone = if inside(SHADOW, x, y) { 1.0 } else { other };
    let shade = 1.0 - (1.0 - IN_SHADE) * gone;
    [lit * shade, lit * shade, (lit - 10.0) * shade]
}

struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    turn: std::cell::Cell<u64>,
    stamps: ID3D12QueryHeap,
    stamp_back: ID3D12Resource,
}

fn buffer(device: &ID3D12Device, bytes: u64, kind: D3D12_HEAP_TYPE) -> ID3D12Resource {
    let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COPY_DEST };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    // SAFETY: plain creation.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
    made.unwrap()
}

fn texture(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    crate::dlssfg::texture(&desc, state).expect("a texture")
}

fn pitch(width: u32, texel: usize) -> usize {
    (width as usize * texel).next_multiple_of(256)
}

/// Copies plane `plane` between `tex` and `buf`.
fn copy(list: &ID3D12GraphicsCommandList, tex: &ID3D12Resource, plane: u32, buf: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2], texel: usize, up: bool) {
    let mut t = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
    };
    let footprint =
        D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size[0], Height: size[1], Depth: 1, RowPitch: pitch(size[0], texel) as u32 };
    let mut b = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(buf.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint },
        },
    };
    // SAFETY: live resources in copy states; the references cloned above are let go once.
    unsafe {
        if up { list.CopyTextureRegion(&t, 0, 0, 0, &b, None) } else { list.CopyTextureRegion(&b, 0, 0, 0, &t, None) }
        std::mem::ManuallyDrop::drop(&mut t.pResource);
        std::mem::ManuallyDrop::drop(&mut b.pResource);
    }
}

impl Card {
    fn new() -> Card {
        let device = crate::host::host().expect("a device").device.clone();
        // SAFETY: plain creation.
        unsafe {
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut stamps: Option<ID3D12QueryHeap> = None;
            let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 };
            device.CreateQueryHeap(&desc, &mut stamps).unwrap();
            let stamp_back = buffer(&device, 16, D3D12_HEAP_TYPE_READBACK);
            Card { queue, fence, turn: Default::default(), stamps: stamps.unwrap(), stamp_back, device }
        }
    }

    /// Runs what `record` records and waits for it.
    fn run(&self, record: &mut dyn FnMut(&ID3D12GraphicsCommandList)) {
        self.turn.set(self.turn.get() + 1);
        // SAFETY: a list recorded, closed, run and waited for before anything of it is let go.
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind).unwrap();
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None).unwrap();
            record(&list);
            list.Close().unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            self.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            self.queue.Signal(&self.fence, self.turn.get()).unwrap();
            self.fence.SetEventOnCompletion(self.turn.get(), event).unwrap();
            WaitForSingleObject(event, INFINITE);
            let _ = windows::Win32::Foundation::CloseHandle(event);
            self.device.GetDeviceRemovedReason().unwrap();
        }
    }

    fn filled(&self, bytes: &[u8]) -> ID3D12Resource {
        let made = buffer(&self.device, bytes.len() as u64, D3D12_HEAP_TYPE_UPLOAD);
        let mut p = std::ptr::null_mut();
        // SAFETY: an upload buffer of that many bytes.
        unsafe {
            made.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            made.Unmap(0, None);
        }
        made
    }

    /// Generates between real frames 4 and 5 of the scene with `fixes`; the
    /// generated picture (RGBA rows of [`pitch`]), the card's milliseconds
    /// (median of [`TIMED`] generations after it, back to back; the mark and
    /// AMD's passes), and the context's memory.
    fn generated(&self, display: [u32; 2], render: [u32; 2], fixes: Wanted, other: Shade) -> (Vec<u8>, f64, u64) {
        const COLOUR: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let context =
            crate::fsrfg::Context::make_with(display, COLOUR, render, crate::fsrfg::flags(true, false, false, COLOUR), fixes)
                .expect("a context");
        println!("version {} swapped {:?}", context.provider, context.patched);
        assert!(context.provider.starts_with("3.1"), "LARP_FSR_FG_VERSION=3.1 is for this test");
        assert_eq!(context.patched.car(), fixes.car);
        let mut mask = context.patched.car().then(|| super::mask::Mask::new(render).expect("a mask"));
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let output = texture(display, COLOUR, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, uav);
        let bytes = pitch(display[0], 4) * display[1] as usize;
        let back = buffer(&self.device, bytes as u64, D3D12_HEAP_TYPE_READBACK);
        // The inputs, the same at every frame but the picture.
        let at = |i: u32, n: u32, whole: f32| (i as f32 + 0.5) / n as f32 * whole;
        let (deep_pitch, motion_pitch, stencil_pitch) = (pitch(render[0], 4), pitch(render[0], 8), pitch(render[0], 1));
        let rows = render[1] as usize;
        let (mut deep, mut motion, mut stencil) =
            (vec![0u8; deep_pitch * rows], vec![0u8; motion_pitch * rows], vec![0u8; stencil_pitch * rows]);
        let (near, far) = (0.1f32, 1000.0f32);
        for y in 0..render[1] {
            for x in 0..render[0] {
                let (sx, sy) = (at(x, render[0], SCENE[0]), at(y, render[1], SCENE[1]));
                let car = inside(CAR, sx, sy);
                // The road is further off up the picture, and the car a little nearer than the road under its middle.
                let far_off = if car { 6.0 } else { 1500.0 / (sy + 60.0) + 4.0 };
                let z = near / (far - near) * (far / far_off - 1.0);
                let (x, y) = (x as usize, y as usize);
                deep[y * deep_pitch + x * 4..][..4].copy_from_slice(&z.to_le_bytes());
                let back = if car { 0.0 } else { -ROAD_STEP * render[1] as f32 / SCENE[1] };
                motion[y * motion_pitch + x * 8 + 4..][..4].copy_from_slice(&back.to_le_bytes());
                stencil[y * stencil_pitch + x] = if car { 0x42 } else { 0 };
            }
        }
        let depth = texture(render, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, dest);
        let vectors = texture(render, DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE, dest);
        let ups = [&deep, &stencil, &motion].map(|b| self.filled(b));
        self.run(&mut |list| {
            copy(list, &depth, 0, &ups[0], DXGI_FORMAT_R32_TYPELESS, render, 4, true);
            copy(list, &depth, 1, &ups[1], DXGI_FORMAT_R8_TYPELESS, render, 1, true);
            copy(list, &vectors, 0, &ups[2], DXGI_FORMAT_R32G32_FLOAT, render, 8, true);
            // SAFETY: an open list.
            unsafe { list.ResourceBarrier(&[transition(&depth, dest, read), transition(&vectors, dest, read)]) };
        });
        // SAFETY: a plain query.
        let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap() as f64;
        let mut times = Vec::new();
        let mut shown = Vec::new();
        let pictures: Vec<_> = (0..6)
            .map(|frame| {
                let picture = texture(display, COLOUR, D3D12_RESOURCE_FLAG_NONE, dest);
                let up = self.filled(&picture_at(display, frame as f32, other));
                self.run(&mut |list| {
                    copy(list, &picture, 0, &up, COLOUR, display, 4, true);
                    // SAFETY: an open list.
                    unsafe { list.ResourceBarrier(&[transition(&picture, dest, read)]) };
                });
                picture
            })
            .collect();
        for frame in 0..6 + TIMED {
            let picture = &pictures[frame % 6];
            let mut table = None;
            self.run(&mut |list| {
                // SAFETY: an open list and our query heap.
                unsafe {
                    list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                }
                let distortion = mask.as_mut().map(|mask| {
                    let inputs = super::mask::Inputs {
                        depth: &depth,
                        vectors: &vectors,
                        render,
                        vectors_size: render,
                        vectors_scale: [1.0, 1.0],
                        depth_inverted: true,
                        reset: frame == 0,
                        fov: 0.8,
                    };
                    let (field, held) = mask.record(list, &inputs).expect("the mark");
                    table = Some(held);
                    field
                });
                let given = crate::fsrfg::Frame {
                    swap_chain: std::ptr::null_mut(),
                    depth: &depth,
                    vectors: &vectors,
                    picture,
                    output: &output,
                    size: display,
                    format: COLOUR,
                    render,
                    jitter: [0.0, 0.0],
                    vectors_scale: [1.0, 1.0],
                    planes: [far, near],
                    fov: 0.8,
                    frame_ms: 33.3,
                    reset: frame == 0,
                    position: [0.0; 3],
                    up: [0.0, 1.0, 0.0],
                    right: [1.0, 0.0, 0.0],
                    forward: [0.0, 0.0, -1.0],
                    hudless: None,
                    distortion,
                };
                context.generate(list, &given).expect("a generation");
                // SAFETY: as above.
                unsafe {
                    list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.stamp_back, 0);
                    list.ResourceBarrier(&[transition(&output, uav, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                }
                copy(list, &output, 0, &back, COLOUR, display, 4, false);
                // SAFETY: as above.
                unsafe { list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, uav)]) };
            });
            let stamps = read_back(&self.stamp_back, 16);
            let tick = |i: usize| u64::from_le_bytes(stamps[i * 8..][..8].try_into().unwrap());
            times.push((tick(1) - tick(0)) as f64 / frequency * 1000.0);
            if frame == 5 {
                shown = read_back(&back, bytes);
            }
        }
        let mut last = times.split_off(6);
        last.sort_by(f64::total_cmp);
        (shown, last[last.len() / 2], context.memory)
    }
}

fn read_back(from: &ID3D12Resource, bytes: usize) -> Vec<u8> {
    let mut p = std::ptr::null_mut();
    // SAFETY: a readback buffer of that many bytes, whose copy has run.
    unsafe {
        from.Map(0, None, Some(&mut p)).unwrap();
        let out = std::slice::from_raw_parts(p.cast::<u8>(), bytes).to_vec();
        from.Unmap(0, None);
        out
    }
}

fn picture_at(size: [u32; 2], time: f32, other: Shade) -> Vec<u8> {
    let row = pitch(size[0], 4);
    let mut out = vec![255u8; row * size[1] as usize];
    for y in 0..size[1] {
        for x in 0..size[0] {
            let c = colour((x as f32 + 0.5) / size[0] as f32 * SCENE[0], (y as f32 + 0.5) / size[1] as f32 * SCENE[1], time, other);
            for k in 0..3 {
                out[y as usize * row + x as usize * 4 + k] = c[k] as u8;
            }
        }
    }
    out
}

/// The mean difference of two pictures in the scene's rectangle `r`.
fn apart(a: &[u8], b: &[u8], size: [u32; 2], r: [f32; 4]) -> f64 {
    let row = pitch(size[0], 4);
    let to = |v: f32, n: u32, whole: f32| (v / whole * n as f32) as usize;
    let (mut sum, mut count) = (0u64, 0u64);
    for y in to(r[1], size[1], SCENE[1])..to(r[3], size[1], SCENE[1]) {
        for x in to(r[0], size[0], SCENE[0])..to(r[2], size[0], SCENE[0]) {
            for k in 0..3 {
                let at = y * row + x * 4 + k;
                sum += u64::from(a[at].abs_diff(b[at]));
                count += 1;
            }
        }
    }
    sum as f64 / count.max(1) as f64
}

/// The generated picture with the car fix is nearer the true one than AMD's
/// round the car and its shadow, and as near elsewhere. Prints both, the
/// card's time and AMD's memory at two sizes.
#[test]
#[ignore = "needs AMD's runtime (LARP_FSR_PATH) with LARP_FSR_FG_VERSION=3.1, a card, and the SDK files at the build"]
fn the_car_and_its_shadow_stay_put() {
    assert!(super::swap::built(), "built without the FidelityFX SDK's files");
    println!("{}", crate::ffx::prepare().expect("AMD's runtime"));
    let card = Card::new();
    let fixes = |car, edge, low_fps| Wanted { car, edge, low_fps };
    let sizes = [([1280, 720], [1280, 720]), ([2560, 1440], [1706, 960]), ([3840, 2160], [1920, 1080])];
    let scenes = [Shade::None, Shade::Edge(612.0), Shade::Edge(640.0), Shade::Edge(660.0), Shade::Leaves];
    for (other, (display, render)) in scenes.into_iter().flat_map(|other| sizes.map(|size| (other, size))) {
        let truth = picture_at(display, 4.5, other);
        let (stock, stock_ms, memory) = card.generated(display, render, Wanted::default(), other);
        let (fixed, fixed_ms, _) = card.generated(display, render, fixes(true, true, false), other);
        let (edge, edge_ms, _) = card.generated(display, render, fixes(false, true, false), other);
        let (low, low_ms, _) = card.generated(display, render, fixes(true, true, true), other);
        println!(
            "{other:?}, {display:?} from {render:?}: AMD's {stock_ms:.2} ms, with both fixes {fixed_ms:.2}, the edge fade alone {edge_ms:.2}, \
             the low frame rate changes too {low_ms:.2}; the context {} MB",
            memory >> 20
        );
        let below = [SHADOW[0] - 20.0, CAR[3], SHADOW[2] + 20.0, SHADOW[3] + 40.0];
        let sides = [SHADOW[0] - 20.0, SHADOW[1] - 40.0, SHADOW[2] + 20.0, SHADOW[3] + 40.0];
        let road = [40.0, 200.0, 400.0, 500.0];
        for (name, r) in [("under the car", below), ("round its lower half", sides), ("the car", CAR), ("open road", road), ("the last rows", [0.0, 690.0, 1280.0, 720.0])] {
            let [stock, fixed, edge, low] = [&stock, &fixed, &edge, &low].map(|p| apart(p, &truth, display, r));
            println!(
                "  {name}: off the true frame by {stock:.2} with AMD's, {fixed:.2} with both fixes, {edge:.2} with the edge fade \
                 alone, {low:.2} with the low frame rate changes too"
            );
        }
        if let Some(folder) = std::env::var_os("LARP_FG_TEST_OUT") {
            for (name, picture) in [("true", &truth), ("amd", &stock), ("fixed", &fixed)] {
                let path = std::path::Path::new(&folder).join(format!("{other:?}-{}-{name}.rgba", display[1]));
                std::fs::write(path, picture).unwrap();
            }
        }
        // With the edge just under the car the shade hides its shadow from AMD's passes too.
        assert!(other == Shade::Edge(612.0) || apart(&fixed, &truth, display, below) < 0.25 * apart(&stock, &truth, display, below));
        assert!(apart(&fixed, &truth, display, road) <= apart(&stock, &truth, display, road) + 0.5);
    }
}
