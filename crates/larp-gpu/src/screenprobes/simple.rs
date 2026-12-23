//! `LARP_SCREEN_PROBES_LIGHT=simple`: in place of the trace, each probe looks round through the occupancy grid. Outside
//! by day it is lit from the title's sky cube where a way is open; in rooms and by night from the light last kept for the
//! surface a way ends on, by its place in the world, on screen or not (`screenprobes_simple.hlsl`). The lighting set is
//! off with it ([`super::light_set`]) but for the sky term ([`super::sky::sky_term`]); the placement and the kept colour
//! are the pass's own. It has its own programs, so the trace's text and pipelines are as without it (`crate::lighting`).

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

use super::Pass;
use crate::lighting::Light;

const SOURCE: &str = include_str!("../screenprobes_simple.hlsl");
const ENTRY: windows::core::PCSTR = windows::core::s!("simple_probes");

/// Whether the probes are lit this way: the light held (`crate::lighting`), and only where our pass runs in place of the
/// title's rays (no ray queries, [`super::fast`]). With ray queries the variable does nothing, so the lighting set's parts that other passes
/// read (the openings, the robustness rules, the exits) stay as without it.
pub(crate) fn on() -> bool {
    wanted(crate::lighting::now(), super::fast(), super::trace())
}

/// The simple light where `light` is chosen, with our pass on (`fast`) and tracing (`trace`).
fn wanted(light: Light, fast: bool, trace: bool) -> bool {
    light == Light::Simple && fast && trace
}

fn source() -> String {
    format!("{}\r\n{SOURCE}", super::source())
}

/// The probes' program, where [`on`]; none if it or the light kept by place could not be made (the trace runs then,
/// without the lighting set).
pub(super) fn pipe(device: &ID3D12Device, pass: &Pass) -> Option<&'static ID3D12PipelineState> {
    pass.kept.as_ref().filter(|_| on())?;
    static PIPE: OnceLock<Option<ID3D12PipelineState>> = OnceLock::new();
    PIPE.get_or_init(|| {
        crate::ours::codes(&source(), &[ENTRY], windows::core::s!("cs_5_1"))
            .and_then(|c| crate::pipeline::ours_compute(device, &pass.root, &pass.root_bytes, &c[0]))
            .map_err(|e| tracing::error!("screen probes: the simple light's pipeline could not be made ({e})"))
            .ok()
    })
    .as_ref()
}

#[cfg(test)]
mod street;

#[cfg(test)]
mod tests {
    use windows::core::s;

    /// With ray queries (our pass off) or without the trace, asking for it does nothing.
    #[test]
    fn it_is_only_for_our_pass_without_ray_queries() {
        use super::Light;
        assert!(super::wanted(Light::Simple, true, true));
        assert!(!super::wanted(Light::Simple, false, true), "ray queries on");
        assert!(!super::wanted(Light::Simple, true, false), "no trace");
        assert!(!super::wanted(Light::Normal, true, true));
    }

    /// Without it the pass's text is the pass's own (none of the simple light's is in it, so the default programs are
    /// as without the simple light).
    #[test]
    fn the_default_pass_is_untouched() {
        let own = super::super::source();
        assert!(!own.contains("simple_probes") && !own.contains("simple_steps"));
        assert!(super::source().starts_with(own) && super::source().contains("void simple_probes"));
        // More probes than one side of a dispatch takes come in rows, as the trace's.
        assert!(super::SOURCE.contains("uint p = probe_of(gid);"));
    }

    /// It compiles (one that does not leaves the run without the light, only in a game).
    #[test]
    fn the_simple_lights_entries_compile() {
        let code = crate::host::compile(&super::source(), super::ENTRY, s!("cs_5_1")).unwrap_or_else(|e| panic!("{e}"));
        assert!(!code.is_empty());
    }

    /// The programs build into pipelines under the pass's root signature.
    #[test]
    #[ignore = "needs a Direct3D 12 device"]
    fn the_simple_lights_pipelines_are_made() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a device");
        let device = device.expect("a device");
        let pass = super::Pass::new(&device).expect("the pass");
        let codes = crate::ours::codes(&super::source(), &[super::ENTRY], s!("cs_5_1")).expect("the entries compile");
        for code in codes {
            crate::pipeline::ours_compute(&device, &pass.root, &pass.root_bytes, &code).expect("a pipeline");
        }
    }
}
