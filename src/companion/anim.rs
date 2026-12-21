//! Time-based animation: springs (the motion model iOS uses for the Dynamic Island) and a few
//! easing helpers. Everything is a closed-form function of real elapsed time, so motion looks
//! the same at 60, 144 or 240 Hz and never depends on how often frames arrive.

/// A damped spring towards `target`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub fn new(v: f32) -> Self {
        Self { value: v, velocity: 0.0, target: v }
    }

    /// Jump to `v` with no motion.
    pub fn snap(&mut self, v: f32) {
        *self = Self::new(v);
    }

    /// Advance by `dt` seconds. `response` ≈ the duration of one oscillation (seconds),
    /// `damping` 1.0 = critically damped (no overshoot), below 1 = a little bounce.
    pub fn step(&mut self, dt: f32, response: f32, damping: f32) {
        if dt <= 0.0 {
            return;
        }
        let dt = dt.min(0.25) as f64; // a long stall shouldn't fling it
        let w = std::f64::consts::TAU / response.max(0.01) as f64;
        let z = damping.clamp(0.05, 1.0) as f64;
        let x = (self.value - self.target) as f64;
        let v = self.velocity as f64;
        let (nx, nv) = if z >= 0.999 {
            let e = (-w * dt).exp();
            let b = v + w * x;
            ((x + b * dt) * e, (v - w * b * dt) * e)
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * dt).exp();
            let (s, c) = (wd * dt).sin_cos();
            let b = (v + z * w * x) / wd;
            (e * (x * c + b * s), e * (v * c - (x * wd + z * w * b) * s))
        };
        self.value = self.target + nx as f32;
        self.velocity = nv as f32;
    }

    /// Close enough to rest that another frame wouldn't move it visibly.
    pub fn settled(&self, eps: f32) -> bool {
        (self.value - self.target).abs() < eps && self.velocity.abs() < eps * 8.0
    }

    /// Step, then snap to the target once settled. Returns true while still moving.
    pub fn update(&mut self, dt: f32, response: f32, damping: f32, eps: f32) -> bool {
        self.step(dt, response, damping);
        if self.settled(eps) {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// 0 → 1 over `edge0..edge1`, smooth at both ends.
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_same_at_any_rate() {
        let run = |hz: f32| {
            let mut s = Spring::new(0.0);
            s.target = 1.0;
            let n = (hz * 0.3) as usize;
            for _ in 0..n {
                s.step(1.0 / hz, 0.45, 0.8);
            }
            s.value
        };
        let (a, b) = (run(60.0), run(240.0));
        assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        let mut s = Spring::new(0.0);
        s.target = 1.0;
        for _ in 0..600 {
            s.step(1.0 / 240.0, 0.45, 0.8);
        }
        assert!(s.settled(1e-3));
    }
}
