//! The lamps' level for the screen probes (part of the lighting set): the title's light list and lamp shadow
//! masks, taken where its programs write them, bound to our pass (t13..t15), and the pass's source with the
//! shader part (`screenprobes_lamps.hlsli`) put in. The records and colours of the lamps are taken
//! from the first program that binds them ([`super::LAMPS`]); the G-buffer's colour is the loop's break's ([`super::ALBEDO`]).

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{Held, Views, held, lamp_term, texture};
use crate::host::HostList;
use crate::object::This;

/// `CS_PrescalarizeLightLoop`: its t1+4 is the light list, 240 x 136 tiles of 8 x 8 pixels by 13 words (a range,
/// then a bit a lamp record).
const LIST: &str = "11eeb27c";
/// The lamps' shadow mask program: its t1+14 holds a word a block of 8 x 8 pixels and mask slot (48 slots of
/// 240 blocks across, 136 down).
const MASKS: &str = "5cf00dc3";

/// The shader's bits of the hygiene constant (`HY_LAMP_*`).
const HY_TERM: u32 = 1 << 16;
pub(super) const HY_ALBEDO: u32 = 1 << 17;
const HY_MASKS: u32 = 1 << 18;
const HY_VOLUME: u32 = 1 << 19;

static LIST_SEEN: Mutex<Option<Held>> = Mutex::new(None);
static MASKS_SEEN: Mutex<Option<Held>> = Mutex::new(None);

/// Whether the views of a dispatch of `hash` are wanted.
pub(super) fn watched(hash: &str) -> bool {
    lamp_term() && (hash.starts_with(LIST) || hash.starts_with(MASKS))
}

/// The light list or the masks a dispatch binds, kept weakly; true where `hash` is one of theirs.
pub(super) fn noted(hash: &str, views: &Views) -> bool {
    let is_list = hash.starts_with(LIST);
    if !is_list && !hash.starts_with(MASKS) {
        return false;
    }
    let (entry, seen) = if is_list { (4, &LIST_SEEN) } else { (14, &MASKS_SEEN) };
    let found = texture(views, 1, entry).filter(|(_, t)| {
        // SAFETY: a live resource.
        let d = unsafe { t.texture.GetDesc() };
        matches!(d.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS)
            && if is_list {
                d.Width >= 240 && d.Height >= 136 && d.DepthOrArraySize >= 13
            } else {
                d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Width >= 48 * 240 && d.Height >= 136
            }
    });
    let mut kept = seen.lock().unwrap_or_else(|e| e.into_inner());
    if kept.is_none() && found.is_some() {
        tracing::info!(hash, "screen probes: the lamps' light list or shadow masks found (the set's lamps' level)");
    }
    *kept = found.map(|(resource, t)| Held { resource, copy: Arc::downgrade(&t) });
    true
}

/// What the level binds this frame.
pub(super) struct Inputs {
    pub(super) bits: u32,
    list: (This, Arc<crate::resource::HostTexture>),
    masks: Option<(This, Arc<crate::resource::HostTexture>)>,
}

/// The level's inputs, if the light list was seen (the masks are optional: the lamps are then unshadowed).
pub(super) fn inputs() -> Option<Inputs> {
    let list = held(&LIST_SEEN)?;
    let masks = held(&MASKS_SEEN);
    // SAFETY: a live resource.
    let volume = unsafe { list.1.texture.GetDesc() }.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let bits = HY_TERM | if masks.is_some() { HY_MASKS } else { 0 } | if volume { HY_VOLUME } else { 0 };
    Some(Inputs { bits, list, masks })
}

fn view(dimension: D3D12_SRV_DIMENSION, layers: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut v = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_UINT,
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        ..Default::default()
    };
    v.Anonymous = match dimension {
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: 0, ArraySize: layers, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
        D3D12_SRV_DIMENSION_TEXTURE3D => D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 },
        },
        _ => D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    };
    v
}

/// Null views in the table's slots 10..12 (t13 the list as an array, t14 the masks, t15 the list as a volume).
pub(super) fn null_views(device: &ID3D12Device, a: D3D12_CPU_DESCRIPTOR_HANDLE, b: D3D12_CPU_DESCRIPTOR_HANDLE, c: D3D12_CPU_DESCRIPTOR_HANDLE) {
    // SAFETY: slots of our heap; null views.
    unsafe {
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&view(D3D12_SRV_DIMENSION_TEXTURE2DARRAY, 1)), a);
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&view(D3D12_SRV_DIMENSION_TEXTURE2D, 1)), b);
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&view(D3D12_SRV_DIMENSION_TEXTURE3D, 1)), c);
    }
}

/// The views of the inputs in the table's slots 10..12, and the textures held by the list.
pub(super) fn bind(
    list: &HostList,
    device: &ID3D12Device,
    i: &Inputs,
    a: D3D12_CPU_DESCRIPTOR_HANDLE,
    b: D3D12_CPU_DESCRIPTOR_HANDLE,
    c: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let (resource, copy) = &i.list;
    crate::list::uses(list, *resource, 0x40);
    // SAFETY: live resources the list keeps; slots of our heap.
    unsafe {
        let d = copy.texture.GetDesc();
        if i.bits & HY_VOLUME != 0 {
            device.CreateShaderResourceView(&copy.texture, Some(&view(D3D12_SRV_DIMENSION_TEXTURE3D, 1)), c);
        } else {
            device.CreateShaderResourceView(&copy.texture, Some(&view(D3D12_SRV_DIMENSION_TEXTURE2DARRAY, u32::from(d.DepthOrArraySize))), a);
        }
        list.keep(&copy.texture);
        if let Some((resource, copy)) = &i.masks {
            crate::list::uses(list, *resource, 0x40);
            device.CreateShaderResourceView(&copy.texture, Some(&view(D3D12_SRV_DIMENSION_TEXTURE2D, 1)), b);
            list.keep(&copy.texture);
        }
    }
}

/// The pass's source with the lamps' part in place of its include line (the runtime's compiler is given no
/// include handler).
pub(super) fn included(source: &str) -> String {
    source.replace("#include \"screenprobes_lamps.hlsli\"", include_str!("../screenprobes_lamps.hlsli"))
}
