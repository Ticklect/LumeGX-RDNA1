//! `LARP_SCREEN_PROBES_LIGHT=simple`: in place of the trace, each probe is lit outside by day from the title's sky cube
//! through the occupancy grid, and in rooms and by night softly by a coarse grid of the light on screen
//! (`screenprobes_simple.hlsl`). The lighting set is off with it ([`super::light_set`]) but for the sky term
//! ([`super::sky::sky_term`]); the placement and the kept colour are the pass's own. Its programs are made only when
//! asked for, so the trace's text and pipelines are as without it.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

use super::Pass;
use crate::host::HostList;

const SOURCE: &str = include_str!("../screenprobes_simple.hlsl");
const ENTRIES: [windows::core::PCSTR; 3] = [windows::core::s!("simple_grid"), windows::core::s!("simple_mean"), windows::core::s!("simple_probes")];
/// The grid's cells (the shader's `SIMPLE_CELLS`).
const CELLS: u32 = 32 * 18;

/// Whether the probes are lit this way: only where our pass runs in place of the title's rays (no ray queries,
/// [`super::fast`]). With ray queries the variable does nothing, so the lighting set's parts that other passes
/// read (the openings, the robustness rules, the exits) stay as without it.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = wanted(std::env::var("LARP_SCREEN_PROBES_LIGHT").ok().as_deref(), super::fast(), super::trace());
        if on {
            tracing::info!("screen probes: the simple light in place of the trace and the lighting set (LARP_SCREEN_PROBES_LIGHT)");
        }
        on
    })
}

/// The simple light for a value of the variable, with our pass on (`fast`) and tracing (`trace`).
fn wanted(value: Option<&str>, fast: bool, trace: bool) -> bool {
    asked(value) && fast && trace
}

fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("simple"))
}

fn source() -> String {
    format!("{}\r\n{SOURCE}", super::source())
}

pub(super) struct Pipes {
    grid: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    probes: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pipes {}
// SAFETY: as above.
unsafe impl Sync for Pipes {}

/// The pipelines, where [`on`]; none if they could not be made (the trace runs then, without the lighting set).
pub(super) fn pipes(device: &ID3D12Device, pass: &Pass) -> Option<&'static Pipes> {
    if !on() {
        return None;
    }
    static PIPES: OnceLock<Option<Pipes>> = OnceLock::new();
    PIPES
        .get_or_init(|| {
            let made = || -> windows::core::Result<Pipes> {
                let codes = crate::ours::codes(&source(), &ENTRIES, windows::core::s!("cs_5_1"))?;
                let make = |i: usize| crate::pipeline::ours_compute(device, &pass.root, &pass.root_bytes, &codes[i]);
                Ok(Pipes { grid: make(0)?, mean: make(1)?, probes: make(2)? })
            };
            made().map_err(|e| tracing::error!("screen probes: the simple light's pipelines could not be made ({e})")).ok()
        })
        .as_ref()
}

fn step(l: &ID3D12GraphicsCommandList, pipe: &ID3D12PipelineState, groups: u32) {
    // SAFETY: an open list; our pipeline, live for the process.
    unsafe {
        l.SetPipelineState(pipe);
        l.Dispatch(groups, 1, 1);
    }
}

/// The grid from the kept colour, after the placement, with the pass's root signature, views and constants bound. No
/// barrier follows: the occupancy grid's passes, which touch nothing of it, run beside it, and [`record`] waits for it.
pub(super) fn grid(list: &HostList, pipes: &Pipes) {
    step(&list.list(), &pipes.grid, CELLS.div_ceil(64));
}

/// The grid's held mean and the sky's levels, then every probe's light: after [`grid`] and the occupancy grid. With
/// `hold` (a trace from a camera away from the main view) what is kept is only read.
pub(super) fn record(list: &HostList, list7: &ID3D12GraphicsCommandList7, pipes: &Pipes, probes: u64, hold: bool) {
    let l = &list.list();
    let wait = || super::barrier(list7, D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
    if !hold {
        wait();
        step(l, &pipes.mean, 1);
        wait();
    }
    step(l, &pipes.probes, probes as u32);
    wait();
}

#[cfg(test)]
mod street;

#[cfg(test)]
mod tests {
    use windows::core::s;

    #[test]
    fn only_the_word_simple_asks_for_it() {
        assert!(super::asked(Some("simple")) && super::asked(Some(" Simple ")));
        assert!(!super::asked(None) && !super::asked(Some("0")) && !super::asked(Some("trace")));
    }

    /// With ray queries (our pass off) or without the trace, asking for it does nothing.
    #[test]
    fn it_is_only_for_our_pass_without_ray_queries() {
        assert!(super::wanted(Some("simple"), true, true));
        assert!(!super::wanted(Some("simple"), false, true), "ray queries on");
        assert!(!super::wanted(Some("simple"), true, false), "no trace");
        assert!(!super::wanted(None, true, true));
    }

    /// Without it the pass's text is the pass's own (none of the simple light's is in it, so the default programs are
    /// as without the simple light), and its grid lies past the light store's words in `sky` and below the lamps'.
    #[test]
    fn the_default_pass_is_untouched_and_the_grid_has_its_own_bytes() {
        let own = super::super::source();
        assert!(!own.contains("simple_probes") && !own.contains("SIMPLE_AT"));
        assert!(super::source().starts_with(own) && super::source().contains("void simple_probes"));
        let at: u64 = super::SOURCE.split("static const uint SIMPLE_AT = ").nth(1).and_then(|t| t.split(';').next()).and_then(|t| t.trim().parse().ok()).expect("SIMPLE_AT");
        let end = at + u64::from(super::CELLS) * 32 + 16 + 20;
        assert!(at >= super::super::worldcache::EMITTED_AT + 512, "the grid over the emitters' light: {at}");
        assert!(end <= 256 + 64 * 64 * 16, "the grid past the lamps' level: {end}");
    }

    /// Its entries compile (one that does not leaves the run without the light, only in a game).
    #[test]
    fn the_simple_lights_entries_compile() {
        for entry in super::ENTRIES {
            // SAFETY: a static string.
            let name = unsafe { entry.to_string() }.unwrap_or_default();
            let code = crate::host::compile(&super::source(), entry, s!("cs_5_1")).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!code.is_empty(), "{name}: empty");
        }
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
        let codes = crate::ours::codes(&super::source(), &super::ENTRIES, s!("cs_5_1")).expect("the entries compile");
        for code in codes {
            crate::pipeline::ours_compute(&device, &pass.root, &pass.root_bytes, &code).expect("a pipeline");
        }
    }
}
