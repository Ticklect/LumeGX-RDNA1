//! CSS-style timing functions and property tweens, so the egui animations keep
//! the exact curves of the web prototypes.

/// A CSS `cubic-bezier(x1, y1, x2, y2)` timing function.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl CubicBezier {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    pub const LINEAR: Self = Self::new(0.0, 0.0, 1.0, 1.0);
    pub const EASE: Self = Self::new(0.25, 0.1, 0.25, 1.0);
    pub const EASE_IN: Self = Self::new(0.42, 0.0, 1.0, 1.0);
    pub const EASE_OUT: Self = Self::new(0.0, 0.0, 0.58, 1.0);
    pub const EASE_IN_OUT: Self = Self::new(0.42, 0.0, 0.58, 1.0);
    /// The drawer's opening curve: `cubic-bezier(.2,.8,.2,1)`.
    pub const DRAWER_OPEN: Self = Self::new(0.2, 0.8, 0.2, 1.0);
    /// The drawer's closing curve: `cubic-bezier(.6,0,.3,1)`.
    pub const DRAWER_CLOSE: Self = Self::new(0.6, 0.0, 0.3, 1.0);

    fn sample(a1: f32, a2: f32, t: f32) -> f32 {
        // B(t) for P0 = 0, P3 = 1
        let u = 1.0 - t;
        3.0 * u * u * t * a1 + 3.0 * u * t * t * a2 + t * t * t
    }

    fn slope(a1: f32, a2: f32, t: f32) -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * a1 + 6.0 * u * t * (a2 - a1) + 3.0 * t * t * (1.0 - a2)
    }

    /// Progress (0..=1) for linear time `x` (0..=1).
    pub fn eval(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        if x <= 0.0 || x >= 1.0 {
            return x;
        }
        // Newton-Raphson, then bisection as a fallback.
        let mut t = x;
        for _ in 0..8 {
            let err = Self::sample(self.x1, self.x2, t) - x;
            if err.abs() < 1e-5 {
                return Self::sample(self.y1, self.y2, t);
            }
            let d = Self::slope(self.x1, self.x2, t);
            if d.abs() < 1e-6 {
                break;
            }
            t -= err / d;
        }
        let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
        t = x;
        for _ in 0..30 {
            let v = Self::sample(self.x1, self.x2, t);
            if (v - x).abs() < 1e-5 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = 0.5 * (lo + hi);
        }
        Self::sample(self.y1, self.y2, t)
    }
}

/// How one property moves when its target changes: like a CSS `transition`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub duration: f32,
    pub delay: f32,
    pub ease: CubicBezier,
}

impl Timing {
    pub const fn new(duration: f32, delay: f32, ease: CubicBezier) -> Self {
        Self { duration, delay, ease }
    }
}

/// A value that animates from wherever it is toward a target, CSS-transition style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween {
    from: f32,
    to: f32,
    start: f64,
    timing: Timing,
}

impl Tween {
    pub fn at(value: f32) -> Self {
        Self { from: value, to: value, start: 0.0, timing: Timing::new(0.0, 0.0, CubicBezier::LINEAR) }
    }

    pub fn value(&self, now: f64) -> f32 {
        let t = (now - self.start) as f32 - self.timing.delay;
        if t <= 0.0 {
            return self.from;
        }
        if self.timing.duration <= 0.0 || t >= self.timing.duration {
            return self.to;
        }
        let p = self.timing.ease.eval(t / self.timing.duration);
        self.from + (self.to - self.from) * p
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Start moving toward `to` from the current value. No-op if already heading there.
    pub fn retarget(&mut self, to: f32, now: f64, timing: Timing) {
        if (self.to - to).abs() < f32::EPSILON {
            return;
        }
        self.from = self.value(now);
        self.to = to;
        self.start = now;
        self.timing = timing;
    }

    /// Jump straight to `value` (used when motion is turned off).
    pub fn snap(&mut self, value: f32) {
        *self = Self::at(value);
    }

    pub fn is_done(&self, now: f64) -> bool {
        (now - self.start) as f32 >= self.timing.delay + self.timing.duration
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_endpoints_and_monotonic() {
        for e in [CubicBezier::EASE, CubicBezier::DRAWER_OPEN, CubicBezier::DRAWER_CLOSE, CubicBezier::EASE_IN_OUT] {
            assert!((e.eval(0.0)).abs() < 1e-4);
            assert!((e.eval(1.0) - 1.0).abs() < 1e-4);
            let mut last = 0.0;
            for i in 0..=100 {
                let v = e.eval(i as f32 / 100.0);
                assert!(v + 1e-3 >= last, "{e:?} not monotonic at {i}");
                last = v;
            }
        }
        // ease-out is ahead of linear halfway
        assert!(CubicBezier::EASE_OUT.eval(0.5) > 0.6);
    }

    #[test]
    fn tween_retarget_midway() {
        let mut t = Tween::at(0.0);
        t.retarget(1.0, 0.0, Timing::new(1.0, 0.0, CubicBezier::LINEAR));
        assert!((t.value(0.5) - 0.5).abs() < 1e-3);
        t.retarget(0.0, 0.5, Timing::new(1.0, 0.0, CubicBezier::LINEAR));
        assert!((t.value(0.5) - 0.5).abs() < 1e-3);
        assert!((t.value(1.5)).abs() < 1e-3);
    }
}
