//! The lamps' level for the screen probes (part of the lighting set): the title's light list and lamp shadow
//! masks, taken where its programs write them, bound to our pass (t13..t15), and the pass's source with the
//! shader part (`screenprobes_lamps.hlsli`) put in. The records and colours of the lamps are taken
//! from the first program that binds them ([`super::LAMPS`]); the G-buffer's colour is the loop's break's ([`super::ALBEDO`]).

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{Held, Views, lamp_term, texture};
use crate::host::HostList;

/// `CS_PrescalarizeLightLoop`: its t1+4 is the light list, a tile of 8 x 8 pixels by [`LIST_WORDS`] words (a range,
/// then a bit a lamp record).
const LIST: &str = "11eeb27c";
const LIST_WORDS: u16 = 13;
/// The lamps' shadow mask programs: the t1+14 of each holds a word a block of 8 x 8 pixels and mask slot
/// ([`SLOTS`] slots side by side). The title runs one of them a frame, by its ray-traced shadow settings and its
/// hair: without rays the checkerboard one without hair, else one of the others, which write the same words.
const MASKS: [&str; 7] = ["5cf00dc3", "208e39fa", "bc76c37f", "b53dd5ba", "12b0005a", "47608b6c", "2889c213"];
const SLOTS: u32 = 48;
/// Frames a list or masks stay good for: a program a setting has turned off leaves its last words behind.
const FRESH: u64 = 2;

/// The shader's bits of the hygiene constant (`HY_LAMP_*`).
const HY_TERM: u32 = 1 << 16;
pub(super) const HY_ALBEDO: u32 = 1 << 17;
const HY_MASKS: u32 = 1 << 18;
const HY_VOLUME: u32 = 1 << 19;

/// The last seen, and the frame it was seen in.
static LIST_SEEN: Mutex<Option<(Held, u64)>> = Mutex::new(None);
static MASKS_SEEN: Mutex<Option<(Held, u64)>> = Mutex::new(None);

/// Whether the light list and the masks (their widths and heights) are of a view of `width` x `height` pixels: the
/// title sizes both for the frame it renders, at any render scale. The masks' slots are as wide as the list.
fn covers(list: (u32, u32), masks: Option<(u32, u32)>, width: u32, height: u32) -> (bool, bool) {
    let enough = |(w, h): (u32, u32)| w >= width / 8 && h >= height / 8;
    let good = enough(list);
    (good, good && masks.is_some_and(|(w, h)| w == list.0 * SLOTS && enough((w / SLOTS, h))))
}

fn is_masks(hash: &str) -> bool {
    MASKS.iter().any(|m| hash.starts_with(m))
}

/// Whether the views of a dispatch of `hash` are wanted.
pub(super) fn watched(hash: &str) -> bool {
    lamp_term() && (hash.starts_with(LIST) || is_masks(hash))
}

/// The light list or the masks a dispatch binds, kept weakly; true where `hash` is one of theirs.
pub(super) fn noted(hash: &str, views: &Views) -> bool {
    let is_list = hash.starts_with(LIST);
    if !is_list && !is_masks(hash) {
        return false;
    }
    let (entry, seen) = if is_list { (4, &LIST_SEEN) } else { (14, &MASKS_SEEN) };
    let found = texture(views, 1, entry).filter(|(_, t)| {
        // SAFETY: a live resource.
        let d = unsafe { t.texture.GetDesc() };
        matches!(d.Format, DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS)
            && if is_list {
                d.DepthOrArraySize >= LIST_WORDS
            } else {
                d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Width >= u64::from(SLOTS)
            }
    });
    let mut kept = seen.lock().unwrap_or_else(|e| e.into_inner());
    if kept.is_none() && found.is_some() {
        tracing::info!(hash, "screen probes: the lamps' light list or shadow masks found (the set's lamps' level)");
    }
    *kept = found.map(|(_, t)| (Held { copy: Arc::downgrade(&t) }, crate::frame::current()));
    true
}

/// What the level binds this frame.
pub(super) struct Inputs {
    pub(super) bits: u32,
    list: Arc<crate::resource::HostTexture>,
    masks: Option<Arc<crate::resource::HostTexture>>,
}

/// What a slot holds, if it was seen in one of the last [`FRESH`] frames.
fn fresh(slot: &Mutex<Option<(Held, u64)>>) -> Option<Arc<crate::resource::HostTexture>> {
    let kept = slot.lock().unwrap_or_else(|e| e.into_inner());
    kept.as_ref().filter(|(_, at)| crate::frame::current().saturating_sub(*at) <= FRESH)?.0.copy.upgrade()
}

/// The level's inputs for a view of `width` x `height`, if its light list was seen (the masks are optional: the
/// lamps are then unshadowed).
pub(super) fn inputs(width: u32, height: u32) -> Option<Inputs> {
    let list = fresh(&LIST_SEEN)?;
    let masks = fresh(&MASKS_SEEN);
    // SAFETY: a live resource.
    let of = |t: &crate::resource::HostTexture| unsafe { t.texture.GetDesc() };
    let size = |t: &Arc<crate::resource::HostTexture>| (of(t).Width as u32, of(t).Height);
    let sizes = (size(&list), masks.as_ref().map(size));
    let (good, shadowed) = covers(sizes.0, sizes.1, width, height);
    if !good || (masks.is_some() && !shadowed) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(width, height, list = ?sizes.0, masks = ?sizes.1, "screen probes: the lamps' light list or shadow masks are not of this view; without them")
        });
    }
    if !good {
        return None;
    }
    let masks = masks.filter(|_| shadowed);
    let volume = of(&list).Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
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
    let copy = &i.list;
    crate::list::reads_kept(list, copy);
    // SAFETY: live resources the list keeps; slots of our heap.
    unsafe {
        let d = copy.texture.GetDesc();
        if i.bits & HY_VOLUME != 0 {
            device.CreateShaderResourceView(&copy.texture, Some(&view(D3D12_SRV_DIMENSION_TEXTURE3D, 1)), c);
        } else {
            device.CreateShaderResourceView(&copy.texture, Some(&view(D3D12_SRV_DIMENSION_TEXTURE2DARRAY, u32::from(d.DepthOrArraySize))), a);
        }
        list.keep(&copy.texture);
        if let Some(copy) = &i.masks {
            crate::list::reads_kept(list, copy);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_and_masks_of_every_render_size_are_taken() {
        for (w, h) in [(432, 240), (736, 416), (848, 480), (1280, 720), (1920, 1072), (1920, 1080), (1920, 1088), (2560, 1440), (3840, 2160)] {
            let tiles: (u32, u32) = (u32::div_ceil(w, 8), u32::div_ceil(h, 8));
            assert_eq!(covers(tiles, Some((tiles.0 * 48, tiles.1)), w, h), (true, true), "{w} x {h}");
            assert_eq!(covers(tiles, None, w, h), (true, false), "{w} x {h}");
            // Left from a smaller render size, or masks of another one: not this view's.
            assert_eq!(covers((tiles.0 / 2, tiles.1 / 2), Some((tiles.0 * 48, tiles.1)), w, h), (false, false));
            assert_eq!(covers(tiles, Some((tiles.0 * 24, tiles.1)), w, h), (true, false));
        }
    }

    #[test]
    fn every_shadow_mask_program_of_the_title_is_known() {
        for hash in ["5cf00dc39042edaf", "208e39fafbdf639d", "bc76c37f9fa3672b", "b53dd5baea7ac7da", "12b0005a30bc18a9", "47608b6c13152cd1", "2889c21328c69e58"] {
            assert!(is_masks(hash), "{hash}");
        }
        // The hair's own program writes over what one of these wrote before it.
        assert!(!is_masks("0a5ecfee6b79e13b"));
    }
}
