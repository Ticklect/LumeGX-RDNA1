//! The rules of the water reflections' temporal resolve and of the fog's tiles.
use super::{Code, S_NOP, code_rules_of};

const WATER: (usize, u64) = (78528, 0x50dd_1599_dd20_8467); // 9a33a94e28209a2f
const FOG: (usize, u64) = (2240, 0x344d_95a2_00f6_26b7); // 022eb4531da1421b

fn rules(key: (usize, u64)) -> Vec<&'static Code> {
    code_rules_of(key).collect()
}

/// Every rule fills its stretch whole, overlaps no other and holds on every host.
#[test]
fn the_rules_fill_their_stretches() {
    for (key, count) in [(WATER, 5), (FOG, 1)] {
        let mut rules = rules(key);
        assert_eq!(rules.len(), count);
        rules.sort_by_key(|r| r.from);
        assert!(rules.iter().all(|r| r.every_host && r.from % 4 == 0 && r.to == r.from + 4 * r.words.len() && r.to <= key.0));
        assert!(rules.windows(2).all(|w| w[0].to <= w[1].from));
    }
    assert!(rules((WATER.0, FOG.1)).is_empty());
}

/// The replaced words are whole instructions one after the other, and the end they branch to is
/// the program's.
#[test]
fn the_rules_decode_as_they_say() {
    let text = |key: (usize, u64), end: usize, wave64: bool| -> Vec<String> {
        let mut code: Vec<u8> = std::iter::repeat_n(S_NOP.to_le_bytes(), key.0 / 4).flatten().collect();
        code[end..end + 4].copy_from_slice(&0xBF81_0000u32.to_le_bytes());
        for r in rules(key) {
            for (at, word) in (r.from..r.to).step_by(4).zip(r.words) {
                code[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        let list = crate::gfx10::decode(&code).unwrap();
        list.iter().filter(|i| i.words != [S_NOP]).map(|i| i.text(wave64)).collect()
    };
    let water = text(WATER, 0x131d4, true);
    assert_eq!(water[0], "s_sub_i32 s96, 2, s75");
    assert_eq!(water[1], "v_lshlrev_b32 v1, s96, v11");
    assert_eq!(water[water.len() - 2..], ["s_cbranch_scc1 label_131D4", "s_endpgm"]);
    let fog = text(FOG, 0x7b4, false);
    assert_eq!(fog.len(), 18); // with the end
    assert_eq!(fog[2..4], ["v_cmpx_gt_u32 exec_lo, s4, v0", "v_cmpx_gt_u32 exec_lo, s5, v5"]);
    assert_eq!(fog[16], "v_add_nc_u32 v4, v6, v4");
}
