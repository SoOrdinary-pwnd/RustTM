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

/// A row of a list that was ended: it dims, slides out, and the rows below move up.
#[derive(Clone, Debug, Default)]
pub struct Leaving {
    /// Asked to end: (row, when).
    asked: Option<(u64, f64)>,
    dim: Spring,
    /// Rows of the previous frame: (row, its text).
    shown: Vec<(u64, String)>,
    /// Gone: where it was, its text, and how much of its place is left (1 → 0).
    gone: Option<(usize, String, Spring)>,
}

impl Leaving {
    pub fn ask(&mut self, id: u64, now: f64) {
        self.asked = Some((id, now));
        self.dim.snap(0.0);
    }

    /// Call once a frame with the rows there are now. True while something moves.
    pub fn update<'a>(&mut self, now: f64, dt: f32, rows: impl Iterator<Item = (u64, &'a str)>) -> bool {
        let rows: Vec<(u64, String)> = rows.map(|(id, t)| (id, t.to_string())).collect();
        let mut moving = false;
        if let Some((id, at)) = self.asked {
            if !rows.iter().any(|r| r.0 == id) {
                self.asked = None;
                // An empty list, or one that shows something else now, has nothing to move up.
                if let Some(k) = self.shown.iter().position(|r| r.0 == id)
                    && !rows.is_empty()
                    && rows.len() + 3 >= self.shown.len()
                {
                    let mut s = Spring::new(1.0);
                    s.target = 0.0;
                    self.gone = Some((k.min(rows.len()), std::mem::take(&mut self.shown[k].1), s));
                }
            } else {
                // It didn't end (it may still ask to save something): back to normal.
                self.dim.target = f32::from(u8::from(now - at < 4.0));
                moving |= self.dim.update(dt, 0.30, 1.0, 0.004);
                if self.dim.target == 0.0 && self.dim.value == 0.0 {
                    self.asked = None;
                }
            }
        }
        if let Some((_, _, s)) = &mut self.gone {
            if s.update(dt, 0.34, 1.0, 0.003) {
                moving = true;
            } else {
                self.gone = None;
            }
        }
        self.shown = rows;
        moving
    }

    /// Seconds until a row that didn't end lights up again.
    pub fn wake(&self, now: f64) -> Option<f64> {
        self.asked.map(|(_, at)| at + 4.01 - now).filter(|s| *s > 0.0)
    }

    /// How visible a row is.
    pub fn opacity(&self, id: u64) -> f32 {
        if self.asked.is_some_and(|a| a.0 == id) { 1.0 - 0.55 * self.dim.value } else { 1.0 }
    }

    pub fn ending(&self, id: u64) -> bool {
        self.asked.is_some_and(|a| a.0 == id) && self.dim.target > 0.0
    }

    /// How far row `i` still is below its place, in rows.
    pub fn below(&self, i: usize) -> f32 {
        self.gone.as_ref().map_or(0.0, |(k, _, s)| if i >= *k { s.value } else { 0.0 })
    }

    /// The row on its way out: (place, text, how much of it is left).
    pub fn ghost(&self) -> Option<(usize, &str, f32)> {
        self.gone.as_ref().map(|(k, t, s)| (*k, t.as_str(), s.value))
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
    fn ended_rows_leave() {
        let mut l = Leaving::default();
        let step = |l: &mut Leaving, now: f64, ids: &[u64]| l.update(now, 0.016, ids.iter().map(|i| (*i, "x")));
        assert!(!step(&mut l, 0.0, &[1, 2, 3]));
        // Gone by itself: nothing to see.
        step(&mut l, 0.1, &[1, 3]);
        assert!(l.ghost().is_none() && l.below(1) == 0.0);
        step(&mut l, 0.2, &[1, 2, 3]);
        l.ask(2, 0.2);
        assert!(step(&mut l, 0.3, &[1, 2, 3]) && l.ending(2) && l.opacity(2) < 1.0 && l.opacity(1) == 1.0);
        assert!(step(&mut l, 0.4, &[1, 3]));
        assert!(l.ghost().is_some_and(|g| g.0 == 1) && l.below(0) == 0.0 && l.below(1) > 0.5);
        let mut n = 0;
        while step(&mut l, 0.5, &[1, 3]) {
            n += 1;
            assert!(n < 100);
        }
        assert!(l.ghost().is_none() && l.below(1) == 0.0);
        // Refuses to end.
        l.ask(3, 1.0);
        for k in 0..400 {
            step(&mut l, 1.0 + k as f64 * 0.016, &[1, 3]);
        }
        assert!(!l.ending(3) && l.opacity(3) == 1.0);
    }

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
