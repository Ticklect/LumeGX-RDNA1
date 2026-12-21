// The world cache's part of the trace (`crate::screenprobes::worldcache`, LARP_PROBE_WORLD_CACHE, on by default): pasted before the
// trace only with the switch, as the cache's programs are pasted after the pass (`screenprobes_cache.hlsli`, where
// `wc_ray` is). Without it the text, and so the trace, is as before.
//
// b0's slot 21: WC_READ, our store of the cache's light is bound (u7 in the trace, u0 in the fill) and the camera's
// world position is known; WC_COUNT_RAYS, the log counts the rays it answers.
#define wc_store_bits unused4
static const uint WC_READ = 1;
static const uint WC_COUNT_RAYS = 2;
// In `sky`, after the cache's other counts (`screenprobes_cache.hlsli`): the rays of probes inside that reached
// nothing on screen answered from the store, and those answered as before.
static const uint WC_RAYS_CACHE = 256 + 52;
static const uint WC_RAYS_OLD = 256 + 56;
groupshared uint wc_rays[2];
// A ray of a probe inside that reached nothing on screen (camera-relative origin `o`, direction `d`, `inv_k` the
// scene's units to this frame's): where our store holds light along it, `light` becomes that light and the answer is
// true; else `light` is left as it is.
bool wc_ray(float3 o, float3 d, float inv_k, inout float3 light);
