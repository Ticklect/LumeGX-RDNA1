// Terrain glints for TL_PS_PBR_MATERIAL_TERRAIN_GLINTS (60aa3af524b8e3d4). Written from that program's
// console listing; byte offsets in the comments are that listing's. The code keeps the console registers as
// names (uint, read through F()): the glint model is long and its order of operations is the title's.
//
// The model: a pixel of terrain material (G-buffer 0x920 .w & 31 == 26) with a glint profile (0xbc0 .w, an
// index into the constant view 0x16a0) gets, per light, a sparkle distribution in place of the smooth GGX one.
// The surface is projected on the plane of its dominant geometric axis (from the camera-relative position's
// screen derivatives); the derivatives' ellipse picks an orientation sector, an anisotropy level and a
// footprint level (0x1250-0x1510 choose the tetrahedron of that grid cell); each of three grids hashes its
// cells and draws counts from a binomial (gaussian) law. Quads work as a unit: their roughness and the result
// are averaged over the quad's terrain pixels, so every branch around the glint code is quad-uniform.

float F(uint x) { return asfloat(x); }
uint m24(uint a, uint b) { return (a & 0xffffffu) * (b & 0xffffffu); }
bool cls(float x, uint m) { return isinf(x); }   // v_cmp_class with 0x204: +-inf
// v_sin/v_cos take turns: the angle is reduced to [-0.5, 0.5] turns first, and the exact half and quarter
// turns give 0 (the translation's form, which the glint hashes are sensitive to).
float sin_turns(float x) { float p = x == 0.0f ? x : x - round(x); return abs(p) == 0.5f ? 0.0f : sin(p * 6.28318548f); }
float cos_turns(float x) { float p = x == 0.0f ? x : x - round(x); return abs(p) == 0.25f ? 0.0f : cos(p * 6.28318548f); }

// The per-pixel glint state, made before the lights (0xab0-0x1b94) and read by each light's glint term.
struct Glint {
    uint v39;   // brightness scale (profile .x of row 2, over pi)
    uint fl;    // bits 0-1: the quad's lowest mode (0 none, 1 glints, 2 a second lobe whose weight is 0 in this
                // build); bit 2: the footprint is not degenerate (v55); bit 3: the pixel is not terrain
    uint v43, v45, v46, v48, v47, v49;   // three grids' cell offsets
    uint v44, v50, v52;                  // three grids' microfacet counts
    uint v51, v53, v54;                  // three grids' weights
};

// gb: the glint profile byte of this pixel or, off terrain, of a terrain neighbour in the quad (0x510-0x5b4).
uint glint_byte(float c94w, bool terrain)
{
    uint v48 = terrain ? uint(255.0f * c94w) : 0u;
    const uint t = terrain ? 1u : 0u;
    const bool nx = QuadReadAcrossX(t) == 0u, ny = QuadReadAcrossY(t) == 0u, nd = QuadReadAcrossDiagonal(t) == 0u;
    const uint bx = QuadReadAcrossX(v48), by = QuadReadAcrossY(v48), bd = QuadReadAcrossDiagonal(v48);
    uint k = 0u;
    if (!terrain) k = !nx ? 1u : (!ny ? 2u : (!nd ? 3u : 0u));
    return k == 3u ? bd : (k == 1u ? bx : (k == 2u ? by : v48));
}

// Inputs: the unjittered camera ray (r0, r1, r2) and its x NDC, the pixel centre, the camera terms, the
// water camera's position (wc) and y jitter, the G-buffer albedo (g73), roughness, the 0xfa0 .y channel.
Glint glint_setup(uint ta, float fx, float fy, float3 rq, float ndcxq, float jy, float invh, float4 c2c,
                  float3 wc, float4 g73, float rr, float fa0y, uint gb, bool nonterrain)
{
    precise uint s1 = 0u, s2 = 0u, s3 = 0u, s4 = 0u, s5 = 0u, s6 = 0u, s16 = 0u, s22 = 0u, s24 = 0u, s25 = 0u, s26 = 0u, s27 = 0u, s88 = 0u, v12 = 0u, v13 = 0u, v21 = 0u;
    precise uint v39 = 0u, v40 = 0u, v42 = 0u, v43 = 0u, v44 = 0u, v45 = 0u, v46 = 0u, v47 = 0u, v48 = 0u, v49 = 0u, v50 = 0u, v51 = 0u, v52 = 0u, v53 = 0u, v54 = 0u, v55 = 0u;
    precise uint v57 = 0u, v58 = 0u, v59 = 0u, v60 = 0u, v61 = 0u, v70 = 0u, v72 = 0u, v73 = 0u, v74 = 0u, v75 = 0u, v76 = 0u, v77 = 0u, v78 = 0u, v79 = 0u, v80 = 0u, v81 = 0u;
    precise uint v82 = 0u, v83 = 0u, v84 = 0u, v85 = 0u;
    bool vcc = false, scc = false, ms1 = false, ms2 = false, ms3 = false, ms4 = false;

    uint v2 = asuint(g73.x), v3 = asuint(g73.y), v4 = asuint(g73.z);
    v21 = asuint(rr);
    v40 = asuint(1.0f - fa0y);
    v42 = asuint(rq.x); v43 = asuint(rq.y); v44 = asuint(rq.z);
    v39 = asuint(ndcxq);
    v45 = asuint(invh * ((0.5f + fy) + (0.5f + fy)));
    s3 = asuint(jy);
    s22 = asuint(c2c.z);
    v47 = asuint(c2c.w - c2c.z);
    v46 = asuint(c2c.w * c2c.z);
    s4 = asuint(wc.x); s5 = asuint(wc.y); s6 = asuint(wc.z);
    v12 = asuint(0.5f + fy); v13 = asuint(0.5f + fx);
    v48 = gb;
    v49 = asuint(F(s3) + asfloat(0xbf800000u)); // 000ab8
    v39 = asuint(mad(F(v39), asfloat(0x3f000000u), asfloat(0x3f000000u))); // 000ac0
    s24 = 0x0092u; // 000ac8
    s25 = 0x00c00000u; // 000acc
    s26 = 0x18500000u; // 000ad4
    v45 = asuint(F(v49) + F(v45)); // 000adc
    s27 = 0u; // 000ae0
    v51 = asuint(float(v48)); // 000ae4
    vcc = 0u != v48; // 000ae8
    v49 = 0u; // 000aec
    v45 = asuint(mad(F(v45), asfloat(0x3f000000u), asfloat(0x3f000000u))); // 000af0
    v50 = 0x3f800000u; // 000af8
    ms1 = asfloat(0x41800000u) > F(v51); // 000afc
    v48 = 1u; // 000b08
    ms1 = vcc && ms1; // 000b0c
    v45 = asuint(tex2(ta, 0xdc0).SampleLevel(s_clamp_tri, float2(F(v39), F(v45)), 0).x); // 000b14
    v39 = asuint(mad(F(v47), F(v45), F(s22))); // 000b48
    v39 = asuint(rcp(F(v39))); // 000b50
    v47 = asuint(F(v46) * F(v39)); // 000b54
    v39 = 0x3ea2f983u; // 000b58
    v45 = asuint(F(v47) * F(v42)); // 000b60
    v46 = asuint(F(v47) * F(v43)); // 000b64
    v47 = asuint(F(v47) * F(v44)); // 000b68
    v42 = asuint(F(v45) - F(s4)); // 000b6c
    v43 = asuint(F(v46) - F(s5)); // 000b70
    v44 = asuint(F(v47) - F(s6)); // 000b74
    if (ms1) {
        // ---- the profile's three rows in the constant view 0x16a0 (16-byte rows): row 2 .y is the mode,
        // rows 0 and 1 hold count and roughness ranges, lerped by the albedo's luminance (0xb80-0xcf4) ----
        Raw gt = cb_view(ta, 0x16a0u);
        v39 = uint(F(v51));
        v50 = (v39 << 1u) + v39;
        v39 = asuint(asfloat(0x3f372474u) * F(v3));
        v49 = 2u + v50;
        v39 = asuint(mad(asfloat(0x3e59999au), F(v2), F(v39)));
        v39 = asuint(mad(asfloat(0x3d93a92au), F(v4), F(v39)));
        v51 = ld1(gt, v49 * 16u + 4u);
        // (the quad's wetness s88 is 0 in this program: its branches are folded)
        v53 = 1u;
        if (v51 == 2u) {
            Raw fr = raw_view(ta, A_FRAME);
            if (0.0f > ldf(fr, 0x654)) { v48 = 0u; v52 = v21; v53 = 0u; }
            else { v53 = 0.0f <= ldf(fr, 0x650) ? 1u : 0u; v48 = 2u; v52 = 0u; }
        }
        if (v53 != 0u) { v52 = v21; v48 = 1u; }
        uint4 e0 = ld4(gt, v50 * 16u), e1 = ld4(gt, (v50 + 1u) * 16u);
        v57 = e0.x; v58 = e0.y; v59 = e0.z; v60 = e0.w;
        v72 = e1.x; v73 = e1.y; v74 = e1.z; v75 = e1.w;
        v51 = ld1(gt, v49 * 16u);
        v50 = asuint(F(v58) - F(v57)); // 000ca0
        v49 = asuint(F(v60) - F(v59)); // 000ca4
        v53 = asuint(F(v75) - F(v74)); // 000cac
        v54 = asuint(F(v73) - F(v72)); // 000cb0
        v55 = asuint(mad(F(v49), F(v39), F(v59))); // 000cb4
        v50 = asuint(mad(F(v50), F(v39), F(v57))); // 000cbc
        v51 = asuint(max(asfloat(0x3f800000u), F(v51))); // 000cc8
        v53 = asuint(mad(F(v53), F(v39), F(v74))); // 000ccc
        v49 = asuint(mad(F(v54), F(v39), F(v72))); // 000cd4
        v39 = asuint(F(v55) - F(v50)); // 000cdc
        v53 = asuint(F(v53) - F(v49)); // 000ce0
        v50 = asuint(mad(F(v39), F(v52), F(v50))); // 000ce4
        v39 = asuint(asfloat(0x3ea2f983u) * F(v51)); // 000ce8
        v49 = asuint(mad(F(v53), F(v52), F(v49))); // 000cf0
    }
    v51 = QuadReadLaneAt(v44, 2); // 000cf8
    v52 = QuadReadLaneAt(v44, 0); // 000d00
    v53 = QuadReadLaneAt(v42, 1); // 000d08
    v54 = QuadReadLaneAt(v42, 0); // 000d10
    v55 = QuadReadLaneAt(v43, 2); // 000d18
    v57 = QuadReadLaneAt(v43, 0); // 000d20
    v58 = QuadReadLaneAt(v44, 1); // 000d28
    v59 = QuadReadLaneAt(v42, 2); // 000d30
    v60 = QuadReadLaneAt(v43, 1); // 000d38
    v51 = asuint(F(v51) - F(v52)); // 000d48
    v53 = asuint(F(v53) - F(v54)); // 000d4c
    v55 = asuint(F(v55) - F(v57)); // 000d50
    v52 = asuint(F(v58) - F(v52)); // 000d54
    v54 = asuint(F(v59) - F(v54)); // 000d58
    v61 = asuint(F(v53) * F(v51)); // 000d5c
    v57 = asuint(F(v60) - F(v57)); // 000d60
    v59 = QuadReadLaneAt(v45, 2); // 000d64
    v58 = asuint(F(v52) * F(v55)); // 000d6c
    v60 = QuadReadLaneAt(v45, 0); // 000d70
    v52 = asuint(mad(F(v52), F(v54), -F(v61))); // 000d78
    v54 = asuint(F(v57) * F(v54)); // 000d80
    v61 = QuadReadLaneAt(v46, 2); // 000d84
    v51 = asuint(mad(F(v57), F(v51), -F(v58))); // 000d8c
    v58 = QuadReadLaneAt(v47, 0); // 000d94
    v57 = asuint(F(v52) * F(v52)); // 000d9c
    v53 = asuint(mad(F(v53), F(v55), -F(v54))); // 000da0
    v55 = QuadReadLaneAt(v46, 1); // 000da8
    v46 = QuadReadLaneAt(v46, 0); // 000db0
    v45 = QuadReadLaneAt(v45, 1); // 000db8
    v57 = asuint(mad(F(v51), F(v51), F(v57))); // 000dc0
    v57 = asuint(mad(F(v53), F(v53), F(v57))); // 000dc4
    v54 = asuint(rsqrt(F(v57))); // 000dc8
    v57 = QuadReadLaneAt(v47, 1); // 000dcc
    v47 = QuadReadLaneAt(v47, 2); // 000dd4
    v45 = asuint(F(v45) - F(v60)); // 000de0
    v53 = asuint(abs(F(v54)) * abs(F(v53))); // 000de4
    v52 = asuint(abs(F(v52)) * abs(F(v54))); // 000dec
    v51 = asuint(abs(F(v51)) * abs(F(v54))); // 000df4
    v54 = QuadReadAcrossX(v50); // 000dfc
    v53 = asuint(max(max(F(v51), F(v52)), F(v53))); // 000e04
    v50 = asuint(F(v54) + F(v50)); // 000e0c
    vcc = F(v53) == F(v51); // 000e10
    ms1 = F(v53) == F(v52); // 000e14
    v51 = asuint(F(v61) - F(v46)); // 000e1c
    v52 = asuint(F(v59) - F(v60)); // 000e20
    v46 = asuint(F(v55) - F(v46)); // 000e24
    v53 = asuint(F(v57) - F(v58)); // 000e2c
    ms1 = vcc || ms1; // 000e30
    v47 = asuint(F(v47) - F(v58)); // 000e38
    v52 = vcc ? v51 : v52; // 000e3c
    v45 = vcc ? v46 : v45; // 000e40
    v53 = ms1 ? v53 : v46; // 000e44
    v44 = ms1 ? v44 : v43; // 000e4c
    v47 = ms1 ? v47 : v51; // 000e54
    v51 = QuadReadAcrossX(v52); // 000e5c
    v57 = QuadReadAcrossX(v45); // 000e64
    v46 = QuadReadAcrossX(v53); // 000e6c
    v42 = vcc ? v43 : v42; // 000e74
    v55 = QuadReadAcrossX(v47); // 000e78
    v51 = asuint(F(v51) + F(v52)); // 000e80
    v45 = asuint(F(v57) + F(v45)); // 000e84
    v46 = asuint(F(v46) + F(v53)); // 000e88
    v53 = QuadReadAcrossX(v49); // 000e8c
    v43 = asuint(F(v55) + F(v47)); // 000e94
    v54 = QuadReadAcrossY(v50); // 000e98
    v57 = QuadReadAcrossX(v42); // 000ea0
    v47 = QuadReadAcrossY(v46); // 000ea8
    v52 = QuadReadAcrossY(v51); // 000eb0
    v55 = QuadReadAcrossX(v44); // 000eb8
    v58 = QuadReadAcrossY(v43); // 000ec0
    v59 = QuadReadAcrossY(v45); // 000ec8
    v46 = asuint(F(v47) + F(v46)); // 000ed0
    v47 = asuint(F(v52) + F(v51)); // 000ed4
    v52 = asuint(F(v55) + F(v44)); // 000ed8
    v49 = asuint(F(v53) + F(v49)); // 000edc
    v51 = QuadReadAcrossX(v48); // 000ee0
    v42 = asuint(F(v57) + F(v42)); // 000ee8
    v50 = asuint(F(v50) + F(v54)); // 000eec
    v43 = asuint(F(v58) + F(v43)); // 000ef0
    v44 = asuint(F(v59) + F(v45)); // 000ef4
    v57 = min(v48, v51); // 000ef8
    v60 = asuint(asfloat(0x3e800000u) * F(v46)); // 000efc
    v61 = asuint(asfloat(0x3e800000u) * F(v47)); // 000f04
    v45 = QuadReadAcrossY(v49); // 000f0c
    v46 = asuint(mad(asfloat(0x3e800000u), F(v50), asfloat(0xbf800000u))); // 000f14
    v47 = QuadReadAcrossY(v52); // 000f20
    v48 = QuadReadAcrossY(v42); // 000f28
    v72 = asuint(asfloat(0x3e800000u) * F(v43)); // 000f30
    v70 = asuint(asfloat(0x3e800000u) * F(v44)); // 000f38
    v44 = 0u; // 000f40
    v59 = asuint(F(v49) + F(v45)); // 000f44
    v76 = asuint(F(v47) + F(v52)); // 000f48
    v43 = asuint(F(v61) * F(v60)); // 000f4c
    v75 = asuint(mad(F(v46), F(v40), asfloat(0x3f800000u))); // 000f50
    v77 = asuint(F(v48) + F(v42)); // 000f58
    v58 = asuint(asfloat(0x41480000u) * F(v40)); // 000f5c
    v74 = QuadReadAcrossY(v57); // 000f64
    v73 = asuint(mad(F(v72), F(v70), -F(v43))); // 000f6c
    v47 = v44; // 000f74
    v46 = v44; // 000f78
    v43 = v44; // 000f7c
    v40 = min(v57, v74); // 000f80
    v57 = asuint(F(v58) * F(v59)); // 000f84
    v49 = v44; // 000f88
    v48 = v44; // 000f8c
    v45 = v44; // 000f90
    v51 = v44; // 000f94
    v53 = v44; // 000f98
    v54 = v44; // 000f9c
    v50 = v44; // 000fa0
    v52 = v44; // 000fa4
    v55 = 0u; // 000fa8
    v42 = asuint(asfloat(0x42000000u) * F(v75)); // 000fac
    v58 = asuint(asfloat(0x3e800000u) * F(v77)); // 000fb4
    v59 = asuint(asfloat(0x3e800000u) * F(v76)); // 000fbc
    if (lg(F(0u), F(v73))) { // 000fc4
        v43 = asuint(rcp(F(v73))); // 000fcc
        // s[4:7] = A+0x2c0 // 000fd0
        s1 = 0x3caaae5fu; // 000fd8
        v44 = asuint(F(v72) * F(v43)); // 000fe0
        v45 = asuint(-F(v61) * F(v43)); // 000fe4
        v46 = asuint(-F(v60) * F(v43)); // 000fec
        v43 = asuint(F(v70) * F(v43)); // 000ff4
        v47 = asuint(F(v44) * F(v44)); // 000ff8
        v48 = asuint(F(v45) * F(v45)); // 000ffc
        v44 = asuint(F(v45) * F(v44)); // 001000
        v47 = asuint(mad(F(v46), F(v46), F(v47))); // 001004
        v48 = asuint(mad(F(v43), F(v43), F(v48))); // 001008
        v44 = asuint(mad(F(v46), F(v43), F(v44))); // 00100c
        s2 = ld1(raw_view(ta, A_SSRCB), 0x120); // 001014
        v46 = asuint(F(v48) + F(v47)); // 00101c
        v47 = asuint(F(v48) * F(v47)); // 001020
        v48 = asuint(asfloat(0x3f00000au) * F(v46)); // 001024
        v47 = asuint(mad(F(v44), F(v44), -F(v47))); // 00102c
        v47 = asuint(mad(F(v48), F(v48), F(v47))); // 001034
        v47 = asuint(sqrt(F(v47))); // 001038
        v48 = asuint(mad(asfloat(0x3f00000au), F(v46), -F(v47))); // 00103c
        v47 = asuint(mad(asfloat(0x3f00000au), F(v46), F(v47))); // 001048
        v49 = asuint(rsqrt(F(v48))); // 001050
        v48 = asuint(mad(-F(v45), F(v45), F(v48))); // 001054
        v45 = asuint(F(v44) * F(v44)); // 00105c
        v46 = asuint(sqrt(F(v47))); // 001060
        v48 = asuint(mad(-F(v43), F(v43), F(v48))); // 001064
        v47 = asuint((rsqrt(F(v47))) * 0.5f); // 00106c
        v45 = asuint(mad(F(v48), F(v48), F(v45))); // 001074
        v46 = asuint(F(v49) * F(v46)); // 001078
        v43 = asuint(rsqrt(F(v45))); // 00107c
        v50 = asuint(min(asfloat(0x44800000u), F(v46))); // 001080
        v47 = asuint(F(s2) * F(v47)); // 00108c
        v46 = asuint(log2(F(v50))); // 001090
        v44 = asuint(F(v43) * F(v44)); // 001094
        v43 = asuint(F(v48) * F(v43)); // 001098
        v47 = asuint(max(asfloat(0x38d1b717u), F(v47))); // 00109c
        v45 = asuint(rcp(F(v44))); // 0010a4
        ms2 = asfloat(0x80000000u) < F(v43); // 0010a8
        v46 = uint(int(F(v46))); // 0010b4
        v46 = asuint(float(int(v46))); // 0010b8
        v48 = asuint(-F(v43) * F(v45)); // 0010bc
        v46 = asuint(exp2(F(v46))); // 0010c4
        v49 = 0x7fffffffu & v48; // 0010c8
        vcc = !(abs(F(v48)) <= asfloat(0x3f800000u)); // 0010d0
        v45 = asuint(rcp(abs(F(v48)))); // 0010d8
        v45 = vcc ? v45 : v49; // 0010e0
        v49 = asuint(F(v45) * F(v45)); // 0010e4
        v51 = asuint(mad(F(v49), F(s1), asfloat(0xbdae5a36u))); // 0010e8
        ms1 = F(0u) > F(v44); // 0010f4
        v51 = asuint(mad(F(v51), F(v49), asfloat(0x3e3876e2u))); // 0010fc
        v51 = asuint(mad(F(v51), F(v49), asfloat(0xbea91d04u))); // 001104
        v49 = asuint(mad(F(v51), F(v49), asfloat(0x3f7ff738u))); // 00110c
        v51 = asuint(F(v45) * F(v49)); // 001114
        v49 = asuint(mad(-F(v45), F(v49), asfloat(0x3fc90fdbu))); // 001118
        v45 = asuint(max(asfloat(0x3f800000u), F(v46))); // 001124
        v46 = vcc ? v49 : v51; // 001128
        vcc = !(F(0u) <= F(v48)); // 00112c
        v54 = asuint(max(asfloat(0x40000000u), F(v45))); // 001130
        v70 = asuint(rcp(F(v45))); // 001134
        v73 = asuint(F(v50) - F(v45)); // 001138
        v46 = vcc ? (0u - v46) : v46; // 00113c
        vcc = asfloat(0x80000000u) >= F(v43); // 001144
        v60 = asuint(rcp(F(v54))); // 00114c
        v50 = asuint(asfloat(0x3fa2f983u) * F(v54)); // 001150
        v48 = asuint(asfloat(0x40490fdbu) + F(v46)); // 001158
        ms3 = ms1 && vcc; // 001160
        v43 = asuint(asfloat(0xc0490fdbu) + F(v46)); // 001164
        ms1 = ms1 && ms2; // 00116c
        v80 = asuint(saturate(mad(-F(v70), F(v73), asfloat(0x3f800000u)))); // 001170
        v46 = ms3 ? v48 : v46; // 001178
        ms3 = F(0u) == F(v44); // 001180
        v44 = asuint(asfloat(0x3fc90fdbu) * F(v60)); // 001188
        v43 = ms1 ? v43 : v46; // 001190
        ms1 = ms3 && ms2; // 001198
        v46 = asuint(log2(F(v47))); // 00119c
        v43 = ms1 ? 0xbfc90fdbu : v43; // 0011a0
        ms1 = ms3 && vcc; // 0011ac
        v47 = asuint(rcp(F(v44))); // 0011b0
        v61 = ms1 ? 0x3fc90fdbu : v43; // 0011b4
        v43 = uint(int(F(v46))); // 0011c0
        v46 = asuint(frac(F(v46))); // 0011c4
        v47 = asuint(F(v61) * F(v47)); // 0011c8
        v49 = 1u + v43; // 0011cc
        v48 = asuint(float(int(v43))); // 0011d0
        v47 = uint(int(F(v47))); // 0011d4
        v49 = asuint(float(int(v49))); // 0011d8
        v51 = asuint(exp2(F(v48))); // 0011dc
        v43 = asuint(float(int(v47))); // 0011e0
        v52 = asuint(exp2(F(v49))); // 0011e4
        v47 = asuint(asfloat(0x3f000000u) + F(v43)); // 0011e8
        v53 = asuint(F(v43) * F(v44)); // 0011ec
        v43 = asuint(F(v51) * F(v51)); // 0011f0
        v47 = asuint(F(v47) * F(v44)); // 0011f4
        v44 = asuint(F(v52) * F(v52)); // 0011f8
        vcc = F(v61) < F(v47); // 0011fc
        v72 = vcc ? v53 : v47; // 001200
        v53 = asuint(F(v45) + F(v45)); // 001204
        vcc = asfloat(0x3f800000u) == F(v45); // 001208
        v47 = asuint(saturate(F(v70) * F(v73))); // 00120c
        v54 = v72; // 001214
        v55 = v72; // 001218
        v61 = asuint(F(v61) - F(v72)); // 00121c
        v74 = asuint(asfloat(0x40490fdbu) + F(v72)); // 001220
        ms1 = F(0u) >= F(v72); // 001228
        v54 = asuint(mad(asfloat(0x3ec90fdbu), F(v60), F(v54))); // 001230
        v55 = asuint(mad(asfloat(0x3f490fdbu), F(v60), F(v55))); // 001238
        v50 = asuint(saturate(F(v61) * F(v50))); // 001240
        v60 = ms1 ? v74 : v72; // 001248
        if (vcc) { // 001250
            v72 = 0u; // 001258
            v76 = 0x3f800000u; // 00125c
            v79 = v72; // 001264
            v61 = v72; // 001268
            v78 = v76; // 00126c
            v75 = v76; // 001270
            if (F(v46) > F(v80)) { // 001274
                v70 = asuint(asfloat(0xbf800000u) + F(v46)); // 00127c
                v61 = asuint(rcp(F(v47))); // 001280
                v72 = 0u; // 001284
                v70 = asuint(F(v70) + F(v47)); // 00128c
                v70 = asuint(saturate(F(v61) * F(v70))); // 001290
                v61 = 0x3f800000u; // 001298
                if (F(v70) <= F(v50)) { // 00129c
                    v61 = 0u; // 0012a0
                    v72 = 0x3f800000u; // 0012a4
                } // restore s2 // 0012a8
                v75 = v72; // 0012ac
                v76 = v61; // 0012b0
                v79 = 0x3f800000u; // 0012b4
                v78 = 0u; // 0012b8
            } // restore s1 // 0012bc
            v74 = v61; // 0012c0
            v73 = v79; // 0012c4
            v81 = v72; // 0012c8
            v70 = v79; // 0012cc
            v80 = 0u; // 0012d0
            v77 = 0x3f800000u; // 0012d4
            v50 = asuint(F(v50) * F(v47)); // 0012d8
        } else { // 0012dc
            v61 = asuint(F(v50) + F(v50)); // 0012e4
            ms1 = asfloat(0x3f000000u) > F(v50); // 0012e8
            ms2 = F(v61) < F(v47); // 0012f0
            ms1 = ms1 && ms2; // 0012f8
            if (ms1) { // 0012fc
                v73 = 0u; // 001304
                v74 = v73; // 00130c
                v72 = v73; // 001310
                if (F(v46) > F(v80)) { // 001314
                    v72 = asuint(asfloat(0xbf800000u) + F(v46)); // 00131c
                    v70 = asuint(rcp(F(v47))); // 001320
                    v73 = 0x3f800000u; // 001324
                    v72 = asuint(F(v72) + F(v47)); // 00132c
                    v74 = asuint(saturate(F(v70) * F(v72))); // 001330
                    v61 = asuint(saturate(F(v61) * F(v70))); // 001338
                    v72 = 0u; // 001340
                    if (F(v74) <= F(v61)) { // 001344
                        v72 = 0x3f000000u; // 001348
                        v73 = 0u; // 00134c
                    } // restore s4 // 001350
                    v74 = 0x3f800000u; // 001354
                } // restore s1 // 001358
                v70 = 0u; // 00135c
                v77 = 0x3f800000u; // 001360
                v75 = 0x3f000000u; // 001364
                v79 = v74; // 001368
                v80 = v70; // 00136c
                v78 = v77; // 001370
                v61 = v70; // 001374
            } else { // 001378
                v61 = asuint(asfloat(0xbf000000u) + F(v50)); // 001380
                v70 = asuint(mad(F(v61), asfloat(0xc0000000u), asfloat(0x3f800000u))); // 001388
                v61 = asuint(F(v61) + F(v61)); // 001390
                if (F(v70) > F(v47)) { // 001394
                    v73 = 0x3f800000u; // 00139c
                    v72 = 0x3f000000u; // 0013a0
                    v70 = 0u; // 0013a4
                    v77 = v73; // 0013ac
                    v79 = v73; // 0013b0
                    v75 = v72; // 0013b4
                    v61 = v73; // 0013b8
                    if (F(v46) < F(v80)) { // 0013bc
                        v61 = asuint(mad(F(v80), asfloat(0x3f000000u), asfloat(0x3f000000u))); // 0013c4
                        v70 = asuint(mad(F(v80), asfloat(0xbf000000u), asfloat(0x3f000000u))); // 0013cc
                        v72 = asuint(rcp(F(v80))); // 0013d4
                        v77 = 0u; // 0013d8
                        v61 = asuint(F(v61) - F(v70)); // 0013dc
                        v70 = asuint(F(v50) - F(v70)); // 0013e0
                        v61 = asuint(rcp(F(v61))); // 0013e4
                        v73 = 0x7fffffffu & v72; // 0013e8
                        ms1 = cls(F(v72), 0x00000204u); // 0013f0
                        v72 = ms1 ? v73 : v72; // 0013fc
                        v73 = 0x3f800000u; // 001404
                        v74 = 0x7fffffffu & v61; // 001408
                        ms1 = cls(F(v61), 0x00000204u); // 001410
                        v72 = asuint(saturate(F(v72) * F(v46))); // 00141c
                        v75 = v73; // 001424
                        v74 = ms1 ? v74 : v61; // 001428
                        v61 = 0x3f000000u; // 001430
                        v70 = asuint(saturate(F(v74) * F(v70))); // 001438
                        if (F(v72) <= F(v70)) { // 001440
                            v77 = 0x3f800000u; // 001444
                            v75 = 0x3f000000u; // 001448
                            v73 = 0u; // 00144c
                            v61 = v77; // 001450
                        } // restore s1 // 001454
                        v72 = v77; // 001458
                        v70 = v73; // 00145c
                        v79 = 0u; // 001460
                    } // restore s5 // 001464
                    v78 = 0u; // 001468
                    v74 = v73; // 00146c
                    v80 = v78; // 001470
                } else { // 001474
                    v73 = 0u; // 00147c
                    v78 = 0x3f800000u; // 001480
                    v74 = v73; // 001488
                    v70 = v73; // 00148c
                    v72 = v78; // 001490
                    if (F(v46) > F(v80)) { // 001494
                        v72 = asuint(asfloat(0xbf800000u) + F(v46)); // 00149c
                        v73 = asuint(asfloat(0xbf800000u) + F(v47)); // 0014a0
                        v70 = asuint(rcp(F(v47))); // 0014a4
                        v74 = asuint(F(v72) + F(v47)); // 0014ac
                        v61 = asuint(F(v73) + F(v61)); // 0014b0
                        v72 = 0x3f000000u; // 0014b4
                        v73 = asuint(saturate(F(v70) * F(v74))); // 0014b8
                        v61 = asuint(saturate(F(v70) * F(v61))); // 0014c0
                        v70 = 0u; // 0014c8
                        v74 = 0x3f800000u; // 0014cc
                        if (F(v73) <= F(v61)) { // 0014d0
                            v70 = 0x3f800000u; // 0014d4
                            v74 = 0u; // 0014d8
                            v72 = v70; // 0014dc
                        } // restore s5 // 0014e0
                        v73 = 0x3f800000u; // 0014e4
                        v78 = v74; // 0014e8
                    } // restore s1 // 0014ec
                    v77 = 0x3f800000u; // 0014f0
                    v75 = 0x3f000000u; // 0014f4
                    v79 = v73; // 0014f8
                    v80 = v77; // 0014fc
                    v61 = v77; // 001500
            }} // restore s2 // 001504
            v81 = 0u; // 001508
            v76 = v77; // 00150c
        } // restore s3 // 001510
        v82 = asuint(floor(F(v13))); // 001514
        v83 = asuint(floor(F(v12))); // 001518
        v50 = asuint(F(v61) - F(v50)); // 00151c
        v47 = asuint(F(v70) - F(v47)); // 001520
        v46 = asuint(F(v46) - F(v76)); // 001524
        v84 = asuint(asfloat(0x3f000000u) * F(v82)); // 001528
        v85 = asuint(asfloat(0x3f000000u) * F(v83)); // 00152c
        s5 = 0x3c6ef35fu; // 001530
        v84 = asuint(trunc(F(v84))); // 001538
        v85 = asuint(trunc(F(v85))); // 00153c
        v82 = asuint((asfloat(0x40000000u) * -F(v84)) + F(v82)); // 001540
        v83 = asuint((asfloat(0x40000000u) * -F(v85)) + F(v83)); // 001548
        v82 = uint(F(v82)); // 001550
        v83 = uint(F(v83)); // 001554
        v82 = (v82 << 1u) + v83; // 001558
        ms3 = 1u == v82; // 001560
        ms2 = 2u == v82; // 001568
        ms1 = 3u == v82; // 001570
        v83 = ms3 ? v78 : v79; // 001578
        v78 = asuint(F(v78) - F(v70)); // 001580
        v82 = ms2 ? v77 : v83; // 001584
        v83 = ms3 ? v80 : v72; // 00158c
        v80 = asuint(F(v80) - F(v61)); // 001594
        v77 = asuint(F(v77) - F(v70)); // 001598
        v82 = ms1 ? v70 : v82; // 00159c
        v83 = ms2 ? v75 : v83; // 0015a4
        v75 = asuint(F(v75) - F(v61)); // 0015ac
        v82 = uint(F(v82)); // 0015b0
        v83 = ms1 ? v61 : v83; // 0015b4
        ms4 = 0u == v82; // 0015bc
        v83 = asuint(F(v83) + F(v83)); // 0015c4
        ms4 = vcc && ms4; // 0015c8
        v83 = uint(F(v83)); // 0015cc
        v60 = ms4 ? 0u : v60; // 0015d0
        v54 = ms4 ? 0u : v54; // 0015d8
        v55 = ms4 ? 0u : v55; // 0015e0
        ms4 = 1u == v82; // 0015e8
        vcc = 1u == v83; // 0015f0
        v45 = ms4 ? v53 : v45; // 0015f4
        v54 = vcc ? v54 : v60; // 0015fc
        vcc = 2u == v83; // 001600
        v60 = asuint(F(v72) - F(v61)); // 001604
        v72 = ms3 ? v73 : v81; // 001608
        v73 = asuint(F(v73) - F(v76)); // 001610
        v54 = vcc ? v55 : v54; // 001614
        vcc = 3u != v83; // 001618
        v72 = ms2 ? v74 : v72; // 00161c
        v55 = asuint(F(v79) - F(v70)); // 001624
        v79 = asuint(F(v81) - F(v76)); // 001628
        v74 = asuint(F(v74) - F(v76)); // 00162c
        v54 = vcc ? v54 : 0u; // 001630
        v72 = ms1 ? v76 : v72; // 001634
        v81 = asuint(asfloat(0x3e22f983u) * F(v54)); // 00163c
        v83 = asuint(asfloat(0x3e22f983u) * F(v54)); // 001640
        v72 = uint(F(v72)); // 001644
        v84 = v54; // 001648
        v81 = asuint(trunc(F(v81))); // 00164c
        v83 = asuint(trunc(F(v83))); // 001650
        vcc = 1u == v72; // 001654
        v54 = asuint(mad(F(v54), asfloat(0x3e22f983u), -F(v81))); // 001658
        v84 = asuint((asfloat(0xc0c90fdbu) * F(v83)) + F(v84)); // 001660
        v51 = vcc ? v52 : v51; // 001668
        v48 = vcc ? v49 : v48; // 00166c
        v49 = asuint(asfloat(0x3dd32618u) * F(v45)); // 001670
        v52 = asuint(sin_turns(F(v54))); // 001678
        v53 = asuint(asfloat(0x3dd32618u) * F(v84)); // 00167c
        v72 = asuint(F(v45) * F(v51)); // 001684
        v48 = asuint(asfloat(0x3dd32618u) * F(v48)); // 001688
        v49 = asuint(frac(F(v49))); // 001690
        v54 = asuint(cos_turns(F(v54))); // 001694
        v53 = asuint(frac(F(v53))); // 001698
        v43 = vcc ? v44 : v43; // 00169c
        v48 = asuint(frac(F(v48))); // 0016a0
        v81 = asuint(F(v52) * F(v59)); // 0016a4
        v52 = asuint(F(v52) * F(v58)); // 0016a8
        v51 = asuint(rcp(F(v51))); // 0016ac
        v82 = asuint(asfloat(0x420551ecu) + F(v53)); // 0016b0
        v43 = asuint(F(v43) * F(v45)); // 0016b8
        v81 = asuint(mad(F(v54), F(v58), F(v81))); // 0016bc
        v52 = asuint(mad(F(v54), F(v59), -F(v52))); // 0016c0
        v72 = asuint(rcp(F(v72))); // 0016c8
        v54 = asuint(asfloat(0x420551ecu) + F(v49)); // 0016cc
        v58 = asuint(F(v53) * F(v82)); // 0016d4
        v51 = asuint(F(v81) * F(v51)); // 0016d8
        v59 = asuint(rcp(F(v75))); // 0016dc
        v58 = asuint(mad(F(v48), F(v54), F(v58))); // 0016e0
        v52 = asuint(F(v52) * F(v72)); // 0016e4
        v72 = asuint(asfloat(0x420551ecu) + F(v48)); // 0016e8
        v48 = asuint(F(v53) + F(v48)); // 0016f0
        v51 = asuint(mad(asfloat(0xbf13cd3au), F(v52), F(v51))); // 0016f4
        v58 = asuint(mad(F(v49), F(v72), F(v58))); // 0016fc
        v52 = asuint(asfloat(0x3f93cd3au) * F(v52)); // 001700
        v54 = asuint(F(v77) * F(v59)); // 001708
        v70 = asuint(F(v74) * F(v59)); // 00170c
        v53 = asuint(frac(F(v51))); // 001710
        v49 = asuint(F(v58) + F(v49)); // 001714
        v48 = asuint(mad(asfloat(0x40000000u), F(v58), F(v48))); // 001718
        v58 = asuint(frac(F(v52))); // 00171c
        v51 = asuint(floor(F(v51))); // 001720
        v61 = asuint(asfloat(0x3f800000u) - F(v53)); // 001724
        v52 = asuint(floor(F(v52))); // 001728
        v48 = asuint(F(v48) * F(v49)); // 00172c
        v78 = asuint(mad(-F(v54), F(v80), F(v78))); // 001730
        v51 = uint(int(F(v51))); // 001738
        v49 = asuint(F(v61) - F(v58)); // 00173c
        v52 = uint(int(F(v52))); // 001740
        v48 = asuint(frac(F(v48))); // 001744
        v55 = asuint(mad(-F(v54), F(v60), F(v55))); // 001748
        v47 = asuint(mad(-F(v54), F(v50), F(v47))); // 001750
        ms4 = asfloat(0x80000000u) < F(v49); // 001758
        v74 = asuint(rcp(F(v78))); // 001764
        v48 = asuint(asfloat(0x4f800000u) * F(v48)); // 001768
        v73 = asuint(mad(-F(v70), F(v80), F(v73))); // 001770
        v79 = asuint(mad(-F(v70), F(v60), F(v79))); // 001778
        v61 = ms4 ? 0u : 0x3f800000u; // 001780
        v46 = asuint(mad(F(v70), F(v50), F(v46))); // 001788
        v48 = uint(F(v48)); // 00178c
        v72 = uint(int(F(v61))); // 001790
        v75 = asuint(asfloat(0x3f800000u) - F(v61)); // 001794
        v48 = m24(0x00c083c5u, v48) + s5; // 001798
        v73 = asuint(F(v73) * F(v74)); // 0017a4
        v76 = v72 + v51; // 0017a8
        v72 = v72 + v52; // 0017ac
        v54 = uint(int(F(v75))); // 0017b0
        v79 = asuint(mad(-F(v55), F(v73), F(v79))); // 0017b4
        v46 = asuint(mad(F(v47), F(v73), F(v46))); // 0017bc
        v75 = m24(0x00c083c5u, v76) + s5; // 0017c0
        v72 = m24(0x00c083c5u, v72) + s5; // 0017cc
        v52 = v54 + v52; // 0017d8
        v51 = v54 + v51; // 0017dc
        v73 = asuint(rcp(F(v79))); // 0017e0
        v54 = m24(v72, v48) + v75; // 0017e4
        v52 = m24(0x00c083c5u, v52) + s5; // 0017ec
        v51 = m24(0x00c083c5u, v51) + s5; // 0017f8
        v70 = m24(v54, v48) + v72; // 001804
        v75 = m24(v52, v48) + v75; // 00180c
        v51 = m24(v72, v48) + v51; // 001814
        v76 = v54 >> 12u; // 00181c
        v78 = v70 >> 12u; // 001820
        v52 = m24(v75, v48) + v52; // 001824
        v72 = m24(v51, v48) + v72; // 00182c
        v77 = m24(v54, v70) + v48; // 001834
        v54 = v76 ^ v54; // 00183c
        v70 = v78 ^ v70; // 001840
        v78 = m24(v75, v52) + v48; // 001844
        v76 = v75 >> 12u; // 00184c
        v48 = m24(v51, v72) + v48; // 001850
        v79 = v51 >> 12u; // 001858
        v81 = v77 >> 12u; // 00185c
        v82 = v52 >> 12u; // 001860
        v75 = v76 ^ v75; // 001864
        v76 = v72 >> 12u; // 001868
        v83 = v48 >> 12u; // 00186c
        v51 = v79 ^ v51; // 001870
        v79 = v78 >> 12u; // 001874
        v77 = v81 ^ v77; // 001878
        v72 = v76 ^ v72; // 00187c
        v48 = v83 ^ v48; // 001880
        v52 = v82 ^ v52; // 001884
        v76 = v79 ^ v78; // 001888
        v78 = asuint(F(v46) * F(v73)); // 00188c
        v54 = m24(v70, v77) + v54; // 001890
        v51 = m24(v72, v48) + v51; // 001898
        v46 = asuint(mad(-F(v46), F(v73), asfloat(0x3f800000u))); // 0018a0
        v75 = m24(v52, v76) + v75; // 0018a8
        v47 = asuint(mad(F(v78), F(v55), F(v47))); // 0018b0
        v55 = 0x00ffffffu & v54; // 0018b4
        v79 = 0x00ffffffu & v51; // 0018bc
        v73 = 0x00ffffffu & v75; // 0018c4
        v44 = asuint(-F(v47) * F(v74)); // 0018cc
        v55 = asuint(float(v55)); // 0018d4
        v79 = asuint(float(v79)); // 0018d8
        v46 = asuint(mad(F(v47), F(v74), F(v46))); // 0018dc
        v73 = asuint(float(v73)); // 0018e0
        v50 = asuint(mad(F(v44), F(v80), F(v50))); // 0018e4
        v47 = asuint(mad(asfloat(0x34000000u), F(v55), asfloat(0xbf800000u))); // 0018e8
        v44 = ms3 ? v44 : v78; // 0018f4
        v55 = asuint(mad(asfloat(0x34000000u), F(v73), asfloat(0xbf800000u))); // 0018fc
        v73 = asuint(mad(asfloat(0x34000000u), F(v79), asfloat(0xbf800000u))); // 001908
        v50 = asuint(mad(F(v78), F(v60), F(v50))); // 001914
        v45 = asuint(asfloat(0xbe7dc8b8u) + abs(F(v47))); // 001918
        vcc = lg(F(0u), F(v47)); // 001924
        v60 = asuint(asfloat(0xbe7dc8b8u) + abs(F(v55))); // 001928
        v74 = asuint(asfloat(0xbe7dc8b8u) + abs(F(v73))); // 001934
        v78 = asuint(-F(v50) * F(v59)); // 001940
        v45 = asuint(max(F(0u), F(v45))); // 001948
        v46 = asuint(mad(F(v50), F(v59), F(v46))); // 00194c
        v60 = asuint(max(F(0u), F(v60))); // 001950
        v74 = asuint(max(F(0u), F(v74))); // 001954
        v44 = ms2 ? v78 : v44; // 001958
        v45 = asuint(F(v45) * F(v45)); // 001960
        v50 = asuint(F(v60) * F(v60)); // 001964
        v59 = asuint(F(v74) * F(v74)); // 001968
        v44 = ms1 ? v46 : v44; // 00196c
        v45 = asuint(mad(asfloat(0xbfe2209bu), F(v45), asfloat(0x3f800000u))); // 001974
        v60 = asuint(mad(F(v61), asfloat(0x40000000u), asfloat(0xbf800000u))); // 001980
        v46 = asuint(mad(asfloat(0xbfe2209bu), F(v50), asfloat(0x3f800000u))); // 001988
        v50 = asuint(mad(asfloat(0xbfe2209bu), F(v59), asfloat(0x3f800000u))); // 001994
        v59 = (0x7fffffffu & 0x3f800000u) | (~0x7fffffffu & v47); // 0019a0
        v45 = asuint(log2(F(v45))); // 0019ac
        v58 = asuint(mad(F(v58), -F(v60), F(v61))); // 0019b0
        v61 = asuint(mad(-F(v60), F(v53), F(v61))); // 0019b8
        v53 = asuint(F(v49) * F(v60)); // 0019c0
        v59 = vcc ? v59 : 0u; // 0019c4
        v46 = asuint(log2(F(v46))); // 0019c8
        v60 = (0x7fffffffu & 0x3f800000u) | (~0x7fffffffu & v55); // 0019cc
        vcc = lg(F(0u), F(v55)); // 0019d8
        v49 = m24(v54, v77) + v70; // 0019dc
        v70 = (0x7fffffffu & 0x3f800000u) | (~0x7fffffffu & v73); // 0019e4
        v50 = asuint(log2(F(v50))); // 0019f0
        v45 = asuint(asfloat(0x3e831e5cu) * F(v45)); // 0019f4
        v60 = vcc ? v60 : 0u; // 0019fc
        vcc = lg(F(0u), F(v73)); // 001a00
        v54 = m24(v54, v49) + v77; // 001a04
        v46 = asuint(asfloat(0x3e831e5cu) * F(v46)); // 001a0c
        v45 = asuint(mad(asfloat(0x3fa06c99u), abs(F(v47)), -F(v45))); // 001a14
        v49 = 0x00ffffffu & v49; // 001a20
        v50 = asuint(asfloat(0x3e831e5cu) * F(v50)); // 001a28
        v46 = asuint(mad(asfloat(0x3fa06c99u), abs(F(v55)), -F(v46))); // 001a30
        v45 = asuint(F(v45) * F(v57)); // 001a3c
        v49 = asuint(float(v49)); // 001a40
        v47 = asuint(mad(asfloat(0x3fa06c99u), abs(F(v73)), -F(v50))); // 001a44
        v46 = asuint(F(v46) * F(v57)); // 001a50
        v50 = vcc ? v70 : 0u; // 001a54
        v45 = asuint(mad(F(v45), F(v59), F(v42))); // 001a58
        v47 = asuint(F(v47) * F(v57)); // 001a60
        v46 = asuint(mad(F(v46), F(v60), F(v42))); // 001a64
        v45 = asuint(med3(F(v45), F(0u), asfloat(0x42480000u))); // 001a6c
        v42 = asuint(mad(F(v47), F(v50), F(v42))); // 001a78
        v46 = asuint(med3(F(v46), F(0u), asfloat(0x42480000u))); // 001a7c
        v47 = m24(v75, v76) + v52; // 001a88
        v45 = asuint(asfloat(0x3fb8aa3bu) * F(v45)); // 001a90
        v50 = m24(v51, v48) + v72; // 001a98
        v42 = asuint(med3(F(v42), F(0u), asfloat(0x42480000u))); // 001aa0
        v46 = asuint(asfloat(0x3fb8aa3bu) * F(v46)); // 001aac
        v52 = 0x00ffffffu & v54; // 001ab4
        v45 = asuint(exp2(F(v45))); // 001abc
        v54 = m24(v75, v47) + v76; // 001ac0
        v42 = asuint(asfloat(0x3fb8aa3bu) * F(v42)); // 001ac8
        v48 = m24(v51, v50) + v48; // 001ad0
        v51 = asuint(float(v52)); // 001ad8
        v46 = asuint(exp2(F(v46))); // 001adc
        v52 = 0x00ffffffu & v54; // 001ae0
        v47 = 0x00ffffffu & v47; // 001ae8
        v50 = 0x00ffffffu & v50; // 001af0
        v48 = 0x00ffffffu & v48; // 001af8
        v42 = asuint(exp2(F(v42))); // 001b00
        v45 = asuint(F(v45) * F(v43)); // 001b04
        v47 = asuint(float(v47)); // 001b08
        v50 = asuint(float(v50)); // 001b0c
        v55 = asuint(float(v48)); // 001b10
        v46 = asuint(F(v46) * F(v43)); // 001b14
        v42 = asuint(F(v42) * F(v43)); // 001b18
        v54 = asuint(max(asfloat(0x38d1b717u), F(v46))); // 001b1c
        v43 = asuint(asfloat(0x38000000u) * F(v49)); // 001b24
        v49 = asuint(float(v52)); // 001b2c
        v52 = asuint(max(asfloat(0x38d1b717u), F(v45))); // 001b30
        v42 = asuint(max(asfloat(0x38d1b717u), F(v42))); // 001b38
        v45 = asuint(asfloat(0x38000000u) * F(v51)); // 001b40
        v57 = asuint(rcp(F(v54))); // 001b48
        v46 = asuint(asfloat(0x38000000u) * F(v47)); // 001b4c
        v47 = asuint(asfloat(0x38000000u) * F(v50)); // 001b54
        v48 = asuint(asfloat(0x38000000u) * F(v49)); // 001b5c
        v49 = asuint(asfloat(0x38000000u) * F(v55)); // 001b64
        v51 = asuint(rcp(-F(v52))); // 001b6c
        v50 = asuint(F(v52) * F(v44)); // 001b74
        v52 = asuint(F(v54) * F(v44)); // 001b78
        v44 = asuint(F(v42) * F(v44)); // 001b7c
        v55 = 1u; // 001b80
        v59 = asuint(rcp(F(v42))); // 001b84
        v51 = asuint(F(v53) * F(v51)); // 001b88
        v53 = asuint(F(v57) * F(v58)); // 001b8c
        v54 = asuint(F(v59) * F(v61)); // 001b90
    } // restore s16 // 001b94
    Glint g;
    g.v39 = v39; g.fl = v40 | (v55 << 2) | (nonterrain ? 8u : 0u); g.v43 = v43; g.v44 = v44; g.v45 = v45; g.v46 = v46; g.v47 = v47; g.v48 = v48;
    g.v49 = v49; g.v50 = v50; g.v51 = v51; g.v52 = v52; g.v53 = v53; g.v54 = v54;
    return g;
}

// The glint term of one light (0x36b4-0x4238 for the sun): for quads of mode 1 where some pixel is nearer
// than the glint fade, the smooth distribution d (GGX D over pi) is replaced by the quad's glint
// distribution, lerped back to d by fade. a is the light's alpha, a2 = a * a; hx, hy the world half vector's
// x and y. Quads must reach this together.
float glint_D(Glint g, float a, float a2, float fade, float d, float hx, float hy)
{
    precise uint s6 = 0u, s7 = 0u, s16 = 0u, s17 = 0u, s18 = 0u, s19 = 0u, v39 = 0u, v40 = 0u, v43 = 0u, v44 = 0u, v45 = 0u, v46 = 0u, v47 = 0u, v48 = 0u, v49 = 0u, v50 = 0u;
    precise uint v51 = 0u, v52 = 0u, v53 = 0u, v54 = 0u, v55 = 0u, v66 = 0u, v72 = 0u, v79 = 0u, v86 = 0u, v87 = 0u, v88 = 0u, v89 = 0u, v90 = 0u, v91 = 0u, v92 = 0u, v93 = 0u;
    precise uint v94 = 0u, v95 = 0u, v96 = 0u, v97 = 0u, v98 = 0u, v99 = 0u, v100 = 0u, v101 = 0u, v102 = 0u, v103 = 0u, v104 = 0u, v105 = 0u, v106 = 0u, v107 = 0u, v108 = 0u, v109 = 0u;
    precise uint v110 = 0u, v111 = 0u, v112 = 0u, v113 = 0u, v114 = 0u, v115 = 0u, v116 = 0u, v117 = 0u, v118 = 0u, v119 = 0u;
    bool vcc = false, scc = false, ms0 = false, ms6 = false;

    v39 = g.v39; v40 = g.fl & 3u; v43 = g.v43; v44 = g.v44; v45 = g.v45; v46 = g.v46; v47 = g.v47; v48 = g.v48;
    v49 = g.v49; v50 = g.v50; v51 = g.v51; v52 = g.v52; v53 = g.v53; v54 = g.v54; v55 = (g.fl >> 2) & 1u;
    ms0 = (g.fl & 8u) != 0u;
    v66 = asuint(a); v72 = asuint(a2); v79 = asuint(fade); v86 = asuint(d); v90 = asuint(hx); v91 = asuint(hy);
    if (1u == v40) { // 0036b4
        vcc = asfloat(0x3f800000u) > F(v79); // 0036bc
        v87 = vcc ? 1u : 0u; // 0036c4
        v87 = QuadReadAcrossX(v87); // 0036cc
        v87 = 0u + v87 + (vcc ? 1u : 0u); // 0036d4
        v88 = QuadReadAcrossY(v87); // 0036d8
        v88 = 0u - v88; // 0036e0
        if (v87 != v88) { // 0036e4
            v87 = asuint(rcp(F(v72))); // 0036ec
            vcc = 0u != v55; // 0036f0
            ms6 = !ms0; // 0036f4
            v93 = asuint(min(asfloat(0x3f7ff972u), F(v66))); // 0036f8
            vcc = vcc && ms6; // 003700
            v92 = vcc ? v86 : 0u; // 003708
            v89 = vcc ? v93 : 0u; // 00370c
            v87 = asuint(F(v66) * F(v87)); // 003710
            v88 = asuint(F(v87) * F(v87)); // 003714
            v87 = vcc ? 0x3f800000u : 0u; // 003718
            v95 = asuint(F(v88) * F(v39)); // 003720
            v96 = QuadReadAcrossX(v87); // 003724
            v94 = v87; // 00372c
            v88 = vcc ? v95 : 0u; // 003730
            const uint q1 = QuadReadAcrossX(v95);
            const uint q2 = QuadReadAcrossX(v86);
            const uint q3 = QuadReadAcrossX(v93);
            if (lg(F(0u), F(v96))) { // 003734
                v94 = q1; // 003738
                v96 = q2; // 003740
                v97 = q3; // 003748
                v88 = asuint(F(v94) + F(v88)); // 003750
                v92 = asuint(F(v96) + F(v92)); // 003754
                v89 = asuint(F(v97) + F(v89)); // 003758
                v94 = asuint(asfloat(0x3f800000u) + F(v87)); // 00375c
            } // restore s6 // 003760
            v96 = QuadReadAcrossY(v87); // 003764
            const uint q4 = QuadReadAcrossY(v95);
            const uint q5 = QuadReadAcrossY(v86);
            const uint q6 = QuadReadAcrossY(v93);
            if (lg(F(0u), F(v96))) { // 003770
                v96 = q4; // 003774
                v97 = q5; // 00377c
                v98 = q6; // 003784
                v94 = asuint(asfloat(0x3f800000u) + F(v94)); // 00378c
                v88 = asuint(F(v96) + F(v88)); // 003790
                v92 = asuint(F(v97) + F(v92)); // 003794
                v89 = asuint(F(v98) + F(v89)); // 003798
            } // restore s6 // 00379c
            v96 = QuadReadAcrossDiagonal(v87); // 0037a0
            const uint q7 = QuadReadAcrossDiagonal(v95);
            const uint q8 = QuadReadAcrossDiagonal(v86);
            const uint q9 = QuadReadAcrossDiagonal(v93);
            if (lg(F(0u), F(v96))) { // 0037ac
                v95 = q7; // 0037b0
                v96 = q8; // 0037b8
                v93 = q9; // 0037c0
                v94 = asuint(asfloat(0x3f800000u) + F(v94)); // 0037c8
                v88 = asuint(F(v95) + F(v88)); // 0037cc
                v92 = asuint(F(v96) + F(v92)); // 0037d0
                v89 = asuint(F(v93) + F(v89)); // 0037d4
            } // restore s6 // 0037d8
            v93 = v86; // 0037dc
            const uint q10 = QuadReadAcrossX(v87);
            const uint q11 = QuadReadAcrossY(v87);
            const uint q12 = QuadReadAcrossDiagonal(v87);
            if (lg(F(0u), F(v94))) { // 0037e4
                v93 = asuint(rcp(F(v94))); // 0037ec
                v95 = asuint(asfloat(0xbf800000u) + F(v50)); // 0037f0
                v97 = asuint(asfloat(0xbf800000u) + F(v52)); // 0037f4
                v98 = asuint(asfloat(0xbf800000u) + F(v44)); // 0037f8
                s16 = 0x00c083c5u; // 0037fc
                s7 = 0x3c6ef35fu; // 003804
                s18 = (s16 >> (0x00180000u & 31u)) & ((1u << ((0x00180000u >> 16) & 127u)) - 1u); // 00380c
                s17 = s18 * 0x0000007bu; // 003814
                s19 = s18 * 0x000001c8u; // 00381c
                v94 = asuint(F(v93) * F(v89)); // 003824
                v88 = asuint(F(v93) * F(v88)); // 003828
                v92 = asuint(F(v93) * F(v92)); // 00382c
                s18 = 0x3c6ef35fu + s17; // 003830
                s17 = 0x3c6ef35fu + s19; // 003838
                v89 = asuint(rcp(F(v94))); // 003840
                v96 = asuint(rcp(F(v88))); // 003844
                v101 = asuint(mad(F(v89), abs(F(v90)), F(v43))); // 003848
                v105 = asuint(mad(F(v89), abs(F(v91)), F(v45))); // 003850
                v92 = asuint(F(v92) * F(v96)); // 003858
                v99 = asuint(floor(F(v105))); // 00385c
                v93 = asuint(mad(-F(v94), F(v92), asfloat(0x3f800000u))); // 003860
                v92 = asuint(F(v94) * F(v92)); // 003868
                v94 = asuint(abs(F(v90)) * F(v89)); // 00386c
                v90 = asuint(floor(F(v101))); // 003874
                v100 = asuint(log2(F(v93))); // 003878
                v96 = asuint(F(v92) * F(v95)); // 00387c
                v95 = asuint(F(v92) * F(v97)); // 003880
                v97 = uint(F(v90)); // 003884
                v90 = asuint(F(v92) * F(v98)); // 003888
                v92 = uint(F(v99)); // 00388c
                v98 = asuint(F(v96) * F(v93)); // 003890
                v99 = asuint(F(v95) * F(v93)); // 003894
                v102 = m24(v97, s16) + 0x61c88639u; // 003898
                v97 = m24(0x00c083c5u, v97) + s7; // 0038a4
                v104 = asuint(F(v100) * F(v52)); // 0038b0
                v103 = m24(0x00c083c5u, v92) + s7; // 0038b4
                v92 = asuint(F(v100) * F(v50)); // 0038c0
                v100 = asuint(F(v100) * F(v44)); // 0038c4
                v106 = m24(0x00c083c5u, v102) + s7; // 0038c8
                v93 = asuint(F(v90) * F(v93)); // 0038d4
                v104 = asuint(exp2(F(v104))); // 0038d8
                v108 = m24(v103, v106) + v97; // 0038e0
                v97 = asuint(abs(F(v91)) * F(v89)); // 0038e8
                v100 = asuint(exp2(F(v100))); // 0038f0
                v109 = v108 >> 12u; // 0038f4
                v107 = asuint(exp2(F(v92))); // 0038f8
                v110 = asuint(saturate(asfloat(0x41200000u) * F(v104))); // 0038fc
                v109 = v109 ^ v108; // 003908
                v92 = asuint(sqrt(F(v93))); // 00390c
                v93 = m24(v108, s18) + v103; // 003910
                v103 = m24(v108, s17) + v103; // 003918
                v91 = asuint(asfloat(0x3f800000u) - F(v100)); // 003920
                v111 = asuint(saturate(asfloat(0x41200000u) * F(v100))); // 003924
                v102 = asuint(asfloat(0x3f800000u) - F(v107)); // 003930
                v100 = m24(v108, v93) + s18; // 003934
                v108 = m24(v108, v103) + s17; // 00393c
                v112 = asuint(sqrt(F(v98))); // 003944
                v98 = asuint(asfloat(0x3f800000u) - F(v104)); // 003948
                v104 = v93 >> 12u; // 00394c
                v116 = m24(v93, v100) + v106; // 003950
                v113 = v103 >> 12u; // 003958
                v106 = m24(v103, v108) + v106; // 00395c
                v114 = asuint(saturate(asfloat(0x41200000u) * F(v102))); // 003964
                v93 = v104 ^ v93; // 003970
                v104 = v116 >> 12u; // 003974
                v103 = v113 ^ v103; // 003978
                v113 = v106 >> 12u; // 00397c
                v119 = v108 >> 12u; // 003980
                v107 = asuint(saturate(asfloat(0x41200000u) * F(v107))); // 003984
                v118 = v100 >> 12u; // 003990
                v114 = asuint(asfloat(0x3dcccccdu) * F(v114)); // 003994
                v116 = v104 ^ v116; // 00399c
                v106 = v113 ^ v106; // 0039a0
                v117 = asuint(saturate(asfloat(0x41200000u) * F(v91))); // 0039a4
                v113 = v118 ^ v100; // 0039b0
                v104 = asuint(F(v114) * F(v107)); // 0039b4
                v118 = m24(v93, v116) + v109; // 0039b8
                v107 = m24(v103, v106) + v109; // 0039c0
                v108 = v119 ^ v108; // 0039c8
                v115 = asuint(saturate(asfloat(0x41200000u) * F(v98))); // 0039cc
                v117 = asuint(asfloat(0x3dcccccdu) * F(v117)); // 0039d8
                v109 = m24(v118, v113) + v93; // 0039e0
                v99 = asuint(sqrt(F(v99))); // 0039e8
                v103 = m24(v107, v108) + v103; // 0039ec
                v115 = asuint(asfloat(0x3dcccccdu) * F(v115)); // 0039f4
                v93 = asuint(F(v117) * F(v111)); // 0039fc
                v111 = 0x00ffffffu & v107; // 003a00
                v113 = m24(v118, v109) + v113; // 003a08
                v107 = m24(v107, v103) + v108; // 003a10
                v100 = asuint(F(v115) * F(v110)); // 003a18
                v114 = 0x00ffffffu & v109; // 003a1c
                v115 = 0x00ffffffu & v103; // 003a24
                v109 = m24(v109, v113) + v116; // 003a2c
                v103 = m24(v103, v107) + v106; // 003a34
                v110 = 0x00ffffffu & v118; // 003a3c
                v107 = 0x00ffffffu & v107; // 003a44
                v117 = asuint(float(v111)); // 003a4c
                v106 = 0x00ffffffu & v109; // 003a50
                v111 = 0x00ffffffu & v113; // 003a58
                v113 = asuint(float(v114)); // 003a60
                v103 = 0x00ffffffu & v103; // 003a64
                v114 = asuint(float(v115)); // 003a6c
                v110 = asuint(float(v110)); // 003a70
                v109 = asuint(float(v111)); // 003a74
                v111 = asuint(asfloat(0x33800000u) * F(v113)); // 003a78
                v113 = asuint(float(v103)); // 003a80
                v107 = asuint(float(v107)); // 003a84
                v106 = asuint(float(v106)); // 003a88
                v108 = asuint(asfloat(0x33800000u) * F(v110)); // 003a8c
                v114 = asuint(mad(asfloat(0x34000000u), F(v114), asfloat(0xbf800000u))); // 003a94
                v113 = asuint(mad(asfloat(0x34000000u), F(v113), asfloat(0xbf800000u))); // 003aa0
                v115 = asuint(mad(asfloat(0x34000000u), F(v107), asfloat(0xbf800000u))); // 003aac
                v110 = asuint(asfloat(0x33800000u) * F(v106)); // 003ab8
                v106 = asuint(mad(asfloat(0x34000000u), F(v117), asfloat(0xbf800000u))); // 003ac0
                v103 = asuint(frac(F(v101))); // 003acc
                v101 = asuint(frac(F(v105))); // 003ad0
                v109 = asuint(asfloat(0x33800000u) * F(v109)); // 003ad4
                v105 = asuint(mad(F(v114), F(v112), F(v96))); // 003adc
                v107 = asuint(mad(F(v106), F(v112), F(v96))); // 003ae4
                v106 = asuint(mad(F(v115), F(v112), F(v96))); // 003aec
                v96 = asuint(mad(F(v113), F(v112), F(v96))); // 003af4
                if (asfloat(0x33d6bf95u) < F(v104)) { // 003af8
                    v112 = asuint(rcp(F(v104))); // 003b04
                    v102 = asuint(F(v104) + F(v102)); // 003b08
                    v104 = asuint(F(v108) - F(v102)); // 003b0c
                    v108 = asuint(F(v111) - F(v102)); // 003b10
                    v109 = asuint(F(v109) - F(v102)); // 003b14
                    v102 = asuint(F(v110) - F(v102)); // 003b18
                    v112 = asuint(asfloat(0xbf000000u) * F(v112)); // 003b1c
                    v111 = asuint(saturate(F(v112) * F(v108))); // 003b20
                    v104 = asuint(saturate(F(v112) * F(v104))); // 003b28
                    v108 = asuint(saturate(F(v112) * F(v109))); // 003b30
                    v102 = asuint(saturate(F(v112) * F(v102))); // 003b38
                } else { // 003b40
                    vcc = F(v108) < F(v102); // 003b44
                    v104 = vcc ? 0x3f800000u : 0u; // 003b48
                    vcc = F(v111) < F(v102); // 003b50
                    v111 = vcc ? 0x3f800000u : 0u; // 003b54
                    vcc = F(v109) < F(v102); // 003b5c
                    v108 = vcc ? 0x3f800000u : 0u; // 003b60
                    vcc = F(v110) < F(v102); // 003b68
                    v102 = vcc ? 0x3f800000u : 0u; // 003b6c
                } // restore s7 // 003b74
                v109 = asuint(F(v94) + F(v46)); // 003b78
                v105 = asuint(floor(F(v105))); // 003b7c
                v110 = asuint(F(v97) + F(v48)); // 003b80
                v107 = asuint(floor(F(v107))); // 003b84
                v96 = asuint(floor(F(v96))); // 003b88
                v112 = asuint(floor(F(v109))); // 003b8c
                v105 = asuint(med3(F(v105), F(0u), F(v50))); // 003b90
                v113 = asuint(floor(F(v110))); // 003b98
                s7 = 0x00c083c5u; // 003b9c
                v106 = asuint(floor(F(v106))); // 003ba4
                v112 = uint(F(v112)); // 003ba8
                v107 = asuint(med3(F(v107), F(0u), F(v50))); // 003bac
                v96 = asuint(med3(F(v96), F(0u), F(v50))); // 003bb4
                v105 = asuint(asfloat(0x3f800000u) + F(v105)); // 003bbc
                v113 = uint(F(v113)); // 003bc0
                v114 = m24(v112, s7) + 0x61c88639u; // 003bc4
                s7 = 0x3c6ef35fu; // 003bd0
                v106 = asuint(med3(F(v106), F(0u), F(v50))); // 003bd8
                v96 = asuint(asfloat(0x3f800000u) + F(v96)); // 003be0
                v105 = asuint(F(v105) * F(v111)); // 003be4
                v112 = m24(0x00c083c5u, v112) + s7; // 003be8
                v113 = m24(0x00c083c5u, v113) + s7; // 003bf4
                v114 = m24(0x00c083c5u, v114) + s7; // 003c00
                v107 = asuint(asfloat(0x3f800000u) + F(v107)); // 003c0c
                v96 = asuint(mad(F(v96), F(v102), -F(v105))); // 003c10
                v106 = asuint(asfloat(0x3f800000u) + F(v106)); // 003c18
                v111 = m24(v113, v114) + v112; // 003c20
                v102 = asuint(F(v107) * F(v104)); // 003c28
                v105 = asuint(mad(F(v96), F(v103), F(v105))); // 003c2c
                v112 = m24(v111, s18) + v113; // 003c30
                v96 = asuint(mad(F(v106), F(v108), -F(v102))); // 003c38
                v106 = m24(v111, s17) + v113; // 003c40
                v105 = asuint(mad(-F(v107), F(v104), F(v105))); // 003c48
                v107 = v111 >> 12u; // 003c50
                v108 = m24(v111, v112) + s18; // 003c54
                v102 = asuint(mad(F(v96), F(v103), F(v102))); // 003c5c
                v104 = m24(v111, v106) + s17; // 003c60
                v105 = asuint(mad(-F(v96), F(v103), F(v105))); // 003c68
                v96 = v112 >> 12u; // 003c70
                v113 = m24(v112, v108) + v114; // 003c74
                v107 = v107 ^ v111; // 003c7c
                v103 = m24(v106, v104) + v114; // 003c80
                v114 = v106 >> 12u; // 003c88
                v115 = v108 >> 12u; // 003c8c
                v111 = v113 >> 12u; // 003c90
                v96 = v96 ^ v112; // 003c94
                v116 = v103 >> 12u; // 003c98
                v112 = v104 >> 12u; // 003c9c
                v106 = v114 ^ v106; // 003ca0
                v111 = v111 ^ v113; // 003ca4
                v102 = asuint(mad(F(v105), F(v101), F(v102))); // 003ca8
                v103 = v116 ^ v103; // 003cac
                v108 = v115 ^ v108; // 003cb0
                v104 = v112 ^ v104; // 003cb4
                v113 = m24(v96, v111) + v107; // 003cb8
                v101 = asuint(frac(F(v109))); // 003cc0
                v105 = m24(v106, v103) + v107; // 003cc4
                v107 = m24(v113, v108) + v96; // 003ccc
                v96 = asuint(F(v102) * F(v51)); // 003cd4
                v109 = m24(v105, v104) + v106; // 003cd8
                v102 = 0x00ffffffu & v113; // 003ce0
                v106 = 0x00ffffffu & v105; // 003ce8
                v108 = m24(v113, v107) + v108; // 003cf0
                v112 = 0x00ffffffu & v107; // 003cf8
                v104 = m24(v105, v109) + v104; // 003d00
                v102 = asuint(float(v102)); // 003d08
                v113 = asuint(float(v106)); // 003d0c
                v107 = m24(v107, v108) + v111; // 003d10
                v105 = 0x00ffffffu & v109; // 003d18
                v108 = 0x00ffffffu & v108; // 003d20
                v106 = asuint(asfloat(0x33800000u) * F(v102)); // 003d28
                v102 = m24(v109, v104) + v103; // 003d30
                v103 = 0x00ffffffu & v104; // 003d38
                v104 = asuint(float(v105)); // 003d40
                v105 = 0x00ffffffu & v107; // 003d44
                v111 = asuint(float(v112)); // 003d4c
                v102 = 0x00ffffffu & v102; // 003d50
                v103 = asuint(float(v103)); // 003d58
                v108 = asuint(float(v108)); // 003d5c
                v112 = asuint(mad(asfloat(0x34000000u), F(v113), asfloat(0xbf800000u))); // 003d60
                v107 = asuint(asfloat(0x33800000u) * F(v111)); // 003d6c
                v102 = asuint(float(v102)); // 003d74
                v105 = asuint(float(v105)); // 003d78
                v104 = asuint(mad(asfloat(0x34000000u), F(v104), asfloat(0xbf800000u))); // 003d7c
                v111 = asuint(mad(asfloat(0x34000000u), F(v103), asfloat(0xbf800000u))); // 003d88
                v109 = asuint(asfloat(0x33800000u) * F(v108)); // 003d94
                v113 = asuint(mad(asfloat(0x34000000u), F(v102), asfloat(0xbf800000u))); // 003d9c
                v108 = asuint(asfloat(0x33800000u) * F(v105)); // 003da8
                v103 = asuint(mad(F(v104), F(v99), F(v95))); // 003db0
                v102 = asuint(frac(F(v110))); // 003db8
                v105 = asuint(mad(F(v112), F(v99), F(v95))); // 003dbc
                v104 = asuint(mad(F(v111), F(v99), F(v95))); // 003dc4
                v95 = asuint(mad(F(v113), F(v99), F(v95))); // 003dcc
                if (asfloat(0x33d6bf95u) < F(v100)) { // 003dd0
                    v99 = asuint(rcp(F(v100))); // 003ddc
                    v98 = asuint(F(v100) + F(v98)); // 003de0
                    v100 = asuint(F(v106) - F(v98)); // 003de4
                    v106 = asuint(F(v107) - F(v98)); // 003de8
                    v107 = asuint(F(v109) - F(v98)); // 003dec
                    v98 = asuint(F(v108) - F(v98)); // 003df0
                    v110 = asuint(asfloat(0xbf000000u) * F(v99)); // 003df4
                    v99 = asuint(saturate(F(v110) * F(v100))); // 003df8
                    v106 = asuint(saturate(F(v110) * F(v106))); // 003e00
                    v100 = asuint(saturate(F(v110) * F(v107))); // 003e08
                    v98 = asuint(saturate(F(v110) * F(v98))); // 003e10
                } else { // 003e18
                    vcc = F(v106) < F(v98); // 003e1c
                    v99 = vcc ? 0x3f800000u : 0u; // 003e20
                    vcc = F(v107) < F(v98); // 003e28
                    v106 = vcc ? 0x3f800000u : 0u; // 003e2c
                    vcc = F(v109) < F(v98); // 003e34
                    v100 = vcc ? 0x3f800000u : 0u; // 003e38
                    vcc = F(v108) < F(v98); // 003e40
                    v98 = vcc ? 0x3f800000u : 0u; // 003e44
                } // restore s7 // 003e4c
                v94 = asuint(F(v94) + F(v47)); // 003e50
                v103 = asuint(floor(F(v103))); // 003e54
                v97 = asuint(F(v97) + F(v49)); // 003e58
                v105 = asuint(floor(F(v105))); // 003e5c
                v95 = asuint(floor(F(v95))); // 003e60
                v107 = asuint(floor(F(v94))); // 003e64
                v103 = asuint(med3(F(v103), F(0u), F(v52))); // 003e68
                v108 = asuint(floor(F(v97))); // 003e70
                s7 = 0x00c083c5u; // 003e74
                v104 = asuint(floor(F(v104))); // 003e7c
                v107 = uint(F(v107)); // 003e80
                v105 = asuint(med3(F(v105), F(0u), F(v52))); // 003e84
                v95 = asuint(med3(F(v95), F(0u), F(v52))); // 003e8c
                v103 = asuint(asfloat(0x3f800000u) + F(v103)); // 003e94
                v108 = uint(F(v108)); // 003e98
                v109 = m24(v107, s7) + 0x61c88639u; // 003e9c
                s7 = 0x3c6ef35fu; // 003ea8
                v104 = asuint(med3(F(v104), F(0u), F(v52))); // 003eb0
                v95 = asuint(asfloat(0x3f800000u) + F(v95)); // 003eb8
                v103 = asuint(F(v103) * F(v106)); // 003ebc
                v107 = m24(0x00c083c5u, v107) + s7; // 003ec0
                v108 = m24(0x00c083c5u, v108) + s7; // 003ecc
                v109 = m24(0x00c083c5u, v109) + s7; // 003ed8
                v105 = asuint(asfloat(0x3f800000u) + F(v105)); // 003ee4
                v95 = asuint(mad(F(v95), F(v98), -F(v103))); // 003ee8
                v104 = asuint(asfloat(0x3f800000u) + F(v104)); // 003ef0
                v94 = asuint(frac(F(v94))); // 003ef4
                v106 = m24(v108, v109) + v107; // 003ef8
                v98 = asuint(F(v105) * F(v99)); // 003f00
                v103 = asuint(mad(F(v95), F(v101), F(v103))); // 003f04
                v107 = m24(v106, s18) + v108; // 003f0c
                v95 = asuint(mad(F(v104), F(v100), -F(v98))); // 003f14
                v100 = m24(v106, s17) + v108; // 003f1c
                v103 = asuint(mad(-F(v105), F(v99), F(v103))); // 003f24
                v105 = v106 >> 12u; // 003f2c
                v104 = m24(v106, v107) + s18; // 003f30
                v98 = asuint(mad(F(v95), F(v101), F(v98))); // 003f38
                v99 = m24(v106, v100) + s17; // 003f3c
                v103 = asuint(mad(-F(v95), F(v101), F(v103))); // 003f44
                v95 = v107 >> 12u; // 003f4c
                v108 = m24(v107, v104) + v109; // 003f50
                v105 = v105 ^ v106; // 003f58
                v101 = m24(v100, v99) + v109; // 003f5c
                v109 = v100 >> 12u; // 003f64
                v95 = v95 ^ v107; // 003f68
                v106 = v108 >> 12u; // 003f6c
                v107 = v99 >> 12u; // 003f70
                v111 = v101 >> 12u; // 003f74
                v100 = v109 ^ v100; // 003f78
                v110 = v104 >> 12u; // 003f7c
                v106 = v106 ^ v108; // 003f80
                v98 = asuint(mad(F(v103), F(v102), F(v98))); // 003f84
                v101 = v111 ^ v101; // 003f88
                v99 = v107 ^ v99; // 003f8c
                v104 = v110 ^ v104; // 003f90
                v108 = m24(v95, v106) + v105; // 003f94
                v96 = asuint(mad(F(v98), F(v53), F(v96))); // 003f9c
                v102 = m24(v100, v101) + v105; // 003fa0
                v98 = 0x00ffffffu & v108; // 003fa8
                v95 = m24(v108, v104) + v95; // 003fb0
                v103 = m24(v102, v99) + v100; // 003fb8
                v100 = 0x00ffffffu & v102; // 003fc0
                v98 = asuint(float(v98)); // 003fc8
                v104 = m24(v108, v95) + v104; // 003fcc
                v99 = m24(v102, v103) + v99; // 003fd4
                v107 = asuint(float(v100)); // 003fdc
                v105 = 0x00ffffffu & v95; // 003fe0
                v100 = asuint(asfloat(0x33800000u) * F(v98)); // 003fe8
                v95 = m24(v95, v104) + v106; // 003ff0
                v98 = m24(v103, v99) + v101; // 003ff8
                v102 = 0x00ffffffu & v103; // 004000
                v99 = 0x00ffffffu & v99; // 004008
                v104 = 0x00ffffffu & v104; // 004010
                v95 = 0x00ffffffu & v95; // 004018
                v98 = 0x00ffffffu & v98; // 004020
                v105 = asuint(float(v105)); // 004028
                v102 = asuint(float(v102)); // 00402c
                v99 = asuint(float(v99)); // 004030
                v103 = asuint(float(v104)); // 004034
                v98 = asuint(float(v98)); // 004038
                v106 = asuint(mad(asfloat(0x34000000u), F(v107), asfloat(0xbf800000u))); // 00403c
                v101 = asuint(asfloat(0x33800000u) * F(v105)); // 004048
                v95 = asuint(float(v95)); // 004050
                v104 = asuint(mad(asfloat(0x34000000u), F(v102), asfloat(0xbf800000u))); // 004054
                v105 = asuint(mad(asfloat(0x34000000u), F(v99), asfloat(0xbf800000u))); // 004060
                v107 = asuint(mad(asfloat(0x34000000u), F(v98), asfloat(0xbf800000u))); // 00406c
                v103 = asuint(asfloat(0x33800000u) * F(v103)); // 004078
                v102 = asuint(asfloat(0x33800000u) * F(v95)); // 004080
                v95 = asuint(frac(F(v97))); // 004088
                v98 = asuint(mad(F(v106), F(v92), F(v90))); // 00408c
                v99 = asuint(mad(F(v104), F(v92), F(v90))); // 004094
                v97 = asuint(mad(F(v105), F(v92), F(v90))); // 00409c
                v90 = asuint(mad(F(v107), F(v92), F(v90))); // 0040a4
                if (asfloat(0x33d6bf95u) < F(v93)) { // 0040a8
                    v92 = asuint(rcp(F(v93))); // 0040b4
                    v91 = asuint(F(v93) + F(v91)); // 0040b8
                    v93 = asuint(F(v100) - F(v91)); // 0040bc
                    v100 = asuint(F(v101) - F(v91)); // 0040c0
                    v101 = asuint(F(v103) - F(v91)); // 0040c4
                    v91 = asuint(F(v102) - F(v91)); // 0040c8
                    v104 = asuint(asfloat(0xbf000000u) * F(v92)); // 0040cc
                    v92 = asuint(saturate(F(v104) * F(v93))); // 0040d0
                    v100 = asuint(saturate(F(v104) * F(v100))); // 0040d8
                    v93 = asuint(saturate(F(v104) * F(v101))); // 0040e0
                    v91 = asuint(saturate(F(v104) * F(v91))); // 0040e8
                } else { // 0040f0
                    vcc = F(v100) < F(v91); // 0040f4
                    v92 = vcc ? 0x3f800000u : 0u; // 0040f8
                    vcc = F(v101) < F(v91); // 004100
                    v100 = vcc ? 0x3f800000u : 0u; // 004104
                    vcc = F(v103) < F(v91); // 00410c
                    v93 = vcc ? 0x3f800000u : 0u; // 004110
                    vcc = F(v102) < F(v91); // 004118
                    v91 = vcc ? 0x3f800000u : 0u; // 00411c
                } // restore s7 // 004124
                v99 = asuint(floor(F(v99))); // 004128
                v90 = asuint(floor(F(v90))); // 00412c
                v98 = asuint(floor(F(v98))); // 004130
                v97 = asuint(floor(F(v97))); // 004134
                v99 = asuint(med3(F(v99), F(0u), F(v44))); // 00413c
                v90 = asuint(med3(F(v90), F(0u), F(v44))); // 004144
                v98 = asuint(med3(F(v98), F(0u), F(v44))); // 00414c
                v97 = asuint(med3(F(v97), F(0u), F(v44))); // 004154
                v99 = asuint(asfloat(0x3f800000u) + F(v99)); // 00415c
                v90 = asuint(asfloat(0x3f800000u) + F(v90)); // 004160
                v98 = asuint(asfloat(0x3f800000u) + F(v98)); // 004164
                v99 = asuint(F(v99) * F(v100)); // 004168
                v90 = asuint(mad(F(v90), F(v91), -F(v99))); // 00416c
                v91 = asuint(asfloat(0x3f800000u) + F(v97)); // 004174
                v97 = asuint(F(v98) * F(v92)); // 004178
                v99 = asuint(mad(F(v90), F(v94), F(v99))); // 00417c
                v90 = asuint(mad(F(v91), F(v93), -F(v97))); // 004180
                v91 = 0x3f800000u; // 004188
                v99 = asuint(mad(-F(v98), F(v92), F(v99))); // 00418c
                v92 = q10; // 004194
                v97 = asuint(mad(F(v90), F(v94), F(v97))); // 00419c
                v99 = asuint(mad(-F(v90), F(v94), F(v99))); // 0041a0
                v97 = asuint(mad(F(v99), F(v95), F(v97))); // 0041a8
                v96 = asuint(mad(F(v97), F(v54), F(v96))); // 0041ac
                v90 = v96; // 0041b0
                const uint q13 = QuadReadAcrossX(v96);
                if (lg(F(0u), F(v92))) { // 0041b4
                    v90 = q13; // 0041b8
                    v91 = 0x40000000u; // 0041c0
                    v90 = asuint(F(v90) + F(v96)); // 0041c4
                } // restore s7 // 0041c8
                v92 = q11; // 0041cc
                const uint q14 = QuadReadAcrossY(v96);
                if (lg(F(0u), F(v92))) { // 0041d8
                    v92 = q14; // 0041dc
                    v91 = asuint(asfloat(0x3f800000u) + F(v91)); // 0041e4
                    v90 = asuint(F(v92) + F(v90)); // 0041e8
                } // restore s7 // 0041ec
                v87 = q12; // 0041f0
                const uint q15 = QuadReadAcrossDiagonal(v96);
                if (lg(F(0u), F(v87))) { // 0041fc
                    v87 = q15; // 004200
                    v91 = asuint(asfloat(0x3f800000u) + F(v91)); // 004208
                    v90 = asuint(F(v87) + F(v90)); // 00420c
                } // restore s7 // 004210
                v87 = asuint(rcp(F(v91))); // 004214
                v88 = asuint(asfloat(0x40800000u) * F(v88)); // 004218
                v88 = asuint(F(v88) * F(v89)); // 00421c
                v87 = asuint(F(v90) * F(v87)); // 004220
                v93 = asuint(F(v88) * F(v87)); // 004224
            } // restore s6 // 004228
            v86 = asuint(F(v86) - F(v93)); // 00422c
            v93 = asuint(mad(F(v86), F(v79), F(v93))); // 004230
            v86 = v93; // 004234
    }} // 004238
    return F(v86);
}
