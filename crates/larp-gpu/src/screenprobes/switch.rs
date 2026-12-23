//! A switch of the light while the title runs (`crate::lighting`): the light that takes over starts with nothing kept, as a
//! run that began with it, whatever it held when it was last drawn.

use super::*;
use crate::lighting::Light;

/// The light of the trace before.
static BEFORE: Mutex<Option<Light>> = Mutex::new(None);

/// Whether the trace being recorded is the first of its light since the other's, for the one before in `slot`.
fn first(slot: &Mutex<Option<Light>>, light: Light) -> (bool, bool) {
    let before = slot.lock().unwrap_or_else(|e| e.into_inner()).replace(light);
    (before != Some(light), before.is_some_and(|b| b != light))
}

/// As [`first`], for the light this thread holds; the log says which light is drawn from here on.
pub(super) fn began() -> (bool, bool) {
    let (new, switched) = first(&BEFORE, crate::lighting::now());
    if new {
        if simple::on() {
            tracing::info!(switched, "screen probes: the simple light in place of the trace and the lighting set (LARP_SCREEN_PROBES_LIGHT)");
        } else {
            tracing::info!(switched, set = light_set(), "screen probes: the traced light; with `set`, the lighting set is on (LARP_LIGHT_SET)");
        }
    }
    (new, switched)
}

/// The buffers whose light (or, of the grid, places) the light held would find from when it was last drawn, and their bytes.
fn stale(device: &ID3D12Device, pass: &Pass) -> Vec<(ID3D12Resource, u64)> {
    let mut all = vec![(pass.sky_mean.clone(), SKY_BYTES)];
    if worldcache::on()
        && let Some(store) = worldcache::store(device)
    {
        all.push((store.clone(), worldcache::STORE_BYTES));
    }
    // The grid is filled under either light; only where the other keeps none it is an old one.
    let other = crate::lighting::hold_to(crate::lighting::now().other());
    let kept = sky::occ_wanted();
    drop(other);
    if sky::occ_wanted()
        && !kept
        && let Ok(grid) = sky::occ_grid(device)
    {
        all.push(grid);
    }
    all
}

/// Zeroes them, as they were made, before anything of the trace; our root signature is bound.
pub(super) fn cleared(list: &HostList, device: &ID3D12Device, pass: &Pass, list7: &ID3D12GraphicsCommandList7) {
    crate::cardzones::own(list, "layer: screen probes, a light's start");
    let l = &list.list();
    for (buffer, bytes) in stale(device, pass) {
        let (count, tail) = fill_words(bytes);
        // SAFETY: an open list with our root signature bound; our live buffer of `bytes`, which the list holds.
        unsafe {
            l.SetPipelineState(&pass.fill);
            l.SetComputeRoot32BitConstants(P_CONSTANTS, 4, [0u32, count, tail, 0].as_ptr().cast(), 0);
            l.SetComputeRootUnorderedAccessView(P_WORDS, buffer.GetGPUVirtualAddress());
            l.Dispatch((count + u32::from(tail != 0)).div_ceil(64), 1, 1);
        }
        list.keep(&buffer);
    }
    barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
}

#[cfg(test)]
mod tests;
