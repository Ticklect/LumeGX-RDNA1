//! The light kept by its place in the world (`screenprobes_kept.hlsli`): what the camera saw lit stays with the surface it
//! was seen on, off screen too, and places in the air about the camera gather it from all sides through the occupancy grid.
//! The simple light takes all of its light from there, but for the sky by day ([`super::simple`]). The trace takes it for
//! the rays that reach nothing on screen, inside and by night outside (`LARP_PROBE_KEPT_LIGHT=0` leaves it out there): most
//! of a room's rays end behind the camera, and with the light of what is there unknown a view of a room that did not show
//! what lights it was black.

use super::*;

const SOURCE: &str = include_str!("../screenprobes_kept.hlsli");
/// The trace's hygiene bit: the light is kept (the shader's `HY_KEPT`).
pub(super) const HY_KEPT: u32 = 1 << 27;
/// The light kept, in the sky's buffer past the lamps' level: 8 bytes for each of the six sides of the occupancy grid's
/// cells, then for each of 4,096 probes, then 32 for each place of the air (the shader's `KEPT_SLOTS`, `KEPT_PROBES`,
/// `AIR_PLACES`).
pub(super) const BYTES: u64 = (64 * 64 * 64 * 6 + 4096) * 8 + AIR_PLACES as u64 * 32;
/// The places of the air's two grids, and one in how many looks round in a frame (all after a cut; the shader's
/// `AIR_EVERY`).
pub(super) const AIR_PLACES: u32 = 2 * 32 * 32 * 16;
pub(super) const AIR_EVERY: u32 = 4;
/// The side in pixels of a group of `kept_find`: 8 x 8 threads, a pixel of every 16 x 16 each.
pub(super) const FIND_GROUP: u32 = 128;

/// Whether `value` of the switch leaves it on: all but `0`.
fn asked(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// Whether the trace takes it (the simple light always does).
fn traced() -> bool {
    static ON: PerLight<bool> = PerLight::new();
    *ON.get_or_init(|| {
        let on = light_set() && asked(std::env::var("LARP_PROBE_KEPT_LIGHT").ok().as_deref());
        if on {
            tracing::info!("screen probes: rays that reach nothing on screen take the light kept by its place, not the view's (LARP_PROBE_KEPT_LIGHT=0 leaves it out)");
        }
        on
    })
}
pub(super) fn on() -> bool {
    simple::on() || traced()
}

/// The pass's text with this part at its end.
pub(super) fn with(text: &mut String) {
    text.push_str(SOURCE);
}

/// The picture's light into its places, the held means and the sky's levels, the air.
pub(super) struct Kept([ID3D12PipelineState; 3]);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Kept {}
// SAFETY: as above.
unsafe impl Sync for Kept {}

impl Kept {
    /// The passes with their groups for a picture of `size`; after a cut every place of the air looks round.
    pub(in crate::screenprobes) fn groups((w, h): (u32, u32), cut: bool) -> [(u32, u32); 3] {
        [(w.div_ceil(FIND_GROUP), h.div_ceil(FIND_GROUP)), (1, 1), (if cut { AIR_PLACES } else { AIR_PLACES / AIR_EVERY }, 1)]
    }

    /// The passes, after the placement and the occupancy grid and before the probes, with the trace's bindings set; a
    /// barrier after each.
    pub(super) fn record(&self, l: &ID3D12GraphicsCommandList, size: (u32, u32), cut: bool, barrier: impl Fn()) {
        for (step, (x, y)) in self.0.iter().zip(Self::groups(size, cut)) {
            // SAFETY: an open list with our root signature and views bound; our live pipelines.
            unsafe {
                l.SetPipelineState(step);
                l.Dispatch(x, y, 1);
            }
            barrier();
        }
    }
}

const ENTRIES: [windows::core::PCSTR; 3] = [windows::core::s!("kept_find"), windows::core::s!("kept_means"), windows::core::s!("kept_air")];

/// The programs, where [`on`].
pub(super) fn made(device: &ID3D12Device, root: &ID3D12RootSignature, root_bytes: &[u8]) -> Option<Kept> {
    if !on() {
        return None;
    }
    let codes = crate::ours::codes(source(), &ENTRIES, windows::core::s!("cs_5_1"));
    codes
        .and_then(|c| {
            let make = |i: usize| crate::pipeline::ours_compute(device, root, root_bytes, &c[i]);
            Ok(Kept([make(0)?, make(1)?, make(2)?]))
        })
        .map_err(|e| tracing::error!("screen probes: the light kept by place could not be made ({e}); the level is the view's"))
        .ok()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The passes as in play, for the benches, each with its groups.
    pub(in crate::screenprobes) fn steps(card: &super::super::worldcache::tests::Card, text: &str, size: (u32, u32)) -> [(ID3D12PipelineState, [u32; 3]); 3] {
        let groups = Kept::groups(size, false);
        std::array::from_fn(|i| (card.pso(text, ENTRIES[i]), [groups[i].0, groups[i].1, 1]))
    }

    #[test]
    fn on_unless_left_out_and_its_programs_compile() {
        assert!(!asked(Some("0")) && !asked(Some(" 0 ")));
        for v in [None, Some(""), Some("1")] {
            assert!(asked(v), "{v:?}");
        }
        let code = |text: &str, entry| crate::host::compile(text, entry, windows::core::s!("cs_5_1")).unwrap_or_else(|e| panic!("{e}"));
        let (off, with) = (source_with(true, false, &["WORLD_CACHE"]), source_with(true, false, &["WORLD_CACHE", "KEPT_LIGHT"]));
        assert!(!off.contains("void kept_find"));
        for entry in ENTRIES {
            code(&with, entry);
        }
        for entry in [windows::core::s!("filter"), windows::core::s!("place"), windows::core::s!("sky_mean")] {
            assert!(code(&off, entry) == code(&with, entry), "a program that does not change changed");
        }
        // The trace with every other part beside it.
        code(&source_with(true, true, &["WORLD_CACHE", "PROBE_TERMS", "OCC_OWN", "OCC_START", "OCC_THIN", "OCC_NO_BODIES", "CAR_SHADE", "KEPT_LIGHT", "STREET_LIGHT"]), windows::core::s!("trace"));
    }

    /// Its words lie past the light store's in `sky` and below the lamps' level, and the store past that.
    #[test]
    fn its_words_are_its_own() {
        let at: u64 = SOURCE.split("static const uint KEPT_STATE = ").nth(1).and_then(|t| t.split(';').next()).and_then(|t| t.trim().parse().ok()).expect("KEPT_STATE");
        assert!(at >= worldcache::EMITTED_AT + 512, "the words over the emitters' light: {at}");
        assert!(at + 84 <= 256 + 64 * 64 * 16, "the words past the lamps' level: {at}");
        assert!(SOURCE.contains("static const uint KEPT_AT = LAMP_AT + 96;"));
    }
}
