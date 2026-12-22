// The entries of `by_hash::CUBE_ARRAYS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
//
// Each works out s, t and a face with v_cubesc, v_cubetc and v_cubeid, moves s and t to
// [1, 2] and adds 8 times a number to the face (v_mac_f32 face, lit(0x41000000), number)
// before the sample at the offset: the console's address of a cube array's texel. Found by
// that pattern in the code of all of the title's programs; the first six were named first by
// PandaChanMan (vodka #1221, GPL-3.0).
&[
    // PSPointLight, PSCapsuleLight: far lamps on surfaces, the number is the lamp's profile.
    (0x55e5_2a40_b5d7_9b20, 0x1600),
    (0xa885_ba5d_98ce_46bf, 0x1720),
    // PSPointLightAtmosphericVolumetric, PSCapsuleLightAtmosphericVolumetric: in mist.
    (0x5d43_8990_2b7a_1230, 0x1844),
    (0x84d6_9062_8d0f_4d29, 0x195c),
    // PSPointLightUnderwaterVolumetric, PSCapsuleLightUnderwaterVolumetric.
    (0x3418_d12b_aef0_2f3c, 0x08cc),
    (0x9ef4_880c_6edb_2123, 0x0adc),
    // PS_GenerateCube: a cube map made from one of an array's, at a named level.
    (0xa728_ac49_8507_5dac, 0x0198),
]
