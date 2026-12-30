//! Small reusable UI pieces for the settings, Wi-Fi, Bluetooth, Gemini and
//! notes pages: a single-line text field, a switch, a segmented control, a
//! slider and a selectable chip. Everything is immediate mode, like `Ui`.

use super::Key;
use crate::anim::Spring;
use crate::gfx::{Painter, TextStyle};
use crate::motion;
use crate::sys::clip;
use crate::ui::{rect_key, stop, StopKind, Ui};
use crate::util::{palette, Color, Rect, SendHwnd};

// ---------------------------------------------------------------------------
// Text field
// ---------------------------------------------------------------------------

/// A box's hint: grey, and still readable (4.8:1 or more in dark and light).
const HINT: Color = Color::white(0.56);

/// How lit the caret after `before` is: it fades softly out and in where the window keeps a clock for it, and stands
/// still elsewhere and while Windows' animations are off.
fn caret_light(before: &str, all: &str) -> f32 {
    if crate::ui::still() {
        return 1.0;
    }
    let t = crate::ui::caret_clock(0x5E77, &format!("{before}|{all}"));
    if crate::ui::wake_in(crate::ui::caret_wait_ms(t)) {
        crate::ui::caret_level(t)
    } else {
        1.0
    }
}

pub struct TextField {
    chars: Vec<char>,
    caret: usize,
    select_all: bool,
    max: usize,
    masked: bool,
    outline: bool,
}

impl TextField {
    pub fn new(max: usize) -> Self {
        Self { chars: Vec::new(), caret: 0, select_all: false, max, masked: false, outline: true }
    }

    /// Draw without the hairline border (a flat filled field).
    pub fn flat(mut self) -> Self {
        self.outline = false;
        self
    }

    /// Show bullets instead of the text (API keys, passwords).
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn set(&mut self, s: &str) {
        self.chars = s.chars().filter(|c| !c.is_control()).take(self.max).collect();
        self.caret = self.chars.len();
        self.select_all = false;
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.caret = 0;
        self.select_all = false;
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    fn insert(&mut self, s: &str) {
        if self.select_all {
            self.clear();
        }
        for c in s.chars().map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c }).filter(|c| !c.is_control()) {
            if self.chars.len() < self.max {
                self.chars.insert(self.caret, c);
                self.caret += 1;
            }
        }
    }

    /// Feed a key press. Returns true when Enter was pressed.
    pub fn key(&mut self, key: Key, hwnd: SendHwnd) -> bool {
        match key {
            Key::Char(c) => {
                let mut b = [0u8; 4];
                self.insert(c.encode_utf8(&mut b));
            }
            Key::Backspace => {
                if self.select_all {
                    self.clear();
                } else if self.caret > 0 {
                    self.caret -= 1;
                    self.chars.remove(self.caret);
                }
            }
            Key::Delete => {
                if self.select_all {
                    self.clear();
                } else if self.caret < self.chars.len() {
                    self.chars.remove(self.caret);
                }
            }
            Key::Left => {
                self.select_all = false;
                self.caret = self.caret.saturating_sub(1);
            }
            Key::Right => {
                self.select_all = false;
                self.caret = (self.caret + 1).min(self.chars.len());
            }
            Key::Home => {
                self.select_all = false;
                self.caret = 0;
            }
            Key::End => {
                self.select_all = false;
                self.caret = self.chars.len();
            }
            Key::SelectAll => self.select_all = !self.chars.is_empty(),
            Key::Paste => {
                if let Some(t) = clip::get_text(hwnd.hwnd()) {
                    self.insert(&t);
                }
            }
            Key::Copy | Key::Cut => {
                if !self.masked && self.select_all && !self.chars.is_empty() {
                    clip::set_text(hwnd.hwnd(), &self.text());
                    if key == Key::Cut {
                        self.clear();
                    }
                }
            }
            Key::Enter { .. } => return true,
            Key::Up | Key::Down | Key::Tab | Key::Escape | Key::Menu => {}
        }
        false
    }

    /// Draw the field. Returns true when it was clicked (the caller then
    /// gives it focus and asks the shell for keyboard input).
    pub fn draw(&mut self, ui: &mut Ui, r: Rect, hint: &str, accent: Color, focused: bool) -> bool {
        self.draw_round(ui, r, hint, accent, focused, 10.0)
    }

    /// A field with no box: just the text (at `size`) and its caret. Returns true when clicked.
    pub fn draw_bare(&mut self, ui: &mut Ui, r: Rect, hint: &str, focused: bool, size: f32) -> bool {
        if ui.hovered(r) {
            ui.hot = true;
        }
        stop(r, 8.0, StopKind::Text);
        let clicked = ui.clicked(r);
        let st = TextStyle::new(size, palette::TEXT);
        let shown: String = if self.masked { "•".repeat(self.chars.len()) } else { self.text() };
        if shown.is_empty() {
            ui.p.text(hint, r, &st.color(HINT));
        }
        let before: String =
            if self.masked { "•".repeat(self.caret) } else { self.chars[..self.caret].iter().collect() };
        let (cx, _) = ui.p.measure(&before, &st);
        let shift = (cx - r.w + 4.0).max(0.0);
        // (p614: what is typed fades out where there is more of it than the box shows)
        let more = ui.p.measure(&shown, &st).0 - shift - r.w;
        ui.p.push_row_clip(r, shift, more);
        if !shown.is_empty() {
            let (tw, _) = ui.p.measure(&shown, &st);
            if self.select_all && focused {
                ui.p.fill_rounded(
                    Rect::new(r.x - shift, r.cy() - size * 0.65, tw, size * 1.3),
                    4.0,
                    Color::white(0.25),
                );
            }
            ui.p.text(&shown, Rect::new(r.x - shift, r.y, tw + 20.0, r.h), &st);
        }
        if focused {
            let a = caret_light(&before, &shown);
            ui.p.fill_rect(Rect::new(r.x + cx - shift, r.cy() - size * 0.6, 2.0, size * 1.2), GLASS_BLUE.with_a(a));
        }
        ui.p.pop_clip();
        clicked
    }

    /// Same, with a custom corner radius (pass half the height for a pill).
    pub fn draw_round(&mut self, ui: &mut Ui, r: Rect, hint: &str, _accent: Color, focused: bool, radius: f32) -> bool {
        // p606: Apple's field: hardly a fill, a hairline, and a soft blue ring outside it that comes and goes with the
        // keyboard
        ui.p.fill_rounded(r, radius, Color::white(0.05));
        if self.outline {
            ui.p.stroke_rounded(r.inset(0.5), radius, 1.0, Color::white(0.08));
            let ring = ui.glide(rect_key(r, "field-ring"), if focused { 1.0 } else { 0.0 });
            if ring > 0.01 {
                ui.p.stroke_rounded(r.expand(1.5), radius + 1.5, 3.0, GLASS_BLUE.with_a(0.5 * ring));
            }
        }
        if ui.hovered(r) {
            ui.hot = true;
        }
        stop(r, radius, StopKind::Text);
        let clicked = ui.clicked(r);
        let tr = r.inset_xy((radius * 0.75).clamp(10.0, 18.0), 0.0);
        let st = TextStyle::new(13.0, palette::TEXT);
        let shown: String = if self.masked { "•".repeat(self.chars.len()) } else { self.text() };
        if shown.is_empty() {
            ui.p.text(hint, tr, &st.color(HINT));
        }
        let before: String =
            if self.masked { "•".repeat(self.caret) } else { self.chars[..self.caret].iter().collect() };
        let (cx, _) = ui.p.measure(&before, &st);
        let shift = (cx - tr.w + 4.0).max(0.0);
        let more = ui.p.measure(&shown, &st).0 - shift - tr.w;
        ui.p.push_row_clip(tr, shift, more);
        if !shown.is_empty() {
            let (tw, _) = ui.p.measure(&shown, &st);
            if self.select_all && focused {
                ui.p.fill_rounded(Rect::new(tr.x - shift, r.cy() - 9.0, tw, 18.0), 4.0, Color::white(0.25));
            }
            ui.p.text(&shown, Rect::new(tr.x - shift, tr.y, tw + 20.0, tr.h), &st);
        }
        if focused {
            let a = caret_light(&before, &shown);
            ui.p.fill_rect(Rect::new(tr.x + cx - shift, r.cy() - 8.0, 2.0, 16.0), GLASS_BLUE.with_a(a));
        }
        ui.p.pop_clip();
        clicked
    }
}

// ---------------------------------------------------------------------------
// Switch, segmented control, slider, chip
// ---------------------------------------------------------------------------

/// The macOS 27 switch centered in `r`: a blue track when on and a white capsule knob (Alcove: black and white).
/// Returns true when `r` was clicked. The knob moves like Apple's Liquid Glass: it lifts into a glass lens while
/// it is held or moving, glides across and settles back into the white capsule.
pub fn switch(ui: &mut Ui, r: Rect, on: bool, _accent: Color) -> bool {
    // (the Wi-Fi menu's switch, everywhere: its shape, scaled down to fit the room it is given, so it is never cut off)
    let tw = r.w.clamp(30.0, 54.0);
    let k = tw / 54.0;
    // (p631: in a row of the Settings window as large as in Apple's own, 36 by 16, its knob 21 by 13)
    let (th, knob, pad) = match tw <= 40.0 {
        true => (tw * 16.0 / 36.0, tw * 21.0 / 36.0, 1.5),
        false => (26.0 * k, 32.0 * k, 2.0 * k),
    };
    // p576: the track on whole screen pixels (half a pixel off, its edges and its knob's came out soft and chipped)
    let track = px_snap(Rect::centered(r.cx(), r.cy(), tw, th), ui.p.scale);
    let trr = track.h * 0.5;
    if ui.hovered(r) {
        ui.hot = true;
    }
    let key = rect_key(r, "switch");
    let target = if on { 1.0 } else { 0.0 };
    // (p612: it glides to the other end and stops there)
    // (p628: there in a quarter of a second, as Apple's in its own video of it)
    let pos = ui.spring(key, target, 0.28, 1.0);
    let t = pos.clamp(0.0, 1.0);
    // the same blue as the top bar's switches
    let on_col = GLASS_BLUE;
    // (p631: in a light window as pale as Apple's, with no line round it)
    let pale = crate::gfx::grey_flip();
    let off_col = Color::white(if pale { 0.105 } else { 0.20 });
    ui.p.fill_rounded(track, trr, off_col.lerp(on_col, t));
    ui.glow(track, trr);
    if t < 0.98 && !pale {
        ui.p.stroke_rounded(track.inset(0.5), trr, 1.0, Color::white(0.08 * (1.0 - t)));
    }
    // the knob turns into glass while it is held and for a moment after each flip, then settles back into white
    let since = flip_age(key, on);
    let still = crate::ui::still();
    if since < 0.7 && !still {
        ui.animate();
    }
    let lift_to = if ui.pressed(r) || (since < 0.24 && !still) { 1.0 } else { 0.0 };
    let lift = ui.spring(rect_key(r, "switch-lift"), lift_to, 0.16, 1.0);
    // the track as it looks under the glass (its colour over the dark panel)
    let under = crate::gfx::flipped(Color::rgba(0.27, 0.27, 0.29, 1.0)).lerp(on_col, t);
    // p576: a knob 22 tall, 2 in from the track (21 and 2.5 put its top and bottom edges on half pixels)
    // p590: the knob stays white in a window drawn light (its greys are turned round, the knob's must not be)
    let flip = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    let behind = if flip { Color::white(1.0) } else { PANEL_BEHIND };
    let pull = if still { 0.0 } else { flip_pull(since) };
    glass_knob(ui.p, track, pos, lift, pull, under, (knob, track.h - 2.0 * pad), pad, behind);
    crate::gfx::set_grey_flip(flip);
    stop(track, trr, StopKind::Press);
    ui.clicked(r)
}

thread_local! {
    /// Each switch: whether it was last on, and when it was flipped.
    static FLIPS: std::cell::RefCell<std::collections::HashMap<u64, (bool, Option<std::time::Instant>)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Seconds since the switch `key` was last flipped (a long time when it never was while showing).
fn flip_age(key: u64, on: bool) -> f32 {
    FLIPS.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 512 {
            m.clear();
        }
        let e = m.entry(key).or_insert((on, None));
        if e.0 != on {
            *e = (on, Some(std::time::Instant::now()));
        }
        e.1.filter(|_| !crate::anim::still()).map_or(9.0, |a| a.elapsed().as_secs_f32())
    })
}

/// p628: how far a switch's knob is pulled out of its shape (0 - 1), `el` seconds after it was flipped: read off Apple's video, picture by
/// picture: longest a tenth of a second after it set off, and back in its shape a little after it has arrived.
pub fn flip_pull(el: f32) -> f32 {
    let s = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    s(el / 0.10) * (1.0 - s((el - 0.13) / 0.21))
}

/// Apple's Liquid Glass switch knob. At rest a solid white capsule; while `lift` (0 - 1) is up it grows and turns
/// into real glass: what lies under it (the track `tr`, its colour as it looks `under`) is seen through it like
/// through a lens. `pos` (0 off - 1 on; a little past either end while it springs) places it on the track; `base`
/// is its size at rest and `pad` its gap from the track's ends; `behind` is roughly what the panel behind the
/// switch looks like (the glass covers what is under it and shows it bent, so it needs to know). `pull`: see `flip_pull`.
#[allow(clippy::too_many_arguments)]
pub fn glass_knob(
    p: &mut Painter<'_>,
    tr: Rect,
    pos: f32,
    lift: f32,
    pull: f32,
    under: Color,
    base: (f32, f32),
    pad: f32,
    behind: Color,
) {
    let x0 = tr.x + pad + base.0 * 0.5;
    let x1 = tr.right() - pad - base.0 * 0.5;
    let sc = p.scale.max(0.5);
    let trr = tr.h * 0.5;
    // (p609: its colours as they show now, dark on light glass)
    let (under, behind) = (crate::gfx::inked(under), crate::gfx::inked(behind));
    let scene = |x: f32, y: f32| -> [f32; 4] {
        let c = (0.5 - rr_sdf(x, y, tr, trr) * sc).clamp(0.0, 1.0);
        [under.r * c, under.g * c, under.b * c, c]
    };
    let pull = pulled(0.20 * pull);
    knob_at(p, x0 + (x1 - x0) * pos, tr.cy(), base, lift, pull, &SWITCH_GLASS, behind, &scene);
}

/// p628: a knob on its way is this much wider and lower (across, down), `d` of its width longer: as much both ways, as Apple's.
fn pulled(d: f32) -> (f32, f32) {
    (1.0 + d, 1.0 - 0.8 * d)
}

/// Apple's Liquid Glass slider: a thin track, filled with `fill` up to `frac` (0 - 1) and `empty` after it, and a
/// white capsule knob at the end of the fill that lifts into real glass while it is held (`lift` 0 - 1): the track
/// and its fill are seen through it, magnified and bent at its rim. `base` is the knob's size at rest; `behind` is
/// roughly what the panel behind the slider looks like.
#[allow(clippy::too_many_arguments)]
pub fn glass_slider(
    p: &mut Painter<'_>,
    track: Rect,
    frac: f32,
    lift: f32,
    fill: Color,
    empty: Color,
    base: (f32, f32),
    behind: Color,
) {
    let f = frac.clamp(0.0, 1.0);
    let th = track.h;
    let rr = th * 0.5;
    let filled = Rect::new(track.x, track.y, (track.w * f).max(th.min(track.w)), th);
    p.fill_rounded(track, rr, empty);
    p.fill_rounded(filled, rr, fill);
    // (p609: its colours as they show now, dark on light glass)
    let (fill, empty, behind) = (crate::gfx::inked(fill), crate::gfx::inked(empty), crate::gfx::inked(behind));
    let sc = p.scale.max(0.5);
    let scene = |x: f32, y: f32| -> [f32; 4] {
        let ce = (0.5 - rr_sdf(x, y, track, rr) * sc).clamp(0.0, 1.0) * empty.a;
        let cf = (0.5 - rr_sdf(x, y, filled, rr) * sc).clamp(0.0, 1.0) * fill.a;
        let k = 1.0 - cf;
        [fill.r * cf + empty.r * ce * k, fill.g * cf + empty.g * ce * k, fill.b * cf + empty.b * ce * k, cf + ce * k]
    };
    // (only while the pointer is over the slider or it is dragged: it grows in from a little smaller as it shows)
    let show = KNOB_SHOW.with(|k| k.replace(0.0)).max(lift).clamp(0.0, 1.0);
    if show < 0.01 {
        return;
    }
    let s = show * show * (3.0 - 2.0 * show);
    let a0 = p.alpha;
    p.alpha = a0 * s;
    let base = (base.0 * (0.6 + 0.4 * s), base.1 * (0.6 + 0.4 * s));
    // (stretched out while it moves forward, squeezed while it moves back, and softly back into its shape after)
    let pull = jelly(track, track.x + track.w * f, lift);
    knob_at(p, track.x + track.w * f, track.cy(), base, lift, pull, &SLIDER_GLASS, behind, &scene);
    p.alpha = a0;
}

thread_local! {
    /// Each slider's jelly: where its knob was, the stretch, how fast the stretch changes, when it was last drawn, its
    /// smoothed speed, which way it last moved (1 forward, -1 back) and when.
    #[allow(clippy::type_complexity)]
    static JELLY: std::cell::RefCell<Vec<(i64, f32, f32, f32, std::time::Instant, f32, f32, std::time::Instant)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A slider's knob is still stretched (keep drawing).
pub fn jelly_moving() -> bool {
    JELLY.with(|j| {
        j.borrow().iter().any(|e| (e.2.abs() > 0.003 || e.3.abs() > 0.05) && e.4.elapsed().as_secs_f32() < 0.5)
    })
}

/// How far a knob being dragged forward stretches (1 = twice as wide), and how far one dragged back squeezes. (p629: as it was before 628, as
/// asked: that one's stretch, a sixth whichever way it went, was Apple's own and looked dull here.)
const JELLY_FWD: f32 = 0.5;
const JELLY_BACK: f32 = 0.5;
/// How long after the knob last moved it still counts as being dragged that way (the pointer's moves come in steps).
const JELLY_HOLD: f32 = 0.11;
/// The pace of its spring: nearly in its new shape after a quarter of a second.
const JELLY_W: f32 = 20.5;

/// How much the knob of the slider on `track` is stretched (across, down) now that it is at `x`, `lift` showing whether
/// it is held. While it is dragged forward it stays stretched out (up to half as wide again, more the faster it goes), while
/// it is dragged back it stays squeezed (down to half as wide); once it stops, or is let go, it flows back into its shape
/// (p612: and no further: it wobbled like jelly).
fn jelly(track: Rect, x: f32, lift: f32) -> (f32, f32) {
    if crate::anim::still() {
        return (1.0, 1.0);
    }
    let key = ((track.y * 4.0).round() as i64) * 1_000_000 + (track.x * 4.0).round() as i64;
    let now = std::time::Instant::now();
    let shape = |d: f32| (1.0 + d, 1.0 / (1.0 + d).max(0.4).sqrt());
    JELLY.with(|j| {
        let mut j = j.borrow_mut();
        j.retain(|e| e.4.elapsed().as_secs_f32() < 5.0);
        let Some(e) = j.iter_mut().find(|e| e.0 == key) else {
            j.push((key, x, 0.0, 0.0, now, 0.0, 0.0, now));
            return (1.0, 1.0);
        };
        let dt = now.duration_since(e.4).as_secs_f32();
        e.4 = now;
        if dt <= 0.0005 {
            return shape(e.2);
        }
        // (it was not drawn for a while (hidden): start again from here, without a jump)
        if dt > 0.12 {
            e.1 = x;
            e.2 = 0.0;
            e.3 = 0.0;
            e.5 = 0.0;
            return (1.0, 1.0);
        }
        let dt = dt.min(0.05);
        // how fast the knob moves (points a second, forward positive), smoothed over the pointer's steps
        let v = (x - e.1) / dt;
        let moved = (x - e.1).abs() > 0.05;
        e.1 = x;
        if moved {
            e.6 = v.signum();
            e.7 = now;
            e.5 += (v.abs() - e.5) * (dt / 0.06).min(1.0);
        }
        let held = lift > 0.5;
        let going = held && now.duration_since(e.7).as_secs_f32() < JELLY_HOLD;
        if !going {
            e.5 *= (1.0 - dt / 0.08).max(0.0);
        }
        // (held stretched while it is dragged: most of the stretch at once, the rest as it goes faster)
        let amount = if going { (0.55 + 0.45 * (e.5 / 900.0).min(1.0)).min(1.0) } else { 0.0 };
        let target = if e.6 >= 0.0 { JELLY_FWD * amount } else { -JELLY_BACK * amount };
        // (a soft spring, in small steps so it stays steady: quick to stretch, and it never runs past its mark)
        let steps = (dt / 0.004).ceil().max(1.0) as i32;
        let h = dt / steps as f32;
        for _ in 0..steps {
            let off = e.2 - target;
            e.3 = crate::anim::arriving(off, e.3, JELLY_W);
            e.3 += (-JELLY_W * JELLY_W * off - 2.0 * JELLY_W * e.3) * h;
            e.2 += e.3 * h;
            if off * (e.2 - target) < 0.0 {
                (e.2, e.3) = (target, 0.0);
            }
        }
        e.2 = e.2.clamp(-0.6, 1.3);
        shape(e.2)
    })
}

thread_local! {
    /// How much the next slider's knob shows (0 - 1), set just before `glass_slider` (see `knob_show`).
    static KNOB_SHOW: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// How much the knob of the slider drawn next shows (0 hidden - 1 shown): the knob shows while the pointer is over
/// its slider or it is dragged, otherwise only the line shows (Apple's minimal look).
pub fn knob_show(v: f32) {
    KNOB_SHOW.with(|k| k.set(v));
}

/// p576: `r` with its edges on whole screen pixels (`sc` screen pixels a dip), so its outline is drawn crisp.
pub fn px_snap(r: Rect, sc: f32) -> Rect {
    let sc = sc.max(0.5);
    let s = |v: f32| (v * sc).round() / sc;
    let (x0, y0, x1, y1) = (s(r.x), s(r.y), s(r.right()), s(r.bottom()));
    Rect::new(x0, y0, (x1 - x0).max(1.0 / sc), (y1 - y0).max(1.0 / sc))
}

/// Signed distance from a point to a rounded rectangle (below 0 inside), in the same units. p593: with Apple's smooth
/// corners, as the rest of the app draws them (a capsule, as the switches and sliders are, stays a capsule).
fn rr_sdf(x: f32, y: f32, r: Rect, rr: f32) -> f32 {
    let (hx, hy) = (r.w * 0.5, r.h * 0.5);
    let (p, n) = crate::gfx::smooth_corner_shape(rr, hx.min(hy), crate::gfx::SMOOTHING);
    crate::gfx::smooth_rr_dist(x - r.cx(), y - r.cy(), hx, hy, p, n).0
}

/// How a knob turns into glass (p628: the switches' measured in Apple's own video of its glass controls): how much it grows, how wide it is
/// then (in heights; 0: it keeps its proportions), how thick the edge is that shows the line under the knob (in heights: along the straight
/// sides, and how much more at the rounded ends), and how far out the glass inside that edge looks (in heights).
struct GlassLook {
    grow: f32,
    wide: f32,
    rim: f32,
    cap: f32,
    push: f32,
    /// p629: the sliders' clear glass, as it was before 628: see `clear_lens`.
    clear: bool,
}

/// The switches' knob: a wide, clear lens a third taller than its track, which shows as a smaller pill inside it.
const SWITCH_GLASS: GlassLook = GlassLook { grow: 0.63, wide: 1.52, rim: 0.03, cap: 0.05, push: 0.8, clear: false };
/// The sliders' knob: it swells by a quarter (p606: as Apple's kit has it held); the line runs straight through its clear
/// middle.
const SLIDER_GLASS: GlassLook = GlassLook { grow: 0.26, wide: 0.0, rim: 0.0, cap: 0.0, push: 0.0, clear: true };

/// A knob centred at (`cx`, `cy`), `base` big at rest: a white capsule that grows (more so across) and turns into
/// glass as `lift` goes up, over what `scene` says lies under it (premultiplied colour at a point) on `behind`.
/// `pull`: how much wider and lower it is while it moves.
#[allow(clippy::too_many_arguments)]
fn knob_at(
    p: &mut Painter<'_>,
    cx: f32,
    cy: f32,
    base: (f32, f32),
    lift: f32,
    pull: (f32, f32),
    look: &GlassLook,
    behind: Color,
    scene: &dyn Fn(f32, f32) -> [f32; 4],
) {
    let l = lift.clamp(0.0, 1.0);
    let e = l * l * (3.0 - 2.0 * l);
    let h = base.1 * (1.0 + look.grow * e);
    let w = if look.wide > 0.0 {
        base.0 + (base.1 * (1.0 + look.grow) * look.wide - base.0) * e
    } else {
        base.0 * (1.0 + look.grow * e)
    };
    let k = Rect::centered(cx, cy, w * pull.0, h * pull.1);
    // p576: at rest its top and bottom edges sit on whole screen pixels (so the white capsule's outline is smooth all
    // the way round; it moves freely across, and while it lifts)
    let k = if e < 0.01 {
        let s = px_snap(k, p.scale);
        Rect::new(k.x, s.y, k.w, s.h)
    } else {
        k
    };
    let rad = k.h * 0.5;
    // p576: a soft shadow under the knob at rest, as Apple's (the hard dark hairline round it read as a chipped edge)
    if e < 0.99 {
        let a = 1.0 - e;
        p.fill_rounded(k.translate(0.0, 1.0).inset(-1.0), rad + 1.0, Color::black(0.06 * a));
        p.fill_rounded(k.translate(0.0, 0.5).inset(-0.5), rad + 0.5, Color::black(0.06 * a));
    }
    if e > 0.01 {
        // (p628: a soft shadow under a switch's lifted glass, as Apple's; the track's colour glowed round it)
        for i in 1..=if look.clear { 0 } else { 4 } {
            let s = 1.5 * i as f32;
            p.fill_rounded(k.translate(0.0, 2.0).inset(-s), rad + s, crate::gfx::keep(Color::black(0.022 * e)));
        }
        let (pic, pw, ph, px) = clear_lens(k, rad, p.scale.max(0.5), look, behind, scene);
        p.draw_pixels(pic, pw, ph, &px, e);
    }
    // the white knob melts into the glass as it lifts, and comes back as it settles
    if e < 0.99 {
        p.fill_rounded(k, rad, crate::gfx::keep(Color::white(0.99 * (1.0 - e))));
    }
}

/// p606: the held knob, worked out per pixel as Apple's kit shows it: clear glass. The glass is a breath lighter than what is behind, more
/// so toward its foot, and has the rim every piece of glass has (see `bevel_pixels`): a line of light along the top and the bottom, a dark
/// one down the sides. A slider's line runs straight through it at its own size and only flares a little right where it goes in and out at the
/// sides (p629: that again, as asked). p628: a switch's bends what is under it as in Apple's video: its very edge looks in to the middle;
/// inside that it looks outward (`push`), so its track shows as a smaller pill with clear glass all round.
/// Returns the place of the picture, its size and its pixels.
fn clear_lens(
    k: Rect,
    rad: f32,
    sc: f32,
    look: &GlassLook,
    behind: Color,
    scene: &dyn Fn(f32, f32) -> [f32; 4],
) -> (Rect, usize, usize, Vec<u32>) {
    // (a little room round it for the smooth edge)
    let (pw, ph) = (((k.w * sc).ceil() as usize + 7).min(400), ((k.h * sc).ceil() as usize + 7).min(400));
    // (on whole screen pixels, so the fine lines stay crisp while it moves)
    let (ox, oy) = (((k.x * sc).floor() - 3.0) / sc, ((k.y * sc).floor() - 3.0) / sc);
    let (cx, cy) = (k.cx(), k.cy());
    let straight = (k.w * 0.5 - rad).max(0.0);
    let bk = [behind.r * behind.a, behind.g * behind.a, behind.b * behind.a, behind.a];
    // (over a bright panel a third of dark, so the clear knob still reads, as before)
    let lum = 0.2126 * behind.r + 0.7152 * behind.g + 0.0722 * behind.b;
    // (p609: not on light glass with dark words: nothing is grey there)
    let dim = 0.35 * ((lum - 0.55) / 0.25).clamp(0.0, 1.0) * behind.a * (1.0 - crate::gfx::ink());
    let ease = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let mut px = vec![0u32; pw * ph];
    for j in 0..ph {
        let y = oy + (j as f32 + 0.5) / sc;
        for i in 0..pw {
            let x = ox + (i as f32 + 0.5) / sc;
            // how deep inside the edge (dips; below 0 outside), and which way the edge faces there
            let deep = -rr_sdf(x, y, k, rad);
            if deep < -1.0 - 0.5 / sc {
                continue;
            }
            let ex = ((x - cx).abs() - straight).max(0.0) * (x - cx).signum();
            let l = (ex * ex + (y - cy) * (y - cy)).sqrt().max(1e-4);
            let (nx, ny) = (ex / l, (y - cy) / l);
            // how much of this pixel lies between two depths
            let part = |a: f32, b: f32| ((deep * sc + 0.5).min(b * sc) - (deep * sc - 0.5).max(a * sc)).clamp(0.0, 1.0);
            let cover = (deep * sc + 0.5).clamp(0.0, 1.0);
            let mut c = [0f32; 4];
            if cover > 0.0 {
                let d = deep.max(0.0);
                let capf = (ex.abs() / rad.max(1e-3)).clamp(0.0, 1.0);
                let band = k.h * (look.rim + look.cap * capf * capf.sqrt());
                // (how far past that edge: the two ways of looking melt into each other over a pixel or so)
                let past = ((d - band) * sc + 0.5).clamp(0.0, 1.0);
                let mut q = [0f32; 4];
                if look.clear {
                    // (at the sides' very edge it looks a little further in toward the line: the line flares there)
                    let bend = 0.35 * nx.abs() * (1.0 - d / 2.5).clamp(0.0, 1.0);
                    q = scene(x, cy + (y - cy) * (1.0 - bend));
                } else if past < 1.0 {
                    let a = scene(x, cy + (y - cy) * (d / band).min(1.0).powf(1.3));
                    for n in 0..4 {
                        q[n] = a[n] * (1.0 - past);
                    }
                }
                if past > 0.0 && !look.clear {
                    let t = (1.0 - d / (k.h * 0.25)).max(0.0);
                    let out = look.push * k.h * t * t;
                    let a = scene(x + nx * out, y + ny * out);
                    for n in 0..4 {
                        q[n] += a[n] * past;
                    }
                }
                for n in 0..4 {
                    c[n] = q[n] + bk[n] * (1.0 - q[3]);
                }
                for v in c.iter_mut().take(3) {
                    *v *= 1.0 - dim;
                }
                c[3] = c[3] * (1.0 - dim) + dim;
                let foot = ((y - cy) / (k.h * 0.5)).clamp(-1.0, 1.0);
                let (top, bottom) = (ease((-ny - 0.57) / 0.35), ease((ny - 0.57) / 0.35));
                let lift = 0.045 + 0.075 * foot.max(0.0) + 0.03 * (-foot).max(0.0).powi(4);
                let glow = 0.05 * (-(deep.max(0.0) / 1.5).powi(2)).exp() * (top + bottom);
                let lit = lift + glow + part(0.0, 1.0) * (0.10 * top + 0.12 * bottom);
                // (light: laid over what shows through)
                for v in c.iter_mut() {
                    *v = (*v + lit * (1.0 - *v)) * cover;
                }
            }
            // p609: the thin dark line down the sides, in the light one's place and as wide (one pixel)
            let side = 1.0 - ease((ny.abs() - 0.57) / 0.35);
            // (p628: a faint one on a switch's: Apple's have next to none)
            let shade = part(0.0, 1.0) * if look.clear { 0.70 } else { 0.28 } * side * cover;
            for v in c.iter_mut().take(3) {
                *v *= 1.0 - shade;
            }
            c[3] += shade * (1.0 - c[3]);
            let to8 = |v: f32| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
            px[j * pw + i] = (to8(c[3]) << 24) | (to8(c[0]) << 16) | (to8(c[1]) << 8) | to8(c[2]);
        }
    }
    (Rect::new(ox, oy, pw as f32 / sc, ph as f32 / sc), pw, ph, px)
}

thread_local! {
    /// The value each slider was last set to, and when (see `held_value`).
    static HELD: std::cell::RefCell<std::collections::HashMap<u64, (f32, std::time::Instant)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// A slider was set to `v` (dragged or clicked): it keeps showing that value until the real one catches up.
pub fn hold_value(key: u64, v: f32) {
    HELD.with(|h| {
        h.borrow_mut().insert(key, (v, std::time::Instant::now()));
    });
}

/// What a slider shows when it is not held: the value it was last set to, for up to a second and a half while the
/// real value (the system's or the settings') still says something else, then the real value. So a slider that is let
/// go stays exactly there instead of jumping back first.
pub fn held_value(key: u64, real: f32) -> f32 {
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        let cur = h.get(&key).copied();
        match cur {
            Some((v, at)) if at.elapsed().as_secs_f32() < 1.5 && (v - real).abs() > 0.004 => v,
            Some(_) => {
                h.remove(&key);
                real
            }
            None => real,
        }
    })
}

/// The grey of the sliders' line (the volume mixer, the Control Center, the big player).
pub const GLASS_GREY: Color = Color::rgba(0.84, 0.84, 0.86, 0.95);

/// The blue of the switches and sliders when on / filled.
/// (p631: macOS 27's own, the same everywhere: see `gfx::WORDS_BLUE`)
pub const GLASS_BLUE: Color = crate::gfx::WORDS_BLUE;
/// Roughly what the notch's and the settings' dark panels look like behind a switch or a slider.
pub const PANEL_BEHIND: Color = Color::rgba(0.07, 0.07, 0.08, 1.0);

/// Row of mutually exclusive options. Returns the index that was clicked.
pub fn segmented(ui: &mut Ui, r: Rect, labels: &[&str], selected: Option<usize>, _accent: Color) -> Option<usize> {
    // p631: as macOS 27's in its Settings: a grey bar of 24 with corners of 6.75, the chosen part filled blue to its full height
    // with white words, and thin lines between the parts that are not chosen
    let r = Rect::new(r.x, r.cy() - 12.0, r.w, 24.0);
    const RAD: f32 = 6.75;
    ui.p.fill_rounded(r, RAD, Color::white(0.08));
    let n = labels.len().max(1) as f32;
    let w = r.w / n;
    // the blue highlight glides to the chosen option
    let pos = selected.map(|i| i as f32);
    let slide =
        ui.spring(rect_key(r, "segmented"), pos.unwrap_or(0.0), crate::motion::SNAPPY.0, crate::motion::SNAPPY.1);
    let flip = crate::gfx::grey_flip();
    for i in 1..labels.len() {
        // (a line fades away as the blue comes up to it)
        let far = if pos.is_some() { ((slide + 0.5 - i as f32).abs() - 0.5).clamp(0.0, 1.0) } else { 1.0 };
        if far > 0.01 {
            let h = r.h * 0.5;
            ui.p.fill_rect(Rect::new(r.x + i as f32 * w - 0.5, r.cy() - h * 0.5, 1.0, h), Color::white(0.18 * far));
        }
    }
    if pos.is_some() {
        let pill = Rect::new(r.x + slide * w, r.y, w, r.h);
        ui.p.fill_rounded(pill, RAD, GLASS_BLUE);
    }
    stop(r, RAD, StopKind::Pick(labels.len(), selected));
    let mut hit = None;
    for (i, label) in labels.iter().enumerate() {
        let seg = Rect::new(r.x + i as f32 * w, r.y, w, r.h);
        let (hover, press) = ui.touch(seg, "segment");
        let near = if pos.is_some() { (1.0 - (slide - i as f32).abs()).clamp(0.0, 1.0) } else { 0.0 };
        let lit = (0.08 * hover + 0.07 * press) * (1.0 - near);
        if lit > 0.002 {
            ui.p.fill_rounded(seg.inset(2.0), RAD - 2.0, Color::white(lit));
        }
        let fg = crate::gfx::flipped(Color::white(0.85)).lerp(Color::white(1.0), near);
        crate::gfx::set_grey_flip(false);
        ui.p.text(label, seg, &TextStyle::new(12.0, fg).medium().center());
        crate::gfx::set_grey_flip(flip);
        if ui.clicked(seg) {
            hit = Some(i);
        }
    }
    hit
}

thread_local! {
    /// The slider the pointer took hold of (it follows the pointer until the button is let go, wherever that goes).
    static DRAGGED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The track of a slider drawn across `r`, and where on it (0 - 1) an x is.
fn slider_track(r: Rect) -> Rect {
    Rect::new(r.x + 14.0, r.cy() - 3.0, (r.w - 28.0).max(8.0), 6.0)
}

/// The x of the place `v` (0 - 1) on a slider drawn across `r`.
pub fn slider_x(r: Rect, v: f32) -> f32 {
    let t = slider_track(r);
    t.x + t.w * v.clamp(0.0, 1.0)
}

/// Is the slider across `r` held by the pointer now?
pub fn slider_held(ui: &Ui, r: Rect) -> bool {
    let key = rect_key(r, "slider-hold");
    let Some((dx, dy)) = ui.input.down else { return false };
    if !r.contains(dx, dy) {
        return false;
    }
    if DRAGGED.with(|d| d.get()) != Some(key) && ui.pressed(r) {
        DRAGGED.with(|d| d.set(Some(key)));
    }
    DRAGGED.with(|d| d.get()) == Some(key)
}

/// What the slider across `r` shows now: the pointer's place while it is held, else its value. For the words beside
/// it, which then change with it.
pub fn slider_shown(ui: &Ui, r: Rect, frac: f32) -> f32 {
    match ui.input.mouse {
        Some((mx, _)) if slider_held(ui, r) => {
            let t = slider_track(r);
            ((mx - t.x) / t.w).clamp(0.0, 1.0)
        }
        _ => held_value(rect_key(r, "slider-hold"), frac.clamp(0.0, 1.0)),
    }
}

/// Apple's Liquid Glass slider across `r`: a thin track filled in blue up to the value and a white capsule knob
/// that lifts into a glass lens while it is dragged. While the button is held the knob follows the mouse (also when
/// it strays off the slider); the new value (0..1) is returned once, when the button is released, so callers can
/// write it to the config without spamming the file.
pub fn slider(ui: &mut Ui, r: Rect, frac: f32, _accent: Color) -> Option<f32> {
    let track = slider_track(r);
    let at = |mx: f32| ((mx - track.x) / track.w).clamp(0.0, 1.0);
    let held = slider_held(ui, r);
    let hk = rect_key(r, "slider-hold");
    let shown = slider_shown(ui, r, frac);
    if held {
        hold_value(hk, shown);
        ui.animate();
    }
    if ui.hovered(r) || held {
        ui.hot = true;
    }
    let lift = ui.spring(rect_key(r, "slider-lift"), if held { 1.0 } else { 0.0 }, 0.22, 1.0);
    // p606: as Apple's, the white knob is always there, and held it turns to clear glass
    knob_show(1.0);
    // p590: the knob stays white in a window drawn light; the track is turned round by hand
    let flip = crate::gfx::grey_flip();
    let (rest, behind) =
        if flip { (Color::black(0.10), Color::white(1.0)) } else { (Color::white(0.09), PANEL_BEHIND) };
    // (the empty part of the line lights up a little while the knob is held)
    let rest = rest.with_a(rest.a + 0.07 * lift.clamp(0.0, 1.0));
    crate::gfx::set_grey_flip(false);
    glass_slider(ui.p, track, shown, lift, GLASS_BLUE, rest, (24.0, 20.0), behind);
    crate::gfx::set_grey_flip(flip);
    stop(r, 12.0, StopKind::Slide(shown));
    let clicked = ui.clicked(r);
    let (press, release) = ui.input.click?;
    let mine = DRAGGED.with(|d| d.get()) == Some(hk) && r.contains(press.0, press.1);
    if !(clicked || mine) {
        return None;
    }
    DRAGGED.with(|d| d.set(None));
    ui.fx.redraw = true;
    let v = at(release.0);
    hold_value(hk, v);
    Some(v)
}

/// Selectable chip: filled with the accent when `on`, with an optional
/// badge number (selection order). Returns true when clicked.
pub fn chip(ui: &mut Ui, r: Rect, label: &str, on: bool, badge: Option<usize>, _accent: Color) -> bool {
    // p612: lit, pressed and chosen all ease (they jumped)
    let (h, p) = ui.touch(r, "chip-touch");
    let a = ui.glide_in(rect_key(r, "chip-on"), if on { 1.0 } else { 0.0 }, 0.07);
    let bg = Color::white(0.05 + 0.05 * h + 0.05 * p).lerp(Color::white(0.94 + 0.06 * h), a);
    let was = ui.press_begin(r, p);
    ui.p.fill_rounded(r, 10.0, bg);
    let fg = palette::TEXT_DIM.lerp(palette::INK, a);
    let tr = if badge.is_some() { Rect::new(r.x + 26.0, r.y, r.w - 32.0, r.h) } else { r.inset_xy(8.0, 0.0) };
    let st = TextStyle::new(12.0, fg).medium();
    ui.p.text(label, tr, &if badge.is_some() { st } else { st.center() });
    if let Some(n) = badge {
        let b = Rect::new(r.x + 7.0, r.cy() - 8.0, 16.0, 16.0);
        ui.p.fill_circle(b.cx(), b.cy(), 8.0, Color::black(0.14));
        ui.p.text(&n.to_string(), b, &TextStyle::new(10.5, palette::INK).semibold().center());
    }
    ui.press_end(was);
    stop(r, 10.0, StopKind::Press);
    ui.clicked(r)
}

/// Apply the mouse wheel to a scroll offset for a list `area` whose content
/// is `content_h` tall.
/// p612: draw the list at what this returns: it follows the wheel smoothly, a touchpad closely, and gives a little at
/// its ends (`off` is where it is going). A list that fits leaves the wheel to the pages.
pub fn scroll(ui: &mut Ui, area: Rect, off: &mut f32, content_h: f32) -> f32 {
    let most = (content_h - area.h).max(0.0);
    let w = if most > 0.5 { ui.wheel(area) } else { 0.0 };
    ui.scrolled(rect_key(Rect::new(area.x, area.y, area.w, 0.0), "list"), off, -w * 52.0, most, area.h)
}

/// p612: the things in a list, each with a place of its own: when one goes the others close up, when one comes they make
/// room for it and it fades in (they jumped). Costs nothing while the list stays as it is.
#[derive(Default)]
pub struct Rows {
    /// What it is, where it is and how much of it shows.
    all: Vec<(u64, Spring, Spring)>,
    at: Option<std::time::Instant>,
    showing: u32,
}

impl Rows {
    /// Call it once in every drawing, before the rows: `n` of them, `pitch` apart, `id` tells the i-th from the others.
    pub fn place(&mut self, ui: &mut Ui, n: usize, pitch: f32, id: impl Fn(usize) -> u64) {
        let gap = self.at.map_or(f32::MAX, |t| ui.now.saturating_duration_since(t).as_secs_f32());
        self.at = Some(ui.now);
        // (a page that was away shows its list as it is now)
        let showing = crate::ui::showing();
        let seen = std::mem::replace(&mut self.showing, showing) == showing
            && gap < f32::MAX
            && !crate::ui::still()
            && !crate::anim::still();
        if self.all.len() != n || self.all.iter().enumerate().any(|(i, r)| r.0 != id(i)) {
            let mut old = std::mem::take(&mut self.all);
            for i in 0..n {
                let id = id(i);
                self.all.push(match old.iter().position(|r| r.0 == id) {
                    Some(k) => old.swap_remove(k),
                    None => {
                        let (y, a) = (motion::SMOOTH, motion::SMOOTH);
                        (id, Spring::new(i as f32 * pitch, y.0, y.1), Spring::unit(0.0, a.0, a.1))
                    }
                });
            }
        }
        let dt = if gap > 0.12 { 1.0 / 60.0 } else { gap.min(0.05) };
        let mut moving = false;
        for (i, (_, y, a)) in self.all.iter_mut().enumerate() {
            y.set_target(i as f32 * pitch);
            a.set_target(1.0);
            if seen {
                moving |= y.step(dt) | a.step(dt);
            } else {
                y.finish();
                a.finish();
            }
        }
        if moving {
            ui.list_moves();
        }
    }

    /// How far down (or along) the i-th is, and how much of it shows (0..1).
    pub fn at(&self, i: usize) -> (f32, f32) {
        self.all.get(i).map_or((0.0, 1.0), |r| (r.1.value, r.2.value.clamp(0.0, 1.0)))
    }
}

/// A name for something in a list (see `Rows`).
pub fn row_id(of: &impl std::hash::Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    of.hash(&mut h);
    std::hash::Hasher::finish(&h)
}

/// Quote a string for the config file.
pub fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::toml_str;

    #[test]
    fn quotes() {
        assert_eq!(toml_str("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }
}
