//! A readback item's copy on the card (`buffers::item_copy`): the phone
//! camera's picture, drawn and copied in one list with no barrier between,
//! the title's barrier for the draw in a list recorded after it and run
//! before it.

use super::buffers;
use crate::barriers::{self, LAYOUT_RENDER_TARGET, Texture, WHOLE};
use crate::object::This;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::s;

const HEIGHT: u32 = 536;
const RENDER_TARGET: u32 = 0x4;
const LAYOUT_GENERIC_READ: u32 = 1;

/// The left half smooth (what a colour-compressed target compresses), the
/// right half noise. `seed` tells one picture from another.
const SHADER: &str = r#"
cbuffer Of : register(b0) { uint width; uint seed; }
float4 vs(uint v : SV_VertexID) : SV_Position {
    return float4(v == 2 ? 3 : -1, v == 1 ? 3 : -1, 0, 1);
}
float4 ps(float4 pos : SV_Position) : SV_Target {
    uint2 p = (uint2)pos.xy;
    uint h = (p.x >> 5) + (p.y >> 4) * 3 + seed * 0x01010101;
    if (p.x >= width / 2) {
        h = p.x * 0x9E3779B1 ^ p.y * 0x85EBCA77 ^ seed;
        [loop] for (uint i = 0; i < 64; i++) { h ^= h >> 15; h *= 0x2C1B3C6D; h ^= h >> 13; }
    }
    return float4(h & 255, (h >> 8) & 255, (h >> 16) & 255, h >> 24) / 255.0;
}
"#;

fn texel(x: u32, y: u32, width: u32, seed: u32) -> u32 {
    if x < width / 2 {
        return (x >> 5) + (y >> 4) * 3 + seed * 0x0101_0101;
    }
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ seed;
    for _ in 0..64 {
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 13;
    }
    h
}

struct Pass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

fn pass(host: &crate::host::Host) -> Pass {
    let vs = crate::host::compile(SHADER, s!("vs"), s!("vs_5_1")).unwrap();
    let ps = crate::host::compile(SHADER, s!("ps"), s!("ps_5_1")).unwrap();
    let code = |b: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() };
    let parameter = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 2 },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: &parameter, ..Default::default() };
    let mut blob = None;
    // SAFETY: descriptions and code that outlive the calls.
    unsafe {
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, bytes).unwrap();
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            VS: code(&vs),
            PS: code(&ps),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        desc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let pipeline = host.device.CreateGraphicsPipelineState(&desc).unwrap();
        Pass { root, pipeline }
    }
}

/// The picture drawn in title list `this`, as a draw of the title's notes it.
fn draw(host: &crate::host::Host, pass: &Pass, this: This, target: This, width: u32, seed: u32) {
    let list = crate::list::host_list(this).unwrap();
    let copy = crate::resource::host_copy(target).unwrap();
    let rtv = host.rtv(0, Some(&copy.texture), None);
    list.uses(target, &copy, RENDER_TARGET);
    let l = list.list();
    // SAFETY: an open list; the pass and the texture outlive its run.
    unsafe {
        l.SetGraphicsRootSignature(&pass.root);
        l.SetPipelineState(&pass.pipeline);
        l.SetGraphicsRoot32BitConstants(0, 2, [width, seed].as_ptr().cast(), 0);
        l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        l.RSSetViewports(&[D3D12_VIEWPORT { Width: width as f32, Height: HEIGHT as f32, MaxDepth: 1.0, ..Default::default() }]);
        l.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: width as i32, bottom: HEIGHT as i32 }]);
        l.OMSetRenderTargets(1, Some(&rtv), false, None);
        l.DrawInstanced(3, 1, 0, 0);
    }
}

/// The title's barrier taking the whole picture from `from` to `to`.
fn barrier(this: This, target: This, from: u32, to: u32) {
    let list = crate::list::host_list(this).unwrap();
    let copy = crate::resource::host_copy(target).unwrap();
    let [mut there, _] = barriers::around(&copy.texture, WHOLE, from, barriers::ACCESS_COPY_SOURCE);
    // (`around`'s first barrier, to the title's layout with any access.)
    there.sync = [1, 1];
    there.access = [0, 0];
    there.layout = [from, to];
    let there: [Texture; 1] = [there];
    barriers::record_textures(list.list(), &there);
    list.stated(&copy, WHOLE, [from, to], [false; 2], to == LAYOUT_RENDER_TARGET, false);
}

/// The texels that differ from the picture, by half (smooth, noise).
fn wrong(block: usize, width: u32, seed: u32) -> [usize; 2] {
    let (pitch, rows) = buffers::item_pitch_and_rows(block).unwrap();
    assert_eq!((pitch, rows), ((width * 4).next_multiple_of(256), HEIGHT));
    let mut wrong = [0; 2];
    for y in 0..HEIGHT {
        for x in 0..width {
            // SAFETY: inside the live block, mapped, its copy has run.
            let had = unsafe { ((block + (y * pitch + x * 4) as usize) as *const u32).read() };
            wrong[usize::from(x >= width / 2)] += usize::from(had != texel(x, y, width, seed));
        }
    }
    wrong
}

#[test]
#[ignore = "needs the card: cargo test --release -p larp-gpu --lib -- --ignored item_tests"]
fn a_picture_drawn_and_copied_in_one_list_reaches_the_item_whole() {
    // SAFETY: before the device is made; no other thread of this test reads it.
    unsafe { std::env::set_var("LARP_D3D12_DEBUG", "1") };
    let host = crate::host::host().expect("a host device on the card");
    println!("debug layer: {}", if host.checked().0 { "on" } else { "not available" });
    let pass = pass(host);
    let mut failed = Vec::new();
    // (952 and 864: rows that are not a multiple of 256 bytes.)
    for width in [960u32, 952, 864] {
        // Whether the draw's list states the layout itself.
        for stated in [false, true] {
            for seed in 1..=8u32 {
                let target = crate::resource::test_linear_target(width, HEIGHT);
                let pitch = (width * 4).next_multiple_of(256);
                let block = buffers::item_block(target as usize, 0, 0, pitch, pitch * HEIGHT).unwrap();
                let photo = crate::list::test_list_on_card();
                let ahead = crate::list::test_list_on_card();
                if stated {
                    barrier(photo, target, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET);
                }
                draw(host, &pass, photo, target, width, seed);
                assert!(buffers::item_copy(photo as usize, block));
                if !stated {
                    barrier(ahead, target, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET);
                }
                let lists = [ahead, photo].map(|l| crate::list::host_list(l).unwrap());
                lists.iter().for_each(|l| l.close());
                host.execute(&lists);
                let wrong = wrong(block, width, seed);
                if wrong != [0, 0] {
                    failed.push((width, stated, seed, wrong));
                }
                assert!(buffers::item_free(block));
                // The layer has it as the title's barriers left it.
                assert_eq!(crate::resource::host_copy(target).unwrap().layouts(), [(WHOLE, LAYOUT_RENDER_TARGET)]);
            }
        }
    }
    assert!(!host.checked().1, "device removed");
    let said = host.log_messages();
    assert!(failed.is_empty() && said.is_none(), "(width, stated, seed, wrong texels smooth/noise): {failed:?}\n{said:?}");
}

#[test]
#[ignore = "needs the card: cargo test --release -p larp-gpu --lib -- --ignored item_tests"]
fn a_copy_ahead_of_the_draw_holds_what_was_there_before() {
    // The copy is the texture's content at its place: ahead of the draw in
    // one list, or in a list run before the draw's, a new picture is black.
    let host = crate::host::host().expect("a host device on the card");
    let pass = pass(host);
    let width = 960;
    for one_list in [true, false] {
        let target = crate::resource::test_linear_target(width, HEIGHT);
        let block = buffers::item_block(target as usize, 0, 0, width * 4, width * 4 * HEIGHT).unwrap();
        let first = crate::list::test_list_on_card();
        let second = crate::list::test_list_on_card();
        assert!(buffers::item_copy(first as usize, block));
        let drawn = if one_list { first } else { second };
        barrier(drawn, target, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET);
        draw(host, &pass, drawn, target, width, 1);
        let lists = [first, second].map(|l| crate::list::host_list(l).unwrap());
        lists.iter().for_each(|l| l.close());
        host.execute(&lists);
        // SAFETY: the live block, mapped, its copy has run.
        let had = unsafe { std::slice::from_raw_parts(block as *const u32, (width * HEIGHT) as usize) };
        assert!(had.iter().all(|&t| t == 0), "one list: {one_list}");
        assert!(buffers::item_free(block));
    }
    assert!(!host.checked().1, "device removed");
}
