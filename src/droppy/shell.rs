//! p636: the Droppy look's island (a part of `app`): how large it is, how it moves, and what is drawn in it. See `droppy/mod.rs`.

use super::*;
use crate::droppy::{self, Glyph, GREY};

/// How the page that goes looks, second by second, and the one that comes: read off a page change filmed at 30 pictures a second. The
/// old one is gone in a tenth of a second, the new one clears out of a blur (in points).
const GO_A: [(f32, f32); 4] = [(0.0, 1.0), (0.033, 0.95), (0.067, 0.45), (0.1, 0.0)];
const GO_B: [(f32, f32); 4] = [(0.0, 0.0), (0.033, 3.0), (0.067, 11.0), (0.1, 14.0)];
const COME_A: [(f32, f32); 7] =
    [(0.067, 0.0), (0.1, 0.15), (0.133, 0.4), (0.167, 0.62), (0.2, 0.8), (0.233, 0.92), (0.3, 1.0)];
const COME_B: [(f32, f32); 11] = [
    (0.067, 10.0),
    (0.1, 9.0),
    (0.133, 7.0),
    (0.167, 5.5),
    (0.2, 4.0),
    (0.233, 3.0),
    (0.267, 2.0),
    (0.3, 1.3),
    (0.333, 0.7),
    (0.367, 0.3),
    (0.4, 0.0),
];
const TURN_SECS: f32 = 0.4;
/// The first page comes this much later than one that takes another's place: the body, all black, opens first.
const LAG: f32 = 0.1;
/// The closed island's own content is back this long after a close.
const BACK: f32 = 0.2;
/// A close goes down to the bare island first; what goes on then grows out of it (six closes in five films: after 0.22 to 0.24).
const BARE: f32 = 0.235;
/// The bubble of a second thing going on beside the island.
const BUBBLE: (f32, f32) = (39.0, 7.6);

/// Something that comes and goes: where it began, and when.
#[derive(Clone, Copy)]
struct Fade {
    on: bool,
    at: Instant,
    from: f32,
}

impl Fade {
    fn new(now: Instant) -> Self {
        Self { on: false, at: now, from: 0.0 }
    }

    /// How much of it is there: it waits `wait`, takes `come` to come and `go` to go (seconds).
    fn level(&self, now: Instant, sp: f32, wait: f32, come: f32, go: f32) -> f32 {
        let e = now.saturating_duration_since(self.at).as_secs_f32() * sp;
        if self.on {
            let w = wait * (1.0 - self.from);
            self.from + (1.0 - self.from) * smoothstep(0.0, come, e - w)
        } else {
            self.from * (1.0 - smoothstep(0.0, go, e))
        }
    }

    fn turn(&mut self, on: bool, now: Instant, level: f32) {
        if self.on != on {
            *self = Self { on, at: now, from: level };
        }
    }
}

/// What the island remembers from one frame to the next.
pub(super) struct Isle {
    open: Fade,
    act: Fade,
    peek: Fade,
    sec: Fade,
    /// The pictures of the page that goes and the one that comes, and of the small things as they blur.
    old: Option<Snapshot>,
    new: Option<Snapshot>,
    /// The last peek and the last activity, kept while they fade.
    last_peek: Option<Peek>,
    last_act: Option<Activity>,
    last_sec: Option<Activity>,
    /// Where the level bars of the page are.
    wave: Option<(Rect, Color, Color, bool)>,
    pub(super) glass: bool,
    /// Until then a closing island is the bare one.
    bare: Option<Instant>,
}

impl Isle {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        let f = Fade::new(now);
        Self {
            open: f,
            act: f,
            peek: f,
            sec: f,
            old: None,
            new: None,
            last_peek: None,
            last_act: None,
            last_sec: None,
            wave: None,
            glass: false,
            bare: None,
        }
    }

    /// Nothing is kept once the look is changed or the island is at rest.
    pub(super) fn clear(&mut self) {
        self.old = None;
        self.new = None;
        self.wave = None;
    }

    /// (frames are needed until then)
    pub(super) fn waits(&self) -> bool {
        self.bare.is_some()
    }
}

/// What kind of thing a peek is drawn as.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// Volume, brightness: a slim capsule with the level.
    Level,
    /// A lock key, the microphone, a greeting: a capsule with a symbol and a word.
    Word,
    /// A message, a download, a device: a wide round card.
    Card,
}

fn shape_of(p: &Peek) -> Shape {
    if matches!(p.key, Some("locks" | "osd-mic" | "devices")) {
        Shape::Word
    } else if p.is_hud() {
        Shape::Level
    } else if p.scan || p.is_compact() {
        Shape::Word
    } else {
        Shape::Card
    }
}

/// What a small capsule says: "Caps Lock \u{00b7} On", "Microphone \u{00b7} Muted".
fn word_of(p: &Peek) -> String {
    match &p.trailing {
        Trailing::Level { text: Some(t), .. } if !t.is_empty() => t.clone(),
        _ if p.title.is_empty() => p.subtitle.clone(),
        _ if p.subtitle.is_empty() || p.subtitle.chars().count() > 16 => p.title.clone(),
        _ => format!("{} \u{00b7} {}", p.title, p.subtitle),
    }
}

/// How wide the closed island is for what goes on.
fn act_width(a: &Activity, notch: bool) -> f32 {
    let side = |s: &Slot| match s {
        Slot::Text(t, _) => 16.0 + 7.4 * t.chars().count() as f32,
        Slot::Empty => 0.0,
        Slot::Battery { .. } => 46.0,
        _ => 32.0,
    };
    let need = side(&a.left) + side(&a.right);
    if notch {
        // (the notch of a Mac is 186 wide, and 29 more on each side with music)
        (186.0 + need * 0.9).max(244.0)
    } else {
        (70.0 + need).clamp(134.0, 260.0)
    }
}

impl App {
    /// It hangs from the top edge.
    fn droppy_notch(&self) -> bool {
        !self.island_now()
    }

    pub(super) fn droppy_targets(&self) -> Targets {
        let notch = self.droppy_notch();
        let (w, h) = if notch { (186.0, 32.0) } else { (58.0, 33.0) };
        let mut t = Targets {
            w,
            h,
            r: if notch { 10.0 } else { h * 0.5 },
            ear: if notch { 6.0 } else { 0.0 },
            glass: 0.0,
            compact: false,
            peek: false,
            exp: false,
            shown: !(self.user_hidden || self.fs_hidden),
            sec: false,
        };
        match self.mode {
            Mode::Expanded => {
                (t.w, t.h) = droppy::page_size(&self.cfg, &self.modules, &self.started, self.page);
                t.r = droppy::PANEL_R.min(t.h * 0.5);
                // (a running clock is one line: a capsule)
                if t.h < 90.0 {
                    t.r = t.h * 0.5;
                }
                t.ear = if notch { 27.5 } else { 0.0 };
                t.glass = 1.0;
                t.exp = true;
            }
            Mode::Peek => {
                t.peek = true;
                match self.peek.as_ref().map(|p| shape_of(&p.peek)) {
                    Some(Shape::Card) => (t.w, t.h) = (404.0, 82.0),
                    Some(Shape::Level) => (t.w, t.h) = (if notch { 322.0 } else { 262.0 }, 34.5),
                    Some(Shape::Word) => {
                        let n = self
                            .peek
                            .as_ref()
                            .map_or(0, |p| p.peek.title.chars().count() + p.peek.subtitle.chars().count().min(14));
                        t.w = (74.0 + 7.2 * n as f32).clamp(150.0, 340.0) + if notch { 110.0 } else { 0.0 };
                        t.h = 34.5;
                    }
                    None => {}
                }
                t.r = if notch { (t.h * 0.34).min(28.0) } else { t.h * 0.5 };
            }
            Mode::Idle => {
                if let Some(a) = &self.activity {
                    t.w = act_width(a, notch);
                    t.h = if notch { 32.0 } else { 34.5 };
                    t.compact = true;
                    t.sec = self.secondary.is_some() && t.shown;
                } else {
                    let g = self.idle_glances();
                    if !g.is_empty() {
                        let need: f32 = g.iter().map(|g| glance_w(g)).sum::<f32>() + 20.0;
                        t.w = t.w.max(need);
                        t.compact = true;
                    }
                    match self.cfg.general.idle_style.as_str() {
                        "hidden" if !self.hovering => t.shown = false,
                        "pill" if !self.hovering => {
                            (t.w, t.h, t.compact) = (if notch { 90.0 } else { 48.0 }, 7.0, false)
                        }
                        _ if self.hovering && !notch => t.w = t.w.max(142.0),
                        _ if self.hovering => t.w = t.w.max(196.0),
                        _ => {}
                    }
                }
                if self.drop.bare.is_some() && t.compact {
                    (t.w, t.h) = (w, h);
                }
                if !notch {
                    t.r = t.h * 0.5;
                }
            }
        }
        t
    }

    fn droppy_speed(&self) -> f32 {
        self.cfg.appearance.animation_speed.max(0.25)
    }

    /// How far the open page, the closed island's content, a peek and the bubble are in.
    fn droppy_levels(&self, now: Instant) -> (f32, f32, f32, f32) {
        let sp = self.droppy_speed();
        let d = &self.drop;
        (
            d.open.level(now, sp, LAG + 0.067, 0.24, 0.07),
            d.act.level(now, sp, 0.04, 0.16, 0.08),
            d.peek.level(now, sp, 0.07, 0.18, 0.09),
            d.sec.level(now, sp, 0.05, 0.2, 0.12),
        )
    }

    pub(super) fn droppy_retarget(&mut self) {
        if self.launcher_island && self.mode != Mode::Expanded && self.anim.exp.value < 0.04 {
            self.launcher_island = false;
        }
        crate::ui::set_island(self.island_now());
        let now = Instant::now();
        let sp = self.droppy_speed();
        if self.mode != Mode::Idle {
            self.drop.bare = None;
        } else if self.drop.open.on && !crate::anim::still() {
            self.drop.bare = Some(now + Duration::from_secs_f32(BARE * self.cfg.appearance.close_time / sp));
        } else if self.drop.bare.is_some_and(|t| now >= t) {
            self.drop.bare = None;
        }
        let t = self.droppy_targets();
        let (lo, la, lp, ls) = self.droppy_levels(now);
        let was_open = self.drop.open.on;
        if was_open && !t.exp {
            // (its picture as it goes: the page that had just come, or a new one of it)
            self.drop.old = None;
        }
        self.drop.open.turn(t.exp, now, lo);
        // (what comes back after a close waits until the body has shrunk)
        let back = now + Duration::from_secs_f32(if was_open && !t.exp { BACK / sp } else { 0.0 });
        self.drop.act.turn(t.compact, if t.compact { back } else { now }, la);
        self.drop.peek.turn(t.peek, if t.peek { back } else { now }, lp);
        self.drop.sec.turn(t.sec, if t.sec { back } else { now }, ls);
        if let Some(p) = &self.peek {
            self.drop.last_peek = Some(p.peek.clone());
        }
        if t.compact {
            self.drop.last_act = self.activity.clone();
        }
        if self.secondary.is_some() {
            self.drop.last_sec = self.secondary.clone();
        }

        // the body: one spring for its size, its corners with it
        let b = (self.cfg.appearance.bounce / 0.3).clamp(0.0, 2.0);
        let z = |x: f32| (1.0 - (1.0 - x) * b).clamp(0.3, 1.0);
        let turning = t.exp && self.page_from.is_some();
        // (how long it has been opening or closing)
        let ap = &self.cfg.appearance;
        let since = now.saturating_duration_since(self.drop.open.at).as_secs_f32() * sp;
        let (opening, closing) = (since / ap.open_time.max(0.1), since / ap.close_time.max(0.1));
        let a = &mut self.anim;
        let (resp, damp) = if turning || (t.exp && opening > 0.7) {
            (0.34, 0.86)
        } else if t.exp {
            (0.4 * self.cfg.appearance.open_time, 0.75)
        } else if t.peek {
            (0.37, 0.8)
        } else if self.drop.bare.is_some() || (closing < 0.6 && !t.compact) {
            (0.33 * self.cfg.appearance.close_time, 0.82)
        } else if closing < 0.9 {
            // (what goes on grows out of the bare island)
            (0.35 * self.cfg.appearance.close_time, 0.8)
        } else {
            (0.38, 0.72)
        };
        for s in [&mut a.w, &mut a.h] {
            s.set_params(resp / sp, z(damp));
        }
        a.w.set_target(t.w);
        a.h.set_target(t.h);
        for s in [&mut a.r, &mut a.ear] {
            s.set_params(resp / sp, 1.0);
        }
        a.r.set_target(t.r);
        a.ear.set_target(t.ear);
        a.glass.set_target(t.glass);
        a.shown.set_params(0.42 / sp, z(0.85));
        a.shown.set_target(if t.shown { 1.0 } else { 0.0 });
        a.split.set_target(0.0);
        a.sec.set_params(0.38 / sp, z(0.76));
        a.sec.set_target(if t.sec { 1.0 } else { 0.0 });
        // (the other parts of the app ask these how far things are)
        for (s, on) in [(&mut a.compact, t.compact), (&mut a.peek, t.peek), (&mut a.exp, t.exp)] {
            s.set_params(if on { 0.24 } else { 0.14 } / sp, 1.0);
            s.set_target(if on { 1.0 } else { 0.0 });
        }
    }

    /// The page is there and can be used (before that a click waits for it, see `keep_early_click`).
    pub(super) fn droppy_coming(&self, now: Instant) -> bool {
        self.droppy_levels(now).0 < 0.75
            || (self.page_from.is_some() && self.droppy_turn(now).is_some_and(|e| curve(&COME_A, e) < 0.75))
    }

    /// Seconds into a page change.
    fn droppy_turn(&self, now: Instant) -> Option<f32> {
        self.page_from?;
        let sp = self.droppy_speed() / self.cfg.appearance.page_time;
        Some(now.saturating_duration_since(self.page_at).as_secs_f32() * sp)
    }

    pub(super) fn droppy_turned(&self, now: Instant) -> bool {
        self.droppy_turn(now).is_none_or(|e| e >= TURN_SECS)
    }

    fn droppy_spots(&self) -> Vec<droppy::Spot> {
        droppy::spots(&self.cfg, &self.modules, &self.started)
    }

    /// Where the pill of pages is while the island is open.
    pub(super) fn droppy_pill(&self) -> Option<Rect> {
        if self.mode != Mode::Expanded && !self.drop.open.on && self.anim.exp.value < 0.02 {
            return None;
        }
        if !self.cfg.droppy.pages || matches!(self.page, modules::alcove_launcher::ID) {
            return None;
        }
        let w = droppy::pill_w(&self.droppy_spots());
        let b = self.body_rect();
        Some(Rect::new(b.cx() - w * 0.5, b.bottom() + droppy::PILL_GAP, w, droppy::PILL_H))
    }

    pub(super) fn droppy_bubble(&self) -> Rect {
        let b = self.body_rect();
        let k = self.anim.sec.value;
        let (w, gap) = BUBBLE;
        Rect::new(b.right() - w + (w + gap) * k, b.y, w, b.h.min(34.5))
    }

    /// The pointer is over the island, its bubble or its pill (with the way down to it).
    pub(super) fn droppy_zone(&self, x: f32, y: f32) -> bool {
        let b = self.body_rect();
        let top = if self.droppy_notch() { 0.0 } else { b.y.min(0.0) };
        if Rect::new(b.x, top, b.w, b.bottom() - top).contains(x, y) {
            return true;
        }
        let w = if self.droppy_notch() { 186.0 } else { 142.0 };
        if self.mode == Mode::Idle && Rect::new(self.win_w * 0.5 - w * 0.5, 0.0, w, 5.0).contains(x, y) {
            return true;
        }
        if self.anim.sec.value > 0.5 && self.droppy_bubble().contains(x, y) {
            return true;
        }
        self.mode == Mode::Expanded
            && self.droppy_pill().is_some_and(|p| {
                Rect::new(p.x - 8.0, b.bottom() - 1.0, p.w + 16.0, p.bottom() - b.bottom() + 7.0).contains(x, y)
            })
    }

    /// A click in the open island: on the panel or on its pill.
    pub(super) fn droppy_inside(&self, x: f32, y: f32) -> bool {
        self.body_rect().contains(x, y) || self.droppy_pill().is_some_and(|p| p.expand(4.0).contains(x, y))
    }

    /// The part of its window that takes clicks: the island, its bubble, and the column of its pill (so the rest of the screen beside
    /// the pill stays free).
    pub(super) fn droppy_region(&mut self, settled: bool) {
        let t = self.droppy_targets();
        let ear = self.anim.ear.target.max(self.anim.ear.value);
        let mid = self.win_w * 0.5;
        let cur = self.body_rect();
        let mut body = Rect::new(mid - t.w * 0.5 - ear, 0.0, t.w + 2.0 * ear, if t.shown { t.h } else { 4.0 });
        if !settled {
            body = body.expand(14.0).union(&Rect::new(cur.x - ear, 0.0, cur.w + 2.0 * ear, cur.bottom().max(0.0)));
            if let Some(prev) = self.region_anim {
                body = body.union(&prev);
            }
            self.region_anim = Some(body);
        } else {
            self.region_anim = None;
        }
        if self.mode == Mode::Idle {
            // (the whole width it has under the pointer, along the edge)
            let w = if self.droppy_notch() { 186.0 } else { 142.0 };
            body = body.union(&Rect::new(mid - w * 0.5, 0.0, w, 4.0));
        }
        if t.sec || self.anim.sec.value > 0.01 {
            body.w = body.w.max(mid + t.w * 0.5 + BUBBLE.0 + BUBBLE.1 + 4.0 - body.x);
        }
        let pill = self.droppy_pill().filter(|_| !self.fs_hidden).map(|p| {
            let low = p.bottom().max(body.bottom() + droppy::PILL_GAP + droppy::PILL_H) + 4.0;
            Rect::new(p.x - 10.0, 0.0, p.w + 20.0, low)
        });
        let s = self.scale;
        let px = |r: Rect| {
            (
                (r.x * s).floor().max(0.0) as i32,
                0,
                (r.right() * s).ceil() as i32,
                ((r.bottom() * s).ceil() as i32).min(self.win_px.3),
            )
        };
        let a = if self.fs_hidden { (0, 0, 0, 0) } else { px(body) };
        let b = pill.map_or((0, 0, 0, 0), px);
        // (both are kept in one key, so nothing is set while nothing changes)
        let key = (a.0 ^ b.0.rotate_left(16), b.3, a.2 ^ b.2.rotate_left(16), a.3);
        if self.region != Some(key) {
            self.region = Some(key);
            unsafe {
                let rgn = CreateRectRgn(a.0, a.1, a.2, a.3);
                if b.3 > 0 {
                    let more = CreateRectRgn(b.0, b.1, b.2, b.3);
                    let _ = windows::Win32::Graphics::Gdi::CombineRgn(
                        Some(rgn),
                        Some(rgn),
                        Some(more),
                        windows::Win32::Graphics::Gdi::RGN_OR,
                    );
                    let _ = windows::Win32::Graphics::Gdi::DeleteObject(more.into());
                }
                SetWindowRgn(self.hwnd, Some(rgn), false);
            }
        }
    }

    /// A page's picture (for its blur as it comes or goes); nothing in it can be pressed.
    fn droppy_picture(&mut self, now: Instant, page: ModuleId, key: u64, reuse: Option<Snapshot>) -> Option<Snapshot> {
        let _second = crate::ui::SecondDrawing::begin();
        let (w, h) = droppy::page_size(&self.cfg, &self.modules, &self.started, page);
        let b = self.body_rect();
        let r = Rect::new(self.win_w * 0.5 - w * 0.5, b.y, w, h);
        let mut scratch = Effects::default();
        let input = Input::default();
        let (modules, started) = (&mut self.modules, &self.started);
        let (cfg, bus, accent) = (&self.cfg, &self.bus, self.accent);
        // (room for the blur round it)
        let region = r.expand(18.0).inset_xy(0.0, 0.0);
        let region = Rect::from_ltrb(region.x.max(0.0), region.y, region.right().min(self.win_w), region.bottom());
        self.res.render_snapshot(&self.gfx, self.scale, region, key, reuse, true, |p| {
            let mut ui =
                Ui { p, input: &input, fx: &mut scratch, cfg, bus, now, accent, hot: false, interactive: false };
            droppy::draw_page(&mut ui, r, modules, started, page);
        })
    }

    /// Another look was chosen: its glass and its pictures go.
    pub(super) fn droppy_leave(&mut self) {
        if self.drop.glass {
            self.host.set_glass(&[]);
            self.drop = Isle::new();
        }
    }

    pub(super) fn render_droppy(&mut self, now: Instant) -> Effects {
        let mut fx = Effects::default();
        // (what another look kept)
        (self.snap_all, self.snap_pages, self.snap_band) = (None, None, None);
        (self.snap_peek, self.snap_act, self.refr_shot, self.refr_rim) = (None, None, None, None);
        self.res.set_true_blur(self.cfg.appearance.true_blur);
        let scale = self.scale;
        let sp = self.droppy_speed();
        let (open, act, peek, sec) = self.droppy_levels(now);
        let still = crate::anim::still();
        let body = self.body_rect();
        let notch = self.droppy_notch();
        // (with Windows' transparency turned off there is no glass: black to the foot)
        let clear = if crate::host::solid() { 0.0 } else { self.cfg.droppy.glass };
        // (over something light its glass is a little darker, for its white words)
        let light = crate::glasscap::ink(self.hwnd.0 as isize);
        // the glass at the foot comes with the content and goes with it; while the body shrinks it is all black
        let melt = if still && self.drop.open.on { 1.0 } else { open } * clear;

        // ---- how the pages look this frame
        let e_open = now.saturating_duration_since(self.drop.open.at).as_secs_f32() * sp;
        let quiet = still || !self.cfg.appearance.motion_cache;
        // (opacity, blur in points) of the page that is there, and of the one before it
        let mut here = (open, 0.0);
        let mut gone = (0.0, 0.0);
        if self.drop.open.on {
            let e = e_open - LAG * (1.0 - self.drop.open.from);
            if self.drop.open.from < 0.5 {
                here = (curve(&COME_A, e).max(self.drop.open.from), curve(&COME_B, e));
            }
        } else if open > 0.002 {
            here = (curve(&GO_A, e_open) * self.drop.open.from, curve(&GO_B, e_open));
        }
        let turn = self.droppy_turn(now).filter(|_| self.drop.open.on);
        if let Some(e) = turn {
            here = (here.0.min(curve(&COME_A, e)), here.1.max(curve(&COME_B, e)));
            gone = (curve(&GO_A, e), curve(&GO_B, e));
        }
        if quiet {
            (here.1, gone.1) = (0.0, 0.0);
        }
        if still && self.drop.open.on {
            here.0 = 1.0;
        }
        // ---- their pictures, while they are blurred (the sharp page is drawn directly)
        let page = self.page;
        if here.0 > 0.002 && here.1 > 0.25 {
            if self.drop.new.as_ref().is_none_or(|s| s.key != page_key(page)) {
                let reuse = self.drop.new.take();
                self.drop.new = self.droppy_picture(now, page, page_key(page), reuse);
                self.drop.wave = droppy::take_wave();
            }
            if let Some(s) = self.drop.new.as_mut() {
                self.res.blur_snapshot(s, here.1 * scale);
            }
        } else {
            self.drop.new = None;
        }
        if let (true, Some((from, _))) = (gone.0 > 0.002, self.page_from) {
            if self.drop.old.as_ref().is_none_or(|s| s.key != page_key(from)) {
                let reuse = self.drop.old.take();
                self.drop.old = self.droppy_picture(now, from, page_key(from), reuse);
                droppy::take_wave();
            }
            if let Some(s) = self.drop.old.as_mut() {
                self.res.blur_snapshot(s, gone.1 * scale);
            }
        } else {
            self.drop.old = None;
        }

        // (words over the clear part get a thin dark outline, so they can be read over a white page)
        self.res.set_halo((melt > 0.3).then(|| body.y + body.h * 0.68));
        let (dc, off) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(e) => {
                log!("BeginDraw failed: {e} - recreating devices");
                self.recover_device();
                return fx;
            }
        };
        let (rad, ear) = (self.anim.r.value, self.anim.ear.value);
        let bubble = self.droppy_bubble();
        let spots = self.droppy_spots();
        let pill = self.droppy_pill();
        let (pw, ph) = droppy::page_size(&self.cfg, &self.modules, &self.started, page);
        let glances = self.idle_glances();
        let coming = self.droppy_coming(now);
        let settled = self.settled;
        droppy::take_wave();
        {
            let mut p = Painter::new(dc.clone(), &self.gfx, &mut self.res, scale, off.x as f32, off.y as f32);
            p.clear();
            let geo = (body.bottom() > 0.25)
                .then(|| {
                    if notch {
                        gfx::notch_path(&p, body, rad, ear).map(|g| (g, true))
                    } else {
                        let r = rad.min(body.h * 0.5).min(body.w * 0.5);
                        p.path(|b| b.rounded_rect(body, r, true)).map(|g| (g, false))
                    }
                })
                .flatten();
            // the second thing going on: a small bubble that slides out from behind the island
            if sec > 0.003 && self.anim.sec.value > 0.02 {
                p.fill_rounded_live(bubble, bubble.h * 0.5, Color::black(1.0));
                if let Some(a) = &self.drop.last_sec {
                    p.alpha = sec;
                    let (at, r) = (bubble.cx(), bubble);
                    slot(&mut p, &a.left, Rect::centered(at, r.cy(), 20.0, 20.0), false, now);
                    p.alpha = 1.0;
                }
            }
            if let Some((g, _)) = &geo {
                // (a notch's drawing begins at the top edge, however far it has slid up)
                let was = p.push_move(0.0, if notch { body.y } else { 0.0 });
                let y0 = if notch { 0.0 } else { body.y };
                droppy::body(&p, g, y0, y0 + body.h, melt, light);
                p.pop_local(was);
                if melt > 0.02 {
                    droppy::foot_rim(&mut p, body, rad.min(body.h * 0.5), melt);
                }
                p.push_clip(Rect::new(body.x, body.y.max(0.0), body.w, body.h));
                let round = rad.min(body.h * 0.5).max(1.0);
                let clip = if notch { Rect::new(body.x, body.y - 60.0, body.w, body.h + 60.0) } else { body };
                let soft = !settled && p.push_round_clip(clip, round);
                let mut ui = Ui {
                    p: &mut p,
                    input: &self.input,
                    fx: &mut fx,
                    cfg: &self.cfg,
                    bus: &self.bus,
                    now,
                    accent: self.accent,
                    hot: false,
                    interactive: self.mode == Mode::Expanded && !coming,
                };
                // ---- closed: what goes on, or the small widgets
                if act > 0.003 {
                    ui.p.alpha = act;
                    match &self.drop.last_act {
                        Some(a) if self.activity.is_some() || !self.drop.act.on => activity(&mut ui, body, a, notch),
                        _ => small(&mut ui, body, &glances),
                    }
                    ui.p.alpha = 1.0;
                }
                // ---- a peek
                if peek > 0.003 {
                    if let Some(k) = &self.drop.last_peek {
                        let wait = self.peek.as_ref().map_or(1.0, |a| {
                            a.until.saturating_duration_since(now).as_secs_f32() / k.duration.as_secs_f32().max(0.1)
                        });
                        ui.p.alpha = peek;
                        // (it comes up a little, as the body does)
                        let was = ui.p.push_scale(0.94 + 0.06 * peek, body.cx(), body.cy());
                        draw_peek(&mut ui, body, k, notch, wait.clamp(0.0, 1.0));
                        ui.p.pop_local(was);
                        ui.p.alpha = 1.0;
                    }
                }
                // ---- open: the page that goes, then the one that is there
                if let (true, Some(s)) = (gone.0 > 0.002, &self.drop.old) {
                    ui.p.snapshot_blurred_scaled(s, 1.0, 0.0, 0.0, gone.0);
                }
                if here.0 > 0.002 {
                    if let Some(s) = self.drop.new.as_ref().filter(|_| here.1 > 0.25) {
                        ui.p.snapshot_blurred_scaled(s, 1.0, 0.0, 0.0, here.0);
                        ui.fx.animate = true;
                    } else {
                        crate::ui::reset_wheel_taken();
                        ui.p.alpha = here.0;
                        let r = Rect::new(body.cx() - pw * 0.5, body.y, pw, ph);
                        droppy::draw_page(&mut ui, r, &mut self.modules, &self.started, page);
                        ui.p.alpha = 1.0;
                        self.drop.wave = droppy::take_wave();
                    }
                }
                if soft {
                    ui.p.pop_round_clip();
                }
                ui.p.pop_clip();
                // ---- its pill of pages
                if let (Some(r), true) = (pill, here.0.max(gone.0) > 0.002 && open > 0.002) {
                    ui.p.alpha = open;
                    droppy::pill(&mut ui, r, &spots, page, clear, light);
                    ui.p.alpha = 1.0;
                }
                // ---- a swipe sideways, or the wheel where nothing scrolls, goes on to the next page
                let over = ui
                    .input
                    .mouse
                    .is_some_and(|(x, y)| body.contains(x, y) || pill.is_some_and(|p| p.expand(4.0).contains(x, y)));
                if over && ui.interactive && !crate::ui::wheel_taken() && page != modules::alcove_launcher::ID {
                    let (h, v) = (ui.input.hwheel, ui.input.wheel);
                    let step = page_step(if h != 0.0 { h } else { -v }, now);
                    if step != 0 {
                        let n = spots.len() as i32;
                        let to = (droppy::spot_of(&spots, page) as i32 + step).rem_euclid(n) as usize;
                        ui.fx.open_page = Some(spots[to].id);
                    }
                }
            }
        }
        if let Err(e) = self.host.end_draw() {
            log!("EndDraw failed: {e}");
            self.recover_device();
        }
        self.res.end_frame();

        // ---- the glass: the panel's (the black covers it where there is none) and the pill's
        let px = |r: Rect| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale);
        let shown = melt > 0.01 && body.h > 60.0;
        if shown {
            crate::glasscap::set_drop_scale(scale);
            let panel = if notch { Rect::new(body.x, body.y - 80.0, body.w, body.h + 80.0) } else { body };
            let mut pieces = [(px(panel), rad.min(body.h * 0.5) * scale, 1.0), (Rect::default(), 0.0, 0.0)];
            if let Some(r) = pill {
                pieces[1] = (px(r), r.h * 0.5 * scale, open);
            }
            self.host.set_glass_styles(&[crate::glasscap::DROP, crate::glasscap::DROP | 0x10]);
            self.host.set_glass_bend(crate::host::bend_level());
            self.host.set_glass(&pieces);
            self.drop.glass = true;
        } else if self.drop.glass {
            self.host.set_glass(&[]);
            self.drop.glass = false;
        }
        self.host.set_backdrop(Rect::default(), 0.0, 0.0);

        // ---- the level bars (Windows moves them by itself)
        let idle_wave = self
            .drop
            .last_act
            .as_ref()
            .filter(|_| act > 0.01 && self.mode == Mode::Idle && self.activity.is_some() && self.cfg.media.visualizer)
            .and_then(|a| match (&a.right, &a.left) {
                (Slot::Bars { playing, .. }, left) => Some((wave_rect(body, notch), colours(left), *playing)),
                _ => None,
            });
        let up = self.anim.shown.value.clamp(0.0, 1.0);
        match (idle_wave, self.drop.wave) {
            (Some((r, (a, b), playing)), _) => self.host.bars.update_wave(px(r), a, b, act * up, playing),
            (None, Some((r, a, b, playing))) if open > 0.01 && here.0 > 0.01 => {
                // (it keeps to its page, which is laid out round the middle of the body)
                self.host.bars.update_wave(px(r), a, b, here.0 * here.0, playing && self.cfg.media.visualizer)
            }
            _ => self.host.bars.hide(),
        }

        let busy = |f: &Fade, secs: f32| now.saturating_duration_since(f.at).as_secs_f32() * sp < secs || f.at > now;
        let d = &self.drop;
        if !still
            && (busy(&d.open, 0.55) || busy(&d.act, 0.3) || busy(&d.peek, 0.35) || busy(&d.sec, 0.35) || turn.is_some())
        {
            fx.animate = true;
        }
        if !self.drop.open.on && open <= 0.002 {
            self.drop.clear();
        }
        if let Some(page) = fx.open_page.take() {
            if page != "settings" && self.mode == Mode::Expanded && self.page_available(page) {
                if self.page != page {
                    self.switch_page(page);
                    self.set_keyboard(page == "ai");
                }
            } else {
                fx.open_page = Some(page);
            }
        }
        if self.mode == Mode::Expanded && self.page == HOME {
            let st = unsafe { GetLocalTime() };
            self.clock_min = st.wSecond;
        }
        fx
    }
}

/// A picture's key: which page it shows.
fn page_key(page: ModuleId) -> u64 {
    page.bytes().fold(0xD20F_0000_0000_0000, |h: u64, b| h.rotate_left(7) ^ b as u64)
}

/// Where the closed island's level bars are: six of them over 15 points, 11 from its right end.
fn wave_rect(body: Rect, notch: bool) -> Rect {
    let _ = notch;
    Rect::new(body.right() - 26.0, body.cy() - 6.5, 15.0, 13.0)
}

fn colours(left: &Slot) -> (Color, Color) {
    match left {
        Slot::Image(a) | Slot::Vinyl { art: Some(a), .. } => droppy::pair(a),
        Slot::Vinyl { color, .. } => (*color, *color),
        _ => (Color::white(0.8), Color::white(0.8)),
    }
}

/// One small thing in the closed island: a cover, a symbol, a ring, a word.
fn slot(p: &mut Painter, s: &Slot, r: Rect, right: bool, _now: Instant) {
    match s {
        Slot::Image(a) => p.image(a, r.center_square(19.5), 5.0, 1.0),
        Slot::Vinyl { art, .. } => droppy::cover(p, art.as_ref(), r.center_square(19.5), 5.0),
        Slot::Icon(i, c) => p.icon_keep(*i, r.center_square(16.0), *c),
        Slot::Ring(frac, c) => {
            let (cx, cy) = (r.cx(), r.cy());
            p.stroke_circle(cx, cy, 7.0, 2.2, c.alpha(0.28));
            use std::f32::consts::{FRAC_PI_2, TAU};
            p.arc(cx, cy, 7.0, -FRAC_PI_2, TAU * frac.unwrap_or(0.25).clamp(0.01, 0.9999), 2.2, *c);
        }
        Slot::Text(t, c) => {
            let st = TextStyle::new(12.5, *c).semibold();
            p.text(t, r, &if right { st.right() } else { st });
        }
        Slot::Battery { level, charging } => {
            let c = battery_color(*level, *charging);
            let st = TextStyle::new(12.0, c).semibold();
            p.text(&format!("{:.0}%", level * 100.0), r, &if right { st.right() } else { st });
        }
        Slot::Wave { levels, color } => {
            let n = 6;
            for i in 0..n {
                let v = levels.len().checked_sub(n - i).map_or(0.0, |k| levels[k]).clamp(0.0, 1.0);
                let h = 2.0 + 11.0 * v;
                let x = r.right() - 15.0 + 2.7 * i as f32;
                p.fill_rounded_live(Rect::new(x, r.cy() - h * 0.5, 1.6, h), 0.8, *color);
            }
        }
        Slot::Bars { .. } | Slot::Empty => {}
    }
}

fn activity(ui: &mut Ui, body: Rect, a: &Activity, notch: bool) {
    let _ = notch;
    let left = match &a.left {
        Slot::Text(..) => Rect::new(body.x + 13.0, body.y, body.w * 0.5 - 13.0, body.h),
        _ => Rect::new(body.x + 12.0, body.cy() - 10.0, 20.0, 20.0),
    };
    slot(ui.p, &a.left, left, false, ui.now);
    let right = match &a.right {
        Slot::Text(..) | Slot::Battery { .. } | Slot::Wave { .. } => {
            Rect::new(body.cx() - 20.0, body.y, body.w * 0.5 + 20.0 - 13.0, body.h)
        }
        _ => Rect::new(body.right() - 31.0, body.cy() - 10.0, 20.0, 20.0),
    };
    slot(ui.p, &a.right, right, true, ui.now);
}

fn glance_w(g: &Glance) -> f32 {
    22.0 + if g.0.is_some() { 17.0 } else { 0.0 } + 7.1 * g.1.chars().count().min(10) as f32
}

/// The small widgets of the closed notch (Settings → Notch): a clock, the battery ...
fn small(ui: &mut Ui, body: Rect, list: &[Glance]) {
    let all: f32 = list.iter().map(glance_w).sum();
    let mut x = body.cx() - all * 0.5;
    for g in list {
        let w = glance_w(g);
        let mut r = Rect::new(x + 11.0, body.y, w - 22.0, body.h);
        x += w;
        if let Some(i) = g.0 {
            ui.p.icon_keep(i, Rect::new(r.x, body.cy() - 7.0, 14.0, 14.0), g.2);
            r.x += 17.0;
            r.w -= 17.0;
        }
        droppy::words(ui, &g.1, r, &TextStyle::new(12.5, g.2).semibold());
    }
}

/// A peek in the island: a level, a word, or a card.
fn draw_peek(ui: &mut Ui, body: Rect, k: &Peek, notch: bool, left: f32) {
    match shape_of(k) {
        Shape::Level => {
            let Trailing::Level { frac, color, text } = &k.trailing else { return };
            let r = Rect::new(body.x + 13.0, body.y, body.w - 26.0, body.h);
            ui.p.icon_solid(k.icon, Rect::new(r.x, r.cy() - 8.0, 16.0, 16.0), Color::white(0.95));
            let word = text.clone().unwrap_or_else(|| format!("{:.0}", frac * 100.0));
            let (ww, _) = ui.p.measure(&word, &TextStyle::new(12.5, Color::white(1.0)).semibold());
            let ww = ww.max(23.0);
            ui.p.text(
                &word,
                Rect::new(r.right() - ww - 2.0, r.y, ww + 2.0, r.h),
                &TextStyle::new(12.5, Color::white(0.95)).semibold().right(),
            );
            let room = if notch { 186.0 } else { 0.0 };
            let bar = Rect::new(r.x + 25.0, r.cy() - 2.75, r.w - 25.0 - ww - 11.0, 5.5);
            let f = ui.glide(0x0D20_0100, frac.clamp(0.0, 1.0));
            if (f - frac.clamp(0.0, 1.0)).abs() > 0.001 {
                ui.animate();
            }
            let _ = room;
            droppy::gauge(ui, bar, 0.0, f, if color.a > 0.0 { *color } else { Color::white(0.95) });
        }
        Shape::Word => {
            let icon = if k.scan { Icon::Unlock } else { k.icon };
            let word = word_of(k);
            let off = matches!(&k.trailing, Trailing::Level { frac, .. } if *frac <= 0.0);
            let r = Rect::new(body.x + 13.0, body.y, body.w - 26.0, body.h);
            let at = if word.is_empty() { r.center_square(17.0) } else { Rect::new(r.x, r.cy() - 8.5, 17.0, 17.0) };
            ui.p.icon_keep(icon, at, if off { Color::white(0.5) } else { k.accent });
            if !word.is_empty() {
                let st = TextStyle::new(12.5, Color::white(0.95)).semibold().right();
                ui.p.text(&word, Rect::new(r.x + 24.0, r.y, r.w - 24.0, r.h), &st);
            }
        }
        Shape::Card => card(ui, body, k, left),
    }
}

/// The wide card: a picture at the left, two lines beside it, and at the right what came of it.
fn card(ui: &mut Ui, body: Rect, k: &Peek, _left: f32) {
    let y = body.y + body.h - 82.0;
    let art = Rect::new(body.x + 17.0, y + 20.0, 42.0, 42.0);
    match &k.image {
        Some(i) => ui.p.image(i, art, 10.0, 1.0),
        None => {
            ui.p.fill_rounded(art, 21.0, k.accent.alpha(0.2));
            ui.p.icon_keep(k.icon, art.center_square(22.0), k.accent);
        }
    }
    let ring = Rect::new(body.right() - 17.0 - 34.0, y + 24.0, 34.0, 34.0);
    let mut end = body.right() - 22.0;
    match &k.trailing {
        Trailing::Text(t, c) => {
            let st = TextStyle::new(13.0, c.lerp(GREY, 0.2)).semibold();
            let (w, _) = ui.p.measure(t, &st);
            let w = w.min(120.0);
            ui.p.text_fit(t, Rect::new(body.right() - 22.0 - w, y, w + 1.0, 82.0), &st);
            end -= w + 10.0;
        }
        Trailing::Ring(f, c) => {
            droppy::ring(ui, ring.cx(), ring.cy(), 34.0, *f, *c);
            let st = TextStyle::new(10.5, Color::white(0.95)).semibold().center();
            ui.p.text(&format!("{:.0}", f * 100.0), ring, &st);
            end = ring.x - 12.0;
        }
        Trailing::Battery { level, charging } => {
            let c = battery_color(*level, *charging);
            droppy::ring(ui, ring.cx(), ring.cy(), 34.0, *level, c);
            let st = TextStyle::new(10.5, Color::white(0.95)).semibold().center();
            ui.p.text(&format!("{:.0}", level * 100.0), ring, &st);
            end = ring.x - 12.0;
        }
        Trailing::None if k.icon == Icon::Check || (k.key == Some("download") && k.accent == palette::GREEN) => {
            ui.p.stroke_circle(ring.cx(), ring.cy(), 16.0, 2.0, Color::white(0.97));
            droppy::draw(ui.p, Glyph::Check, Rect::centered(ring.cx(), ring.cy(), 12.5, 15.0), Color::white(0.97));
            end = ring.x - 12.0;
        }
        _ => {}
    }
    let x = body.x + 73.5;
    let w = (end - x).max(40.0);
    let one = k.subtitle.is_empty();
    let title = Rect::new(x, if one { y } else { y + 23.0 }, w, if one { 82.0 } else { 20.0 });
    droppy::words(ui, &k.title, title, &TextStyle::new(14.5, Color::white(0.97)).semibold());
    if !one {
        droppy::words(ui, &k.subtitle, Rect::new(x, y + 41.5, w, 18.0), &TextStyle::new(13.0, GREY));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: Instant, ms: u64) -> Instant {
        t + Duration::from_millis(ms)
    }

    #[test]
    fn a_fade_goes_on_from_where_it_was_when_it_is_turned_round() {
        let t = Instant::now();
        let mut f = Fade::new(t);
        assert_eq!(f.level(t, 1.0, 0.1, 0.2, 0.1), 0.0);
        f.turn(true, t, 0.0);
        assert_eq!(f.level(at(t, 90), 1.0, 0.1, 0.2, 0.1), 0.0);
        let half = f.level(at(t, 200), 1.0, 0.1, 0.2, 0.1);
        assert!((half - 0.5).abs() < 0.02, "{half}");
        f.turn(false, at(t, 200), half);
        assert!((f.level(at(t, 200), 1.0, 0.1, 0.2, 0.1) - half).abs() < 0.001);
        assert_eq!(f.level(at(t, 320), 1.0, 0.1, 0.2, 0.1), 0.0);
        // one that is to come back later stays away until then
        f.turn(true, at(t, 600), 0.0);
        assert_eq!(f.level(at(t, 590), 1.0, 0.0, 0.1, 0.1), 0.0);
        assert_eq!(f.level(at(t, 720), 1.0, 0.0, 0.1, 0.1), 1.0);
    }

    #[test]
    fn a_page_is_never_gone_and_not_yet_there_for_long() {
        // (both at once under a fifth: at most a twentieth of a second)
        let thin =
            (0..400).filter(|ms| curve(&GO_A, *ms as f32 / 1000.0).max(curve(&COME_A, *ms as f32 / 1000.0)) < 0.2);
        assert!(thin.count() < 50);
        assert_eq!(curve(&COME_A, TURN_SECS), 1.0);
        assert_eq!(curve(&COME_B, TURN_SECS), 0.0);
    }

    #[test]
    fn the_closed_island_is_as_wide_as_in_its_films() {
        let music = Activity {
            priority: 1,
            left: Slot::Icon(Icon::Music, Color::white(1.0)),
            right: Slot::Bars { color: Color::white(1.0), playing: true },
            wing: 1.0,
            page: None,
        };
        assert_eq!(act_width(&music, false), 134.0);
        assert_eq!(act_width(&music, true), 244.0);
    }
}
