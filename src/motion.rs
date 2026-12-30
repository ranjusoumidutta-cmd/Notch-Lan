//! p612: the app's one language of movement: how long things take, how a press answers, how a list scrolls and what
//! happens at its ends. Every part of the app that moves takes its numbers from here, so a menu, a panel and a card feel
//! like one thing.
//!
//! The rules (Apple's, for the desktop): a movement answers at once and is over soon; nothing runs past its mark, whatever
//! opened, closed, lit or threw it (only the notch may bounce, see `anim::Spring::springy`); what goes leaves faster than
//! it came; a movement can be turned round half way without a jump (springs do that by themselves); with Windows'
//! "Animation effects" off nothing slides or grows.

use crate::anim::{still, Spring};

/// A movement's spring: response in seconds, damping (1.0: it never runs past its mark).
pub type Pace = (f32, f32);

/// A row lighting up, a button under the pointer, a press: there before the hand has left.
pub const QUICK: Pace = (0.18, 1.0);
/// Something let go or set by hand (a switch, a dragged card finding its place).
/// (p628: an eighth quicker, and the next one, as asked: the app's movements took too long.)
pub const SNAPPY: Pace = (0.28, 1.0);
/// Menus, panels and cards coming, and things finding a new place.
pub const SMOOTH: Pace = (0.30, 1.0);
/// Whatever goes: quicker than it came.
pub const LEAVE: Pace = (0.22, 1.0);

/// How small a button gets while it is held down, for its size (its longer side): a small one gives by 6 %, a wide one by
/// a point or two in all, so every button seems pressed equally deep.
pub fn press_scale(side: f32, k: f32) -> f32 {
    1.0 - (3.0 / side.max(1.0)).clamp(0.008, 0.06) * k.clamp(0.0, 1.0)
}

/// How far a list `dim` tall gives when it is pulled `x` past its end: easily at first, then less and less, as on a Mac.
pub fn band(x: f32, dim: f32) -> f32 {
    let d = dim.max(1.0);
    x.signum() * (1.0 - 1.0 / (x.abs() * 0.55 / d + 1.0)) * d
}

/// The most a list of the notch gives past its end, whatever the wheel does.
const PULL_MOST: f32 = 90.0;
const PULL_S: f32 = 0.40;
/// The speed that takes the spring back at the end (`PULL_S`, no bounce) one point out before it turns.
const PULL_V: f32 = std::f32::consts::TAU / PULL_S * std::f32::consts::E;

/// A list that scrolls: it follows a wheel smoothly and a touchpad closely, keeps its speed from step to step, and comes to
/// rest softly at its ends. (The notch's lists give a little there and come back: `giving`.)
#[derive(Clone, Copy, Debug)]
pub struct Scroll {
    at: Spring,
    pull: Spring,
    most: f32,
    gives: bool,
}

impl Default for Scroll {
    fn default() -> Self {
        Self::new()
    }
}

impl Scroll {
    pub fn new() -> Self {
        let mut at = Spring::new(0.0, 0.24, 1.0);
        at.snap(0.0);
        Self { at, pull: Spring::new(0.0, PULL_S, 1.0), most: 0.0, gives: false }
    }

    /// A list of the notch: it gives a little at its ends.
    pub fn giving() -> Self {
        Self { gives: true, ..Self::new() }
    }

    /// Turned by `d` points (`fine`: in the small steps of a touchpad), in a list that scrolls by at most `most`.
    pub fn turn(&mut self, d: f32, fine: bool, most: f32) {
        self.most = most.max(0.0);
        self.at.set_params(if fine { 0.09 } else { 0.24 }, 1.0);
        let want = self.at.target + d;
        let to = want.clamp(0.0, self.most);
        self.at.set_target(to);
        let past = want - to;
        if past != 0.0 && self.gives && !still() {
            // (a push, not a jump: it gives from where it is and springs back by itself; a list still far from its end
            // gets there first)
            let near = 1.0 - ((self.at.value - to).abs() / 120.0).min(1.0);
            let hit = past * near * PULL_V * if fine { 0.8 } else { 0.35 };
            self.pull.velocity = (self.pull.velocity + hit).clamp(-PULL_MOST * PULL_V, PULL_MOST * PULL_V);
        }
    }

    /// p622: the same, with the time it follows in said by the list (a long one of large pictures shows every change of speed).
    pub fn turn_in(&mut self, d: f32, response: f32, most: f32) {
        self.turn(d, true, most);
        self.at.set_params(response, 1.0);
    }

    /// Scroll to `to` (a row that must be seen).
    pub fn go(&mut self, to: f32, most: f32) {
        self.most = most.max(0.0);
        self.at.set_params(0.24, 1.0);
        self.at.set_target(to.clamp(0.0, self.most));
    }

    /// Straight to `to`, with no movement.
    pub fn jump(&mut self, to: f32) {
        self.at.snap(to.max(0.0));
        self.pull.snap(0.0);
    }

    /// The list has another length now.
    pub fn fit(&mut self, most: f32) {
        self.most = most.max(0.0);
        if self.at.target > self.most {
            self.at.set_target(self.most);
        }
    }

    /// Where it is going.
    pub fn to(&self) -> f32 {
        self.at.target
    }

    /// Where a list `dim` tall is drawn now (one that gives: past its ends for a moment).
    pub fn at(&self, dim: f32) -> f32 {
        self.at.value + band(self.pull.value, dim)
    }

    /// It stands still.
    pub fn rests(&self) -> bool {
        self.at.value == self.at.target && self.pull.value == 0.0
    }

    /// One frame. True while it moves.
    pub fn step(&mut self, dt: f32) -> bool {
        if still() {
            return self.at.finish() | self.pull.finish();
        }
        self.at.step(dt) | self.pull.step(dt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(s: &mut Scroll) -> f32 {
        let mut far = 0.0f32;
        for _ in 0..240 {
            s.step(1.0 / 60.0);
            far = far.max(s.at(300.0));
        }
        assert!(s.rests());
        far
    }

    #[test]
    fn scrolls_and_stops_where_it_should() {
        let mut s = Scroll::new();
        s.turn(50.0, false, 200.0);
        s.turn(50.0, false, 200.0);
        let far = settle(&mut s);
        assert_eq!(s.at(300.0), 100.0);
        assert!(far <= 100.5, "ran past: {far}");
    }

    #[test]
    fn stops_at_its_ends() {
        let mut s = Scroll::new();
        for _ in 0..4 {
            s.turn(500.0, false, 200.0);
            s.step(1.0 / 60.0);
        }
        assert!(settle(&mut s) <= 200.0);
        for _ in 0..200 {
            s.turn(-30.0, true, 200.0);
            s.step(1.0 / 60.0);
            assert!(s.at(300.0) >= 0.0 && s.at(300.0) <= 200.0);
        }
    }

    #[test]
    fn the_notch_s_lists_give_at_the_end_and_come_back() {
        let mut s = Scroll::giving();
        s.turn(500.0, false, 200.0);
        settle(&mut s);
        for _ in 0..3 {
            let was = s.at(300.0);
            s.turn(100.0, false, 200.0);
            assert_eq!(s.at(300.0), was, "no jump");
            s.step(1.0 / 60.0);
        }
        let far = settle(&mut s);
        assert!(far > 210.0 && far < 200.0 + PULL_MOST, "{far}");
        assert_eq!(s.at(300.0), 200.0);
        s.turn(-1000.0, false, 200.0);
        settle(&mut s);
        assert_eq!(s.at(300.0), 0.0);
    }

    #[test]
    fn a_shorter_list_pulls_it_in() {
        let mut s = Scroll::new();
        s.turn(150.0, true, 200.0);
        settle(&mut s);
        s.fit(80.0);
        settle(&mut s);
        assert_eq!(s.at(300.0), 80.0);
    }

    #[test]
    fn the_band_gives_less_and_less() {
        assert!(band(20.0, 300.0) - band(10.0, 300.0) < band(10.0, 300.0));
        assert_eq!(band(-30.0, 300.0), -band(30.0, 300.0));
        assert!(band(1e6, 300.0) <= 300.0);
    }

    #[test]
    fn a_press_is_as_deep_on_every_button() {
        assert!(press_scale(28.0, 1.0) >= 0.93 && press_scale(300.0, 1.0) >= 0.98);
        assert_eq!(press_scale(100.0, 0.0), 1.0);
    }
}
