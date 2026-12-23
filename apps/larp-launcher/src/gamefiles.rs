//! Whether the game's archives are all there and whole, by their sizes, looked at before the start.
//!
//! In players' logs a copy of the game that did not finish, or lost a piece since, was the cause of
//! crashes at addresses that say nothing of it (`+0x4da6315`, `+0x108557`, `+0x4f28e0f`), of surfaces with no picture and
//! of freezes. A size does not tell a file that is long enough and wrong inside: the game's own reads
//! do, and the crash record then names it (`larp_loader::note_damaged_file`).

use std::path::Path;

/// The size of the game's executable the sizes below belong to. With another (an update of the
/// game), nothing is said.
const EXE_SIZE: u64 = 120_181_760;

/// The archives of the game and their sizes. A larger one is a mod's.
const FILES: [(&str, u64); 79] = [
    (r"anim.rpf", 4_407_626_384),
    (r"appdata0.rpf", 8_880),
    (r"audio.rpf", 28_543_454_672),
    (r"common.rpf", 6_642_192),
    (r"data.rpf", 481_544_304),
    (r"data\ttdb\graphics\ttdb_graphics.ttpf", 34_411_776),
    (r"data\ttdb\interiors\ttdb_interiors_0_3.ttpf", 883_202_048),
    (r"data\ttdb\interiors\ttdb_interiors_1_3.ttpf", 898_113_536),
    (r"data\ttdb\interiors\ttdb_interiors_2_3.ttpf", 881_431_552),
    (r"data\ttdb\interiors\ttdb_interiors_3_3.ttpf", 900_875_008),
    (r"data\ttdb\lighting\lighting.ttpf", 151_531_776),
    (r"data\ttdb\maps\ttdb_maps_0_7.ttpf", 1_765_679_616),
    (r"data\ttdb\maps\ttdb_maps_1_7.ttpf", 1_746_187_776),
    (r"data\ttdb\maps\ttdb_maps_2_7.ttpf", 1_818_806_528),
    (r"data\ttdb\maps\ttdb_maps_3_7.ttpf", 1_787_349_760),
    (r"data\ttdb\maps\ttdb_maps_4_7.ttpf", 1_791_670_784),
    (r"data\ttdb\maps\ttdb_maps_5_7.ttpf", 1_840_029_440),
    (r"data\ttdb\maps\ttdb_maps_6_7.ttpf", 1_745_923_072),
    (r"data\ttdb\maps\ttdb_maps_7_7.ttpf", 1_755_748_608),
    (r"data\ttdb\peds\decorations_0_3.ttpf", 494_316_032),
    (r"data\ttdb\peds\decorations_1_3.ttpf", 510_001_152),
    (r"data\ttdb\peds\decorations_2_3.ttpf", 491_507_456),
    (r"data\ttdb\peds\decorations_3_3.ttpf", 497_391_360),
    (r"data\ttdb\peds\peds_loose.ttpf", 135_676_160),
    (r"data\ttdb\peds\ttdb_peds_0_3.ttpf", 953_116_416),
    (r"data\ttdb\peds\ttdb_peds_1_3.ttpf", 965_556_736),
    (r"data\ttdb\peds\ttdb_peds_2_3.ttpf", 937_699_072),
    (r"data\ttdb\peds\ttdb_peds_3_3.ttpf", 957_291_520),
    (r"data\ttdb\props\octa_imposters.ttpf", 983_620_352),
    (r"data\ttdb\props\ttdb_props_0_3.ttpf", 1_304_458_240),
    (r"data\ttdb\props\ttdb_props_1_3.ttpf", 1_256_908_800),
    (r"data\ttdb\props\ttdb_props_2_3.ttpf", 1_239_990_784),
    (r"data\ttdb\props\ttdb_props_3_3.ttpf", 1_328_911_616),
    (r"data\ttdb\terrain\ttdb_terrain_0_7.ttpf", 2_775_084_288),
    (r"data\ttdb\terrain\ttdb_terrain_1_7.ttpf", 2_739_444_480),
    (r"data\ttdb\terrain\ttdb_terrain_2_7.ttpf", 2_780_145_920),
    (r"data\ttdb\terrain\ttdb_terrain_3_7.ttpf", 2_718_679_808),
    (r"data\ttdb\terrain\ttdb_terrain_4_7.ttpf", 2_741_339_648),
    (r"data\ttdb\terrain\ttdb_terrain_5_7.ttpf", 2_674_379_008),
    (r"data\ttdb\terrain\ttdb_terrain_6_7.ttpf", 2_688_808_960),
    (r"data\ttdb\terrain\ttdb_terrain_7_7.ttpf", 2_828_296_704),
    (r"data\ttdb\terrain\ttdb_terrain_image_based_0_1.ttpf", 1_946_070_528),
    (r"data\ttdb\terrain\ttdb_terrain_image_based_1_1.ttpf", 1_890_978_048),
    (r"data\ttdb\ui\platform.ttpf", 222_976),
    (r"data\ttdb\ui\ttdb_ui.ttpf", 845_115_648),
    (r"data\ttdb\vehicles\ttdb_vehicles.ttpf", 195_418_624),
    (r"data\ttdb\vehicles\ttdb_vehicles_loose_0_1.ttpf", 838_474_496),
    (r"data\ttdb\vehicles\ttdb_vehicles_loose_1_1.ttpf", 890_206_208),
    (r"data\ttdb\vfx\ttdb_vfx.ttpf", 238_897_664),
    (r"data\ttdb\weapons\ttdb_weapons.ttpf", 1_421_518_080),
    (r"data\ttdb\weapons\weapon_liveries.ttpf", 739_758_848),
    (r"levels.rpf", 76_155_065_056),
    (r"movies.rpf", 8_832_481_776),
    (r"navmeshes.rpf", 6_707_512_496),
    (r"pack\core_bvh4\core_bvh4.rpf", 8_297_921_520),
    (r"pack\core_licenses\core_licenses_data.rpf", 13_536),
    (r"pack\core_restofworld001\core_restofworld001.rpf", 791_984),
    (r"pack\core_restofworld001\data\ttdb\ui\ttdb_ui.ttpf", 38_656),
    (r"pack\core_restofworld\core_restofworld.rpf", 1_295_760_752),
    (r"pack\core_restofworld\data\ttdb\peds\ttdb_peds.ttpf", 24_529_408),
    (r"pack\core_restofworld\data\ttdb\props\ttdb_props.ttpf", 35_286_784),
    (r"pack\core_restofworld\data\ttdb\textures_loose.ttpf", 21_081_856),
    (r"pack\core_restofworld\data\ttdb\ui\ttdb_ui.ttpf", 4_729_600),
    (r"pack\core_restofworld\data\ttdb\vfx\ttdb_vfx.ttpf", 3_129_600),
    (r"pack\shared_minigame000\data\ttdb\maps\ttdb_maps.ttpf", 193_522_176),
    (r"pack\shared_minigame000\data\ttdb\terrain\ttdb_terrain_image_based.ttpf", 1_427_712),
    (r"pack\shared_minigame000\shared_minigame000.rpf", 810_581_008),
    (r"pack\shared_minigame000_bvh4\shared_minigame000_bvh4.rpf", 61_987_040),
    (r"pack\story000\data\ttdb\maps\ttdb_maps.ttpf", 697_378_560),
    (r"pack\story000\data\ttdb\terrain\ttdb_terrain_image_based.ttpf", 222_333_440),
    (r"pack\story000\data\ttdb\vfx\ttdb_vfx.ttpf", 3_357_184),
    (r"pack\story000\story000.rpf", 20_022_508_672),
    (r"pack\story000\story000_script.rpf", 78_023_728),
    (r"pack\story000_bvh4\story000_bvh4.rpf", 5_632),
    (r"pack\story000_restofworld\story000_restofworld.rpf", 198_354_992),
    (r"packs.rpf", 4_798_213_264),
    (r"script.rpf", 4_358_960),
    (r"shaders.rpf", 411_695_600),
    (r"textures.rpf", 192_585_024),
];

/// An archive that is missing (`None`) or shorter than it should be (its size).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bad {
    pub name: &'static str,
    pub is: Option<u64>,
    pub should: u64,
}

/// The archives in the game folder `dir` that are missing or cut short.
pub fn bad(dir: &str) -> Vec<Bad> {
    let dir = Path::new(dir.trim());
    let size = |name: &str| std::fs::metadata(dir.join(name)).ok().filter(|m| m.is_file()).map(|m| m.len());
    if size(crate::paths::GAME_EXE) != Some(EXE_SIZE) {
        return Vec::new();
    }
    FILES
        .iter()
        .map(|&(name, should)| Bad { name, is: size(name), should })
        .filter(|b| b.is.is_none_or(|n| n < b.should))
        .collect()
}

/// The first of `bad` for the player to read, a line each; `missing` is the word for one that is
/// not there.
pub fn list(bad: &[Bad], missing: &str) -> String {
    const SHOWN: usize = 8;
    let mb = |n: u64| crate::paths::thousands(n >> 20, ',');
    let mut lines: Vec<String> = bad
        .iter()
        .take(SHOWN)
        .map(|b| match b.is {
            None => format!("{} ({missing})", b.name),
            Some(n) => format!("{} ({} / {} MB)", b.name, mb(n), mb(b.should)),
        })
        .collect();
    if bad.len() > SHOWN {
        lines.push(format!("... (+{})", bad.len() - SHOWN));
    }
    lines.join("\n")
}

/// What stands for `bad` in the launcher's choices, once the player chose to start all the same.
pub fn mark(bad: &[Bad]) -> String {
    // FNV-1a: the same in every version of the launcher.
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bad {
        for byte in b.name.bytes().chain(b.is.unwrap_or(u64::MAX).to_le_bytes()) {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

/// Whether the player is to be asked about `bad` with `seen` kept of an earlier answer.
pub fn asks(bad: &[Bad], seen: &str) -> bool {
    !bad.is_empty() && mark(bad) != seen
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game folder of files with the right sizes and nothing in them (sparse: no room on the disk).
    fn whole(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-gamefiles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (file, size) in FILES.iter().copied().chain([(crate::paths::GAME_EXE, EXE_SIZE)]) {
            let at = dir.join(file);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            set(&at, size);
        }
        dir
    }

    fn set(at: &Path, size: u64) {
        use std::os::windows::io::AsRawHandle;
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(at).unwrap();
        let mut n = 0u32;
        // SAFETY: a file of ours; FSCTL_SET_SPARSE takes and gives nothing.
        unsafe {
            windows_sys::Win32::System::IO::DeviceIoControl(
                f.as_raw_handle(), 0x900C4, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut n, std::ptr::null_mut(),
            )
        };
        f.set_len(size).unwrap();
    }

    #[test]
    fn a_missing_or_short_archive_is_named_once() {
        let dir = whole("bad");
        let at = dir.to_str().unwrap();
        assert_eq!(bad(at), []);
        assert!(!asks(&[], ""));
        set(&dir.join("levels.rpf"), 90 << 30); // a mod's
        assert_eq!(bad(at), []);
        let cut = r"data\ttdb\terrain\ttdb_terrain_5_7.ttpf";
        set(&dir.join(cut), 300_000);
        std::fs::remove_file(dir.join("anim.rpf")).unwrap();
        let found = bad(at);
        assert_eq!(found.iter().map(|b| (b.name, b.is)).collect::<Vec<_>>(), [("anim.rpf", None), (cut, Some(300_000))]);
        assert_eq!(list(&found, "missing"), format!("anim.rpf (missing)\n{cut} (0 / 2,550 MB)"));
        assert!(asks(&found, ""));
        assert!(!asks(&found, &mark(&found)), "the player chose to start all the same");
        set(&dir.join(cut), 400_000);
        assert!(asks(&bad(at), &mark(&found)), "another finding");
        // Another version of the game: its sizes are not known here.
        set(&dir.join(crate::paths::GAME_EXE), EXE_SIZE + 1);
        assert_eq!(bad(at), []);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
