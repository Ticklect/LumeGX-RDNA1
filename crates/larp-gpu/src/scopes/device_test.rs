//! The cuts and the depth textures' read layout against the D3D12 debug
//! layer, through the title's barrier calls and `Host::execute`.
//! `LARP_D3D12_DEBUG=1 cargo test --release -p larp-gpu --lib scopes::device_test -- --ignored --test-threads=1 --nocapture`

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::{IUnknown, Interface, PCSTR};

use crate::barriers::title_entry_for_test as entry;
use crate::host::{HostList, host};
use crate::object::This;

const NONE: u32 = 0;
const NO_ACCESS: u32 = 0x8000_0000;
const UNDEFINED: u32 = u32::MAX;
/// (sync, access, layout) of a shader's read, a target, a copy's source, and
/// of nothing.
const READ: (u32, u32, u32) = (0x1000, 0x80, 6);
const TARGET: (u32, u32, u32) = (0x40, 0x8, 2);
const SOURCE: (u32, u32, u32) = (0x200, 0x800, 7);
const DEPTH_AND_READ: (u32, u32, u32) = (0x1020, 0xc0, 19);
const GONE: (u32, u32, u32) = (NONE, NO_ACCESS, UNDEFINED);

static SEEN: Mutex<Vec<i32>> = Mutex::new(Vec::new());

unsafe extern "system" fn message(
    _: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    text: PCSTR,
    _: *mut c_void,
) {
    // (A call with nothing but barriers in its lists, as here, is said to
    // need none of them: a hint.)
    const ONLY_BARRIERS: i32 = 1356;
    if severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 && id.0 != ONLY_BARRIERS {
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(id.0);
        // SAFETY: the layer's text ends in a zero.
        eprintln!("D3D12 {}: {}", id.0, unsafe { text.to_string() }.unwrap_or_default());
    }
}

fn texture(format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> IUnknown {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 64,
        Height: 64,
        DepthOrArraySize: 1,
        MipLevels: 2,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let mut made: This = std::ptr::null();
    crate::resource::create_committed(
        std::ptr::null(),
        std::ptr::from_ref(&heap).cast(),
        0,
        std::ptr::from_ref(&desc).cast(),
        state.0 as u32,
        std::ptr::null(),
        &crate::resource::PAGEABLE_IIDS[0],
        &mut made,
    );
    assert!(!made.is_null());
    // SAFETY: a title object, whose one reference this takes.
    unsafe { IUnknown::from_raw(made.cast_mut().cast()) }
}

fn list(entries: &[(&IUnknown, (u32, u32, u32), (u32, u32, u32))]) -> HostList {
    let list = host().unwrap().new_list().unwrap();
    for (texture, before, after) in entries {
        entry(&list, texture.as_raw() as usize, *before, *after);
    }
    list.close();
    list
}

/// The messages of one submission of `lists`.
fn messages(lists: &[&HostList]) -> Vec<i32> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    host().unwrap().execute(lists);
    std::mem::take(&mut *SEEN.lock().unwrap_or_else(|e| e.into_inner()))
}

fn listen() -> bool {
    let Some(host) = host() else {
        eprintln!("no host GPU; skipped");
        return false;
    };
    let Ok(queue) = host.device.cast::<ID3D12InfoQueue1>() else {
        eprintln!("no D3D12 debug layer (LARP_D3D12_DEBUG=1, Windows' Graphics Tools); skipped");
        return false;
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut cookie = 0;
        // SAFETY: the callback touches only a static.
        unsafe { queue.RegisterMessageCallback(Some(message), D3D12_MESSAGE_CALLBACK_FLAG_NONE, std::ptr::null_mut(), &mut cookie) }.unwrap();
    });
    true
}

#[test]
#[ignore = "requires the D3D12 debug layer (LARP_D3D12_DEBUG=1); run alone"]
fn a_texture_used_again_after_its_end_is_valid_only_with_the_cut() {
    if !listen() {
        return;
    }
    let colour = texture(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
    let mut seen = Vec::new();
    for off in [true, false] {
        super::OFF.store(off, Relaxed);
        let first = list(&[(&colour, TARGET, READ), (&colour, READ, GONE)]);
        let between = list(&[]);
        let second = list(&[(&colour, GONE, TARGET)]);
        seen.push(messages(&[&first, &between, &second]));
    }
    super::OFF.store(false, Relaxed);
    eprintln!("without the cut {:?}, with it {:?}", seen[0], seen[1]);
    assert!(seen[0].contains(&1417), "{seen:?}");
    assert!(seen[1].is_empty(), "{seen:?}");
}

/// (With `LARP_DEPTH_READ_LAYOUT=0` this fails: the texture is not in the
/// layout the second list's barrier names.)
#[test]
#[ignore = "requires the D3D12 debug layer (LARP_D3D12_DEBUG=1); run alone"]
fn a_depth_texture_left_for_both_reads_is_in_the_layout_a_later_list_states() {
    if !listen() {
        return;
    }
    let depth = texture(DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE);
    let written = (0x20, 0x20, 4);
    let first = list(&[(&depth, written, DEPTH_AND_READ)]);
    let second = list(&[(&depth, READ, SOURCE), (&depth, SOURCE, READ)]);
    let third = list(&[(&depth, DEPTH_AND_READ, written)]);
    let seen = messages(&[&first, &second, &third]);
    assert!(seen.is_empty(), "{seen:?}");
}
