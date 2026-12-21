// LumeGX hero: per-pixel warps of the coast art.
// Mirrors the formulas in motion.rs; keep the two in sync.

struct Uniforms {
    // xy: screen size in points, zw: art size in px
    screen_art: vec4<f32>,
    // xy: art origin on screen (points), z: points per art px, w: time (s)
    place: vec4<f32>,
    // quad to draw, in points: min.xy, max.xy
    quad: vec4<f32>,
    // amplitudes in art px: palms, clouds, water, road
    amp: vec4<f32>,
    // x: heat amplitude, y: number of exhaust anchors (0..2), z: pixels per point (unused)
    heat: vec4<f32>,
    // two exhaust anchors in art px
    exhaust: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var t_art: texture_2d<f32>;
@group(0) @binding(2) var t_motion: texture_2d<f32>;
@group(0) @binding(3) var s_lin: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) art: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    );
    let c = corners[vi];
    let p = mix(u.quad.xy, u.quad.zw, c);
    var out: VsOut;
    out.pos = vec4(p.x / u.screen_art.x * 2.0 - 1.0, 1.0 - p.y / u.screen_art.y * 2.0, 0.0, 1.0);
    out.art = (p - u.place.xy) / u.place.z;
    return out;
}

fn gust(t: f32) -> f32 {
    return 0.6 + 0.4 * sin(0.29 * t + 0.8 * sin(0.11 * t));
}

fn palm_offset(p: vec2<f32>, t: f32, a: f32) -> vec2<f32> {
    let g = gust(t);
    let ph = 0.004 * p.x + 0.003 * p.y;
    let sway = sin(1.05 * t - ph);
    let flutter = sin(3.3 * t + 0.05 * p.x + 0.037 * p.y) * sin(2.1 * t + 0.043 * p.y - 0.02 * p.x);
    return vec2(a * (0.8 * g * sway + 0.35 * g * flutter), a * (0.3 * g * cos(1.05 * t - ph) + 0.25 * flutter));
}

fn cloud_offset(p: vec2<f32>, t: f32, a: f32) -> vec2<f32> {
    let drift = sin(6.2831853 * t / 52.0);
    return vec2(
        a * (drift + 0.35 * sin(0.008 * p.x + 0.07 * t) * sin(0.019 * p.y - 0.05 * t)),
        a * 0.2 * sin(0.011 * p.x - 0.06 * t + 0.017 * p.y),
    );
}

fn water_offset(p: vec2<f32>, t: f32, a: f32) -> vec2<f32> {
    return vec2(
        a * (0.7 * sin(0.55 * p.y + 1.8 * t + 1.6 * sin(0.012 * p.x + 0.25 * t)) + 0.3 * sin(0.31 * p.y - 1.1 * t + 0.024 * p.x)),
        a * 0.3 * sin(0.4 * p.y + 2.2 * t + 0.03 * p.x),
    );
}

fn road_offset(p: vec2<f32>, t: f32, a: f32) -> vec2<f32> {
    return vec2(
        a * (0.65 * sin(0.42 * p.y + 1.4 * t + 1.3 * sin(0.01 * p.x - 0.2 * t)) + 0.35 * sin(0.23 * p.y - 0.9 * t + 0.03 * p.x)),
        a * 0.2 * sin(0.35 * p.y + 1.7 * t + 0.02 * p.x),
    );
}

fn heat_weight(p: vec2<f32>, anchor: vec2<f32>) -> f32 {
    let q = p - anchor;
    let a = q.x / 38.0;
    let b = (q.y + 30.0) / 24.0;
    return exp(-(a * a + b * b));
}

fn heat_offset(p: vec2<f32>, t: f32, a: f32) -> vec2<f32> {
    return vec2(
        a * (0.7 * sin(0.28 * p.y + 5.2 * t + 0.12 * p.x) + 0.3 * sin(0.5 * p.y + 7.1 * t)),
        a * 0.6 * sin(0.22 * p.x - 4.0 * t + 0.1 * p.y),
    );
}

fn shade(art: vec2<f32>, gx: vec2<f32>, gy: vec2<f32>) -> vec4<f32> {
    let size = u.screen_art.zw;
    let t = u.place.w;
    let m = textureSampleLevel(t_motion, s_lin, art / size, 0.0);
    var d = vec2(0.0);
    d += m.r * palm_offset(art, t, u.amp.x);
    d += m.g * cloud_offset(art, t, u.amp.y);
    d += m.b * water_offset(art, t, u.amp.z);
    d += m.a * road_offset(art, t, u.amp.w);
    var hw = 0.0;
    if (u.heat.y > 0.5) { hw += heat_weight(art, u.exhaust.xy); }
    if (u.heat.y > 1.5) { hw += heat_weight(art, u.exhaust.zw); }
    d += hw * heat_offset(art, t, u.heat.x);
    let uv = clamp((art - d) / size, vec2(0.0), vec2(1.0));
    // filter footprint from the undisplaced position, so the warp never shimmers the mip choice
    return textureSampleGrad(t_art, s_lin, uv, gx, gy);
}

@fragment
fn fs_gamma(in: VsOut) -> @location(0) vec4<f32> {
    let uv0 = in.art / u.screen_art.zw;
    return shade(in.art, dpdx(uv0), dpdy(uv0));
}

fn linear_from_gamma(c: vec3<f32>) -> vec3<f32> {
    let cutoff = c < vec3(0.04045);
    let lower = c / vec3(12.92);
    let higher = pow((c + vec3(0.055)) / vec3(1.055), vec3(2.4));
    return select(higher, lower, cutoff);
}

@fragment
fn fs_linear(in: VsOut) -> @location(0) vec4<f32> {
    let uv0 = in.art / u.screen_art.zw;
    let c = shade(in.art, dpdx(uv0), dpdy(uv0));
    return vec4(linear_from_gamma(c.rgb), c.a);
}
