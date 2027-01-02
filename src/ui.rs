//! Tiny immediate-mode UI layer on top of `Painter`.
//!
//! Modules describe their UI every frame; interaction is resolved against
//! the input snapshot (hover position, press and click positions).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use crate::bus::Bus;
use crate::config::Config;
use crate::gfx::{Align, Icon, ImageData, Painter, TextStyle};
use crate::modules::Effects;
use crate::motion::{self, Scroll};
use crate::util::{palette, Color, Rect};

#[derive(Default, Clone, Debug)]
pub struct Input {
    /// Cursor position (logical, window-relative) when over the notch.
    pub mouse: Option<(f32, f32)>,
    /// Press position while the left button is held.
    pub down: Option<(f32, f32)>,
    /// Completed click this frame: (press, release).
    pub click: Option<((f32, f32), (f32, f32))>,
    pub right_click: Option<(f32, f32)>,
    /// Wheel notches this frame (positive = up).
    pub wheel: f32,
    /// Sideways wheel / touchpad swipe this frame (positive = right).
    pub hwheel: f32,
}

#[allow(dead_code)] // fields are for modules to use
pub struct Ui<'p, 'a> {
    pub p: &'p mut Painter<'a>,
    pub input: &'p Input,
    pub fx: &'p mut Effects,
    pub cfg: &'p Config,
    pub bus: &'p Bus,
    pub now: Instant,
    /// Current accent color (album art driven or configured).
    pub accent: Color,
    /// Set when the cursor is over something interactive.
    pub hot: bool,
    /// Interaction is disabled while content is fading (prevents misclicks).
    pub interactive: bool,
}

thread_local! {
    /// Set when something on the open page used the wheel this frame (a list that scrolls).
    static WHEEL_TAKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Did a part of the page use the wheel this frame?
pub fn wheel_taken() -> bool {
    WHEEL_TAKEN.with(|t| t.get())
}

pub fn reset_wheel_taken() {
    WHEEL_TAKEN.with(|t| t.set(false));
}

// -- a window that draws with this layer (Settings): its keyboard stops, reduced motion, and when it draws next ------
// All of it is off (and costs one comparison) while anything else draws.

/// What a keyboard stop is: something to press, a box to type in, a slider (its place, 0 - 1) or a choice of a few
/// (how many there are, and which is chosen).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum StopKind {
    Press,
    Text,
    Slide(f32),
    Pick(usize, Option<usize>),
}

/// A control the keyboard can reach: where it answers the pointer, and the shape its focus ring goes round.
#[derive(Clone, Copy, Debug)]
pub struct Stop {
    pub r: Rect,
    pub ring: Rect,
    pub radius: f32,
    pub kind: StopKind,
}

thread_local! {
    static STOPS: RefCell<Option<Vec<Stop>>> = const { RefCell::new(None) };
    static STILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Milliseconds until the window wants its next drawing (None: this window does not keep such a clock).
    static WAKE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Start gathering the controls that are drawn (see `stops_take`).
pub fn stops_begin() {
    STOPS.with(|s| *s.borrow_mut() = Some(Vec::new()));
}

/// The controls drawn since `stops_begin`, or since this was last asked. `more`: go on gathering.
pub fn stops_take(more: bool) -> Vec<Stop> {
    STOPS.with(|s| std::mem::replace(&mut *s.borrow_mut(), more.then(Vec::new))).unwrap_or_default()
}

/// A control is at `r`. `Ui::clicked` calls it for everything that can be clicked; a control that is more than
/// something to press says so just before that.
pub fn stop(r: Rect, radius: f32, kind: StopKind) {
    STOPS.with(|s| {
        let mut s = s.borrow_mut();
        let Some(v) = s.as_mut() else { return };
        if r.x < -10_000.0 || r.w < 1.0 {
            return;
        }
        let within = |a: Rect, b: Rect| {
            a.x >= b.x - 0.5 && a.y >= b.y - 0.5 && a.right() <= b.right() + 0.5 && a.bottom() <= b.bottom() + 0.5
        };
        if let Some(l) = v.last_mut() {
            // (part of the control just named, or the same one again)
            if within(r, l.r) {
                return;
            }
            // (its own, larger, clickable area)
            let centred = (l.r.cx() - r.cx()).abs() < 1.0 && (l.r.cy() - r.cy()).abs() < 1.0;
            if kind == StopKind::Press && (l.kind != StopKind::Press || centred) && within(l.r, r) {
                l.r = r;
                return;
            }
        }
        v.push(Stop { r, ring: r, radius, kind });
    });
}

/// Nothing glides or springs while this is on (Windows' animation effects are off, in the window being drawn).
pub fn set_still(on: bool) {
    STILL.with(|s| s.set(on));
}

pub fn still() -> bool {
    STILL.with(|s| s.get())
}

/// The window being drawn can wait for a set time and then draw once (a caret, a message that goes away).
pub fn wakes_begin() {
    WAKE.with(|w| w.set(Some(u32::MAX)));
}

/// How long the window may wait before it draws again (None: until something happens).
pub fn wakes_take() -> Option<u32> {
    WAKE.with(|w| w.replace(None)).filter(|&ms| ms < u32::MAX)
}

/// Draw again in `ms`. False when the window being drawn keeps no such clock.
pub fn wake_in(ms: u32) -> bool {
    WAKE.with(|w| match w.get() {
        Some(t) => {
            w.set(Some(t.min(ms.max(10))));
            true
        }
        None => false,
    })
}

thread_local! {
    /// Values that are gliding towards a target (see `Ui::glide`): key → (shown, last touched).
    /// (p612: where it is, when that was, and where it was going when the page was last drawn for real)
    static GLIDE: RefCell<HashMap<u64, (f32, Instant, f32)>> = RefCell::new(HashMap::new());
    /// Flip clock digits: slot → (digit shown, previous digit, when it changed, last drawn).
    static FLIP: RefCell<HashMap<u32, (u8, u8, Instant, Instant)>> = RefCell::new(HashMap::new());
    /// Rolling numbers (see `Ui::roll_number`): key → (shown, previous, when it changed, last drawn).
    static ROLL: RefCell<HashMap<u64, (String, String, Instant, Instant, Vec<Instant>)>> = RefCell::new(HashMap::new());
    /// Presses that are glowing from within (see `Ui::glow`): a handful at most, empty when idle.
    static GLOWS: RefCell<Vec<Glow>> = const { RefCell::new(Vec::new()) };
}

/// One press of the Alcove "glow from within": a soft light that starts where the pointer went down,
/// spreads over the control while held and eases away after the release.
struct Glow {
    key: u64,
    x: f32,
    y: f32,
    t0: Instant,
    /// When the button went up (a tap on a quick click: just after the light has come up).
    rel: Option<Instant>,
    /// Last frame the control was drawn, so a glow whose control left the screen is dropped.
    seen: Instant,
}

/// Seconds for the light to come up, and for it to ease away after the release.
const GLOW_RAMP: f32 = 0.14;
const GLOW_FADE: f32 = 0.6;
/// Seconds for the light to spread out to its full size.
const GLOW_SPREAD: f32 = 0.7;

static GLOW_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// The glow's strength (0 - 1) as `f32` bits; 0.5 to begin with.
static GLOW_AMT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F00_0000);

/// Applies `[glass] glow` and `glow_amount`. Called when the settings load or change.
pub fn set_glow(on: bool, amount: f32) {
    GLOW_ON.store(on, std::sync::atomic::Ordering::Relaxed);
    GLOW_AMT.store(amount.clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

impl Glow {
    /// How lit it is now (0 - 1), or None once it has faded out.
    fn level(&self, now: Instant) -> Option<f32> {
        let up = |s: f32| {
            let u = (s / GLOW_RAMP).min(1.0);
            u * (2.0 - u)
        };
        match self.rel {
            None => Some(up(now.saturating_duration_since(self.t0).as_secs_f32())),
            Some(rel) => {
                let held = up(rel.saturating_duration_since(self.t0).as_secs_f32());
                let u = now.saturating_duration_since(rel).as_secs_f32() / GLOW_FADE;
                (u < 1.0).then(|| held * (1.0 - u) * (1.0 - u))
            }
        }
    }
}

/// An instant safely in the past (never underflows right after boot).
pub fn long_ago(now: Instant) -> Instant {
    now.checked_sub(std::time::Duration::from_secs(60)).unwrap_or(now)
}

/// When a digit that changes now starts to turn: with Windows' animation effects off it is there at once.
fn roll_start(now: Instant) -> Instant {
    if crate::anim::still() {
        long_ago(now)
    } else {
        now
    }
}

/// How long one flip takes (seconds): slow enough to read, quick enough to keep up.
const FLIP_SECS: f32 = 0.6;

/// How long one rolling digit takes (seconds).
const ROLL_SECS: f32 = 0.34;
/// How long a rolling readout (volume, brightness, battery) takes to change its digits.
const NUM_ROLL_SECS: f32 = 0.22;
/// A rolling readout stays small and grey this long after its last change ...
const NUM_HOLD: f32 = 0.12;
/// ... then takes this long to grow back to full size and white.
const NUM_BACK: f32 = 0.16;
/// How big a changing digit is next to a resting one.
const NUM_SMALL: f32 = 0.86;
/// How bright a changing digit is (it keeps its white, only fainter).
const NUM_DIM: f32 = 0.5;

const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

thread_local! {
    /// Springs (see `Ui::spring`): key -> (value, velocity, last touched).
    static SPRING: RefCell<HashMap<u64, (f32, f32, Instant, f32)>> = RefCell::new(HashMap::new());
}

/// p612: a light under the pointer, and a press: there at once, gone softly.
const LIGHT_UP: f32 = 0.035;
const LIGHT_OUT: f32 = 0.11;
const PRESS_UP: f32 = 0.022;
const PRESS_OUT: f32 = 0.085;
/// p612: not drawn for longer than this: whatever moves next starts from rest, its first step one frame long (it was
/// three: the first frame of a movement jumped).
const REST_GAP: f32 = 0.12;

/// How long the step since `at` is for something that moves now.
fn step_since(at: Instant, now: Instant, most: f32) -> f32 {
    let dt = now.saturating_duration_since(at).as_secs_f32();
    if dt > REST_GAP {
        1.0 / 60.0
    } else {
        dt.min(most)
    }
}

thread_local! {
    /// p612: the lists that scroll (see `Ui::scrolled`): how each moves, what it was drawn at, and when.
    static SCROLLS: RefCell<HashMap<u64, (Scroll, f32, Instant)>> = RefCell::new(HashMap::new());
    /// The frame in which a list last moved: what comes under the pointer then is lit straight away.
    static LIST_MOVED: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Overall look: 3 = nothing, 5 = alcove, 7 = droppy (p636), 6 = tuna (the default; the other numbers are the retired looks).
static LOOK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(6);

/// Applies `[appearance] look`. Called when the settings load or change.
pub fn set_look(name: &str) {
    let v = match name.trim().to_ascii_lowercase().as_str() {
        "nothing" => 3,
        "alcove" => 5,
        "droppy" => 7,
        // tuna, and the retired beams, calm, minimal and bloom
        _ => 6,
    };
    LOOK.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// True in the Nothing look: monochrome, dot-matrix "glyph" lights with a single red accent.
pub fn look_nothing() -> bool {
    LOOK.load(std::sync::atomic::Ordering::Relaxed) == 3
}

/// True where Bloom's soft capsule gauges are drawn (only Alcove: Tuna has gauges of its own).
pub fn look_bloom() -> bool {
    matches!(LOOK.load(std::sync::atomic::Ordering::Relaxed), 4 | 5)
}

/// True in the Alcove look: Bloom's capsule gauges inside Alcove's island layouts.
pub fn look_alcove() -> bool {
    LOOK.load(std::sync::atomic::Ordering::Relaxed) == 5
}

/// p636: True in the Droppy look: a black island that melts into glass toward its foot, with a pill of pages under it. Drawn from
/// scratch in `droppy/`, after what its films show; it shares no layout with the other three.
pub fn look_droppy() -> bool {
    LOOK.load(std::sync::atomic::Ordering::Relaxed) == 7
}

/// True where the liquid glass edge is drawn (Alcove and Tuna).
pub fn look_glass() -> bool {
    matches!(LOOK.load(std::sync::atomic::Ordering::Relaxed), 5 | 6)
}

/// The accent of the Bloom layouts: iOS blue, or a lighter launcher blue in Tuna.
pub fn bloom_blue() -> Color {
    if look_tuna() {
        Color::hex(0x6FA8E8)
    } else {
        BLOOM_BLUE
    }
}

/// True in the Tuna look: its own layout (a row of glass boxes over a floating glass panel) and its own gauges
/// (glowing liquid in glass tubes), dressed like the launcher (deep blue for whatever is chosen).
pub fn look_tuna() -> bool {
    LOOK.load(std::sync::atomic::Ordering::Relaxed) == 6
}

/// The fill of whatever is chosen in the Tuna look (the launcher's blue).
pub fn tuna_sel() -> Color {
    Color::hex(0x15334B).with_a(0.92)
}

/// The edge of whatever is chosen in the Tuna look.
pub fn tuna_rim() -> Color {
    Color::hex(0x5C8FC7).with_a(0.85)
}

/// The blue liquid of the Tuna gauges.
pub const TUNA_BLUE: Color = Color::hex(0x4DA3FF);

/// Monochrome icons (`[appearance] mono_icons`): any coloured icon is drawn white.
static MONO_ICONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_mono_icons(on: bool) {
    MONO_ICONS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// p569: how lit a text caret is `t` seconds after its text last changed: Apple's caret, measured from the macOS 27
/// video frame by frame (lit for 0.6 s, out over 0.1 s, off for 0.17 s, back in over 0.13 s, once a second).
pub fn caret_level(t: f32) -> f32 {
    let p = t.max(0.0).rem_euclid(1.0);
    let s = |x: f32| x * x * (3.0 - 2.0 * x);
    if p < 0.60 {
        1.0
    } else if p < 0.70 {
        1.0 - s((p - 0.60) / 0.10)
    } else if p < 0.87 {
        0.0
    } else {
        s((p - 0.87) / 0.13)
    }
}

/// p569: milliseconds until the caret's light next changes (`t` as in `caret_level`): a frame every 33 ms while it
/// fades, otherwise nothing until its next fade.
pub fn caret_wait_ms(t: f32) -> u32 {
    let p = t.max(0.0).rem_euclid(1.0);
    let wait = if p < 0.60 {
        0.60 - p
    } else if p < 0.70 {
        0.033
    } else if p < 0.87 {
        0.87 - p
    } else {
        0.033
    };
    ((wait * 1000.0).ceil() as u32 + 1).clamp(10, 1000)
}

thread_local! {
    /// p569: each caret's text (as a hash) and when it last changed, by who draws it.
    static CARETS: RefCell<Vec<(u32, u64, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// p569: seconds since the text by caret `who` last changed (or since `caret_restart`), so the caret stays lit
/// while typing and only then starts to fade.
pub fn caret_clock(who: u32, text: &str) -> f32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    h ^= text.len() as u64;
    CARETS.with(|c| {
        let mut c = c.borrow_mut();
        match c.iter_mut().find(|e| e.0 == who) {
            Some(e) => {
                if e.1 != h {
                    e.1 = h;
                    e.2 = Instant::now();
                }
                e.2.elapsed().as_secs_f32()
            }
            None => {
                c.push((who, h, Instant::now()));
                0.0
            }
        }
    })
}

/// p569: the caret of `who` starts lit again (its box was opened).
pub fn caret_restart(who: u32) {
    CARETS.with(|c| {
        if let Some(e) = c.borrow_mut().iter_mut().find(|e| e.0 == who) {
            e.2 = Instant::now();
        }
    });
}

pub fn mono_icons() -> bool {
    MONO_ICONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Dynamic Island mode (`[appearance] island`): the body floats and has no ears.
static ISLAND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_island(on: bool) {
    ISLAND.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn island() -> bool {
    ISLAND.load(std::sync::atomic::Ordering::Relaxed)
}

/// The accent of the Bloom look (iOS blue).
pub const BLOOM_BLUE: Color = Color::hex(0x0A84FF);

/// The one accent colour of the Nothing look.
pub const NOTHING_RED: Color = Color::hex(0xD71921);

/// Stable key for a value that should glide, e.g. `gkey("cpu", 0)`.
pub fn gkey(tag: &str, i: usize) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tag.hash(&mut h);
    i.hash(&mut h);
    h.finish()
}

pub fn rect_key(r: Rect, tag: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tag.hash(&mut h);
    (r.x.round() as i32, r.y.round() as i32, r.w.round() as i32).hash(&mut h);
    h.finish()
}

thread_local! {
    static SECOND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p612: while this lives, what is drawn is a second drawing of something on the screen (the soft strip along the bottom
/// of the open notch, a picture of a page). It is drawn without the pointer, and used to put out every light and let go
/// of every held slider of the real page in each frame: hover and press never showed there. Now lights, glides and
/// springs go on to where the real page last sent them.
pub struct SecondDrawing(bool);

impl SecondDrawing {
    pub fn begin() -> Self {
        Self(SECOND.with(|s| s.replace(true)))
    }
}

impl Drop for SecondDrawing {
    fn drop(&mut self) {
        let was = self.0;
        SECOND.with(|s| s.set(was));
    }
}

thread_local! {
    static SHOWING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// p612: the notch opened, or another page came: the lists on it start as they are (see `widgets::Rows`).
pub fn page_shown() {
    motion::forget(motion::Who::Notch);
    SHOWING.with(|s| s.set(s.get().wrapping_add(1)));
}

/// Which showing of a page this is: as long as it stays the same, the page has been on screen all along.
pub fn showing() -> u32 {
    SHOWING.with(|s| s.get())
}

fn second_drawing() -> bool {
    SECOND.with(|s| s.get())
}

/// Drawn a moment ago: the real page is there too.
fn lately(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at).as_secs_f32() < 0.25
}

/// Beam style: false = blue with a hint of white, true = white with a hint of blue.
static WHITE_BEAMS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Applies `[appearance] white_beams`. Called when the settings load or change.
pub fn set_white_beams(on: bool) {
    WHITE_BEAMS.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn white_beams() -> bool {
    WHITE_BEAMS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Every lit beam in the app has this colour (the callers' colours only carry opacity).
/// Bloom gauges are white; a colour that carries meaning (a warning red, a charging green) tints them.
fn bloom_tint(c: Color) -> Color {
    let a = c.a.clamp(0.0, 1.0);
    let sat = (c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b)).clamp(0.0, 1.0);
    Color::white(0.97).lerp(c, (sat * 0.8).min(0.75)).with_a(a)
}

fn themed(c: Color) -> Color {
    let base = if white_beams() { Color::hex(0xF4F8FF) } else { palette::BLUE };
    base.with_a(c.a)
}

/// Leading edge of a beam: light blue in the blue style, a soft blue touch in the white one.
pub fn beam_lead() -> Color {
    if white_beams() {
        Color::hex(0x5BAEFF)
    } else {
        Color::hex(0x8CC8FF)
    }
}

/// Colour of a tick that is not lit.
const TICK_DIM: Color = Color::white(0.16);

#[derive(Clone, Copy)]
pub struct ButtonStyle {
    pub fg: Color,
    pub bg: Color,
    pub hover_bg: Color,
    pub radius: f32,
    pub icon_scale: f32,
}

impl Default for ButtonStyle {
    fn default() -> Self {
        Self { fg: palette::TEXT, bg: Color::white(0.0), hover_bg: Color::white(0.12), radius: 999.0, icon_scale: 0.62 }
    }
}

#[allow(dead_code)]
impl ButtonStyle {
    /// White capsule with dark text: the "active" / primary look.
    pub fn inverted() -> Self {
        Self { fg: palette::INK, bg: Color::white(0.95), hover_bg: Color::white(1.0), ..Default::default() }
    }
    pub fn filled(bg: Color) -> Self {
        Self { bg, hover_bg: bg.lerp(Color::white(1.0), 0.15).with_a(bg.a.max(0.2)), ..Default::default() }
    }
    pub fn fg(mut self, c: Color) -> Self {
        self.fg = c;
        self
    }
    pub fn scale(mut self, s: f32) -> Self {
        self.icon_scale = s;
        self
    }
    pub fn radius(mut self, r: f32) -> Self {
        self.radius = r;
        self
    }
}

#[allow(dead_code)]
impl<'p, 'a> Ui<'p, 'a> {
    pub fn hovered(&self, r: Rect) -> bool {
        self.interactive && self.input.mouse.is_some_and(|(x, y)| r.contains(x, y))
    }

    pub fn pressed(&self, r: Rect) -> bool {
        self.interactive
            && self.input.down.is_some_and(|(x, y)| r.contains(x, y))
            && self.input.mouse.is_some_and(|(x, y)| r.contains(x, y))
    }

    pub fn clicked(&mut self, r: Rect) -> bool {
        stop(r, 8.0, StopKind::Press);
        if !self.interactive {
            return false;
        }
        let hit = self.input.click.is_some_and(|((px, py), (ux, uy))| r.contains(px, py) && r.contains(ux, uy));
        if hit {
            self.fx.redraw = true;
            self.fx.nudge = true;
        }
        hit
    }

    /// Click position inside `r` as a 0..1 fraction of its width.
    pub fn clicked_at(&mut self, r: Rect) -> Option<f32> {
        if self.clicked(r) {
            self.input.click.map(|(_, (ux, _))| ((ux - r.x) / r.w).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    pub fn right_clicked(&self, r: Rect) -> bool {
        self.interactive && self.input.right_click.is_some_and(|(x, y)| r.contains(x, y))
    }

    pub fn wheel(&self, r: Rect) -> f32 {
        if self.hovered(r) {
            let w = self.input.wheel;
            if w != 0.0 {
                WHEEL_TAKEN.with(|t| t.set(true));
            }
            w
        } else {
            0.0
        }
    }

    pub fn animate(&mut self) {
        self.fx.animate = true;
    }

    /// Alcove's "glow from within": a soft light that starts at the pointer when `r` is pressed, spreads
    /// over the control and eases away about a third of a second after the release. Call it right after
    /// the control's background is drawn (`radius` is that background's corner radius). Costs a couple of
    /// comparisons when nothing is pressed and asks for frames only while the light is changing.
    pub fn glow(&mut self, r: Rect, radius: f32) {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.interactive || !look_alcove() || !GLOW_ON.load(Relaxed) {
            return;
        }
        let held = self.pressed(r);
        let tap = self.input.click.filter(|&((px, py), (ux, uy))| r.contains(px, py) && r.contains(ux, uy));
        let start = if held { self.input.down } else { tap.map(|(p, _)| p) };
        if start.is_none() && GLOWS.with(|g| g.borrow().is_empty()) {
            return;
        }
        let key = rect_key(r, "glow");
        let now = self.now;
        let amt = f32::from_bits(GLOW_AMT.load(Relaxed));
        // (x, y, level, seconds since the press began, still changing)
        let live = GLOWS.with(|g| {
            let mut g = g.borrow_mut();
            g.retain(|e| e.key == key || now.saturating_duration_since(e.seen).as_secs_f32() < 0.6);
            let fresh = |(x, y): (f32, f32), rel: Option<Instant>| Glow { key, x, y, t0: now, rel, seen: now };
            let tap_rel = Some(now + std::time::Duration::from_secs_f32(GLOW_RAMP));
            match g.iter().position(|e| e.key == key) {
                Some(i) => {
                    let e = &mut g[i];
                    e.seen = now;
                    if e.rel.is_none() {
                        if !held {
                            e.rel = Some(now);
                        }
                    } else if let Some(p) = start {
                        // pressed again while the last light was still fading
                        *e = fresh(p, if held { None } else { tap_rel });
                    }
                }
                None => {
                    if let Some(p) = start {
                        if g.len() >= 6 {
                            g.remove(0);
                        }
                        g.push(fresh(p, if held { None } else { tap_rel }));
                    }
                }
            }
            let i = g.iter().position(|e| e.key == key)?;
            let Some(level) = g[i].level(now) else {
                g.swap_remove(i);
                return None;
            };
            let e = &g[i];
            let age = now.saturating_duration_since(e.t0).as_secs_f32();
            Some((e.x, e.y, level, age, e.rel.is_some() || age < GLOW_SPREAD))
        });
        let Some((x, y, level, age, changing)) = live else { return };
        let a = amt * level;
        if a > 0.002 {
            // a small light that opens slowly from the pointer, easing out, and is dimmer the further
            // from the pointer it is, down to nothing at its edge
            let s = (age / GLOW_SPREAD).min(1.0);
            let ease = 1.0 - (1.0 - s) * (1.0 - s) * (1.0 - s);
            let reach = (r.h.min(r.w) * 1.1 + r.w.max(r.h) * 0.2).clamp(28.0, 90.0);
            // (p625: added to what it lies on, in its colour, not painted over it)
            self.p.glow_rounded(r, radius, x, y, reach * (0.3 + 0.7 * ease), 0.36 * a, 0.0);
        }
        if changing {
            self.fx.animate = true;
        }
    }

    /// Like `animate`, for slow, gentle motion: drawn at about 30 frames a second.
    pub fn animate_slow(&mut self) {
        self.fx.animate_slow = true;
    }

    // -- widgets --------------------------------------------------------------

    /// Eased hover and press amounts (0..1) for a control, so highlights fade and presses settle
    /// instead of snapping. Also marks the pointer as over something clickable.
    /// p612: both answer at once (a press in the frame it comes) and go softly; a tap too quick for a frame of its own
    /// is still seen; while something else is held the pointer lights nothing it passes.
    pub fn touch(&mut self, r: Rect, tag: &str) -> (f32, f32) {
        let free = self.input.down.is_none_or(|(x, y)| r.contains(x, y));
        let (hover, pressed) = (self.hovered(r) && free, self.pressed(r));
        if hover {
            self.hot = true;
        }
        let key = rect_key(r, tag);
        let h = self.light(key, hover);
        (h, self.press_light(r, key ^ 0x9e37, pressed))
    }

    /// p612: how far down (0..1) something at `r` is, under a key of its own (it may move while it is held).
    pub fn press(&mut self, r: Rect, key: u64) -> f32 {
        let pressed = self.pressed(r);
        self.press_light(r, key, pressed)
    }

    /// p612: a light (0..1) that comes up at once and goes out softly.
    pub fn light(&mut self, key: u64, on: bool) -> f32 {
        let from = if LIST_MOVED.with(|l| l.get()) == Some(self.now) { 1.0 } else { 0.0 };
        self.lit(key, on, from, LIGHT_UP, LIGHT_OUT)
    }

    /// A light that is kept only while it is not dark (`from`: where a new one starts), so a long list costs nothing.
    fn lit(&mut self, key: u64, on: bool, from: f32, up: f32, out: f32) -> f32 {
        let now = self.now;
        if second_drawing() {
            return GLIDE.with(|m| m.borrow().get(&key).filter(|e| lately(e.1, now)).map_or(0.0, |e| e.0));
        }
        let fresh = GLIDE.with(|m| !m.borrow().contains_key(&key));
        if fresh && !on {
            return 0.0;
        }
        if fresh {
            // (one frame old already: it shows in this very frame)
            let at = now.checked_sub(std::time::Duration::from_millis(16)).unwrap_or(now);
            GLIDE.with(|m| m.borrow_mut().insert(key, (from, at, on as u8 as f32)));
        }
        let v = self.glide_in(key, on as u8 as f32, if on { up } else { out });
        if !on && v == 0.0 {
            GLIDE.with(|m| m.borrow_mut().remove(&key));
        }
        v
    }

    /// How far down a button at `r` is.
    fn press_light(&mut self, r: Rect, key: u64, pressed: bool) -> f32 {
        let tapped = self.interactive
            && !pressed
            && self.input.click.is_some_and(|((px, py), (ux, uy))| r.contains(px, py) && r.contains(ux, uy));
        if tapped && !still() && !crate::anim::still() {
            self.glide_set(key, 1.0);
            self.fx.animate = true;
            return 1.0;
        }
        self.lit(key, pressed, 0.0, PRESS_UP, PRESS_OUT)
    }

    /// p612: what is drawn next gives as one piece, as a button `p` down (0..1) at `r` does; hand the answer to `press_end`.
    pub fn press_begin(&mut self, r: Rect, p: f32) -> Option<windows_numerics::Matrix3x2> {
        (p > 0.004).then(|| self.p.push_scale(motion::press_scale(r.w.max(r.h), p), r.cx(), r.cy()))
    }

    pub fn press_end(&mut self, was: Option<windows_numerics::Matrix3x2>) {
        if let Some(m) = was {
            self.p.pop_local(m);
        }
    }

    /// p612: the pointer took hold of `r` and has not let go, wherever it has gone since: how far along `r` it is
    /// (0..1). For anything that is dragged along a line.
    pub fn drag_along(&self, r: Rect, hold: Rect) -> Option<f32> {
        if !self.interactive || !self.input.down.is_some_and(|(x, y)| hold.contains(x, y)) {
            return None;
        }
        self.input.mouse.map(|(x, _)| ((x - r.x) / r.w.max(1.0)).clamp(0.0, 1.0))
    }

    /// p612: a list `dim` long on the screen that can scroll by `most`, turned by `d` points this frame: where it is
    /// drawn now (a little past its ends while it gives). `off` is what the caller keeps: set it to send the list
    /// there. All lists scroll alike (`motion::Scroll`): a wheel smoothly, a touchpad under the fingers.
    pub fn scrolled(&mut self, key: u64, off: &mut f32, d: f32, most: f32, dim: f32) -> f32 {
        let (now, w) = (self.now, self.input.wheel + self.input.hwheel);
        let fine = (w - w.round()).abs() > 0.001;
        let most = most.max(0.0);
        let (at, to, moving) = SCROLLS.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() > 64 {
                m.retain(|_, e| now.saturating_duration_since(e.2).as_secs() < 60);
            }
            let e = m.entry(key).or_insert_with(|| {
                let mut s = Scroll::giving();
                s.jump(off.clamp(0.0, most));
                (s, *off, now)
            });
            if now.saturating_duration_since(e.2).as_secs_f32() > 0.5 && e.1 != *off {
                // (it was out of sight and has been sent somewhere else since)
                e.0.jump(off.clamp(0.0, most));
            } else if e.1 != *off {
                e.0.go(*off, most);
            }
            e.0.fit(most);
            if d != 0.0 && most > 0.0 {
                e.0.turn(d, fine, most);
            }
            if still() {
                e.0.jump(e.0.to());
            }
            let moving = e.0.step(step_since(e.2, now, 0.05)) && !e.0.rests();
            e.2 = now;
            e.1 = e.0.to();
            (e.0.at(dim), e.1, moving)
        });
        *off = to;
        if moving {
            self.fx.animate = true;
            LIST_MOVED.with(|l| l.set(Some(now)));
        }
        at
    }

    /// p612: rows are on their way to another place: more frames, and the one under the pointer is lit straight away.
    pub fn list_moves(&mut self) {
        self.fx.animate = true;
        let now = self.now;
        LIST_MOVED.with(|l| l.set(Some(now)));
    }

    /// Put the list `key` straight at `to` (its scroll bar is being dragged).
    pub fn scroll_set(&mut self, key: u64, to: f32) {
        let now = self.now;
        SCROLLS.with(|m| {
            if let Some(e) = m.borrow_mut().get_mut(&key) {
                e.0.jump(to);
                e.1 = to;
                e.2 = now;
            }
        });
    }

    /// The sideways wheel (or a two-finger swipe) over `r`; nothing else gets it then.
    pub fn hwheel(&self, r: Rect) -> f32 {
        if !self.hovered(r) || self.input.hwheel == 0.0 {
            return 0.0;
        }
        WHEEL_TAKEN.with(|t| t.set(true));
        self.input.hwheel
    }

    /// p629: a symbol at `r` under a key of its own: play turns into pause and back (they changed from one picture to the next).
    pub fn icon_turning(&mut self, key: u64, icon: Icon, r: Rect, c: Color) {
        if second_drawing() {
            return self.p.icon(icon, r, c);
        }
        let (was, k) = motion::symbol_pair(motion::Who::Notch, ("icon", key as usize), icon);
        self.fx.animate |= was.is_some();
        self.p.icon_to(was, icon, k, r, c);
    }

    /// p629: words at `r` under a key of their own: another state's come up as the last one's go.
    pub fn text_turning(&mut self, key: u64, s: &str, r: Rect, st: &TextStyle) {
        if second_drawing() {
            return self.p.text(s, r, st);
        }
        let (was, k) = motion::words(motion::Who::Notch, ("words", key as usize), s);
        self.fx.animate |= was.is_some();
        self.p.text_to(was.as_deref(), s, k, r, st);
    }

    /// Round icon button. Returns true when clicked.
    pub fn icon_button(&mut self, r: Rect, icon: Icon, style: ButtonStyle) -> bool {
        let (h, p) = self.touch(r, "icon-button");
        let bg = style.bg.lerp(style.hover_bg, h);
        // (p612: button and glyph give together, as deep as every other button)
        let was = self.press_begin(r, p);
        self.p.fill_rounded(r, style.radius, bg);
        self.glow(r, style.radius);
        let s = r.w.min(r.h) * style.icon_scale;
        self.icon_turning(rect_key(r, "icon-button"), icon, r.center_square(s), style.fg);
        self.press_end(was);
        stop(r, style.radius.min(r.h * 0.5), StopKind::Press);
        self.clicked(r)
    }

    /// Capsule button with a text label (and optional leading icon).
    pub fn pill_button(&mut self, r: Rect, label: &str, icon: Option<Icon>, style: ButtonStyle) -> bool {
        let (h, p) = self.touch(r, "pill-button");
        let bg = style.bg.lerp(style.hover_bg, h);
        // (p612: the words go down with the button)
        let was = self.press_begin(r, p);
        self.p.fill_rounded(r, style.radius.min(r.h * 0.5), bg);
        self.glow(r, style.radius.min(r.h * 0.5));
        let ts = TextStyle::new((r.h * 0.42).clamp(10.0, 15.0), style.fg).medium().center();
        match icon {
            Some(ic) => {
                let (tw, _) = self.p.measure(label, &ts);
                let is = r.h * 0.5;
                let total = is + 6.0 + tw;
                // (p629: "Pause" and "Resume" are not as wide: it glides to its new middle)
                let key = rect_key(r, "pill-words");
                let x = r.cx() - self.glide_in(key, total, 0.07) * 0.5;
                self.icon_turning(key, ic, Rect::new(x, r.cy() - is * 0.5, is, is), style.fg);
                let tr = Rect::new(x + is + 6.0, r.y, r.right() - x - is - 6.0, r.h);
                self.text_turning(key, label, tr, &TextStyle { align: crate::gfx::Align::Start, ..ts });
            }
            None => self.p.text(label, r, &ts),
        }
        self.press_end(was);
        stop(r, style.radius.min(r.h * 0.5), StopKind::Press);
        self.clicked(r)
    }

    /// Put a glide straight at `value` (a slider that was dragged there: it glides on from where it was let go).
    pub fn glide_set(&mut self, key: u64, value: f32) {
        let now = self.now;
        GLIDE.with(|m| {
            m.borrow_mut().insert(key, (value, now, value));
        });
        SPRING.with(|m| {
            if let Some(e) = m.borrow_mut().get_mut(&key) {
                *e = (value, 0.0, now, value);
            }
        });
    }

    /// Eases a value towards `target` instead of jumping: call it every frame
    /// with the same key and show the result. Keeps frames coming until it has
    /// arrived, then costs nothing.
    /// p629: at Apple's pace: it starts softly, is there in a third of a second and never runs past. (It leapt off at full speed and then
    /// crept up to its place for half a second.)
    pub fn glide(&mut self, key: u64, target: f32) -> f32 {
        self.spring(key, target, motion::SMOOTH.0, motion::SMOOTH.1)
    }

    /// p612: `glide` with a pace of its own (`tau`: seconds until about two thirds of the way are done).
    pub fn glide_in(&mut self, key: u64, target: f32, tau: f32) -> f32 {
        let now = self.now;
        if still() {
            self.glide_set(key, target);
            return target;
        }
        let (v, moving) = GLIDE.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() > 512 {
                m.retain(|_, e| now.saturating_duration_since(e.1).as_secs() < 10);
            }
            let e = m.entry(key).or_insert((target, now, target));
            let target = if second_drawing() && lately(e.1, now) { e.2 } else { target };
            e.2 = target;
            // a long gap (idle) still starts the glide gently instead of snapping
            let dt = step_since(e.1, now, 1.0 / 30.0);
            e.1 = now;
            if (target - e.0).abs() < 0.0015 || crate::anim::still() {
                e.0 = target;
            } else {
                e.0 += (target - e.0) * (1.0 - (-dt / tau).exp());
            }
            (e.0, (target - e.0).abs() >= 0.0015)
        });
        if moving {
            self.fx.animate = true;
        }
        v
    }

    /// Like `glide`, but a spring: with `damping` 1.0 it never runs past its target; lower is bouncier, and only for what
    /// belongs to the notch alone (p612). `response` is the rough period in seconds. Costs nothing at rest.
    pub fn spring(&mut self, key: u64, target: f32, response: f32, damping: f32) -> f32 {
        let now = self.now;
        if still() {
            SPRING.with(|m| m.borrow_mut().insert(key, (target, 0.0, now, target)));
            return target;
        }
        let w = std::f32::consts::TAU / response.max(0.05);
        let (v, moving) = SPRING.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() > 512 {
                m.retain(|_, e| now.saturating_duration_since(e.2).as_secs() < 10);
            }
            let e = m.entry(key).or_insert((target, 0.0, now, target));
            let target = if second_drawing() && lately(e.2, now) { e.3 } else { target };
            e.3 = target;
            let dt = step_since(e.2, now, 0.05);
            e.2 = now;
            let n = ((dt / 0.004).ceil() as usize).max(1);
            let h = dt / n as f32;
            for _ in 0..n {
                let off = e.0 - target;
                if damping >= 1.0 {
                    e.1 = crate::anim::arriving(off, e.1, w);
                }
                e.1 += (-w * w * off - 2.0 * damping * w * e.1) * h;
                e.0 += e.1 * h;
                if damping >= 1.0 && off * (e.0 - target) < 0.0 {
                    (e.0, e.1) = (target, 0.0);
                }
            }
            let moving = ((target - e.0).abs() > 0.002 || e.1.abs() > 0.02) && !crate::anim::still();
            if !moving {
                e.0 = target;
                e.1 = 0.0;
            }
            (e.0, moving)
        });
        if moving {
            self.fx.animate = true;
        }
        v
    }

    /// A spring with the strength chosen in Settings (Page spring); at 0 it settles without overshoot.
    pub fn page_spring(&mut self, key: u64, target: f32) -> f32 {
        let d = 1.0; // widgets glide into place; only the notch body springs (Settings: Page spring)
        self.spring(key, target, 0.36, d)
    }

    /// One flip-clock digit: a dark tile split in two halves. When the digit
    /// changes the upper half folds down and the new lower half folds in.
    /// `slot` identifies the digit between frames.
    pub fn flip_digit(&mut self, r: Rect, slot: u32, digit: u8, size: f32) {
        let now = self.now;
        let (cur, prev, t) = FLIP.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.entry(slot).or_insert((digit, digit, long_ago(now), now));
            // coming back after a while (page was closed): no flip for a stale digit
            if now.saturating_duration_since(e.3).as_secs_f32() > 2.0 {
                *e = (digit, digit, long_ago(now), now);
            }
            if e.0 != digit {
                e.1 = e.0;
                e.0 = digit;
                e.2 = roll_start(now);
            }
            e.3 = now;
            (e.0, e.1, now.saturating_duration_since(e.2).as_secs_f32() / FLIP_SECS)
        });
        let radius = (r.h * 0.14).min(10.0);
        let mid = r.cy();
        let top = Rect::new(r.x, r.y, r.w, r.h * 0.5);
        let bot = Rect::new(r.x, mid, r.w, r.h * 0.5);
        let style = TextStyle::new(size, palette::TEXT).semibold().display().center();
        let face = Color::white(0.05);
        let digit_text = |ui: &mut Self, d: u8, shade: f32| {
            ui.p.fill_rounded(r, radius, face.lerp(Color::black(1.0), shade));
            ui.p.text(&d.to_string(), r, &style);
        };
        if t >= 1.0 || prev == cur {
            // at rest: one tile, one text draw
            digit_text(self, cur, 0.0);
            return;
        }
        // static halves: the new top and the bottom (old one until the flap lands)
        self.p.push_clip(top);
        digit_text(self, cur, 0.0);
        self.p.pop_clip();
        let flipping = t < 1.0 && prev != cur;
        let bottom_digit = if flipping { prev } else { cur };
        self.p.push_clip(bot);
        digit_text(self, bottom_digit, 0.0);
        self.p.pop_clip();
        if flipping {
            self.fx.animate = true;
            let k = |x: f32| x * x * (3.0 - 2.0 * x);
            if t < 0.5 {
                // the old upper half falls forward and darkens
                let f = k((t * 2.0).clamp(0.0, 1.0));
                self.p.push_clip(top);
                let saved = self.p.push_scale_y(1.0 - f, mid);
                digit_text(self, prev, 0.35 * f);
                self.p.pop_local(saved);
                self.p.pop_clip();
            } else {
                // the new lower half folds down into place
                let f = k(((t - 0.5) * 2.0).clamp(0.0, 1.0));
                self.p.push_clip(bot);
                let saved = self.p.push_scale_y(f, mid);
                digit_text(self, cur, 0.35 * (1.0 - f));
                self.p.pop_local(saved);
                self.p.pop_clip();
            }
        }
    }

    /// A number whose digits roll like a reel when it changes. A place that changes rolls (old digit
    /// out, new one in) and stays a little smaller and fainter white while it keeps changing; each place
    /// keeps its own clock, so going from 22 to 34 the tens move once and are back to full size and white
    /// while the ones are still moving. Places that did not change stay put. `suffix` (a "%") stays put
    /// after the digits. `key` identifies the number between frames and `style.align` says where in `r` it sits.
    pub fn roll_number(&mut self, r: Rect, key: u64, digits: &str, suffix: &str, style: &TextStyle) {
        let now = self.now;
        let fresh = |d: &str| (d.to_string(), d.to_string(), long_ago(now), now, Vec::new());
        let (cur, prev, since, marks) = ROLL.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.entry(key).or_insert_with(|| fresh(digits));
            // coming back after a while: no roll for a stale number
            if now.saturating_duration_since(e.3).as_secs_f32() > 2.0 {
                *e = fresh(digits);
            }
            if e.0 != digits {
                // each place (counted from the right) remembers when it last changed
                let a: Vec<char> = e.0.chars().rev().collect();
                let b: Vec<char> = digits.chars().rev().collect();
                let len = a.len().max(b.len());
                if e.4.len() < len {
                    e.4.resize(len, long_ago(now));
                }
                for j in 0..len {
                    if a.get(j) != b.get(j) {
                        e.4[j] = roll_start(now);
                    }
                }
                e.1 = std::mem::replace(&mut e.0, digits.to_string());
                e.2 = roll_start(now);
            }
            e.3 = now;
            let marks: Vec<f32> = e.4.iter().map(|t| now.saturating_duration_since(*t).as_secs_f32()).collect();
            (e.0.clone(), e.1.clone(), now.saturating_duration_since(e.2).as_secs_f32(), marks)
        });
        let t = (since / NUM_ROLL_SECS).clamp(0.0, 1.0);
        let rolling = t < 1.0 && prev != cur;
        let dw = self.p.measure("0", style).0;
        let sw = if suffix.is_empty() { 0.0 } else { self.p.measure(suffix, style).0 };
        let new: Vec<char> = cur.chars().collect();
        let old: Vec<char> = if rolling { prev.chars().collect() } else { Vec::new() };
        let n = new.len().max(old.len());
        let total = dw * n as f32 + sw;
        let x0 = match style.align {
            Align::Start => r.x,
            Align::Center => r.cx() - total * 0.5,
            Align::End => r.right() - total,
        };
        let mut cs = *style;
        cs.align = Align::Center;
        let grew = cur.parse::<i64>().unwrap_or(0) >= prev.parse::<i64>().unwrap_or(0);
        let dir = if grew { 1.0 } else { -1.0 };
        let e = 1.0 - (1.0 - t).powi(3);
        // smear along the path while it moves fast, gone by the time it rests
        let g = (1.0 - t).powi(2);
        let bl = r.h * 0.22 * g;
        let dim = style.color.with_a(style.color.a * NUM_DIM);
        let a0 = self.p.alpha;
        let mut busy = rolling;
        self.p.push_clip(Rect::new(x0 - 2.0, r.y - bl, total + 4.0, r.h + 2.0 * bl));
        for i in 0..n {
            let x = x0 + dw * i as f32;
            let nc = i.checked_sub(n - new.len()).and_then(|k| new.get(k)).copied();
            let oc = i.checked_sub(n - old.len()).and_then(|k| old.get(k)).copied();
            let moves = rolling && nc != oc;
            // this place's own look: small and faint while it is changing, then it grows back
            let ds_since = marks.get(n - 1 - i).copied().unwrap_or(f32::MAX);
            let marked = moves || ds_since < NUM_HOLD + NUM_BACK;
            let mut ds = cs;
            let mut saved = None;
            if marked {
                busy = true;
                let back = ((ds_since - NUM_HOLD) / NUM_BACK).clamp(0.0, 1.0);
                let look = 1.0 - back * back * (3.0 - 2.0 * back);
                let q = back - 1.0;
                let grow = 1.0 + q * q * q; // 0 -> 1, and no further
                let small = NUM_SMALL + (1.0 - NUM_SMALL) * grow;
                ds.color = cs.color.lerp(dim, look);
                saved = Some(self.p.push_scale(small, x + dw * 0.5, r.cy()));
            }
            if !moves {
                if let Some(c) = nc {
                    self.p.text(&c.to_string(), Rect::new(x, r.y, dw, r.h), &ds);
                }
            } else {
                if let Some(c) = oc {
                    let s = c.to_string();
                    let y = r.y - dir * r.h * e;
                    self.p.alpha = a0 * (1.0 - e) * 0.35 * g;
                    self.p.text(&s, Rect::new(x, y - bl, dw, r.h), &ds);
                    self.p.text(&s, Rect::new(x, y + bl, dw, r.h), &ds);
                    self.p.alpha = a0 * (1.0 - e);
                    self.p.text(&s, Rect::new(x, y, dw, r.h), &ds);
                }
                if let Some(c) = nc {
                    let s = c.to_string();
                    let y = r.y + dir * r.h * (1.0 - e);
                    self.p.alpha = a0 * e * 0.35 * g;
                    self.p.text(&s, Rect::new(x, y - bl, dw, r.h), &ds);
                    self.p.text(&s, Rect::new(x, y + bl, dw, r.h), &ds);
                    self.p.alpha = a0 * e;
                    self.p.text(&s, Rect::new(x, y, dw, r.h), &ds);
                }
                self.p.alpha = a0;
            }
            if let Some(m) = saved {
                self.p.pop_local(m);
            }
        }
        self.p.pop_clip();
        if sw > 0.0 {
            let mut ss = *style;
            ss.align = Align::Start;
            self.p.text(suffix, Rect::new(x0 + dw * n as f32, r.y, sw + 4.0, r.h), &ss);
        }
        if busy {
            self.fx.animate = true;
        }
    }

    /// The home clock in the style chosen under Settings → Look.
    #[allow(clippy::too_many_arguments)]
    pub fn clock(&mut self, x: f32, y: f32, tile_w: f32, tile_h: f32, h: u8, m: u8, s: u8, slot0: u32) -> f32 {
        if self.cfg.appearance.clock_style.eq_ignore_ascii_case("flip") {
            self.flip_clock(x, y, tile_w, tile_h, h, m, s, slot0)
        } else {
            self.roll_clock(x, y, tile_w, tile_h, h, m, s, slot0)
        }
    }

    /// One rolling digit: when it changes, the old one slides up and fades while the new
    /// one rises in from below. Bare text, no tile: two text draws only while it moves.
    fn roll_digit(&mut self, r: Rect, slot: u32, digit: u8, size: f32, color: Color) {
        let now = self.now;
        let (cur, prev, t) = FLIP.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.entry(slot).or_insert((digit, digit, long_ago(now), now));
            if now.saturating_duration_since(e.3).as_secs_f32() > 2.0 {
                *e = (digit, digit, long_ago(now), now);
            }
            if e.0 != digit {
                e.1 = e.0;
                e.0 = digit;
                e.2 = roll_start(now);
            }
            e.3 = now;
            (e.0, e.1, now.saturating_duration_since(e.2).as_secs_f32() / ROLL_SECS)
        });
        let style = TextStyle::new(size, color).semibold().display().center();
        if t >= 1.0 || prev == cur {
            self.p.text(DIGITS[(cur % 10) as usize], r, &style);
            return;
        }
        self.fx.animate = true;
        let e = 1.0 - (1.0 - t).powi(3); // ease out
        let travel = r.h * 0.85;
        let a0 = self.p.alpha;
        self.p.push_clip(Rect::new(r.x - 2.0, r.y - r.h * 0.3, r.w + 4.0, r.h * 1.6));
        self.p.alpha = a0 * (1.0 - (t / 0.7).min(1.0));
        self.p.text(DIGITS[(prev % 10) as usize], r.translate(0.0, (-travel * e).round()), &style);
        self.p.alpha = a0 * ((t - 0.15) / 0.6).clamp(0.0, 1.0);
        self.p.text(DIGITS[(cur % 10) as usize], r.translate(0.0, (travel * (1.0 - e)).round()), &style);
        self.p.alpha = a0;
        self.p.pop_clip();
    }

    /// Rolling clock "HH:MM:SS" in bare digits; the seconds are dimmer. Same footprint
    /// and return value as `flip_clock`.
    #[allow(clippy::too_many_arguments)]
    pub fn roll_clock(&mut self, x: f32, y: f32, tile_w: f32, tile_h: f32, h: u8, m: u8, s: u8, slot0: u32) -> f32 {
        let size = tile_h * 0.86;
        let cell = tile_w * 0.74;
        let pair_gap = (tile_w * 0.42).max(9.0);
        let mut cx = x;
        for (i, v) in [h, m, s].into_iter().enumerate() {
            let col = if i == 2 { Color::white(0.86) } else { palette::TEXT };
            for (j, d) in [v / 10, v % 10].into_iter().enumerate() {
                self.roll_digit(Rect::new(cx, y, cell, tile_h), slot0 + (i * 2 + j) as u32, d, size, col);
                cx += cell;
                if j == 0 {
                    cx += 1.0;
                }
            }
            if i < 2 {
                let dx = cx + pair_gap * 0.5;
                let dot = (tile_w * 0.05).max(1.5);
                self.p.fill_circle(dx, y + tile_h * 0.38, dot, Color::white(0.45));
                self.p.fill_circle(dx, y + tile_h * 0.62, dot, Color::white(0.45));
            }
            cx += pair_gap;
        }
        cx - pair_gap - x
    }

    /// A flip clock "HH MM SS": six digit tiles in pairs. `slot0` keeps the
    /// digits apart from other clocks. Returns the width used.
    #[allow(clippy::too_many_arguments)]
    pub fn flip_clock(&mut self, x: f32, y: f32, tile_w: f32, tile_h: f32, h: u8, m: u8, s: u8, slot0: u32) -> f32 {
        let gap = (tile_w * 0.09).max(2.0);
        let pair_gap = (tile_w * 0.36).max(8.0);
        let size = tile_h * 0.66;
        let mut cx = x;
        for (i, v) in [h, m, s].into_iter().enumerate() {
            for (j, d) in [v / 10, v % 10].into_iter().enumerate() {
                self.flip_digit(Rect::new(cx, y, tile_w, tile_h), slot0 + (i * 2 + j) as u32, d, size);
                cx += tile_w + if j == 0 { gap } else { 0.0 };
            }
            if i < 2 {
                // a colon between hours, minutes and seconds
                let dx = cx + pair_gap * 0.5;
                let dot = (tile_w * 0.07).max(1.6);
                self.p.fill_circle(dx, y + tile_h * 0.36, dot, Color::white(0.7));
                self.p.fill_circle(dx, y + tile_h * 0.64, dot, Color::white(0.7));
            }
            cx += pair_gap;
        }
        cx - pair_gap - x
    }

    /// Circular gauge, filling clockwise from 12 o'clock (each look draws its own).
    pub fn ring(&mut self, cx: f32, cy: f32, diameter: f32, stroke: f32, frac: f32, color: Color) {
        let color = themed(color);
        let key = rect_key(Rect::new(cx, cy, diameter, 0.0), "ring");
        let frac = self.glide2(key, frac.clamp(0.0, 1.0));
        self.line_ring(cx, cy, diameter, stroke, frac, color);
    }

    /// The same ring for "working on it".
    pub fn ring_spin(&mut self, cx: f32, cy: f32, diameter: f32, stroke: f32, color: Color) {
        self.line_ring_spin(cx, cy, diameter, stroke, color);
    }

    /// A row of thin vertical ticks that fills left to right (the app's gauge look).
    pub fn ticks(&mut self, r: Rect, frac: f32, color: Color) {
        self.ticks_ex(r, frac, color, false);
    }

    /// Kept so callers need no change: every look draws its own gauges.
    pub fn beams<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        f(self)
    }

    // ---- Bloom look: soft capsules, thick rounded rings, white on a faint track ----

    /// A capsule from `from` to `to` (0..1) over a faint track.
    fn bloom_bar(&mut self, r: Rect, from: f32, to: f32, color: Color) {
        let t = (r.h * 0.55).clamp(5.0, 9.0).min(r.h.max(5.0));
        let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
        self.p.fill_rounded_live(track, t * 0.5, Color::white(0.18));
        let (x0, x1) = (r.x + r.w * from.clamp(0.0, 1.0), r.x + r.w * to.clamp(0.0, 1.0));
        if x1 - x0 > 0.5 {
            let w = (x1 - x0).max(t.min(r.w));
            let c = bloom_tint(color);
            self.p.fill_rounded_live(Rect::new(x0, track.y, w, t), t * 0.5, c);
        }
    }

    /// "Working on it": a soft capsule gliding to and fro along the track.
    fn bloom_sweep(&mut self, r: Rect) {
        let t = (r.h * 0.55).clamp(5.0, 9.0).min(r.h.max(5.0));
        let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
        self.p.fill_rounded_live(track, t * 0.5, Color::white(0.14));
        let seg = (r.w * 0.3).max(t * 2.0).min(r.w);
        let ping = 0.5 - 0.5 * ((epoch_secs() % 1.8) / 1.8 * std::f32::consts::TAU).cos();
        let x = r.x + ping * (r.w - seg);
        self.p.fill_rounded_live(Rect::new(x, track.y, seg, t), t * 0.5, Color::white(0.92));
        self.fx.animate = true;
    }

    /// A thick ring with round ends, filling clockwise from 12 o'clock.
    fn bloom_ring(&mut self, cx: f32, cy: f32, diameter: f32, frac: f32, color: Color) {
        let w = (diameter * 0.14).clamp(2.5, 5.0);
        let rad = (diameter * 0.5 - w * 0.5).max(1.0);
        self.p.stroke_circle(cx, cy, rad, w, Color::white(0.14));
        if frac > 0.004 {
            let sweep = (std::f32::consts::TAU * frac.clamp(0.0, 1.0)).min(std::f32::consts::TAU - 0.002);
            self.p.arc(cx, cy, rad, 0.0, sweep, w, bloom_tint(color));
        }
    }

    /// A thick ring with one soft arc turning around it.
    fn bloom_ring_spin(&mut self, cx: f32, cy: f32, diameter: f32) {
        let w = (diameter * 0.14).clamp(2.5, 5.0);
        let rad = (diameter * 0.5 - w * 0.5).max(1.0);
        self.p.stroke_circle(cx, cy, rad, w, Color::white(0.14));
        let start = (epoch_secs() * 0.8).fract() * std::f32::consts::TAU;
        self.p.arc(cx, cy, rad, start, 1.5, w, Color::white(0.92));
        self.fx.animate = true;
    }

    // ---- Tuna look: thin flat bars and rings in the launcher's blue ----

    /// The colour of a Tuna gauge (the callers' colours only carry opacity).
    fn tube_liquid(c: Color) -> Color {
        TUNA_BLUE.with_a(c.a.clamp(0.0, 1.0))
    }

    /// The faint rail of a bar.
    fn tube_glass(&mut self, r: Rect) -> Rect {
        let t = (r.h * 0.6).clamp(5.0, 8.0);
        let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
        self.p.fill_rounded_live(track, t * 0.5, Color::white(0.1));
        track
    }

    /// The lit part of a bar.
    fn tube_fill(&mut self, track: Rect, x0: f32, w: f32, c: Color) {
        self.p.fill_rounded_live(Rect::new(x0, track.y, w, track.h), track.h * 0.5, c);
    }

    /// `from`..`to` (0..1) of a bar.
    fn tube_bar(&mut self, r: Rect, from: f32, to: f32, color: Color) {
        let track = self.tube_glass(r);
        let (x0, x1) = (r.x + r.w * from.clamp(0.0, 1.0), r.x + r.w * to.clamp(0.0, 1.0));
        if x1 - x0 > 0.5 {
            let w = (x1 - x0).max(track.h.min(r.w));
            self.tube_fill(track, x0, w, Self::tube_liquid(color));
        }
    }

    /// "Working on it": a short bar gliding to and fro.
    fn tube_sweep(&mut self, r: Rect) {
        let track = self.tube_glass(r);
        let seg = (r.w * 0.3).max(track.h * 2.0).min(r.w);
        let ping = 0.5 - 0.5 * ((epoch_secs() % 1.8) / 1.8 * std::f32::consts::TAU).cos();
        self.tube_fill(track, r.x + ping * (r.w - seg), seg, Self::tube_liquid(Color::white(1.0)));
        self.fx.animate = true;
    }

    /// A ring filling clockwise from 12 o'clock.
    fn tube_ring(&mut self, cx: f32, cy: f32, diameter: f32, frac: f32, color: Color) {
        let w = (diameter * 0.12).clamp(2.5, 5.0);
        let rad = (diameter * 0.5 - w * 0.5).max(1.0);
        self.p.stroke_circle(cx, cy, rad, w, Color::white(0.1));
        if frac > 0.004 {
            let sweep = (std::f32::consts::TAU * frac.clamp(0.0, 1.0)).min(std::f32::consts::TAU - 0.002);
            self.p.arc(cx, cy, rad, 0.0, sweep, w, Self::tube_liquid(color));
        }
    }

    /// A ring with one arc turning around it.
    fn tube_ring_spin(&mut self, cx: f32, cy: f32, diameter: f32) {
        let w = (diameter * 0.12).clamp(2.5, 5.0);
        let rad = (diameter * 0.5 - w * 0.5).max(1.0);
        self.p.stroke_circle(cx, cy, rad, w, Color::white(0.1));
        let start = (epoch_secs() * 0.8).fract() * std::f32::consts::TAU;
        self.p.arc(cx, cy, rad, start, 1.5, w, TUNA_BLUE);
        self.fx.animate = true;
    }

    // ---- Nothing look: dot-matrix "glyph" lights, white on black with one red accent ----

    /// A row of LED dots. `from`..`to` (0..1) are lit white; the leading dot is red.
    fn glyph_bar(&mut self, r: Rect, from: f32, to: f32, color: Color) {
        let pitch = if r.w < 60.0 { 4.6 } else { 6.0 };
        let n = ((r.w / pitch).floor() as usize).max(3);
        let step = r.w / n as f32;
        let dot = (step * 0.26).clamp(1.1, 1.8);
        let (from, to) = (from.clamp(0.0, 1.0) * n as f32, to.clamp(0.0, 1.0) * n as f32);
        let a = color.a.clamp(0.0, 1.0);
        let head = if to > from + 0.01 && to < n as f32 - 0.01 { Some((to - 0.001).floor() as usize) } else { None };
        for i in 0..n {
            let t = (to - i as f32).clamp(0.0, 1.0) * (i as f32 + 1.0 - from).clamp(0.0, 1.0);
            let lit = if Some(i) == head { NOTHING_RED } else { Color::white(0.95) };
            let c = Color::white(0.13).lerp(lit, t).with_a((0.13 + 0.82 * t) * if t > 0.0 { a } else { 1.0 });
            self.p.fill_circle(r.x + step * (i as f32 + 0.5), r.cy(), dot, c);
        }
    }

    /// "Working on it": a short comet of LED dots that steps along the row, red at the head.
    fn glyph_sweep(&mut self, r: Rect) {
        let pitch = if r.w < 60.0 { 4.6 } else { 6.0 };
        let n = ((r.w / pitch).floor() as usize).max(3);
        let step = r.w / n as f32;
        let dot = (step * 0.26).clamp(1.1, 1.8);
        let head = ((epoch_secs() * 14.0) as usize % (n + 5)) as i32;
        for i in 0..n {
            let back = head - i as i32;
            let c = match back {
                0 => NOTHING_RED,
                1 => Color::white(0.9),
                2 => Color::white(0.45),
                3 => Color::white(0.22),
                _ => Color::white(0.13),
            };
            self.p.fill_circle(r.x + step * (i as f32 + 0.5), r.cy(), dot, c);
        }
        self.fx.animate = true;
    }

    /// A circle of LED dots that light clockwise from 12 o'clock, red at the head.
    fn glyph_ring(&mut self, cx: f32, cy: f32, diameter: f32, frac: f32, color: Color) {
        let (n, rad, dot) = Self::dot_ring_geom(diameter);
        let lit_n = frac.clamp(0.0, 1.0) * n as f32;
        let head = if lit_n > 0.01 && lit_n < n as f32 - 0.01 { Some((lit_n - 0.001).floor() as usize) } else { None };
        let a = color.a.clamp(0.0, 1.0);
        for i in 0..n {
            let t = (lit_n - i as f32).clamp(0.0, 1.0);
            let lit = if Some(i) == head { NOTHING_RED } else { Color::white(0.95) };
            let c = Color::white(0.13).lerp(lit, t).with_a((0.13 + 0.82 * t) * if t > 0.0 { a } else { 1.0 });
            let ang = std::f32::consts::TAU * i as f32 / n as f32;
            self.p.fill_circle(cx + rad * ang.sin(), cy - rad * ang.cos(), dot, c);
        }
    }

    /// A ring of LED dots with a red head and a short white tail, stepping around.
    fn glyph_ring_spin(&mut self, cx: f32, cy: f32, diameter: f32) {
        let (n, rad, dot) = Self::dot_ring_geom(diameter);
        let head = ((epoch_secs() * 0.9).fract() * n as f32) as i32;
        for i in 0..n as i32 {
            let back = (head - i).rem_euclid(n as i32);
            let c = match back {
                0 => NOTHING_RED,
                1 => Color::white(0.9),
                2 => Color::white(0.5),
                3 => Color::white(0.25),
                _ => Color::white(0.13),
            };
            let ang = std::f32::consts::TAU * i as f32 / n as f32;
            self.p.fill_circle(cx + rad * ang.sin(), cy - rad * ang.cos(), dot, c);
        }
        self.fx.animate = true;
    }

    /// Tab or page marker: a short line (beams in the beam look, a plain line otherwise).
    pub fn underline(&mut self, r: Rect, c: Color) {
        if look_nothing() {
            self.p.fill_circle(r.cx(), r.cy(), 2.0, NOTHING_RED.with_a(c.a));
        } else {
            self.p.fill_rounded_live(r, r.h * 0.5, c);
        }
    }

    /// Gauge without beams: pill segments for a small meter and a glow bar for anything wider.
    /// The lit part shines white at its leading edge and swells a little there.
    fn line_bar(&mut self, r: Rect, frac: f32, color: Color) {
        if look_droppy() {
            return crate::droppy::gauge(self, r, 0.0, frac, color);
        }
        if look_nothing() {
            return self.glyph_bar(r, 0.0, frac, color);
        }
        if look_tuna() {
            return self.tube_bar(r, 0.0, frac, color);
        }
        if look_bloom() {
            return self.bloom_bar(r, 0.0, frac, color);
        }
    }

    /// "Working on it" without beams: a soft shimmer sliding along a rail, whitest and largest in
    /// the middle of the stretch.
    fn line_sweep(&mut self, r: Rect, _color: Color) {
        if look_droppy() {
            return self.progress_indeterminate(r, _color);
        }
        if look_nothing() {
            return self.glyph_sweep(r);
        }
        if look_tuna() {
            return self.tube_sweep(r);
        }
        if look_bloom() {
            return self.bloom_sweep(r);
        }
    }

    /// A range without beams: a glow range with a white, swollen leading end.
    fn line_range(&mut self, r: Rect, from: f32, to: f32, color: Color) {
        if look_droppy() {
            return crate::droppy::gauge(self, r, from, to, color);
        }
        if look_nothing() {
            return self.glyph_bar(r, from, to, color);
        }
        if look_tuna() {
            return self.tube_bar(r, from, to, color);
        }
        if look_bloom() {
            return self.bloom_bar(r, from, to, color);
        }
    }

    /// Ring without beams: a circle of dots that light up clockwise from 12 o'clock. The leading
    /// dots brighten toward white.
    fn line_ring(&mut self, cx: f32, cy: f32, diameter: f32, _stroke: f32, frac: f32, color: Color) {
        if look_droppy() {
            return crate::droppy::ring(self, cx, cy, diameter, frac, color);
        }
        if look_nothing() {
            return self.glyph_ring(cx, cy, diameter, frac, color);
        }
        if look_tuna() {
            return self.tube_ring(cx, cy, diameter, frac, color);
        }
        if look_bloom() {
            return self.bloom_ring(cx, cy, diameter, frac, color);
        }
    }

    /// Dot count, ring radius and dot radius for a dot ring of this diameter.
    fn dot_ring_geom(diameter: f32) -> (usize, f32, f32) {
        let spacing = (diameter * 0.16).clamp(4.2, 7.0);
        let dot = spacing * 0.3;
        let rad = (diameter * 0.5 - dot - 0.5).max(2.0);
        let n = ((std::f32::consts::TAU * rad / spacing).round() as usize).clamp(10, 48);
        (n, rad, dot)
    }

    /// Spinning ring without beams: a dot ring with a bright head and a fading tail, circling.
    fn line_ring_spin(&mut self, cx: f32, cy: f32, diameter: f32, _stroke: f32, _color: Color) {
        if look_droppy() {
            return crate::droppy::ring_spin(self, cx, cy, diameter);
        }
        if look_nothing() {
            return self.glyph_ring_spin(cx, cy, diameter);
        }
        if look_tuna() {
            return self.tube_ring_spin(cx, cy, diameter);
        }
        if look_bloom() {
            return self.bloom_ring_spin(cx, cy, diameter);
        }
    }

    /// A value that eases in and out: two gentle glides in a row, so it starts and stops softly.
    fn glide2(&mut self, key: u64, target: f32) -> f32 {
        let first = self.glide(key, target);
        self.glide(key ^ 0x9E37_79B9, first)
    }

    /// `warm` is kept for callers; every gauge now shines white at its leading edge.
    pub fn ticks_ex(&mut self, r: Rect, frac: f32, color: Color, _warm: bool) {
        let frac = self.glide2(rect_key(r, "ticks"), frac.clamp(0.0, 1.0));
        self.line_bar(r, frac, color);
    }

    /// The volume / brightness bar (the same look as every gauge).
    pub fn ticks_hud(&mut self, r: Rect, frac: f32) {
        self.beams(|ui| ui.ticks_ex(r, frac, Color::white(1.0), true));
    }

    /// A gauge with only the stretch from `from` to `to` (0..1 of the width) lit, like a temperature range.
    pub fn tick_range(&mut self, r: Rect, from: f32, to: f32, color: Color) {
        self.line_range(r, from, to, color);
    }

    /// A bright stretch sliding along a rail ("working on it").
    pub fn ticks_sweep(&mut self, r: Rect, color: Color) {
        self.line_sweep(r, color);
    }

    /// Mini bar graph of recent values (0..1, oldest first): one tick per
    /// sample, taller for higher values, older ones fading out. New values
    /// glide into place.
    pub fn tick_graph(&mut self, r: Rect, values: &[f32], color: Color) {
        if look_droppy() {
            return crate::droppy::dots(self, r, values, color);
        }
        if look_nothing() {
            // columns of LED dots, one per sample, newest in red at the top of its column
            let n = values.len().max(1);
            let step = r.w / n as f32;
            let dot = (step * 0.28).clamp(0.9, 1.6);
            let pitch = dot * 3.2;
            let rows = ((r.h / pitch).floor() as usize).max(2);
            for (i, v) in values.iter().enumerate() {
                let v = self.glide(rect_key(r, "graph") ^ gkey("g", i), v.clamp(0.0, 1.0));
                let lit = (v * rows as f32).round() as usize;
                let x = r.x + step * (i as f32 + 0.5);
                for k in 0..rows {
                    let y = r.bottom() - pitch * (k as f32 + 0.5);
                    let c = if k < lit {
                        if i + 1 == n && k + 1 == lit {
                            NOTHING_RED
                        } else {
                            Color::white(0.3 + 0.65 * (i + 1) as f32 / n as f32)
                        }
                    } else {
                        Color::white(0.08)
                    };
                    self.p.fill_circle(x, y, dot, c);
                }
            }
            return;
        }
        if look_tuna() {
            // upright bars; the newest sample is the brightest
            let n = values.len().max(1);
            let step = r.w / n as f32;
            let w = (step * 0.62).max(2.0);
            let blue = Self::tube_liquid(color);
            for (i, v) in values.iter().enumerate() {
                let v = self.glide(rect_key(r, "graph") ^ gkey("g", i), v.clamp(0.0, 1.0));
                let x = r.x + i as f32 * step + (step - w) * 0.5;
                self.p.fill_rounded(Rect::new(x, r.y, w, r.h), w * 0.5, Color::white(0.06));
                let h = (v * r.h).max(w);
                let age = (i + 1) as f32 / n as f32;
                let c = blue.with_a(blue.a * (0.35 + 0.65 * age));
                self.p.fill_rounded(Rect::new(x, r.bottom() - h, w, h), w * 0.5, c);
            }
            return;
        }
        if look_bloom() {
            let n = values.len().max(1);
            let step = r.w / n as f32;
            let w = (step * 0.62).max(1.8);
            let color = bloom_tint(color);
            for (i, v) in values.iter().enumerate() {
                let v = self.glide(rect_key(r, "graph") ^ gkey("g", i), v.clamp(0.0, 1.0));
                let h = (v * r.h).max(w);
                let age = (i + 1) as f32 / n as f32;
                let c = Color::white(0.2).lerp(color, 0.3 + 0.7 * age);
                self.p.fill_rounded(
                    Rect::new(r.x + i as f32 * step + (step - w) * 0.5, r.bottom() - h, w, h),
                    w * 0.5,
                    c,
                );
            }
            return;
        }
        let n = values.len().max(1);
        let step = r.w / n as f32;
        let w = (step * 0.56).max(1.4);
        let color = themed(color);
        for (i, v) in values.iter().enumerate() {
            let v = self.glide(rect_key(r, "graph") ^ gkey("g", i), v.clamp(0.0, 1.0));
            let h = (v * r.h).max(2.0);
            let age = (i + 1) as f32 / n as f32;
            let mut c = TICK_DIM.lerp(color, 0.25 + 0.75 * age);
            if white_beams() {
                // white style: the newest samples are blue
                c = c.lerp(palette::BLUE.with_a(c.a), ((age - 0.55) / 0.45).clamp(0.0, 1.0));
            }
            if !white_beams() {
                // the newest samples shine white, like the leading edge of a gauge
                c = c.lerp(Color::white(1.0).with_a(c.a), ((age - 0.8) / 0.2).clamp(0.0, 1.0).powi(2) * 0.8);
            }
            self.p.fill_rounded(Rect::new(r.x + i as f32 * step + (step - w) * 0.5, r.bottom() - h, w, h), w * 0.5, c);
        }
    }

    /// A short faint run of ticks, used as a section rule or header accent.
    pub fn tick_rule(&mut self, r: Rect, alpha: f32) {
        if look_nothing() {
            let n = ((r.w / 6.0) as usize).max(2);
            for i in 0..n {
                self.p.fill_circle(r.x + r.w * (i as f32 + 0.5) / n as f32, r.cy(), 1.0, Color::white(alpha * 1.4));
            }
            return;
        }
        self.p.fill_rounded(r, r.h * 0.5, Color::white(alpha));
    }

    /// Progress bar, drawn as ticks (the rect's height only sets how tall they are).
    pub fn progress(&mut self, r: Rect, frac: f32, color: Color) {
        if !look_nothing() && !look_tuna() {
            // p606: Apple's: one round-ended line, blue over a faint one
            let frac = self.glide2(rect_key(r, "progress"), frac.clamp(0.0, 1.0));
            let t = r.h.clamp(4.0, 6.0);
            let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
            self.p.fill_rounded_live(track, t * 0.5, Color::white(0.10));
            self.p.fill_rounded_live(Rect::new(r.x, track.y, (r.w * frac).max(t.min(r.w)), t), t * 0.5, color);
            return;
        }
        let h = (r.h * 2.6).clamp(8.0, 14.0);
        self.ticks(Rect::new(r.x, r.cy() - h * 0.5, r.w, h), frac, color);
    }

    /// Indeterminate progress: a bright stretch of ticks sliding along.
    pub fn progress_indeterminate(&mut self, r: Rect, _color: Color) {
        if look_nothing() {
            return self.glyph_sweep(r);
        }
        if look_tuna() {
            return self.tube_sweep(Rect::new(r.x, r.cy() - 3.0, r.w, 6.0));
        }
        // p606: Apple's: a blue light with a long soft tail runs along the line, again and again
        let t = r.h.clamp(4.0, 6.0);
        let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
        self.p.fill_rounded_live(track, t * 0.5, Color::white(0.10));
        let blue = crate::gfx::accent();
        let len = r.w * 0.45;
        let head = r.x + (epoch_secs() % 1.4) as f32 / 1.4 * (r.w + len);
        let (x0, x1) = ((head - len).max(r.x), head.min(r.right()));
        if x1 - x0 > 0.5 {
            let part = Rect::new(x0, track.y, x1 - x0, t);
            if let Some(g) = self.p.path(|b| b.rounded_rect(part, (t * 0.5).min(part.w * 0.5), false)) {
                self.p.fill_geometry_hgrad(&g, head - len, head, &[(0.0, blue.with_a(0.0)), (1.0, blue)]);
            }
        }
        self.fx.animate = true;
    }

    /// A record: dark disc, faint grooves, two sheen arcs that turn with it
    /// and a coloured label carrying the music note.
    pub fn vinyl(&mut self, r: Rect, angle: f32, label: Color, art: Option<&ImageData>) {
        let (cx, cy) = (r.cx(), r.cy());
        let rad = r.w.min(r.h) * 0.5;
        self.p.fill_circle(cx, cy, rad, Color::hex(0x0C0C0E));
        self.p.stroke_circle(cx, cy, rad - 0.5, 1.0, Color::white(0.16));
        for k in 1..=4 {
            self.p.stroke_circle(cx, cy, rad * (0.40 + 0.12 * k as f32), 0.6, Color::white(0.05));
        }
        let sheen = Color::white(0.08);
        self.p.arc(cx, cy, rad * 0.70, angle, 0.75, rad * 0.30, sheen);
        self.p.arc(cx, cy, rad * 0.70, angle + std::f32::consts::PI, 0.75, rad * 0.30, sheen);
        match art {
            // the cover is the record's label and turns with it
            Some(img) => {
                let lr = rad * 0.46;
                self.p.image_disc(img, cx, cy, lr, angle);
                self.p.stroke_circle(cx, cy, lr, 1.0, Color::black(0.55));
                self.p.fill_circle(cx, cy, rad * 0.055, Color::hex(0x0C0C0E));
                self.p.stroke_circle(cx, cy, rad * 0.055, 0.8, Color::white(0.25));
            }
            None => {
                let lr = rad * 0.38;
                self.p.fill_circle(cx, cy, lr, label.lerp(Color::black(1.0), 0.55));
                self.p.fill_circle(
                    cx + lr * 0.72 * angle.cos(),
                    cy + lr * 0.72 * angle.sin(),
                    rad * 0.035,
                    Color::white(0.45),
                );
                self.p.icon(Icon::Music, Rect::new(cx - lr * 0.5, cy - lr * 0.5, lr, lr), Color::white(0.95));
            }
        }
    }

    /// p612: the scrubber at `r` is held: its fill is exactly under the pointer, and goes on from there when let go.
    pub fn scrub_set(&mut self, r: Rect, frac: f32) {
        self.glide_set(rect_key(r, "scrub"), frac.clamp(0.0, 1.0));
    }

    /// Scrubber for the media player: a row of ticks that fills as the track
    /// plays (the last few warm towards yellow), with a tall playhead on the edge.
    pub fn scrubber(&mut self, r: Rect, frac: f32, hover: bool) {
        if look_droppy() {
            return crate::droppy::scrub_bar(self, r, frac, hover);
        }
        if look_nothing() {
            let frac = self.glide(rect_key(r, "scrub"), frac.clamp(0.0, 1.0));
            let grow = self.glide(rect_key(r, "scrub-hover"), if hover { 1.0 } else { 0.0 });
            self.glyph_bar(Rect::new(r.x, r.cy() - 3.0, r.w, 6.0), 0.0, frac, Color::white(1.0));
            if grow > 0.02 {
                self.p.fill_circle(r.x + r.w * frac, r.cy(), 2.2 + 1.8 * grow, NOTHING_RED.with_a(grow));
            }
            return;
        }
        if look_tuna() {
            let frac = self.glide(rect_key(r, "scrub"), frac.clamp(0.0, 1.0));
            let grow = self.glide(rect_key(r, "scrub-hover"), if hover { 1.0 } else { 0.0 });
            self.tube_bar(Rect::new(r.x, r.cy() - 5.0, r.w, 10.0), 0.0, frac, Color::white(1.0));
            // a bead on the bar
            let px = r.x + (r.w * frac).clamp(0.0, r.w);
            let k = 5.0 + 2.5 * grow;
            self.p.fill_circle(px, r.cy(), k + 3.0, TUNA_BLUE.with_a(0.25 + 0.25 * grow));
            self.p.fill_circle(px, r.cy(), k, Color::white(0.96));
            return;
        }
        if look_bloom() {
            let frac = self.glide(rect_key(r, "scrub"), frac.clamp(0.0, 1.0));
            let grow = self.glide(rect_key(r, "scrub-hover"), if hover { 1.0 } else { 0.0 });
            let t = 5.0 + 2.0 * grow;
            let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
            self.p.fill_rounded_live(track, t * 0.5, Color::white(0.2));
            let w = (r.w * frac).max(t.min(r.w));
            self.p.fill_rounded_live(Rect::new(r.x, track.y, w, t), t * 0.5, Color::white(0.96));
            if grow > 0.02 {
                let px = r.x + (r.w * frac).clamp(0.0, r.w);
                self.p.fill_circle(px, r.cy() + 1.0, 6.5 * grow, Color::black(0.3 * grow));
                self.p.fill_circle(px, r.cy(), 6.5 * grow, Color::white(grow));
            }
            return;
        }
    }

    /// Rounded card background, highlighted on hover when `interactive`.
    pub fn card(&mut self, r: Rect, interactive: bool) -> bool {
        let hover = interactive && self.hovered(r);
        if hover {
            self.hot = true;
        }
        // (the light under the pointer comes up and fades out softly)
        // (p612: at once, and a little brighter still while it is pressed)
        let h = if interactive {
            let p = self.pressed(r);
            self.light(rect_key(r, "card"), hover) + self.press_light(r, rect_key(r, "card-down"), p) * 0.9
        } else {
            0.0
        };
        if look_droppy() {
            self.p.fill_rounded(r, 12.0, Color::white(0.08 + 0.05 * h));
            return interactive && self.clicked(r);
        }
        if look_alcove() {
            // a soft grey tile, no border
            self.p.fill_rounded(r, 20.0, Color::white(0.07 + 0.04 * h));
            if interactive {
                self.glow(r, 20.0);
            }
            return interactive && self.clicked(r);
        }
        if look_tuna() {
            // a soft tile with a faint rim, like the launcher's
            self.p.fill_rounded(r, 20.0, Color::white(0.05 + 0.04 * h));
            self.p.stroke_rounded(r.inset(0.5), 19.5, 1.0, Color::white(0.08 + 0.06 * h));
            return interactive && self.clicked(r);
        }
        if look_bloom() {
            // a bordered, translucent group card
            self.p.fill_rounded(r, 18.0, Color::white(0.04 + 0.04 * h));
            self.p.stroke_rounded(r.inset(0.5), 18.0, 1.0, Color::white(0.1));
            return interactive && self.clicked(r);
        }
        // flat on black: no background until hovered
        if h > 0.002 {
            self.p.fill_rounded(r, 18.0, Color::white(0.05 * h));
        }
        interactive && self.clicked(r)
    }

    /// Flat list row: no background, a hairline underneath and a soft
    /// highlight when hovered, or `tint` for the row that is in use.
    pub fn row_bg(&mut self, row: Rect, hover: bool, tint: Option<Color>) {
        let p = self.pressed(row);
        let h = self.light(rect_key(row, "row-bg"), hover) + self.press_light(row, rect_key(row, "row-down"), p) * 0.9;
        if look_droppy() {
            self.p.fill_rounded(row, 11.0, tint.unwrap_or(Color::white(0.08 + 0.05 * h)));
            return;
        }
        if look_alcove() {
            let fill = match tint {
                Some(t) => t,
                None => Color::white(0.07 + 0.04 * h),
            };
            self.p.fill_rounded(row, 14.0, fill);
            self.glow(row, 14.0);
            return;
        }
        if look_tuna() {
            match tint {
                Some(_) => {
                    self.p.fill_rounded(row, 16.0, tuna_sel());
                    self.p.stroke_rounded(row.inset(0.5), 15.5, 1.0, tuna_rim());
                }
                None => {
                    if h > 0.002 {
                        self.p.fill_rounded(row, 16.0, Color::white(0.07 * h));
                    }
                }
            }
            return;
        }
        if look_bloom() {
            let fill = match tint {
                Some(t) => t,
                None => Color::white(0.04 + 0.04 * h),
            };
            self.p.fill_rounded(row, 14.0, fill);
            self.p.stroke_rounded(row.inset(0.5), 14.0, 1.0, Color::white(0.08));
            return;
        }
        match tint {
            Some(t) => self.p.fill_rounded(row, 14.0, t),
            None => {
                if h > 0.002 {
                    self.p.fill_rounded(row, 14.0, Color::white(0.05 * h));
                }
                self.p.fill_rect(
                    Rect::new(row.x + 12.0, row.bottom() - 0.5, (row.w - 24.0).max(0.0), 1.0),
                    Color::white(0.06),
                );
            }
        }
    }

    pub fn label(&mut self, s: &str, r: Rect, style: TextStyle) {
        self.p.text(s, r, &style);
    }

    /// Section header: small dim caps text.
    pub fn caption(&mut self, _s: &str, _r: Rect) {
        // section labels are gone: the content speaks for itself
    }

    /// Empty-state placeholder: icon + message centered in `r`.
    pub fn empty_state(&mut self, r: Rect, icon: Icon, msg: &str) {
        let is = 26.0;
        let total = is + 8.0 + 18.0;
        let top = r.cy() - total * 0.5;
        self.p.icon(icon, Rect::new(r.cx() - is * 0.5, top, is, is), Color::white(0.7));
        self.p.text(msg, Rect::new(r.x, top + is + 8.0, r.w, 18.0), &TextStyle::new(12.5, Color::white(0.86)).center());
    }
}

/// Seconds since process start, used to keep looping animations continuous.
pub fn epoch_secs() -> f32 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}
