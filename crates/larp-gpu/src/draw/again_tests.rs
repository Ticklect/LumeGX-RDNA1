//! Batches of mesh executions on the card ([`State::flush_mesh`]) that ask for more than the
//! records' buffer has: each group's record is written by a compute pass of the test's, and read
//! by its draw, whose vertices count those that hold what was written.

use super::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;

const SOURCE: &str = "
#define RECORD 1048576u
cbuffer Item : register(b0) { uint item; };
RWByteAddressBuffer records : register(u0);
RWByteAddressBuffer place : register(u1);
RWByteAddressBuffer counts : register(u2);
uint at(uint group, uint w) { return place.Load(0) + group * RECORD + w * (RECORD / 64u); }
uint tag(uint group, uint w) { return (item + 1u) * 1000003u + group * 641u + w; }
[numthreads(1, 1, 1)] void write(uint3 id : SV_GroupID) {
    for (uint w = 0; w < 64; ++w) records.Store(at(id.x, w), tag(id.x, w));
}
float4 read(uint group : SV_InstanceID) : SV_Position {
    uint good = 1;
    for (uint w = 0; w < 64; ++w) if (records.Load(at(group, w)) != tag(group, w)) good = 0;
    counts.InterlockedAdd(item * 4u, good);
    return float4(9, 9, 9, 1);
}
";
const MIB: u32 = 1 << 20;

fn compiled(entry: windows::core::PCSTR, target: windows::core::PCSTR) -> windows::Win32::Graphics::Direct3D::ID3DBlob {
    let mut code = None;
    // SAFETY: the source lives through the call; the out pointer is ours.
    unsafe { D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), None, None, None, entry, target, 0, 0, &mut code, None) }.unwrap();
    code.unwrap()
}

/// Runs batches of executions of so many groups in one list, with or without the run after the
/// batch, by the place view (`views`) or by the signature with the records' address: how many of
/// each execution's vertices read their group's record.
fn drawn(batches: &[&[u32]], again: bool, views: bool) -> Vec<u32> {
    let host = crate::host::host().expect("D3D12");
    let parameter = |kind, register| D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: register, RegisterSpace: 0, Num32BitValues: 0 },
        },
    };
    let mut parameters = [0, 1, 2].map(|r| parameter(D3D12_ROOT_PARAMETER_TYPE_UAV, r));
    for (r, p) in parameters.iter_mut().enumerate() {
        p.Anonymous = D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: r as u32, RegisterSpace: 0 } };
    }
    let mut constants = parameter(D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, 0);
    constants.Anonymous.Constants.Num32BitValues = 1;
    let parameters = [constants, parameters[0], parameters[1], parameters[2]];
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 4, pParameters: parameters.as_ptr(), ..Default::default() };
    let (cs, vs) = (compiled(windows::core::s!("write"), windows::core::s!("cs_5_1")), compiled(windows::core::s!("read"), windows::core::s!("vs_5_1")));
    // SAFETY: plain D3D12 calls on objects made here or that live as long as the process; the
    // list is run and waited for before its buffers are read or dropped.
    unsafe {
        let mut blob = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = host
            .device
            .CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()))
            .unwrap();
        let code = |b: &windows::Win32::Graphics::Direct3D::ID3DBlob| D3D12_SHADER_BYTECODE {
            pShaderBytecode: b.GetBufferPointer(),
            BytecodeLength: b.GetBufferSize(),
        };
        let compute: ID3D12PipelineState = host
            .device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: code(&cs),
                ..Default::default()
            })
            .unwrap();
        let graphics: ID3D12PipelineState = host
            .device
            .CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            })
            .unwrap();
        let all: Vec<u32> = batches.concat();
        let bytes = all.len() as u64 * 4;
        let (args, words) = host.upload_buffer(crate::hostmem::Pool::Bind, bytes * 3).unwrap();
        for (k, &groups) in all.iter().enumerate() {
            words.cast::<[u32; 3]>().add(k).write([groups, 1, 1]);
        }
        let counts = host.uav_buffer(crate::hostmem::Pool::Bind, bytes).unwrap();
        let (zeros, z) = host.upload_buffer(crate::hostmem::Pool::Bind, bytes).unwrap();
        z.write_bytes(0, bytes as usize);
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let mut back: Option<ID3D12Resource> = None;
        let desc = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..counts.GetDesc() };
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .unwrap();
        let back = back.unwrap();

        let list = host.new_list().unwrap();
        let l = list.list();
        let uav = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
        l.CopyBufferRegion(&counts, 0, &zeros, 0, bytes);
        l.ResourceBarrier(&[crate::host::transition(&counts, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        let mut state = State::default();
        let mut k = 0usize;
        for batch in batches {
            for _ in *batch {
                let uav = |value| Had { kind: Arg::Uav as u8, value, words: Vec::new() };
                let had = || {
                    vec![
                        Had { kind: Arg::Constants as u8, value: 0, words: vec![k as u32] },
                        Had::default(),
                        uav(crate::indirect::mesh_place(None).unwrap()),
                        uav(counts.GetGPUVirtualAddress()),
                    ]
                };
                state.deferred.push(DeferredMesh {
                    cs: (compute.clone(), root.clone()),
                    draw: Some((graphics.clone(), root.clone())),
                    compute_args: had(),
                    graphics_args: had(),
                    records_cs: 1,
                    records_vs: Some(1),
                    place_cs: views.then_some(2),
                    place_vs: views.then_some(2),
                    base: None,
                    src: (args.clone(), 12 * k as u64),
                    count: None,
                    stride: 12,
                    per_part: 128,
                    corners: 3,
                    rb: MIB,
                    stencil: None,
                    note: None,
                });
                k += 1;
            }
            crate::meshrecords::set_again_for_test(again);
            state.flush_mesh(&list);
        }
        crate::meshrecords::set_again_for_test(false);
        l.ResourceBarrier(std::slice::from_ref(&uav));
        l.ResourceBarrier(&[crate::host::transition(&counts, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.CopyBufferRegion(&back, 0, &counts, 0, bytes);
        list.close();
        host.execute(&[&list]);
        let mut from = std::ptr::null_mut();
        back.Map(0, None, Some(&mut from)).unwrap();
        let read = std::slice::from_raw_parts(from.cast::<u32>(), all.len()).to_vec();
        list.release();
        read
    }
}

#[test]
#[ignore = "requires D3D12, no title"]
fn what_a_batch_has_no_room_for_is_drawn_after_it() {
    assert_eq!(crate::meshrecords::records().unwrap().bytes, 256 << 20, "the test is made for the usual size");
    // Of 256 MB: a batch of 500 and one of 240; 260 in executions of 20; one alone; two that fit
    // as a pair only because the second takes what the first left.
    let twenty = [20u32; 13];
    let over: [&[u32]; 5] = [&[100, 128, 72, 100, 100], &[80, 80, 80], &twenty, &[128], &[100, 28]];
    let fits: [&[u32]; 4] = [&[100, 90], &[60], &[30, 20], &[120, 80]];
    for views in [true, false] {
        let whole = |batches: &[&[u32]]| batches.concat().iter().map(|g| g * 3).collect::<Vec<u32>>();
        assert_eq!(drawn(&fits, false, views), whole(&fits), "views {views}: fits");
        assert_eq!(drawn(&fits, true, views), whole(&fits), "views {views}: fits, again on");
        assert_eq!(drawn(&over, true, views), whole(&over), "views {views}: over");
        // Without it, some are not drawn, and those that are, whole.
        let without = drawn(&over, false, views);
        assert!(without.iter().zip(whole(&over)).all(|(&n, w)| n == w || n == 0), "views {views}: {without:?}");
        assert!(without.contains(&0), "views {views}: {without:?}");
    }
}
