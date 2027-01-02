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

/// p632: how big a glass button gets while it is held down: it swells under the finger and lights up, as Apple's glass
/// does in macOS 27 ("interactive glass"; read off its own film: a point or so wider and taller, there in a seventh of a
/// second and gone as quickly, never past it). `side` is its shorter side. Buttons that are not glass keep their size.
pub fn glass_press(side: f32, k: f32) -> f32 {
    1.0 + (1.0 / side.max(1.0)).clamp(0.008, 0.032) * k.clamp(0.0, 1.0)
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

/// p635: how much of a small window's scroll bar shows: nothing of it until the pointer is over the list or the list moves, and nothing
/// again a moment after, as on a Mac.
#[derive(Clone, Copy, Debug, Default)]
pub struct BarShow {
    k: f32,
    stay: f32,
    over: bool,
}

impl BarShow {
    /// How long it stays after the list has moved, and how long it takes to come and to go (seconds).
    const STAY: f32 = 0.8;
    const FADE: f32 = 0.25;

    /// The pointer is over the list, or not any more. True when that is new.
    pub fn over(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.over, on) != on
    }

    /// The list moves.
    pub fn moved(&mut self) {
        self.stay = Self::STAY;
    }

    /// One frame. True while there is something to come.
    pub fn step(&mut self, dt: f32) -> bool {
        let to = if self.over || self.stay > 0.0 { 1.0 } else { 0.0 };
        self.stay = (self.stay - dt).max(0.0);
        let by = if still() { 1.0 } else { dt / Self::FADE };
        self.k += (to - self.k).clamp(-by, by);
        self.k != to || self.stay > 0.0
    }

    pub fn at(&self) -> f32 {
        self.k
    }
}

// ---- p629: what changes in place: a symbol that turns into another, a control that goes on, a name that is another one now. It used to be
// simply something else in the next picture; now the old one makes way and the new one comes up, as in Apple's own panels. Each window
// asks with its own name (`Who`), so only the window with the change draws; a window at rest keeps nothing running.

/// Whose changes they are: the window that draws them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Who {
    Bar,
    Notch,
    Dock,
}

/// Which one of its things: what it is and its number (a tile, a row).
pub type Which = (&'static str, usize);

/// Something with two looks at most at a time: what it is, what it was, and how far it is from the one to the other (0 - 1).
struct Turning<T> {
    who: Who,
    of: Which,
    is: T,
    was: Option<T>,
    k: Spring,
    at: std::time::Instant,
}

/// How far one step goes after a picture at `was`: a window that stood still begins calmly, not with a jump.
fn step_from(was: std::time::Instant) -> (std::time::Instant, f32) {
    let now = crate::pacer::now();
    let dt = now.saturating_duration_since(was).as_secs_f32();
    (now, if dt > 0.1 { 1.0 / 120.0 } else { dt })
}

impl<T: Clone + PartialEq> Turning<T> {
    fn to(&mut self, is: &T, pace: Pace) {
        if self.is != *is {
            if self.was.as_ref() == Some(is) {
                // (back again before it was there: from where it is, the other way)
                let old = std::mem::replace(&mut self.is, is.clone());
                self.was = Some(old);
                (self.k.value, self.k.velocity) = (1.0 - self.k.value, -self.k.velocity);
            } else {
                self.was = Some(std::mem::replace(&mut self.is, is.clone()));
                self.k.snap(0.0);
            }
            self.k.set_params(pace.0, pace.1);
            self.k.set_target(1.0);
        }
        let (now, dt) = step_from(self.at);
        self.at = now;
        if still() {
            self.k.finish();
        } else {
            self.k.step(dt);
        }
        if self.k.value >= 1.0 {
            self.was = None;
        }
    }
}

/// All of one kind that a thread draws.
type Turnings<T> = std::cell::RefCell<Vec<Turning<T>>>;

thread_local! {
    static SYMBOLS: Turnings<crate::gfx::Icon> = const { std::cell::RefCell::new(Vec::new()) };
    static WORDS: Turnings<String> = const { std::cell::RefCell::new(Vec::new()) };
    static VALUES: std::cell::RefCell<Vec<(Who, Which, Spring, std::time::Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn turn<T: Clone + PartialEq, R>(
    all: &mut Vec<Turning<T>>,
    who: Who,
    of: Which,
    is: impl FnOnce(Option<&T>) -> Option<T>,
    pace: Pace,
    out: impl FnOnce(&Turning<T>) -> R,
) -> R {
    let i = match all.iter().position(|e| e.who == who && e.of == of) {
        Some(i) => i,
        None => {
            // (`is` always makes one when there is none yet)
            let first = is(None).expect("a first look");
            all.push(Turning {
                who,
                of,
                is: first,
                was: None,
                k: Spring::unit(1.0, pace.0, pace.1),
                at: crate::pacer::now(),
            });
            return out(&all[all.len() - 1]);
        }
    };
    let next = is(Some(&all[i].is)).unwrap_or_else(|| all[i].is.clone());
    all[i].to(&next, pace);
    out(&all[i])
}

/// The symbol that `of` shows is `is` now: what it was (while the two change places) and how far that is (1: done). See
/// `Painter::icon_to`.
pub fn symbol(who: Who, of: Which, is: crate::gfx::Icon) -> (Option<crate::gfx::Icon>, f32) {
    SYMBOLS.with(|s| turn(&mut s.borrow_mut(), who, of, |_| Some(is), SMOOTH, |e| (e.was, e.k.value)))
}

/// The same, for a symbol that is in a list or on a page that others share its place with: only two looks of one thing turn into each
/// other (play and pause); anything else there is simply another thing.
pub fn symbol_pair(who: Who, of: Which, is: crate::gfx::Icon) -> (Option<crate::gfx::Icon>, f32) {
    SYMBOLS.with(|s| {
        let mut s = s.borrow_mut();
        // (a page that scrolls has them in ever new places)
        if s.len() > 256 {
            s.retain(|e| e.at.elapsed().as_secs_f32() < 0.25);
        }
        if let Some(e) = s.iter_mut().find(|e| e.who == who && e.of == of && !one_thing(e.is, is)) {
            (e.is, e.was) = (is, None);
            e.k.finish();
        }
        turn(&mut s, who, of, |_| Some(is), SMOOTH, |e| (e.was, e.k.value))
    })
}

/// Whether two symbols are two looks of one thing.
fn one_thing(a: crate::gfx::Icon, b: crate::gfx::Icon) -> bool {
    use crate::gfx::Icon::*;
    let pair = |x, y| (a, b) == (x, y) || (a, b) == (y, x);
    a == b
        || pair(Play, Pause)
        || pair(Play, Stop)
        || pair(Mic, Stop)
        || pair(Copy, Check)
        || pair(Volume, Mute)
        || pair(Lock, Unlock)
        || pair(Plus, Check)
}

/// The words that `of` shows are `is` now: the ones before (while they change places) and how far that is. See `Painter::text_to`.
pub fn words(who: Who, of: Which, is: &str) -> (Option<String>, f32) {
    WORDS.with(|s| {
        let next = |old: Option<&String>| (old.map(String::as_str) != Some(is)).then(|| is.to_string());
        turn(&mut s.borrow_mut(), who, of, next, SMOOTH, |e| (e.was.clone(), e.k.value))
    })
}

/// `to`, softly: where `of` is on its way there (a control going on, a line that fills). The first time it is simply there.
pub fn soft(who: Who, of: Which, to: f32, pace: Pace) -> f32 {
    VALUES.with(|s| {
        let mut all = s.borrow_mut();
        let Some(e) = all.iter_mut().find(|e| (e.0, e.1) == (who, of)) else {
            all.push((who, of, Spring::unit(to, pace.0, pace.1), crate::pacer::now()));
            return to;
        };
        let (now, dt) = step_from(e.3);
        e.3 = now;
        if e.2.target != to {
            e.2.set_params(pace.0, pace.1);
            e.2.set_target(to);
        }
        if still() {
            e.2.finish();
        } else {
            e.2.step(dt);
        }
        e.2.value
    })
}

/// `of` is at `to`, with no way there (it is held and goes with the pointer).
pub fn put(who: Who, of: Which, to: f32) -> f32 {
    VALUES.with(|s| {
        if let Some(e) = s.borrow_mut().iter_mut().find(|e| (e.0, e.1) == (who, of)) {
            e.2.snap(to);
            e.3 = crate::pacer::now();
        }
    });
    soft(who, of, to, SNAPPY)
}

/// Something of this window is still changing: it draws again.
pub fn turning(who: Who) -> bool {
    // (one that is not drawn any more does not count)
    let new = |at: &std::time::Instant| at.elapsed().as_secs_f32() < 0.25;
    SYMBOLS.with(|s| s.borrow().iter().any(|e| e.who == who && e.k.value != e.k.target && new(&e.at)))
        || WORDS.with(|s| s.borrow().iter().any(|e| e.who == who && e.k.value != e.k.target && new(&e.at)))
        || VALUES.with(|s| s.borrow().iter().any(|e| e.0 == who && e.2.value != e.2.target && new(&e.3)))
}

/// Another panel opens (or none is left): whatever it shows is simply there.
pub fn forget(who: Who) {
    SYMBOLS.with(|s| s.borrow_mut().retain(|e| e.who != who));
    WORDS.with(|s| s.borrow_mut().retain(|e| e.who != who));
    VALUES.with(|s| s.borrow_mut().retain(|e| e.0 != who));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scroll_bar_comes_and_goes() {
        let mut b = BarShow::default();
        assert!(!b.step(0.1) && b.at() == 0.0);
        // the pointer comes: it is there a moment later, and then nothing runs
        assert!(b.over(true) && !b.over(true));
        for _ in 0..20 {
            b.step(0.05);
        }
        assert!(b.at() == 1.0 && !b.step(0.05));
        // the list moved and the pointer left: it stays a moment, goes, and rests
        b.over(false);
        b.moved();
        b.step(0.1);
        assert!(b.at() == 1.0);
        for _ in 0..40 {
            b.step(0.05);
        }
        assert!(b.at() == 0.0 && !b.step(0.05));
    }

    /// p629: a symbol that turns into another is there at first, goes there without running past, and can turn back half way; at rest
    /// nothing asks for another picture.
    #[test]
    fn what_changes_in_place_makes_way_softly() {
        use crate::gfx::Icon;
        let of = ("test", 1);
        assert!(symbol(Who::Notch, of, Icon::Play) == (None, 1.0) && !turning(Who::Notch));
        let (was, k) = symbol(Who::Notch, of, Icon::Pause);
        assert!(was == Some(Icon::Play) && k < 0.2 && turning(Who::Notch) && !turning(Who::Bar));
        let wait = || std::thread::sleep(std::time::Duration::from_millis(8));
        let mut last = k;
        for _ in 0..6 {
            wait();
            let k = symbol(Who::Notch, of, Icon::Pause).1;
            assert!(k >= last && k <= 1.0);
            last = k;
        }
        // (turned round: as far from the other one as it was near this one)
        let (was, k) = symbol(Who::Notch, of, Icon::Play);
        assert!(was == Some(Icon::Pause) && (k - (1.0 - last)).abs() < 0.12, "{last} {k}");
        for _ in 0..90 {
            wait();
            symbol(Who::Notch, of, Icon::Play);
        }
        assert!(symbol(Who::Notch, of, Icon::Play) == (None, 1.0) && !turning(Who::Notch));
        // the same for a value and for words
        assert_eq!(soft(Who::Notch, of, 0.0, QUICK), 0.0);
        let k = soft(Who::Notch, of, 1.0, QUICK);
        assert!(k < 0.3 && turning(Who::Notch));
        assert_eq!(put(Who::Notch, of, 0.5), 0.5);
        assert!(!turning(Who::Notch));
        assert_eq!(words(Who::Notch, of, "Off").0, None);
        assert_eq!(words(Who::Notch, of, "On").0.as_deref(), Some("Off"));
        forget(Who::Notch);
        assert!(!turning(Who::Notch) && words(Who::Notch, of, "Off") == (None, 1.0));
        // (with Windows' "Animation effects" off it is simply the other one)
        forget(Who::Notch);
    }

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
        // p632: a glass button of Apple's Siri panel (34 here) grows by a point, and never by more than one can see
        let more = 34.0 * (glass_press(34.0, 1.0) - 1.0);
        assert!((0.9..1.1).contains(&more) && glass_press(5.0, 2.0) <= 1.0321 && glass_press(34.0, 0.0) == 1.0);
    }
}
