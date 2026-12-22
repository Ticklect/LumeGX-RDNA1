// The entries of `by_hash::KEPT_LOOPS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // The two tables of the specular reflection's integral, by angle and roughness: each pixel
    // sums 1,024 samples, four a pass, in two loops or three that count to 1,024. AMD's compiler
    // writes all passes out: 18,000 and 55,000 instructions, and over a minute for each on RDNA1
    // and RDNA4 alike. As loops they are 600 and 800 instructions and compile in 0.04 s
    // on RDNA4, every texel the same. A table is drawn once, so that the loops are slower to run
    // (1.9 and 3.0 ms for 512x512, from 1.3 and 1.8) does not matter.
    // PS_IntegrateEnvBRDF_Beckmann
    0x8992_ac65_c3b6_b5eb,
    // PS_IntegrateEnvBRDF
    0xa467_d848_ace5_810d,
]
