//! The street's light by place, by night (with the lighting set; `LARP_PROBE_STREET_LIGHT=0` leaves it out).
//!
//! What a probe's ray outside takes where it finds nothing on screen was one level of the whole picture: the title's lamps
//! over the probes on screen. By night most of a street's indirect light comes that way, so it was wrong by up to 2 EV
//! with the way the camera looked, had no colour, and was nothing where the lamps' list was not found. Here the light of
//! the street's surfaces is kept by where they are (`screenprobes_street.hlsli`), and a probe takes the level at its own
//! place, or that of the light kept by place where it is the brighter ([`super::kept`], which knows the direction but looks
//! no farther than 16 m: from beyond that comes most of the light of a front across a wide street). By daylight nothing is
//! kept and nothing changes.

use super::*;

pub(super) const HY_STREET: u32 = 1 << 28;
/// The head, the levels at the grid's points, the groups of cells and the cells (`SL_*` of the shader), in the sky's buffer.
pub(super) const BYTES: u64 = 32 + 1024 * 16 + 256 * 32 + 8192 * 36;
const STEPS: [(windows::core::PCSTR, u32); 3] = [(windows::core::s!("street_find"), 64), (windows::core::s!("street_cells"), 128), (windows::core::s!("street_levels"), 4)];

/// Whether `value` of the switch leaves it on: all but `0`.
fn asked(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

pub(super) fn on() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = light_set() && kept::on() && asked(std::env::var("LARP_PROBE_STREET_LIGHT").ok().as_deref());
        if on {
            tracing::info!("screen probes: the street's light by night from its surfaces by place, not from the view (LARP_PROBE_STREET_LIGHT=0 leaves it out)");
        }
        on
    })
}

/// The programs: this frame's points, the cells, the levels.
pub(super) struct Street([ID3D12PipelineState; 3]);

impl Street {
    /// The passes, before the trace and with its bindings set; a barrier after each.
    pub(super) fn record(&self, l: &ID3D12GraphicsCommandList, barrier: impl Fn()) {
        for (step, (_, groups)) in self.0.iter().zip(STEPS) {
            // SAFETY: an open list with our root signature and views bound; our live pipelines.
            unsafe {
                l.SetPipelineState(step);
                l.Dispatch(groups, 1, 1);
            }
            barrier();
        }
    }
}

/// The programs, made with the switch.
pub(super) fn made(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<Street> {
    if !on() {
        return None;
    }
    let codes = crate::ours::codes(source(), &STEPS.map(|s| s.0), windows::core::s!("cs_5_1"));
    codes
        .and_then(|c| {
            let make = |i: usize| crate::pipeline::ours_compute(device, root, root_bytes, &c[i]);
            Ok(Street([make(0)?, make(1)?, make(2)?]))
        })
        .map_err(|e| tracing::error!("screen probes: the street's light by place could not be made ({e}); the level is the view's"))
        .ok()
}

#[cfg(test)]
mod tests;
