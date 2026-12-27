//! Physically based spring animation.
//!
//! Springs are parameterised the same way SwiftUI does it: a `response`
//! (roughly the period of the oscillation, in seconds) and a damping ratio
//! (1.0 = critically damped, < 1.0 = bouncy).  Integration uses fixed
//! sub-steps so the motion is identical at 60, 120 or 240 Hz.
//!
//! p612: nothing in the app runs past its mark, except the notch: a spring made with `new` or `unit` glides to its
//! target and stops there, whatever damping it is given and however fast it was going; only the notch's own springs are
//! made with `springy`, which may bounce.

use std::sync::atomic::{AtomicBool, Ordering};

const SUBSTEP: f32 = 1.0 / 480.0;

/// Windows' own "Animation effects" are off: the notch, its pages and the pop-ups change in one step.
static STILL: AtomicBool = AtomicBool::new(false);

/// True while Windows' "Animation effects" are off.
pub fn still() -> bool {
    STILL.load(Ordering::Relaxed)
}

/// Set from Windows' setting at the start and whenever Windows says its settings changed.
pub fn set_still(on: bool) {
    STILL.store(on, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    stiffness: f32,
    damping: f32,
    eps: f32,
    /// p612: it may run past its target and come back (the notch only).
    loose: bool,
    /// A target that will be applied once `delay` has elapsed.
    pending: Option<(f32, f32)>,
    /// The spring settings that come with the delayed target.
    pending_p: Option<(f32, f32)>,
}

impl Spring {
    pub fn new(value: f32, response: f32, damping_ratio: f32) -> Self {
        let mut s = Self {
            value,
            velocity: 0.0,
            target: value,
            stiffness: 0.0,
            damping: 0.0,
            eps: 0.02,
            loose: false,
            pending: None,
            pending_p: None,
        };
        s.set_params(response, damping_ratio);
        s
    }

    /// Spring for 0..1 values (opacity, progress) — tighter settle threshold.
    pub fn unit(value: f32, response: f32, damping_ratio: f32) -> Self {
        let mut s = Self::new(value, response, damping_ratio);
        s.eps = 0.003;
        s
    }

    /// p612: a spring that may bounce: `damping_ratio` under 1.0 runs past the target and settles back. For the notch,
    /// the one thing in the app that does.
    pub fn springy(value: f32, response: f32, damping_ratio: f32) -> Self {
        let mut s = Self::new(value, response, damping_ratio);
        s.loose = true;
        s.set_params(response, damping_ratio);
        s
    }

    /// `springy`, for 0..1 values.
    pub fn springy_unit(value: f32, response: f32, damping_ratio: f32) -> Self {
        let mut s = Self::springy(value, response, damping_ratio);
        s.eps = 0.003;
        s
    }

    pub fn set_params(&mut self, response: f32, damping_ratio: f32) {
        let response = response.max(0.02);
        let damping_ratio = if self.loose { damping_ratio } else { damping_ratio.max(1.0) };
        let w = std::f32::consts::TAU / response;
        self.stiffness = w * w;
        self.damping = 2.0 * damping_ratio * w;
    }

    pub fn set_target(&mut self, t: f32) {
        self.pending = None;
        self.pending_p = None;
        self.target = t;
    }

    /// Change the target after `delay` seconds (cancelled by `set_target`).
    pub fn set_target_delayed(&mut self, t: f32, delay: f32) {
        if delay <= 0.0 {
            self.set_target(t);
        } else if self.pending.map(|p| p.0) != Some(t) && self.target != t {
            // (p612: the settings waiting for another target go with it, or the wrong movement got them)
            self.pending = Some((t, delay));
            self.pending_p = None;
        } else if self.target == t {
            self.pending = None;
            self.pending_p = None;
        }
    }

    /// Like `set_target_delayed`, and the spring takes these settings at the moment the target is applied.
    pub fn set_target_delayed_with(&mut self, t: f32, delay: f32, response: f32, damping_ratio: f32) {
        if delay <= 0.0 {
            self.set_params(response, damping_ratio);
            self.set_target(t);
        } else {
            self.set_target_delayed(t, delay);
            if self.pending.map(|p| p.0) == Some(t) {
                self.pending_p = Some((response, damping_ratio));
            }
        }
    }

    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
        self.pending = None;
        self.pending_p = None;
    }

    /// Go straight to where it is heading (a delayed target too). Returns true when that moved it.
    pub fn finish(&mut self) -> bool {
        let to = self.pending.map_or(self.target, |(t, _)| t);
        let moved = self.value != to;
        self.snap(to);
        moved
    }

    /// Advance the simulation. Returns true while still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut dt = dt.clamp(0.0, 0.1);
        if let Some((t, d)) = self.pending {
            let d = d - dt;
            if d <= 0.0 {
                self.target = t;
                self.pending = None;
                if let Some((r, z)) = self.pending_p.take() {
                    self.set_params(r, z);
                }
            } else {
                self.pending = Some((t, d));
            }
        }
        if self.velocity == 0.0 && self.value == self.target {
            return self.pending.is_some();
        }
        while dt > 0.0 {
            let h = dt.min(SUBSTEP);
            let off = self.value - self.target;
            if !self.loose {
                self.velocity = arriving(off, self.velocity, self.stiffness.sqrt());
            }
            let force = -self.stiffness * off - self.damping * self.velocity;
            self.velocity += force * h;
            self.value += self.velocity * h;
            dt -= h;
            if !self.loose && off * (self.value - self.target) < 0.0 {
                self.value = self.target;
                self.velocity = 0.0;
                break;
            }
        }
        if (self.value - self.target).abs() < self.eps && self.velocity.abs() < self.eps * 25.0 {
            self.value = self.target;
            self.velocity = 0.0;
        }
        true
    }
}

/// p612: the speed a thing `off` its mark may have, going at `v` on a spring of pace `w`: toward the mark no more than the
/// spring can still take out of it, so it slows down into its place in one curve and never runs past.
pub fn arriving(off: f32, v: f32, w: f32) -> f32 {
    if off * v < 0.0 {
        v.clamp(-w * off.abs(), w * off.abs())
    } else {
        v
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Quint ease-out, close to CSS `cubic-bezier(0.23, 1, 0.32, 1)`.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles() {
        let mut s = Spring::springy(0.0, 0.4, 0.8);
        s.set_target(100.0);
        let mut frames = 0;
        while s.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 600, "spring never settled");
        }
        assert_eq!(s.value, 100.0);
    }

    #[test]
    fn nothing_runs_past_its_mark() {
        // (asked to bounce, thrown at its mark, sent a shorter way at full speed: it glides in and stops)
        for (damping, throw) in [(0.5, 0.0), (0.86, 0.0), (1.0, 9000.0), (1.0, -3000.0), (0.3, 40000.0)] {
            for fps in [30.0, 60.0, 144.0] {
                let mut s = Spring::new(0.0, 0.32, damping);
                s.set_target(100.0);
                s.velocity = throw;
                let (mut n, mut last) = (0, f32::MIN);
                while s.step(1.0 / fps) {
                    assert!(s.value <= 100.0, "{damping} {throw}: {}", s.value);
                    if throw >= 0.0 {
                        assert!(s.value >= last, "it turned back");
                        last = s.value;
                    }
                    n += 1;
                    assert!(n < 600);
                }
                assert_eq!(s.value, 100.0);
            }
        }
        let mut s = Spring::new(0.0, 0.32, 1.0);
        s.set_target(100.0);
        while s.value < 50.0 {
            s.step(1.0 / 60.0);
        }
        let to = s.value + 5.0;
        s.set_target(to);
        while s.step(1.0 / 60.0) {
            assert!(s.value <= to);
        }
    }

    #[test]
    fn only_the_notch_may_bounce() {
        let most = |mut s: Spring| {
            s.set_target(100.0);
            let mut most = 0.0f32;
            while s.step(1.0 / 60.0) {
                most = most.max(s.value);
            }
            most
        };
        assert!(most(Spring::springy(0.0, 0.38, 0.57)) > 105.0);
        assert!(most(Spring::new(0.0, 0.38, 0.57)) <= 100.0);
    }

    #[test]
    fn delayed_target() {
        let mut s = Spring::unit(0.0, 0.2, 1.0);
        s.set_target_delayed(1.0, 0.1);
        s.step(0.05);
        assert_eq!(s.target, 0.0);
        s.step(0.06);
        assert_eq!(s.target, 1.0);
    }

    #[test]
    fn a_dropped_target_takes_its_settings_with_it() {
        let mut s = Spring::new(0.0, 0.4, 1.0);
        s.set_target_delayed_with(100.0, 0.1, 0.33, 0.5);
        s.set_target_delayed(-10.0, 0.05);
        assert_eq!(s.pending_p, None);
        while s.step(1.0 / 60.0) {}
        assert_eq!(s.value, -10.0);
    }

    #[test]
    fn finish_lands_on_a_delayed_target() {
        let mut s = Spring::unit(0.0, 0.2, 1.0);
        s.set_target_delayed(1.0, 0.1);
        assert!(s.finish());
        assert_eq!((s.value, s.target), (1.0, 1.0));
        assert!(!s.finish());
        assert!(!s.step(0.1));
    }
}

/// How far a spring that starts one unit away from its mark still has to go `t` seconds later: 1 at
/// the start, 0 once it has settled, a little below 0 while it runs past the mark. `damping` is the
/// damping ratio (1.0 = no overshoot, lower = bouncier).
pub fn settle(t: f32, damping: f32) -> f32 {
    let t = t.max(0.0);
    let w = std::f32::consts::TAU / 0.34;
    let z = damping.clamp(0.2, 1.0);
    if z >= 0.999 {
        return (1.0 + w * t) * (-w * t).exp();
    }
    let wd = w * (1.0 - z * z).sqrt();
    (-z * w * t).exp() * ((wd * t).cos() + (z * w / wd) * (wd * t).sin())
}

/// The damping ratio for the Page spring setting (0 = no overshoot, 1 = quite bouncy).
pub fn spring_damping(strength: f32) -> f32 {
    (1.0 - 0.95 * strength.clamp(0.0, 1.0)).max(0.2)
}
