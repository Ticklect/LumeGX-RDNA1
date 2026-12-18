// 60aa3af524b8e3d4, pixel: TL_PS_PBR_MATERIAL_TERRAIN_GLINTS, the clustered deferred lighting of standard
// materials with the directional light and terrain glints. The program is tl_pbr_lighting.hlsli with
// tl_pbr_sun.hlsli and tl_pbr_glint.hlsli.

#define TL_SUN 1
#define TL_GLINT 1
#include "tl_pbr_lighting.hlsli"

PSOut main(float4 pos : SV_Position) { return tl_main(pos); }
