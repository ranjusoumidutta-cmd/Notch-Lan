//! What the tools that open for a moment share (the radial menu, the app switcher, Mission Control, the clipboard bar):
//! whether anything may move, whether the pointer has really been moved since the tool opened, and one calm spring.

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Windows' "Animation effects" are off: things fade or change at once, nothing slides, grows or glides.
pub fn still() -> bool {
    !crate::winset::animations()
}

/// Where the pointer lay when a tool opened. Windows sends a mouse move for a window that appears under a pointer nobody
/// touched: until the pointer really moves, it must not change what is chosen.
#[derive(Default)]
pub struct Rest(Option<(i32, i32)>);

impl Rest {
    pub fn here() -> Self {
        Self(cursor())
    }

    /// The pointer lies where it was when the tool opened.
    pub fn resting(&mut self) -> bool {
        let Some(at) = self.0 else { return false };
        match cursor() {
            Some(now) if (now.0 - at.0).abs() + (now.1 - at.1).abs() <= 3 => true,
            _ => {
                self.0 = None;
                false
            }
        }
    }
}

fn cursor() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt) }.ok()?;
    Some((pt.x, pt.y))
}

/// A value on a spring that never overshoots. It keeps its place and its speed when it is sent somewhere else on the way,
/// so a tool can be closed while it still opens without a jump.
#[derive(Clone, Copy, Default)]
pub struct Glide {
    pub x: f32,
    v: f32,
}

impl Glide {
    pub fn at(x: f32) -> Self {
        Self { x, v: 0.0 }
    }

    /// p617: it goes on as fast as the fingers that let it go (a second).
    pub fn push(&mut self, v: f32) {
        self.v = v;
    }

    /// p617: never past `lo` or `hi`, however hard it was pushed.
    pub fn within(&mut self, lo: f32, hi: f32) {
        if self.x < lo || self.x > hi {
            *self = Self::at(self.x.clamp(lo, hi));
        }
    }

    /// One step of `dt` seconds towards `to`, `w` its pace (22: nearly there after 0.22 s). True while it still moves.
    pub fn step(&mut self, to: f32, dt: f32, w: f32, eps: f32) -> bool {
        let d = self.x - to;
        let n = self.v + w * d;
        let e = (-w * dt).exp();
        self.x = to + (d + n * dt) * e;
        self.v = (self.v - w * n * dt) * e;
        if (self.x - to).abs() < eps && self.v.abs() < eps * w {
            *self = Self::at(to);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Glide;

    #[test]
    fn glides_without_a_jump() {
        let mut g = Glide::at(0.0);
        let mut last = 0.0;
        for _ in 0..6 {
            g.step(1.0, 0.015, 22.0, 0.002);
            assert!(g.x > last && g.x < 1.0);
            last = g.x;
        }
        // sent back on the way: it goes on from where it is
        let before = g.x;
        g.step(0.0, 0.001, 22.0, 0.002);
        assert!((g.x - before).abs() < 0.02);
        let mut n = 0;
        while g.step(0.0, 0.015, 22.0, 0.002) {
            n += 1;
            assert!(n < 60 && g.x > -0.01);
        }
        assert_eq!(g.x, 0.0);
    }
}
