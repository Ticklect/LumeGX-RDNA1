//! The "still but alive" motion: tuning values and the displacement fields.
//!
//! All positions and amplitudes are in pixels of the source art (1672x941 for coast).
//! The same formulas are mirrored in `hero.wgsl`; keep the two in sync.

use egui::{vec2, Vec2};

/// Amplitudes and switches for each effect. `Default` matches the web prototype the
/// user signed off on (Dec 20): everything subtle, nothing that loops visibly.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionTuning {
    /// Global multiplier on every amplitude (0 = still, 1 = as designed).
    pub intensity: f32,
    /// Frames per second requested while motion is on. 30 is plenty for slow motion.
    pub fps: f32,
    /// Palm frond sway, px of source art at the frond tips.
    pub palms: f32,
    /// Cloud drift, px. Clouds also warp slowly by about a third of this.
    pub clouds: f32,
    /// Water ripple, px.
    pub water: f32,
    /// Wet road reflection shimmer, px.
    pub road: f32,
    /// Exhaust heat haze, px.
    pub heat: f32,
    /// Smoke wisp opacity multiplier (0 hides the smoke).
    pub smoke: f32,
    /// Sun glint on the water, opacity multiplier.
    pub glint: f32,
    /// Palm shadows on the ground, opacity multiplier.
    pub shadows: f32,
    /// Birds glide and loop.
    pub birds: bool,
    /// Faint idle pulse in the taillights (off by default: a parked car's lights don't pulse).
    pub taillight_idle: f32,
    /// Seconds to fade the motion in or out when it is switched on or off.
    pub fade_secs: f32,
}

impl Default for MotionTuning {
    fn default() -> Self {
        Self {
            intensity: 1.0,
            fps: 30.0,
            palms: 5.0,
            clouds: 6.0,
            water: 2.6,
            road: 2.0,
            heat: 2.4,
            smoke: 1.0,
            glint: 1.0,
            shadows: 1.0,
            birds: true,
            taillight_idle: 0.0,
            fade_secs: 0.6,
        }
    }
}

/// Wind strength over time, 0.2..1.0. Shared by frond sway and the ground shadows.
#[inline]
pub fn gust(t: f32) -> f32 {
    0.6 + 0.4 * (0.29 * t + 0.8 * (0.11 * t).sin()).sin()
}

/// The crown-level sway, -1..1, at point `p`. Shadows sample this at the palm's crown.
#[inline]
pub fn palm_sway(p: Vec2, t: f32) -> f32 {
    let ph = 0.004 * p.x + 0.003 * p.y;
    (1.05 * t - ph).sin()
}

pub fn palm_offset(p: Vec2, t: f32, amp: f32) -> Vec2 {
    let g = gust(t);
    let ph = 0.004 * p.x + 0.003 * p.y;
    let sway = (1.05 * t - ph).sin();
    let flutter = (3.3 * t + 0.05 * p.x + 0.037 * p.y).sin() * (2.1 * t + 0.043 * p.y - 0.02 * p.x).sin();
    vec2(
        amp * (0.8 * g * sway + 0.35 * g * flutter),
        amp * (0.3 * g * (1.05 * t - ph).cos() + 0.25 * flutter),
    )
}

pub fn cloud_offset(p: Vec2, t: f32, amp: f32) -> Vec2 {
    let drift = (std::f32::consts::TAU * t / 52.0).sin();
    vec2(
        amp * (drift + 0.35 * (0.008 * p.x + 0.07 * t).sin() * (0.019 * p.y - 0.05 * t).sin()),
        amp * 0.2 * (0.011 * p.x - 0.06 * t + 0.017 * p.y).sin(),
    )
}

pub fn water_offset(p: Vec2, t: f32, amp: f32) -> Vec2 {
    vec2(
        amp * (0.7 * (0.55 * p.y + 1.8 * t + 1.6 * (0.012 * p.x + 0.25 * t).sin()).sin()
            + 0.3 * (0.31 * p.y - 1.1 * t + 0.024 * p.x).sin()),
        amp * 0.3 * (0.4 * p.y + 2.2 * t + 0.03 * p.x).sin(),
    )
}

pub fn road_offset(p: Vec2, t: f32, amp: f32) -> Vec2 {
    vec2(
        amp * (0.65 * (0.42 * p.y + 1.4 * t + 1.3 * (0.01 * p.x - 0.2 * t).sin()).sin()
            + 0.35 * (0.23 * p.y - 0.9 * t + 0.03 * p.x).sin()),
        amp * 0.2 * (0.35 * p.y + 1.7 * t + 0.02 * p.x).sin(),
    )
}

/// Heat haze weight around one exhaust anchor: strongest 30 px above the pipe, faint on the pipe itself.
#[inline]
pub fn heat_weight(p: Vec2, anchor: Vec2) -> f32 {
    let q = p - anchor;
    let a = q.x / 38.0;
    let b = (q.y + 30.0) / 24.0;
    (-(a * a + b * b)).exp()
}

/// Rising heat shimmer (unweighted).
pub fn heat_offset(p: Vec2, t: f32, amp: f32) -> Vec2 {
    vec2(
        amp * (0.7 * (0.28 * p.y + 5.2 * t + 0.12 * p.x).sin() + 0.3 * (0.5 * p.y + 7.1 * t).sin()),
        amp * 0.6 * (0.22 * p.x - 4.0 * t + 0.1 * p.y).sin(),
    )
}

/// Glint opacity, 0..1, from the web keyframes (3.4 s: 0, .5 @30%, .15 @55%, .4 @75%, 0).
pub fn glint_opacity(t: f32) -> f32 {
    const KEYS: [(f32, f32); 5] = [(0.0, 0.0), (0.30, 0.5), (0.55, 0.15), (0.75, 0.4), (1.0, 0.0)];
    let x = (t / 3.4).rem_euclid(1.0);
    for w in KEYS.windows(2) {
        let (x0, v0) = w[0];
        let (x1, v1) = w[1];
        if x <= x1 {
            let u = ((x - x0) / (x1 - x0)).clamp(0.0, 1.0);
            let e = crate::easing::CubicBezier::EASE_IN_OUT.eval(u);
            return v0 + (v1 - v0) * e;
        }
    }
    0.0
}

/// Cheap deterministic hash to 0..1, so each smoke cycle drifts a little differently.
#[inline]
pub fn hash01(a: u32, b: u32) -> f32 {
    let mut h = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    (h & 0x00FF_FFFF) as f32 / 16_777_215.0
}

/// One smoke wisp at time `t`.
pub struct Puff {
    /// Offset from the tailpipe, px of source art (up and slightly back).
    pub offset: Vec2,
    /// Radius, px of source art.
    pub radius: f32,
    /// 0..1
    pub opacity: f32,
}

/// Idle exhaust, seen from behind the car: it comes straight back out of the pipes, towards
/// the viewer. So it mostly grows (0.5x to 3.3x, nearer), sinks a little as it comes closer
/// (about 20 px), spreads a few px to either side, and lifts only faintly as it fades.
/// 7.8 s life, peaks at 18% of it. Each cycle varies a little.
pub fn puff(t: f32, delay: f32, seed: u32) -> Option<Puff> {
    const LIFE: f32 = 7.8;
    let local = t - delay;
    if local < 0.0 {
        return None;
    }
    let cycle = (local / LIFE).floor() as u32;
    let u = (local / LIFE).fract();
    let r1 = hash01(seed, cycle);
    let r2 = hash01(seed ^ 0xA5A5, cycle);
    let e = crate::easing::CubicBezier::EASE_OUT.eval(u);
    let drift = vec2(14.0 * (r1 * 2.0 - 1.0), 20.0 * (0.8 + 0.4 * r2));
    let lift = vec2(0.0, -12.0 * u * u);
    let wobble = vec2(4.0 * (u * 7.0 + r1 * 6.0).sin() * u, 0.0);
    let opacity = if u < 0.18 { 0.75 * (u / 0.18) } else { 0.75 * (1.0 - (u - 0.18) / 0.82) };
    Some(Puff {
        offset: drift * e + lift + wobble,
        radius: 20.7 * (0.5 + 2.8 * e), // 26 hero px = 41.5 px of art at scale 0.6268
        opacity: opacity.max(0.0),
    })
}

/// Bird flight path from the web keyframes (46 s loop, hero px converted to art px):
/// glide left 240 px, fade out, re-enter from the right, settle back home.
/// Returns (offset, opacity).
pub fn bird_path(t: f32, offset_secs: f32) -> (Vec2, f32) {
    const S: f32 = 1.0 / 0.6268; // hero px -> art px
    const KEYS: [(f32, f32, f32, f32); 6] = [
        (0.0, 0.0, 0.0, 1.0),
        (0.40, -150.0, -9.0, 1.0),
        (0.62, -220.0, -6.0, 0.0),
        (0.63, 150.0, 10.0, 0.0),
        (0.70, 120.0, 8.0, 1.0),
        (1.0, 0.0, 0.0, 1.0),
    ];
    let x = ((t + offset_secs) / 46.0).rem_euclid(1.0);
    for w in KEYS.windows(2) {
        let (x0, ax, ay, ao) = w[0];
        let (x1, bx, by, bo) = w[1];
        if x <= x1 {
            let u = ((x - x0) / (x1 - x0)).clamp(0.0, 1.0);
            // a slow bob on top of the linear glide
            let bob = 1.5 * (t * 0.9 + offset_secs).sin();
            return (vec2(ax + (bx - ax) * u, ay + (by - ay) * u + bob) * S, ao + (bo - ao) * u);
        }
    }
    (Vec2::ZERO, 1.0)
}

/// Occasional wing flex: vertical scale of the bird sprite (1 = as painted).
pub fn bird_flap(t: f32, offset_secs: f32) -> f32 {
    // short bursts of two or three beats every ~6 s, otherwise gliding
    let burst = ((t + offset_secs * 1.7) * std::f32::consts::TAU / 6.3).sin().max(0.0).powi(8);
    1.0 - 0.28 * burst * (t * 9.0).sin().abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_is_zero_at_rest_points() {
        // bird starts home and visible
        let (o, a) = bird_path(0.0, 0.0);
        assert!(o.length() < 3.0 && (a - 1.0).abs() < 1e-3);
        // glint starts dark
        assert!(glint_opacity(0.0).abs() < 1e-3);
        // amplitude scales linearly
        let p = vec2(1300.0, 120.0);
        assert!((palm_offset(p, 3.0, 2.0) - palm_offset(p, 3.0, 1.0) * 2.0).length() < 1e-4);
    }

    #[test]
    fn puffs_fade_in_and_out() {
        let a = puff(0.05, 0.0, 1).unwrap();
        let b = puff(7.8 * 0.18, 0.0, 1).unwrap();
        let c = puff(7.79, 0.0, 1).unwrap();
        assert!(a.opacity < b.opacity && c.opacity < 0.05);
        assert!(puff(1.0, 2.0, 1).is_none());
    }
}
