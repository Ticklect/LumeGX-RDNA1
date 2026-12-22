// The entries of `by_hash::LEGACY_ZERO`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
//
// The programs that shade hair. A strand's shading divides by lengths that can be 0 and
// multiplies the infinity by a 0 (v_mul_legacy_f32, v_mac_legacy_f32, v_mad_legacy_f32), 0 on
// the console; as a plain product it is no number, and shows as a black pixel that comes and
// goes on light hair. The rule for hair is AURIX RX's (GPL-3.0). Not here: hair in
// ray-traced reflections (up to 2,600 such products a program, for a picture that small), its
// geometry and its blur.
&[
    // the lighting of hair on people and animals (TL_PS_, with and without the sun).
    0x6992_feba_843e_3b84, 0x8be3_f98f_633e_3561, 0x0267_1957_78c9_df59,
    0xe5a6_ec76_5799_0b89, 0xa526_d35f_b055_216b, 0x6714_207e_d48b_0464,
    0x0ec9_2cc4_249a_78bb, 0xa944_b2f7_3276_0372,
    // the same in mirrors and in the studio (PS_MIRROR_, PS_STUDIOSHOT_).
    0xcdeb_13e0_fa34_536d, 0xdd98_419e_b738_db95,
    // hair strands into the G-buffer: hair_resolve:CS_ResolveToGBufferTiled_0 to _7,
    // CS_ResolveToMirrorGBuffer, PS_HairStrandGBuffer.
    0x1c81_6562_6a58_1de4, 0x0ccc_1487_7cbe_c21e, 0xa83a_0864_ccef_9b67,
    0x7383_50c1_a01b_713a, 0xd240_837d_597c_e9d1, 0xf7fe_cc64_e2b9_8ed5,
    0x0c03_80d9_ec64_8626, 0x54bc_c847_8432_ba15, 0x1204_a7eb_55bd_b895,
    0x4454_eab1_bf64_eca9, 0x0ce8_8770_4e52_e51d,
    // strands drawn by compute: smh_draw_64, smh_draw_128 CS_VisHair.
    0xedc4_3d3e_658a_4b9d, 0xb6df_66af_105d_8b2d,
]
