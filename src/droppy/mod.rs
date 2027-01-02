//! p636: the Droppy look, the fourth one beside Tuna, Alcove and Nothing: a black island that floats under the top edge, swells into a
//! wide panel whose foot melts into bent glass, and has a small pill of pages under it.
//!
//! All of it is written from scratch. The sizes, colours and movements were measured on the films and pictures its makers show (25 clips,
//! two pixels to a point); none of their code, symbols or artwork is in here. Sizes are in points of a Mac; the whole look is drawn
//! `[droppy] size` times as large.
//!
//! This file has what every page shares; `shell.rs` (a part of `app`) is the island itself, the other files are the pages, each a part
//! of the module it shows.

use std::cell::RefCell;

use crate::config::Config;
use windows::Win32::Graphics::Direct2D::ID2D1Geometry;

use crate::gfx::{Icon, ImageData, Painter, TextStyle};
use crate::modules::{Module, ModuleId};
use crate::ui::Ui;
use crate::util::{Color, Rect};

/// The most widgets side by side on the first page, and the most pages pinned in the pill.
pub const MOST_HOME: usize = 4;
pub const MOST_PINS: usize = 4;
/// The page of all widgets (no module of its own).
pub const WIDGETS: ModuleId = "droppy-widgets";
pub const TRAY: ModuleId = crate::modules::shelf::ID;
/// The widest the open island gets, and the room its window has (the rest is margin for the springs).
pub const MOST_W: f32 = 736.0;
pub const WIN_W: f32 = 856.0;
pub const WIN_H: f32 = 500.0;
/// The tallest page (the pill has to fit under it).
pub const MOST_H: f32 = 430.0;
/// The island floats this far under the top edge.
pub const FLOAT: f32 = 6.0;
/// Widgets side by side are all this high.
pub const ROW_H: f32 = 152.0;
/// The corners of the open panel, and its pill of pages.
pub const PANEL_R: f32 = 34.0;
pub const PILL_GAP: f32 = 13.0;
pub const PILL_H: f32 = 30.0;
const PILL_ITEM: f32 = 31.2;
const PILL_PAD: f32 = 2.2;

pub const GREY: Color = Color::rgba(0.55, 0.55, 0.56, 1.0);
pub const RED: Color = Color::hex(0xFF4245);
pub const ORANGE: Color = Color::hex(0xFF9500);
pub const INDIGO: Color = Color::hex(0x4B4DF5);
pub const LILAC: Color = Color::hex(0x9EA8FD);
pub const MINT: Color = Color::hex(0x91F4D6);

/// What can stand on the first page (Settings → Droppy), by module.
pub const HOME_CHOICES: [(&str, &str); 8] = [
    ("media", "Now Playing"),
    ("calendar", "Calendar"),
    ("weather", "Weather"),
    ("timer", "Focus"),
    ("stats", "Stats"),
    ("notes", "Notes"),
    ("clipboard", "Clipboard"),
    ("mixer", "Mixer"),
];

/// The pages on the page of widgets, in this order: module, name there.
pub const PAGES: [(&str, &str); 17] = [
    ("media", "Now Playing"),
    ("calendar", "Calendar"),
    ("weather", "Weather"),
    ("notes", "Notes"),
    ("timer", "Focus"),
    ("mirror", "Camera"),
    ("clipboard", "Clipboard"),
    ("stats", "Stats"),
    ("mixer", "Mixer"),
    ("downloads", "Downloads"),
    ("notifications", "Messages"),
    ("control", "Devices"),
    ("voice", "Dictation"),
    ("gemini", "Siri"),
    ("ai", "Agents"),
    ("ports", "Ports"),
    ("settings", "Settings"),
];

/// It can be opened in this look.
pub fn opens(m: &dyn Module) -> bool {
    m.has_page() || m.droplet(true).is_some()
}

// ---------------------------------------------------------------------------
// What the pages are and how large
// ---------------------------------------------------------------------------

/// The widgets on the first page: where each is in `modules`, and its width. Those that do not fit are left out.
pub fn home(cfg: &Config, modules: &[Box<dyn Module>], started: &[bool]) -> Vec<(usize, f32)> {
    let mut out: Vec<(usize, f32)> = Vec::new();
    let mut w = 0.0;
    for id in &cfg.droppy.home {
        let Some(i) = modules.iter().position(|m| m.id() == id.as_str()) else { continue };
        if !started[i] || out.iter().any(|o| o.0 == i) {
            continue;
        }
        if let Some((iw, _)) = modules[i].droplet(false) {
            if w + iw <= MOST_W {
                w += iw;
                out.push((i, iw));
            }
        }
    }
    if out.is_empty() {
        // (nothing chosen, or what was chosen is turned off)
        if let Some(i) = (0..modules.len()).find(|&i| started[i] && modules[i].droplet(true).is_some()) {
            out.push((i, 0.0));
        }
    }
    if let [one] = out[..] {
        out[0].1 = modules[one.0].droplet(true).map_or(262.0, |s| s.0);
    }
    out
}

/// The pages the page of widgets leads to.
pub fn pages(modules: &[Box<dyn Module>], started: &[bool]) -> Vec<(ModuleId, &'static str)> {
    PAGES
        .iter()
        .filter_map(|(id, name)| {
            let i = modules.iter().position(|m| m.id() == *id)?;
            (started[i] && opens(&*modules[i])).then(|| (modules[i].id(), *name))
        })
        .collect()
}

/// Columns and rows of the page of widgets.
fn grid(n: usize) -> (usize, usize) {
    let cols = if n <= 10 { 5 } else { 6 };
    (cols, n.div_ceil(cols).max(1))
}

/// Room round a page that has no drawing of its own: left and right, above, below.
const FRAME: (f32, f32, f32) = (22.0, 20.0, 26.0);
const FRAME_W: f32 = 588.0;

/// How large the open island is for a page.
pub fn page_size(cfg: &Config, modules: &[Box<dyn Module>], started: &[bool], page: ModuleId) -> (f32, f32) {
    let (w, h) = own_size(cfg, modules, started, page);
    (if cfg.droppy.is_notch() { w.max(NOTCH_LEAST) } else { w }, h)
}

/// The narrowest the open notch gets (its player, 286 points wide on the island, has 332 there).
const NOTCH_LEAST: f32 = 332.0;

fn own_size(cfg: &Config, modules: &[Box<dyn Module>], started: &[bool], page: ModuleId) -> (f32, f32) {
    if page == crate::app::HOME {
        let h = home(cfg, modules, started);
        return match h[..] {
            [] => (286.0, ROW_H),
            [(i, w)] => (w, modules[i].droplet(true).map_or(ROW_H, |s| s.1)),
            _ => (h.iter().map(|x| x.1).sum(), ROW_H),
        };
    }
    if page == WIDGETS {
        let (cols, rows) = grid(pages(modules, started).len());
        return (471.0 + 89.7 * (cols as f32 - 5.0), 253.0 + 102.6 * (rows as f32 - 2.0));
    }
    let Some(m) = modules.iter().find(|m| m.id() == page) else { return (286.0, ROW_H) };
    if let Some((w, h)) = m.droplet(true) {
        return (w.min(MOST_W), h.min(MOST_H));
    }
    let h = m.page_height(FRAME_W - 2.0 * FRAME.0).clamp(60.0, MOST_H - FRAME.1 - FRAME.2);
    (FRAME_W, h + FRAME.1 + FRAME.2)
}

/// Draw a page in the open island `r`.
pub fn draw_page(ui: &mut Ui, r: Rect, modules: &mut [Box<dyn Module>], started: &[bool], page: ModuleId) {
    if page == crate::app::HOME {
        let list = home(ui.cfg, modules, started);
        let alone = list.len() == 1;
        let mut x = r.x;
        for (i, w) in list {
            modules[i].draw_droplet(ui, Rect::new(x, r.y, if alone { r.w } else { w }, r.h), alone);
            x += w;
        }
        return;
    }
    if page == WIDGETS {
        return widgets(ui, r, modules, started);
    }
    let Some(m) = modules.iter_mut().find(|m| m.id() == page) else { return };
    if m.droplet(true).is_some() {
        return m.draw_droplet(ui, r, true);
    }
    let inner = Rect::new(r.x + FRAME.0, r.y + FRAME.1, r.w - 2.0 * FRAME.0, r.h - FRAME.1 - FRAME.2);
    m.draw_page(ui, inner);
}

// ---------------------------------------------------------------------------
// The body: black that melts into glass
// ---------------------------------------------------------------------------

/// How much of the screen shows at each height of the panel (0: its top, 1: its foot), at full strength: measured on panels of 133 to 253
/// points, it goes by the share of the height. (As in its newest films; the ones before them began a little lower.)
const MELT: [(f32, f32); 11] = [
    (0.47, 0.0),
    (0.55, 0.033),
    (0.6, 0.072),
    (0.65, 0.15),
    (0.7, 0.263),
    (0.75, 0.4),
    (0.8, 0.557),
    (0.85, 0.72),
    (0.9, 0.862),
    (0.95, 0.963),
    (1.0, 1.0),
];

/// How much black stays on the clear parts where something light is behind them: the words on them are white.
const SHADE: f32 = 0.55;

/// Fill the island: black, and toward its foot `amount` as clear as it gets (`light`: how light the screen behind it is, 0 - 1). That the
/// glass is a little lighter than what is behind it is in its own picture (see `glasscap::DROP_LIFT`).
pub fn body(p: &Painter, g: &ID2D1Geometry, y0: f32, y1: f32, amount: f32, light: f32) {
    if amount <= 0.003 {
        return p.fill_geometry(g, Color::black(1.0));
    }
    let mut stops = [(0.0, Color::black(1.0)); 12];
    for (s, (at, see)) in stops[1..].iter_mut().zip(MELT) {
        *s = (at, Color::black(1.0 - see * amount * (1.0 - SHADE * light)));
    }
    p.fill_geometry_vgrad(g, y0, y1, &stops);
}

/// The thin light line round the glass foot: brightest at the very bottom, gone half way up.
pub fn foot_rim(p: &mut Painter, r: Rect, rad: f32, k: f32) {
    if k <= 0.01 {
        return;
    }
    let w = 1.0;
    let band = Rect::new(r.x - 1.0, r.y + r.h * 0.6, r.w + 2.0, r.h * 0.4 + 2.0);
    let n = 5;
    let was = p.alpha;
    for i in 0..n {
        // (in steps of height, each a little brighter: there is no line with a vertical fade)
        let y0 = band.y + band.h * i as f32 / n as f32;
        p.push_clip(Rect::new(band.x, y0, band.w, band.h / n as f32));
        p.alpha = was * k;
        let a = 0.02 + 0.3 * ((i as f32 + 0.5) / n as f32).powi(2);
        p.stroke_rounded(r.inset(w * 0.5), rad - w * 0.5, w, Color::white(a));
        p.pop_clip();
    }
    p.alpha = was;
}

// ---------------------------------------------------------------------------
// Gauges (also used by the pages that have no drawing of their own)
// ---------------------------------------------------------------------------

/// A round-ended line, grey where it is filled as its player's.
pub fn gauge(ui: &mut Ui, r: Rect, from: f32, to: f32, color: Color) {
    let t = r.h.clamp(4.0, 8.0);
    let track = Rect::new(r.x, r.cy() - t * 0.5, r.w, t);
    ui.p.fill_rounded_live(track, t * 0.5, Color::white(0.13));
    let (a, b) = (from.clamp(0.0, 1.0), to.clamp(0.0, 1.0));
    if b > a {
        let w = (track.w * (b - a)).max(t);
        ui.p.fill_rounded_live(
            Rect::new((track.x + track.w * a).min(track.right() - w), track.y, w, t),
            t * 0.5,
            color,
        );
    }
}

pub fn ring(ui: &mut Ui, cx: f32, cy: f32, d: f32, frac: f32, color: Color) {
    let w = (d * 0.13).clamp(1.8, 3.4);
    let rad = (d - w) * 0.5;
    ui.p.stroke_circle(cx, cy, rad, w, color.alpha(0.28));
    if frac > 0.004 {
        use std::f32::consts::{FRAC_PI_2, TAU};
        ui.p.arc(cx, cy, rad, -FRAC_PI_2, TAU * frac.clamp(0.0, 0.9999), w, color);
    }
}

pub fn ring_spin(ui: &mut Ui, cx: f32, cy: f32, d: f32) {
    let w = (d * 0.13).clamp(1.8, 3.4);
    let t = crate::ui::epoch_secs();
    ui.p.stroke_circle(cx, cy, (d - w) * 0.5, w, Color::white(0.16));
    ui.p.arc(cx, cy, (d - w) * 0.5, t * 5.6, 1.5, w, Color::white(0.9));
    ui.fx.animate = true;
}

/// A history in small square dots: as many light up in a column as its value is high, the old ones dimmer.
pub fn dots(ui: &mut Ui, r: Rect, values: &[f32], color: Color) {
    let (pitch, s) = (5.2f32, 3.4f32);
    let cols = ((r.w / pitch).floor() as usize).max(2);
    let rows = ((r.h / pitch).floor() as usize).max(2);
    let x0 = r.right() - cols as f32 * pitch + (pitch - s);
    for c in 0..cols {
        // (the newest stands at the right; before the first one there is nothing but the faint grid)
        let back = cols - 1 - c;
        let v = values.len().checked_sub(back + 1).map_or(0.0, |i| values[i].clamp(0.0, 1.0));
        let lit = (v * rows as f32).ceil() as usize;
        let age = 0.45 + 0.55 * (c + 1) as f32 / cols as f32;
        for k in 0..rows {
            let y = r.bottom() - pitch * (k as f32 + 1.0) + (pitch - s);
            let q = Rect::new(x0 + c as f32 * pitch, y, s, s);
            let col = if k < lit { color.alpha(age) } else { Color::white(0.055) };
            ui.p.fill_rounded(q, 1.0, col);
        }
    }
}

/// The part `cut` of the round shape `r`, in `c`: a capsule filled to its level, the coloured head of a tile.
pub fn level(p: &mut Painter, r: Rect, rad: f32, cut: Rect, c: Color) {
    p.push_clip(cut);
    p.fill_rounded(r, rad, c);
    p.pop_clip();
}

/// The player's line: thick and fully round, grey where it has been played; it swells a little under the pointer.
pub fn scrub_bar(ui: &mut Ui, r: Rect, frac: f32, hover: bool) {
    let key = crate::ui::rect_key(r, "drop-scrub");
    let frac = ui.glide(key, frac.clamp(0.0, 1.0));
    let grow = ui.glide(key ^ 1, if hover { 1.0 } else { 0.0 });
    let t = r.h + 2.0 * grow;
    let track = Rect::new(r.x - grow, r.cy() - t * 0.5, r.w + 2.0 * grow, t);
    ui.p.fill_rounded_live(track, t * 0.5, Color::white(0.13));
    if frac > 0.0005 {
        // (round at its left end, straight where it has got to; at first it is a dot)
        let ink = GREY.lerp(Color::white(0.85), grow * 0.6);
        let w = track.w * frac;
        if w <= t {
            ui.p.fill_rounded_live(Rect::new(track.x, track.y, t, t), t * 0.5, ink);
        } else {
            level(ui.p, track, t * 0.5, Rect::new(track.x, track.y, w, t), ink);
        }
    }
}

// ---------------------------------------------------------------------------
// Buttons and words
// ---------------------------------------------------------------------------

/// A filled circle with a symbol in it; it gives a little under the finger.
pub fn round_button(ui: &mut Ui, r: Rect, g: Glyph, fill: Color, ink: Color, tag: &str) -> bool {
    let (h, p) = ui.touch(r, tag);
    let was = ui.press_begin(r, p);
    ui.p.fill_circle(r.cx(), r.cy(), r.w * 0.5, fill);
    if h > 0.01 {
        ui.p.fill_circle(r.cx(), r.cy(), r.w * 0.5, Color::white(0.08 * h));
    }
    let k = match g {
        Glyph::Pause | Glyph::Play => 0.37,
        Glyph::Cross => 0.36,
        _ => 0.5,
    };
    draw(ui.p, g, r.center_square(r.w * k), ink);
    ui.press_end(was);
    ui.clicked(r)
}

/// A bare symbol that can be pressed (the player's buttons); under the pointer a soft round plate lights up behind it.
pub fn bare_button(ui: &mut Ui, c: (f32, f32), g: Glyph, (w, h): (f32, f32), ink: Color, on: bool, tag: &str) -> bool {
    let hit = Rect::centered(c.0, c.1, 34.0, 32.0);
    let (hv, p) = ui.touch(hit, tag);
    let plate = ui.glide_in(crate::ui::rect_key(hit, "drop-plate"), if on { 1.0 } else { 0.0 }, 0.07);
    let was = ui.press_begin(hit, p);
    if plate.max(hv) > 0.01 {
        ui.p.fill_rounded(hit, 10.0, Color::white(0.16 * plate + 0.08 * hv * (1.0 - plate)));
    }
    draw(ui.p, g, Rect::centered(c.0, c.1, w, h), ink);
    ui.press_end(was);
    ui.clicked(hit)
}

/// A capsule with a word in it.
pub fn capsule(ui: &mut Ui, r: Rect, word: &str, fill: Color, ink: Color, size: f32, tag: &str) -> bool {
    let (h, p) = ui.touch(r, tag);
    let was = ui.press_begin(r, p);
    ui.p.fill_rounded(r, r.h * 0.5, fill);
    if h > 0.01 {
        ui.p.fill_rounded(r, r.h * 0.5, Color::white(0.07 * h));
    }
    ui.p.text(word, r, &TextStyle::new(size, ink).semibold().center());
    ui.press_end(was);
    ui.clicked(r)
}

/// One line of words; what does not fit fades out at its end.
pub fn words(ui: &mut Ui, s: &str, r: Rect, st: &TextStyle) {
    let (w, _) = ui.p.measure(s, st);
    if w <= r.w {
        return ui.p.text(s, r, st);
    }
    let wide = Rect::new(r.x, r.y, w + 2.0, r.h);
    ui.p.push_row_clip(r, 0.0, w - r.w);
    ui.p.text(s, wide, st);
    ui.p.pop_clip();
}

/// The cover, or a plain dark square with a note.
pub fn cover(p: &mut Painter, art: Option<&ImageData>, r: Rect, rad: f32) {
    match art {
        Some(a) => p.image(a, r, rad, 1.0),
        None => {
            p.fill_rounded(r, rad, Color::white(0.12));
            draw(p, Glyph::Note, r.center_square(r.w * 0.46), Color::white(0.6));
        }
    }
}

// ---------------------------------------------------------------------------
// The wave of level bars: its colours go from the cover's warm one to its cool one
// ---------------------------------------------------------------------------

/// Where the wave is this frame, its two colours and whether it moves: whatever drew it last says so here, the island places the
/// bars there (Windows moves them by itself, nothing is drawn for them).
type Wave = (Rect, Color, Color, bool);
thread_local! {
    static WAVE: std::cell::Cell<Option<Wave>> = const { std::cell::Cell::new(None) };
    /// The two colours of the last cover.
    static PAIR: RefCell<Option<(u64, (Color, Color))>> = const { RefCell::new(None) };
}

pub fn set_wave(r: Rect, art: Option<&ImageData>, playing: bool) {
    let (a, b) = art.map_or((Color::white(0.7), Color::white(0.7)), pair);
    WAVE.with(|w| w.set(Some((r, a, b, playing))));
}

pub fn take_wave() -> Option<Wave> {
    WAVE.with(|w| w.take())
}

/// The warm and the cool colour of a cover (one of them twice where it has no other).
pub fn pair(img: &ImageData) -> (Color, Color) {
    if let Some(c) = PAIR.with(|p| p.borrow().as_ref().filter(|p| p.0 == img.id).map(|p| p.1)) {
        return c;
    }
    let (mut warm, mut cool) = ([0.0f32; 4], [0.0f32; 4]);
    let n = img.pixels.len() / 4;
    for px in img.pixels.chunks_exact(4).step_by((n / 4000).max(1)) {
        let (b, g, r) = (px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0);
        let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
        let w = (hi - lo).powi(2) * hi;
        let side = if r >= b { &mut warm } else { &mut cool };
        for (s, v) in side.iter_mut().zip([r * w, g * w, b * w, w]) {
            *s += v;
        }
    }
    let mean = |s: [f32; 4]| -> Option<Color> {
        (s[3] > 0.5).then(|| {
            let (r, g, b) = (s[0] / s[3], s[1] / s[3], s[2] / s[3]);
            // (bright enough to be seen on black)
            let k = (0.78 / r.max(g).max(b).max(0.05)).max(1.0);
            Color::rgba((r * k).min(1.0), (g * k).min(1.0), (b * k).min(1.0), 1.0)
        })
    };
    let plain = img.accent.unwrap_or(Color::white(0.8));
    let c = match (mean(warm), mean(cool)) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, a.lerp(Color::white(1.0), 0.35)),
        (None, Some(b)) => (b.lerp(Color::white(1.0), 0.35), b),
        _ => (plain, plain),
    };
    PAIR.with(|p| *p.borrow_mut() = Some((img.id, c)));
    c
}

// ---------------------------------------------------------------------------
// Symbols, all drawn here
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Glyph {
    House,
    Tray,
    Grid,
    Tiles,
    Swap,
    Play,
    Pause,
    Prev,
    Next,
    List,
    Laptop,
    Speaker,
    Headphones,
    Check,
    Cross,
    Note,
    Basket,
    Trash,
    Left,
    Right,
    Clock,
    /// An arrow that goes back round (everything as it was).
    Reset,
    /// A check on a filled disc (choose all), a processor, a memory bar.
    CheckDisc,
    Chip,
    Memory,
    Page(Icon),
}

/// A symbol put together from simple parts and painted as one shape: where parts overlap nothing is painted twice, and every stroke has
/// round ends.
struct Parts {
    r: Rect,
    s: f32,
    figs: Vec<Vec<(f32, f32)>>,
}

impl Parts {
    fn new(r: Rect) -> Self {
        Self { r, s: r.w.min(r.h), figs: Vec::new() }
    }

    fn at(&self, q: (f32, f32)) -> (f32, f32) {
        (self.r.x + self.r.w * q.0, self.r.y + self.r.h * q.1)
    }

    /// (full parts go round one way, holes the other)
    fn put(mut self, mut pts: Vec<(f32, f32)>, full: bool) -> Self {
        let n = pts.len();
        let area: f32 = (0..n).map(|i| pts[i].0 * pts[(i + 1) % n].1 - pts[(i + 1) % n].0 * pts[i].1).sum();
        if (area > 0.0) != full {
            pts.reverse();
        }
        self.figs.push(pts);
        self
    }

    fn poly(self, pts: &[(f32, f32)], full: bool) -> Self {
        let q = pts.iter().map(|q| self.at(*q)).collect();
        self.put(q, full)
    }

    fn line(self, a: (f32, f32), b: (f32, f32), w: f32) -> Self {
        let (a, b, t) = (self.at(a), self.at(b), w * self.s * 0.5);
        self.put(capsule_points(a, b, t), true)
    }

    fn slot(self, a: (f32, f32), b: (f32, f32), w: f32) -> Self {
        let (a, b, t) = (self.at(a), self.at(b), w * self.s * 0.5);
        self.put(capsule_points(a, b, t), false)
    }

    fn oval(self, q: (f32, f32), rx: f32, ry: f32) -> Self {
        let (x, y) = self.at(q);
        let (rx, ry) = (rx * self.s, ry * self.s);
        let pts =
            (0..40).map(|i| (i as f32 * std::f32::consts::TAU / 40.0).sin_cos()).map(|(a, b)| (x + rx * b, y + ry * a));
        let pts = pts.collect();
        self.put(pts, true)
    }

    /// A box with round corners, from (`a`) to (`b`).
    fn card(self, a: (f32, f32), b: (f32, f32), rad: f32) -> Self {
        let ((x0, y0), (x1, y1), t) = (self.at(a), self.at(b), rad * self.s);
        let ends = [(x1 - t, y1 - t), (x0 + t, y1 - t), (x0 + t, y0 + t), (x1 - t, y0 + t)];
        let pts = (0..36).map(|i| {
            let (q, n) = (ends[i / 9], (i / 9) as f32 + (i % 9) as f32 / 8.0);
            let (s, c) = (n * std::f32::consts::FRAC_PI_2).sin_cos();
            (q.0 + t * c, q.1 + t * s)
        });
        let pts = pts.collect();
        self.put(pts, true)
    }

    /// Painted from one colour at its top to another at its foot.
    fn shade(self, p: &Painter, top: Color, foot: Color) {
        let ys = || self.figs.iter().flatten().map(|q| q.1);
        let (y0, y1) = (ys().fold(f32::MAX, f32::min), ys().fold(f32::MIN, f32::max));
        if let Some(g) = self.path(p) {
            p.fill_geometry_vgrad(&g, y0, y1, &[(0.0, top), (1.0, foot)]);
        }
    }

    fn fill(self, p: &Painter, c: Color) {
        if let Some(g) = self.path(p) {
            p.fill_geometry(&g, c);
        }
    }

    fn path(&self, p: &Painter) -> Option<ID2D1Geometry> {
        p.path(|b| {
            for f in &self.figs {
                for (i, q) in f.iter().enumerate() {
                    if i == 0 {
                        b.move_to(q.0, q.1)
                    } else {
                        b.line_to(q.0, q.1)
                    }
                }
                b.close();
            }
        })
    }
}

/// The outline of a stroke from `a` to `b` with round ends, `t` its half width.
fn capsule_points(a: (f32, f32), b: (f32, f32), t: f32) -> Vec<(f32, f32)> {
    let way = (b.1 - a.1).atan2(b.0 - a.0);
    let turn = std::f32::consts::FRAC_PI_2;
    let end = |c: (f32, f32), from: f32| {
        (0..=8)
            .map(move |i| (from + std::f32::consts::PI * i as f32 / 8.0).sin_cos())
            .map(move |(s, k)| (c.0 + t * k, c.1 + t * s))
    };
    end(b, way - turn).chain(end(a, way + turn)).collect()
}

/// Draw a symbol in the box `r`.
pub fn draw(p: &mut Painter, g: Glyph, r: Rect, c: Color) {
    let at = |x: f32, y: f32| (r.x + r.w * x, r.y + r.h * y);
    let s = r.w.min(r.h);
    let poly = |p: &Painter, pts: &[(f32, f32)]| {
        if let Some(g) = p.path(|b| {
            for (i, q) in pts.iter().enumerate() {
                let (x, y) = at(q.0, q.1);
                if i == 0 {
                    b.move_to(x, y)
                } else {
                    b.line_to(x, y)
                }
            }
            b.close();
        }) {
            p.fill_geometry(&g, c);
        }
    };
    // a three-sided arrow head pointing right (or left) with softly rounded corners
    let head = |p: &Painter, x0: f32, x1: f32, y0: f32, y1: f32| {
        let (ax, ay) = at(x0, y0);
        let (bx, by) = at(x1, (y0 + y1) * 0.5);
        let (cx, cy) = at(x0, y1);
        let q = 0.14;
        let m = |a: (f32, f32), b: (f32, f32), t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        let (a, b, d) = ((ax, ay), (bx, by), (cx, cy));
        if let Some(g) = p.path(|k| {
            let s = m(a, b, q);
            k.move_to(s.0, s.1);
            let turn = |from: (f32, f32), tip: (f32, f32), to: (f32, f32)| {
                let (e, f) = (m(from, tip, 1.0 - q), m(tip, to, q));
                k.line_to(e.0, e.1);
                k.cubic_to(
                    e.0 + (tip.0 - e.0) * 0.6,
                    e.1 + (tip.1 - e.1) * 0.6,
                    f.0 + (tip.0 - f.0) * 0.6,
                    f.1 + (tip.1 - f.1) * 0.6,
                    f.0,
                    f.1,
                );
            };
            turn(a, b, d);
            turn(b, d, a);
            turn(d, a, b);
            k.close();
        }) {
            p.fill_geometry(&g, c);
        }
    };
    let line = |p: &Painter, a: (f32, f32), b: (f32, f32), w: f32| {
        let (a, b) = (at(a.0, a.1), at(b.0, b.1));
        p.line(a.0, a.1, b.0, b.1, w * s, c);
    };
    let bar = |p: &Painter, x: f32, y: f32, w: f32, h: f32, rad: f32| {
        let (x, y) = at(x, y);
        p.fill_rounded(Rect::new(x, y, w * r.w, h * r.h), rad * s, c);
    };
    match g {
        Glyph::House => {
            // the roof hangs over the walls, a chimney at its right; the door is left open
            let wall = [(0.14, 0.62), (0.5, 0.29), (0.86, 0.62), (0.86, 0.9), (0.81, 0.95), (0.19, 0.95), (0.14, 0.9)];
            let door = [(0.395, 0.58), (0.605, 0.58), (0.605, 0.85), (0.395, 0.85)];
            Parts::new(r).poly(&wall, true).poly(&door, false).fill(p, c);
            let roof = Parts::new(r).line((0.05, 0.53), (0.5, 0.12), 0.095).line((0.95, 0.53), (0.5, 0.12), 0.095);
            roof.poly(&[(0.76, 0.14), (0.87, 0.14), (0.87, 0.47), (0.76, 0.37)], true).fill(p, c);
        }
        Glyph::Tray => {
            // the box: its front full with a dip in the middle, its back an outline
            let out = [
                (0.2, 0.15),
                (0.25, 0.12),
                (0.75, 0.12),
                (0.8, 0.15),
                (0.985, 0.49),
                (1.0, 0.56),
                (1.0, 0.8),
                (0.97, 0.87),
                (0.91, 0.895),
                (0.09, 0.895),
                (0.03, 0.87),
                (0.0, 0.8),
                (0.0, 0.56),
                (0.015, 0.49),
            ];
            let hole = [
                (0.27, 0.215),
                (0.73, 0.215),
                (0.875, 0.475),
                (0.645, 0.475),
                (0.615, 0.55),
                (0.56, 0.6),
                (0.44, 0.6),
                (0.385, 0.55),
                (0.355, 0.475),
                (0.125, 0.475),
            ];
            Parts::new(r).poly(&out, true).poly(&hole, false).fill(p, c);
        }
        Glyph::Grid => {
            for (x, y) in [(0.0, 0.0), (0.55, 0.0), (0.0, 0.55), (0.55, 0.55)] {
                bar(p, x, y, 0.45, 0.45, 0.11);
            }
        }
        Glyph::Tiles => {
            bar(p, 0.02, 0.1, 0.55, 0.36, 0.09);
            bar(p, 0.64, 0.1, 0.34, 0.36, 0.09);
            bar(p, 0.02, 0.54, 0.34, 0.36, 0.09);
            bar(p, 0.43, 0.54, 0.55, 0.36, 0.09);
        }
        Glyph::Swap => {
            let mut k = Parts::new(r);
            for (y, x0, x1, t) in [(0.3, 0.05, 0.95, 0.72), (0.7, 0.95, 0.05, 0.28)] {
                k = k.line((x0, y), (x1, y), 0.1).line((x1, y), (t, y - 0.2), 0.1).line((x1, y), (t, y + 0.2), 0.1);
            }
            k.fill(p, c);
        }
        Glyph::Play => head(p, 0.1, 1.0, 0.0, 1.0),
        Glyph::Pause => {
            bar(p, 0.06, 0.02, 0.32, 0.96, 0.1);
            bar(p, 0.62, 0.02, 0.32, 0.96, 0.1);
        }
        Glyph::Next => {
            head(p, 0.0, 0.54, 0.0, 1.0);
            head(p, 0.47, 1.0, 0.0, 1.0);
        }
        Glyph::Prev => {
            head(p, 1.0, 0.46, 0.0, 1.0);
            head(p, 0.53, 0.0, 0.0, 1.0);
        }
        Glyph::List => {
            let mut k = Parts::new(r);
            for y in [0.12, 0.5, 0.88] {
                k = k.oval((0.07, y), 0.07, 0.07).line((0.28, y), (0.97, y), 0.1);
            }
            k.fill(p, c);
        }
        Glyph::Laptop => {
            let (x, y) = at(0.13, 0.06);
            p.stroke_rounded(Rect::new(x, y, r.w * 0.74, r.h * 0.72), s * 0.12, s * 0.1, c);
            line(p, (0.02, 0.93), (0.98, 0.93), 0.1);
        }
        Glyph::Reset => {
            // most of a ring, open at its top left, with a point at its end
            let (x, y) = at(0.5, 0.54);
            let on = |i: i32, d: f32| {
                let (sn, cs) = (-1.72 + 4.9 * i as f32 / 20.0).sin_cos();
                (x + s * (0.37 + d) * cs, y + s * (0.37 + d) * sn)
            };
            let w = 0.05;
            let band = (0..=20).map(|i| on(i, w)).chain((0..=20).rev().map(|i| on(i, -w))).collect();
            let k = Parts::new(r).put(band, true).put(capsule_points(on(20, 0.0), on(20, 0.0), w * s), true);
            let (px, py) = on(0, 0.0);
            let tip = |dx: f32, dy: f32| (px + s * dx, py + s * dy);
            k.put(vec![tip(-0.23, 0.02), tip(0.05, -0.2), tip(0.08, 0.2)], true).fill(p, c);
        }
        Glyph::Speaker => {
            // a full cone with two waves before it
            bar(p, 0.02, 0.33, 0.3, 0.34, 0.09);
            poly(p, &[(0.2, 0.35), (0.48, 0.13), (0.53, 0.16), (0.53, 0.84), (0.48, 0.87), (0.2, 0.65)]);
            let (x, y) = at(0.5, 0.5);
            for (rad, half) in [(0.25f32, 0.72f32), (0.45, 0.8)] {
                let on = |i: i32, d: f32| {
                    let (sn, cs) = (half * (i as f32 / 4.0 - 1.0)).sin_cos();
                    (x + s * (rad + d) * cs, y + s * (rad + d) * sn)
                };
                let w = 0.045;
                let band = (0..=8).map(|i| on(i, w)).chain((0..=8).rev().map(|i| on(i, -w))).collect();
                let k = Parts::new(r).put(band, true).put(capsule_points(on(0, 0.0), on(0, 0.0), w * s), true);
                k.put(capsule_points(on(8, 0.0), on(8, 0.0), w * s), true).fill(p, c);
            }
        }
        Glyph::Headphones => p.icon_keep(Icon::Headphones, r.center_square(s * 1.05), c),
        Glyph::Check => {
            Parts::new(r).line((0.06, 0.54), (0.38, 0.86), 0.14).line((0.38, 0.86), (0.94, 0.16), 0.14).fill(p, c);
        }
        Glyph::CheckDisc => {
            p.fill_circle(r.cx(), r.cy(), s * 0.47, c);
            let q = r.center_square(s * 0.44);
            let w = s * 0.085;
            let ink = Color::black(0.82);
            let k = Parts::new(q).line((0.04, 0.56), (0.36, 0.86), w / q.w);
            k.line((0.36, 0.86), (0.95, 0.14), w / q.w).fill(p, ink);
        }
        Glyph::Chip => {
            let q = r.center_square(s);
            p.stroke_rounded(q.inset(s * 0.2), s * 0.1, s * 0.13, c);
            p.fill_rounded(q.inset(s * 0.39), s * 0.03, c);
            for i in 0..3 {
                let t = s * (0.32 + 0.18 * i as f32);
                for (a, b) in [(0.0, 0.12), (0.88, 1.0)] {
                    p.line(q.x + t, q.y + s * a, q.x + t, q.y + s * b, s * 0.075, c);
                    p.line(q.x + s * a, q.y + t, q.x + s * b, q.y + t, s * 0.075, c);
                }
            }
        }
        Glyph::Memory => {
            p.fill_rounded(Rect::new(r.x, r.y + r.h * 0.2, r.w, r.h * 0.56), s * 0.1, c);
            for i in 0..5 {
                let x = r.x + r.w * (0.14 + 0.18 * i as f32);
                p.line(x, r.y + r.h * 0.7, x, r.y + r.h * 0.92, s * 0.1, c);
                p.line(x, r.y + r.h * 0.06, x, r.y + r.h * 0.3, s * 0.1, c);
            }
        }
        Glyph::Cross => {
            Parts::new(r).line((0.09, 0.09), (0.91, 0.91), 0.15).line((0.91, 0.09), (0.09, 0.91), 0.15).fill(p, c);
        }
        Glyph::Note => {
            // one note: its head low at the left, a slanted flag at the top right
            let stem = [
                (0.79, 0.085),
                (0.79, 0.275),
                (0.755, 0.31),
                (0.53, 0.41),
                (0.53, 0.8),
                (0.44, 0.8),
                (0.44, 0.27),
                (0.475, 0.215),
                (0.74, 0.09),
            ];
            Parts::new(r).poly(&stem, true).oval((0.39, 0.82), 0.145, 0.115).fill(p, c);
        }
        Glyph::Basket => {
            let k = Parts::new(r).line((0.07, 0.42), (0.93, 0.42), 0.15).line((0.27, 0.36), (0.4, 0.07), 0.085);
            let k = k.line((0.73, 0.36), (0.6, 0.07), 0.085);
            let mut k =
                k.poly(&[(0.11, 0.53), (0.89, 0.53), (0.82, 0.9), (0.77, 0.94), (0.23, 0.94), (0.18, 0.9)], true);
            for x in [0.32, 0.44, 0.56, 0.68] {
                k = k.slot((x, 0.64), (x, 0.82), 0.05);
            }
            k.fill(p, c);
        }
        Glyph::Trash => {
            let k = Parts::new(r).line((0.16, 0.22), (0.84, 0.22), 0.1).line((0.38, 0.1), (0.62, 0.1), 0.085);
            let k = k.line((0.38, 0.1), (0.38, 0.2), 0.085).line((0.62, 0.1), (0.62, 0.2), 0.085);
            let can = [(0.2, 0.31), (0.8, 0.31), (0.75, 0.93), (0.71, 0.97), (0.29, 0.97), (0.25, 0.93)];
            let mut k = k.poly(&can, true);
            for x in [0.37, 0.5, 0.63] {
                k = k.slot((x, 0.42), (x, 0.85), 0.055);
            }
            k.fill(p, c);
        }
        Glyph::Left | Glyph::Right => {
            let m = |x: f32| if g == Glyph::Left { 1.0 - x } else { x };
            line(p, (m(0.34), 0.14), (m(0.7), 0.5), 0.13);
            line(p, (m(0.7), 0.5), (m(0.34), 0.86), 0.13);
        }
        Glyph::Clock => {
            // a stopwatch: a full disc with its hand cut out, a button on top and a small one at its side
            let mid = (0.5, 0.58);
            let k = Parts::new(r).oval(mid, 0.43, 0.43).line((0.5, 0.06), (0.5, 0.2), 0.1);
            let k = k.line((0.78, 0.3), (0.84, 0.24), 0.075).line((0.79, 0.19), (0.89, 0.29), 0.075);
            // (the hand and the knob it turns on, cut out as one outline)
            let knob = (0..=12).map(|i| (-0.96 + (std::f32::consts::TAU - 1.22) * i as f32 / 12.0).sin_cos());
            let mut cut: Vec<(f32, f32)> = knob.map(|(a, b)| (0.5 + 0.065 * b, 0.58 + 0.065 * a)).collect();
            cut.extend([(0.4625, 0.33), (0.48, 0.305), (0.52, 0.305), (0.5375, 0.33)]);
            k.poly(&cut, false).fill(p, c);
        }
        Glyph::Page(i) => p.icon_keep(i, r.expand(s * 0.06), c),
    }
}

// ---------------------------------------------------------------------------
// The page of widgets: dark tiles with a name under each
// ---------------------------------------------------------------------------

const TILE: f32 = 53.5;

fn widgets(ui: &mut Ui, r: Rect, modules: &mut [Box<dyn Module>], started: &[bool]) {
    let list = pages(modules, started);
    let (cols, _) = grid(list.len());
    let dark = Color::white(0.14);
    let ink = Color::white(0.95);
    // the buttons of the page: what it shows is set in Settings; the other one turns the island into a notch and back
    if round_button(ui, Rect::new(r.x + 16.0, r.y + 15.0, 28.0, 28.0), Glyph::Tiles, dark, ink, "drop-layout") {
        ui.fx.open_page = Some("settings");
        ui.fx.collapse = true;
    }
    if round_button(ui, Rect::new(r.right() - 44.0, r.y + 15.0, 28.0, 28.0), Glyph::Swap, dark, ink, "drop-swap") {
        let to = if ui.cfg.droppy.is_notch() { "\"island\"" } else { "\"notch\"" };
        ui.fx.save_config.push(("droppy".into(), "shape".into(), to.into()));
    }
    for (i, (id, name)) in list.iter().enumerate() {
        let x = r.x + 28.0 + (i % cols) as f32 * 89.7;
        let y = r.y + 53.0 + (i / cols) as f32 * 102.6;
        let t = Rect::new(x, y, TILE, TILE);
        let hit = Rect::new(x - 15.0, y - 4.0, TILE + 30.0, TILE + 34.0);
        let (h, p) = ui.touch(hit, "drop-tile");
        let was = ui.press_begin(t, p);
        tile(ui.p, id, t, h);
        ui.press_end(was);
        let st = TextStyle::new(12.0, Color::white(0.95)).semibold().center();
        ui.p.text(name, Rect::new(x - 18.0, y + TILE + 13.0, TILE + 36.0, 18.0), &st);
        if ui.clicked(hit) {
            ui.fx.open_page = Some(*id);
            if *id == "settings" {
                ui.fx.collapse = true;
            }
        }
    }
}

/// One tile: a dark rounded square, lighter at the top, a hairline round it, and a small picture of what it is. Everything in it is lit
/// from above.
pub fn tile(p: &mut Painter, id: &str, t: Rect, lit: f32) {
    let k = t.w / TILE;
    let rad = 13.0 * k;
    let square = p.path(|b| b.rounded_rect(t, rad, true));
    if let Some(g) = &square {
        let (a, b) = (0.122 + 0.05 * lit, 0.065 + 0.04 * lit);
        p.fill_geometry_vgrad(
            g,
            t.y,
            t.bottom(),
            &[(0.0, Color::rgba(a, a, a, 1.0)), (1.0, Color::rgba(b, b, b, 1.0))],
        );
    }
    // (its places are in points of a tile of 53.5)
    let u = |x: f32, y: f32| (x / TILE, y / TILE);
    let parts = || Parts::new(t);
    let hex = Color::hex;
    let (cx, cy) = (TILE * 0.5, TILE * 0.5);
    // the coloured band at the top of a sheet
    let band = |p: &mut Painter, top: u32, foot: u32| {
        if let Some(g) = &square {
            let h = 13.5 * k;
            p.push_clip(Rect::new(t.x, t.y, t.w, h));
            p.fill_geometry_vgrad(g, t.y, t.y + h, &[(0.0, hex(top)), (1.0, hex(foot))]);
            p.pop_clip();
        }
    };
    match id {
        "media" => {
            // two notes under one slanted beam
            let n = parts().poly(&[u(18.6, 14.6), u(41.0, 8.4), u(41.0, 18.2), u(18.6, 24.4)], true);
            let n = n.line(u(20.0, 16.0), u(20.0, 40.0), 2.9 / TILE).line(u(39.6, 10.0), u(39.6, 35.5), 2.9 / TILE);
            n.oval(u(16.2, 40.6), 5.3 / TILE, 4.3 / TILE).oval(u(35.8, 36.2), 5.3 / TILE, 4.3 / TILE).shade(
                p,
                hex(0xA6A8FB),
                hex(0x4C50C6),
            );
        }
        "calendar" => {
            band(p, 0xFBAA98, 0xD55F4E);
            let mut days = parts();
            for row in 0..4 {
                for col in 0..7 {
                    if (row == 0 && col < 2) || (row == 3 && col > 4) || (row, col) == (2, 4) {
                        continue;
                    }
                    days = days.oval(u(9.4 + col as f32 * 5.8, 22.4 + row as f32 * 7.3), 1.2 / TILE, 1.2 / TILE);
                }
            }
            days.fill(p, Color::white(0.95));
            parts().oval(u(32.6, 37.0), 5.2 / TILE, 5.2 / TILE).shade(p, hex(0xC47C6E), hex(0xA04A3D));
            parts().oval(u(32.6, 37.0), 1.9 / TILE, 1.9 / TILE).fill(p, hex(0xF0A79B));
        }
        "weather" => {
            parts().oval(u(36.7, 21.0), 10.5 / TILE, 10.5 / TILE).shade(p, hex(0xFFC508), hex(0xDE9600));
            // (the sun shows through the cloud a little)
            let c = parts().oval(u(21.4, 25.0), 9.6 / TILE, 9.6 / TILE).oval(u(35.0, 32.4), 8.2 / TILE, 8.2 / TILE);
            let c = c.oval(u(13.6, 33.6), 7.4 / TILE, 7.4 / TILE).card(u(13.6, 27.0), u(35.0, 41.0), 1.0 / TILE);
            c.shade(p, Color::rgba(0.95, 0.95, 0.95, 0.8), Color::rgba(0.44, 0.44, 0.45, 0.84));
        }
        "notes" => {
            band(p, 0xF8E486, 0xE5C03B);
            let mut holes = parts();
            for i in 0..15 {
                holes = holes.oval(u(3.4 + 3.33 * i as f32, 15.6), 0.55 / TILE, 0.55 / TILE);
            }
            holes.fill(p, Color::white(0.45));
            let l = parts().line(u(7.0, 26.7), u(46.5, 26.7), 1.1 / TILE);
            l.line(u(7.0, 40.2), u(46.5, 40.2), 1.1 / TILE).fill(p, Color::white(0.4));
        }
        "timer" => {
            p.stroke_circle(t.cx(), t.cy(), 15.5 * k, 3.6 * k, ORANGE.alpha(0.26));
            p.arc(t.cx(), t.cy(), 15.5 * k, -1.5708, 4.4, 3.6 * k, ORANGE);
            let h =
                parts().line(u(cx, cy), u(cx, cy - 8.8), 2.6 / TILE).line(u(cx, cy), u(cx + 5.6, cy + 3.2), 2.6 / TILE);
            h.fill(p, Color::white(0.95));
        }
        "mirror" => {
            // a lens: its ring, dark glass, and the light that lies on it
            let ring = |r: f32| parts().oval(u(cx, cy), r / TILE, r / TILE);
            ring(21.4).shade(p, hex(0xB6B9C1), hex(0x6B6E77));
            ring(19.6).fill(p, hex(0x08090F));
            ring(18.0).shade(p, hex(0x171A4A), hex(0x0A0B1C));
            ring(11.0).shade(p, hex(0x2A2F78), hex(0x0E1030));
            ring(6.4).fill(p, hex(0x07080F));
            parts().oval(u(cx - 5.6, cy - 6.6), 4.2 / TILE, 3.4 / TILE).shade(p, hex(0xB9BEFF), hex(0x5D63D8));
            parts().oval(u(cx + 5.2, cy + 6.6), 2.0 / TILE, 1.7 / TILE).fill(p, Color::white(0.45));
        }
        "clipboard" => {
            parts().card(u(19.0, 14.5), u(44.0, 46.0), 3.6 / TILE).shade(p, hex(0x63DEDA), hex(0x2A9D99));
            parts().card(u(9.5, 7.5), u(34.5, 39.5), 3.6 / TILE).shade(p, hex(0xF7F8F8), hex(0xC3CACC));
            let mut l = parts();
            for (i, w) in [8.5, 17.0, 14.5, 17.0, 11.5].iter().enumerate() {
                let y = 13.2 + 5.1 * i as f32;
                l = l.line(u(13.6, y), u(13.6 + w, y), 1.5 / TILE);
            }
            l.fill(p, hex(0x4A5255));
        }
        "stats" => {
            for (i, h) in [15.0, 24.0, 19.0, 31.0].into_iter().enumerate() {
                let x = 10.4 + 8.9 * i as f32;
                let (a, b) = if i % 2 == 0 { (0xB3B5FF, 0x5F63DB) } else { (0xA6FBE3, 0x3FB895) };
                parts().card(u(x, 42.5 - h), u(x + 6.2, 42.5), 2.3 / TILE).shade(p, hex(a), hex(b));
            }
        }
        "mixer" => {
            for (i, v) in [0.72f32, 0.4, 0.86].into_iter().enumerate() {
                let y = 11.2 + 11.5 * i as f32;
                parts().card(u(9.0, y), u(44.5, y + 8.0), 4.0 / TILE).fill(p, Color::white(0.13));
                parts().card(u(9.0, y), u(9.0 + 35.5 * v, y + 8.0), 4.0 / TILE).shade(p, hex(0x93BFFF), hex(0x3F7BEA));
            }
        }
        "downloads" => {
            let a = parts().line(u(cx, 10.5), u(cx, 31.0), 4.0 / TILE).line(u(cx, 31.5), u(cx - 8.0, 23.5), 4.0 / TILE);
            a.line(u(cx, 31.5), u(cx + 8.0, 23.5), 4.0 / TILE).shade(p, hex(0x93C6FF), hex(0x3A86F0));
            parts().line(u(13.0, 41.5), u(TILE - 13.0, 41.5), 3.6 / TILE).fill(p, Color::white(0.88));
        }
        "notifications" => {
            let b = parts().card(u(8.5, 11.0), u(45.0, 37.5), 11.0 / TILE);
            b.poly(&[u(14.5, 32.0), u(13.0, 43.5), u(26.0, 36.0)], true).shade(p, hex(0x86F29A), hex(0x2DB44C));
        }
        "gemini" => {
            for (i, ink) in [0xFF5FA2u32, 0x8B6CFF, 0x3EA8FF, 0x4FE3C1].into_iter().enumerate() {
                let a = i as f32 * std::f32::consts::FRAC_PI_2 + 0.5;
                p.fill_circle(t.cx() + 7.0 * k * a.cos(), t.cy() + 7.0 * k * a.sin(), 11.5 * k, hex(ink).alpha(0.75));
            }
            p.fill_circle(t.cx(), t.cy(), 6.6 * k, Color::white(0.85));
        }
        "control" => draw(p, Glyph::Headphones, t.center_square(33.0 * k), Color::white(0.92)),
        "voice" => p.icon_keep(Icon::Mic, t.center_square(32.0 * k), hex(0xFF6B6B)),
        "ai" => p.icon_keep(Icon::Sparkle, t.center_square(33.0 * k), hex(0xFFB36B)),
        "ports" => p.icon_keep(Icon::Globe, t.center_square(32.0 * k), hex(0x6FD3FF)),
        "settings" => p.icon_keep(Icon::Settings, t.center_square(33.0 * k), Color::white(0.85)),
        TRAY => draw(p, Glyph::Tray, t.center_square(32.0 * k), LILAC),
        _ => draw(p, Glyph::Grid, t.center_square(26.0 * k), Color::white(0.8)),
    }
    p.stroke_rounded(t.inset(0.4), rad - 0.4, 0.8, Color::white(0.17 + 0.08 * lit));
}

// ---------------------------------------------------------------------------
// The pill of pages
// ---------------------------------------------------------------------------

pub struct Spot {
    pub id: ModuleId,
    glyph: Glyph,
    badge: usize,
}

/// What stands in the pill: the first page, the tray, the pinned ones, the page of widgets.
pub fn spots(cfg: &Config, modules: &[Box<dyn Module>], started: &[bool]) -> Vec<Spot> {
    let mut out = vec![Spot { id: crate::app::HOME, glyph: Glyph::House, badge: 0 }];
    let on = |id: &str| modules.iter().position(|m| m.id() == id).filter(|&i| started[i] && opens(&*modules[i]));
    if let Some(i) = on(TRAY) {
        let n = modules[i].count();
        out.push(Spot { id: modules[i].id(), glyph: Glyph::Tray, badge: n });
    }
    for id in cfg.droppy.pins.iter().take(MOST_PINS) {
        if let Some(i) = on(id).filter(|&i| !out.iter().any(|o| o.id == modules[i].id())) {
            let glyph = match id.as_str() {
                "media" => Glyph::Note,
                "timer" => Glyph::Clock,
                _ => Glyph::Page(modules[i].icon()),
            };
            out.push(Spot { id: modules[i].id(), glyph, badge: 0 });
        }
    }
    out.push(Spot { id: WIDGETS, glyph: Glyph::Grid, badge: 0 });
    out
}

fn spot_w(s: &Spot) -> f32 {
    if s.badge > 0 {
        PILL_ITEM + 14.0
    } else {
        PILL_ITEM
    }
}

pub fn pill_w(spots: &[Spot]) -> f32 {
    2.0 * PILL_PAD + spots.iter().map(spot_w).sum::<f32>()
}

/// Which of them is the page `page` (one that is not in the pill was reached through the widgets).
pub fn spot_of(spots: &[Spot], page: ModuleId) -> usize {
    spots.iter().position(|s| s.id == page).unwrap_or(spots.len() - 1)
}

/// Draw the pill in `r`; a click on a symbol opens its page. `clear`: how clear its glass is (0: black), `light`: how light the screen
/// behind it is.
pub fn pill(ui: &mut Ui, r: Rect, spots: &[Spot], page: ModuleId, clear: f32, light: f32) {
    // clear glass: a wall of (15, 20, 215) is (45, 51, 255) behind it, lighter still just inside its edge, and a hairline holds that
    let rad = r.h * 0.5;
    ui.p.fill_rounded_live(r, rad, Color::black(1.0 - clear.clamp(0.0, 1.0) * (1.0 - SHADE * light)));
    ui.p.stroke_rounded(r.inset(1.6), rad - 1.6, 2.4, Color::white(0.035));
    ui.p.stroke_rounded(r.inset(0.4), rad - 0.4, 0.8, Color::white(0.3));
    let now = spot_of(spots, page);
    let mut x = r.x + PILL_PAD;
    let places: Vec<Rect> = spots
        .iter()
        .map(|s| {
            let w = spot_w(s);
            x += w;
            Rect::new(x - w, r.y, w, r.h)
        })
        .collect();
    // the lighter capsule slides to the page it shows
    let to = places[now];
    let cx = ui.spring(0x0D20_0001, to.cx(), 0.2, 0.9);
    let cw = ui.spring(0x0D20_0002, to.w - 1.2, 0.2, 0.9);
    if (cx - to.cx()).abs() > 0.05 || (cw - to.w + 1.2).abs() > 0.05 {
        ui.animate();
    }
    ui.p.fill_rounded_live(Rect::centered(cx, r.cy(), cw, r.h - 5.5), (r.h - 5.5) * 0.5, Color::white(0.18));
    for (i, (s, q)) in spots.iter().zip(&places).enumerate() {
        let (h, p) = ui.touch(*q, "drop-spot");
        let near = (1.0 - (cx - q.cx()).abs() / (q.w * 0.7)).clamp(0.0, 1.0);
        let ink = Color::white((0.5 + 0.25 * h).max(0.5 + 0.5 * near).max(0.78 * light));
        let was = ui.press_begin(*q, p);
        let mut c = q.cx();
        if s.badge > 0 {
            c -= 7.8;
            let b = Rect::centered(q.cx() + 9.5, q.cy(), if s.badge > 9 { 18.0 } else { 14.2 }, 13.0);
            ui.p.fill_rounded(b, 6.5, Color::white(0.24 + 0.1 * near));
            let st = TextStyle::new(9.5, Color::white(0.95)).semibold().center();
            ui.p.text(&s.badge.to_string(), b, &st);
        }
        let d = if s.glyph == Glyph::Grid { 9.5 } else { 12.0 };
        draw(ui.p, s.glyph, Rect::centered(c, q.cy(), d, d.min(11.5)), ink);
        ui.press_end(was);
        if i != now && ui.clicked(*q) {
            ui.fx.open_page = Some(s.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_fits_its_window() {
        let mut cfg = Config::default();
        let modules = crate::modules::all();
        let started = vec![true; modules.len()];
        let mut ids: Vec<ModuleId> = pages(&modules, &started).iter().map(|p| p.0).collect();
        ids.extend([crate::app::HOME, WIDGETS, TRAY]);
        for (shape, least) in [("island", 200.0), ("notch", NOTCH_LEAST)] {
            cfg.droppy.shape = shape.into();
            for id in &ids {
                let (w, h) = page_size(&cfg, &modules, &started, id);
                // (the open notch has a shoulder of 27.5 at either side)
                assert!(w >= least && w <= WIN_W - 56.0, "{id}: {w}");
                assert!(h >= 60.0 && FLOAT + h + PILL_GAP + PILL_H <= WIN_H, "{id}: {h}");
            }
        }
    }

    #[test]
    fn what_does_not_fit_on_the_first_page_is_left_out() {
        let mut cfg = Config::default();
        let modules = crate::modules::all();
        let started = vec![true; modules.len()];
        cfg.droppy.home = HOME_CHOICES.iter().take(4).map(|c| c.0.to_string()).collect();
        let all = home(&cfg, &modules, &started);
        assert!(!all.is_empty() && all.iter().map(|a| a.1).sum::<f32>() <= MOST_W);
        // nothing chosen, or something that is not there: still one page
        cfg.droppy.home = vec!["nothing".into()];
        assert_eq!(home(&cfg, &modules, &started).len(), 1);
    }

    #[test]
    fn the_pill_is_as_wide_as_in_its_films() {
        let s = |badge| Spot { id: TRAY, glyph: Glyph::Tray, badge };
        assert!((pill_w(&[s(0), s(0), s(0)]) - 98.5).abs() < 2.0);
        assert!((pill_w(&[s(0), s(0), s(0), s(0)]) - 128.5).abs() < 2.0);
        assert!((pill_w(&[s(0), s(4), s(0), s(0)]) - 142.4).abs() < 2.0);
    }
}
