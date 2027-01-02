//! p635: what goes with Siri's answers, in its panel and in its window, as on macOS 27 (read off films of both): the pictures on their card, the
//! little row under an answer (good, bad, copy, more) that shows while the pointer is there, and the small sheet that lists the sites an answer
//! is from, or what else can be done with it.

use std::sync::Mutex;
use std::time::Instant;

use super::siri::doc::{sheet, Pics, WIDER};
use super::siri::text::{self, Src};
use crate::gfx::{Icon, ImageData, Painter, TextStyle};
use crate::util::{Color, Rect};

/// How lit a place is, and how far it is pressed in (the panel's and the window's own).
pub(super) type Feel = fn(&Painter, Rect) -> (f32, f32);

// -- what was said about an answer ------------------------------------------------------------------------------

/// The answers marked good or bad (a number made of their words, and which): only here, and only as long as the app runs. Siri is told with the
/// next question.
static RATED: Mutex<Vec<(u64, bool)>> = Mutex::new(Vec::new());

fn mark_of(answer: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text::without_sources(answer).hash(&mut h);
    h.finish()
}

pub(super) fn rated(answer: &str) -> Option<bool> {
    let all = RATED.lock().ok()?;
    if all.is_empty() {
        return None;
    }
    let m = mark_of(answer);
    all.iter().find(|r| r.0 == m).map(|r| r.1)
}

/// Good (`up`) or bad; the same once more takes it back.
pub(super) fn rate(answer: &str, up: bool) {
    let (was, m) = (rated(answer), mark_of(answer));
    let Ok(mut all) = RATED.lock() else { return };
    all.retain(|r| r.0 != m);
    if was != Some(up) {
        all.push((m, up));
    }
    if all.len() > 200 {
        all.remove(0);
    }
}

// -- pictures ---------------------------------------------------------------------------------------------------

/// What a picture line shows, in words, and the page it is from.
pub(super) fn pic_about(tag: &str) -> (String, String) {
    if let Some(u) = tag.strip_prefix("web:") {
        return (String::new(), u.trim().to_string());
    }
    if let Some(s) = tag.strip_prefix("site:") {
        let host = text::host_of(s.trim());
        return (host.clone(), format!("https://{host}"));
    }
    let name = tag.strip_prefix("auto:").unwrap_or(tag).trim();
    let page: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'(' | b')' | b',' => {
                (b as char).to_string()
            }
            b' ' => "_".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    (name.to_string(), format!("https://en.wikipedia.org/wiki/{page}"))
}

/// Draws an answer's pictures at their place (the answer's corner is at `x`, `y`), and says where each one is.
pub(super) fn pictures(p: &mut Painter, at: &Pics, pics: &[ImageData], x: f32, y: f32) -> Vec<Rect> {
    let (top, room) = at.place();
    let k = (room / (at.card.bottom() - top).max(1.0)).clamp(0.0, 1.0);
    if k <= 0.01 {
        return Vec::new();
    }
    let was = p.alpha;
    p.alpha = was * k * k;
    let opens = k < 0.995;
    if opens {
        p.push_clip(Rect::new(x - WIDER - 2.0, y + top, at.card.w + 2.0 * WIDER, room));
    }
    let many = at.each.len() > 1 && !at.small;
    let round = many && p.push_round_clip(at.card.translate(x, y), CORNER);
    let out: Vec<Rect> = at.each.iter().map(|r| r.translate(x, y)).collect();
    for (img, r) in pics.iter().zip(&out) {
        let (iw, ih) = (img.width.max(1) as f32, img.height.max(1) as f32);
        // (all of its place is filled; of one that is taller than it, rather the upper part: that is where faces are)
        let s = (r.w / iw).max(r.h / ih);
        let (w, h) = (iw * s, ih * s);
        let whole = Rect::new(r.cx() - w * 0.5, r.y - (h - r.h) * 0.33, w, h);
        let rad = if many {
            if round {
                0.0
            } else {
                6.0
            }
        } else if at.small {
            14.0
        } else {
            CORNER
        };
        p.image_window(img, whole, *r, rad, 1.0);
    }
    if round {
        p.pop_round_clip();
    }
    if opens {
        p.pop_clip();
    }
    p.alpha = was;
    out
}

/// How round a picture's card is.
pub(super) const CORNER: f32 = 20.0;

// -- the row under an answer ------------------------------------------------------------------------------------

/// How far the row's middle is under the answer's foot, and how much room it takes.
pub(super) const ROW_AT: f32 = 24.0;
pub(super) const ROW_ROOM: f32 = 41.0;
const ROW_W: f32 = 121.0;
/// Where the middle of each sign is: good, bad, copy, more.
const SIGNS: [f32; 4] = [17.5, 45.0, 72.0, 101.0];

/// A stroke along these points, all of one piece (it is as light where two parts meet as anywhere).
fn stroke(p: &Painter, pts: &[(f32, f32)], closed: bool, w: f32, c: Color) {
    let h = w * 0.5;
    let n = pts.len();
    let g = p.path(|b| {
        for i in 0..if closed { n } else { n - 1 } {
            let (a, z) = (pts[i], pts[(i + 1) % n]);
            let (dx, dy) = (z.0 - a.0, z.1 - a.1);
            let l = (dx * dx + dy * dy).sqrt();
            if l < 1e-3 {
                continue;
            }
            let (nx, ny) = (-dy / l * h, dx / l * h);
            b.move_to(a.0 + nx, a.1 + ny);
            b.line_to(z.0 + nx, z.1 + ny);
            b.arc_to(z.0 - nx, z.1 - ny, h, false);
            b.line_to(a.0 - nx, a.1 - ny);
            b.arc_to(a.0 + nx, a.1 + ny, h, false);
            b.close();
        }
    });
    if let Some(g) = g {
        p.fill_geometry(&g, c);
    }
}

/// Corners taken off a line of points: each one a small curve of up to `rad`.
fn rounded(pts: &[(f32, f32)], rad: &[f32], closed: bool) -> Vec<(f32, f32)> {
    let n = pts.len();
    let mut out = Vec::with_capacity(n * 6);
    for i in 0..n {
        let q = pts[i];
        if !closed && (i == 0 || i == n - 1) {
            out.push(q);
            continue;
        }
        let (a, b) = (pts[(i + n - 1) % n], pts[(i + 1) % n]);
        let to = |t: (f32, f32)| {
            let (dx, dy) = (t.0 - q.0, t.1 - q.1);
            let l = (dx * dx + dy * dy).sqrt().max(1e-3);
            let r = rad[i % rad.len()].min(l * 0.5);
            (q.0 + dx / l * r, q.1 + dy / l * r)
        };
        let (s, e) = (to(a), to(b));
        for k in 0..=6 {
            let t = k as f32 / 6.0;
            let u = 1.0 - t;
            let f = |s: f32, q: f32, e: f32| u * u * s + 2.0 * u * t * q + t * t * e;
            out.push((f(s.0, q.0, e.0), f(s.1, q.1, e.1)));
        }
    }
    out
}

/// A thumb up or down (the same turned half round), 14 points large: our own drawing, after the sign in Apple's row.
fn thumb(p: &Painter, cx: f32, cy: f32, up: bool, full: bool, k: f32, c: Color) {
    let put = |v: &[(f32, f32)]| -> Vec<(f32, f32)> {
        let s = if up { k } else { -k };
        v.iter().map(|q| (cx + q.0 * s, cy + q.1 * s)).collect()
    };
    // (from the tip of the thumb to the right: the notch over the fingers, their side, the heel of the hand, the wrist)
    const HAND: [(f32, f32); 8] =
        [(0.9, -7.2), (3.5, -6.9), (2.3, -1.6), (6.9, -1.6), (5.6, 6.9), (-0.9, 7.1), (-3.5, 4.2), (-3.0, -0.6)];
    const SOFT: [f32; 8] = [1.5, 1.5, 0.6, 1.9, 2.6, 2.6, 2.4, 2.2];
    const CUFF: [(f32, f32); 5] = [(-3.4, -1.0), (-5.9, -1.0), (-7.1, 2.6), (-5.6, 6.3), (-2.4, 6.6)];
    let hand = put(&rounded(&HAND, &SOFT, true));
    let cuff = put(&rounded(&CUFF, &[1.0, 2.4, 3.0, 2.4, 1.0], false));
    if full {
        let fill = |v: &[(f32, f32)], c: Color| {
            let g = p.path(|b| {
                b.move_to(v[0].0, v[0].1);
                v[1..].iter().for_each(|q| b.line_to(q.0, q.1));
                b.close();
            });
            if let Some(g) = g {
                p.fill_geometry(&g, c);
            }
        };
        fill(&hand, c);
    }
    stroke(p, &hand, true, 1.15 * k, c);
    stroke(p, &cuff, false, 1.15 * k, c);
}

/// The row under an answer, its left end at `x` and its middle at `y`, `k` of it showing: good, bad, copy, more. `said`: what was said about the
/// answer; `copied`: how long ago it was copied. Gives where each sign takes clicks.
pub(super) fn row(p: &mut Painter, x: f32, y: f32, k: f32, said: Option<bool>, copied: f32, feel: Feel) -> [Rect; 4] {
    let at = SIGNS.map(|s| Rect::centered(x + s, y, 27.0, 28.0));
    if k <= 0.01 {
        return at;
    }
    let was = p.alpha;
    p.alpha = was * k;
    p.fill_rounded(Rect::new(x, y - 15.0, ROW_W, 30.0), 15.0, Color::white(0.05));
    for (n, r) in at.iter().enumerate() {
        let (lit, down) = feel(p, *r);
        p.fill_circle(r.cx(), y, 12.5, Color::white(0.07 * lit + 0.08 * down));
        let (s, c) = (1.0 - 0.10 * down, Color::white(0.86 + 0.14 * lit));
        match n {
            0 | 1 => thumb(p, r.cx(), y, n == 0, said == Some(n == 0), s, c),
            2 => {
                // (it turns into a tick for a moment)
                let done = copied < 1.4;
                let t = ((copied - if done { 0.0 } else { 1.4 }) / 0.26).clamp(0.0, 1.0);
                let (from, to) = if done { (Icon::Copy, Icon::Check) } else { (Icon::Check, Icon::Copy) };
                let box_ = Rect::centered(r.cx(), y, 15.5 * s, 15.5 * s);
                p.icon_to(Some(from), to, t * t * (3.0 - 2.0 * t), box_, c);
            }
            _ => [-4.55, 0.0, 4.55].iter().for_each(|d| p.fill_circle(r.cx() + d * s, y, 1.4 * s, c)),
        }
    }
    p.alpha = was;
    at
}

// -- the small sheet --------------------------------------------------------------------------------------------

/// What can be done with an answer, from its "more".
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Act {
    Copy,
    Again,
}

pub(super) enum Line {
    Site(Src),
    Do(&'static str, Act),
}

/// What a click on the sheet was.
pub(super) enum Hit {
    /// Beside it: it goes.
    Beside,
    /// On it, but on none of its lines.
    Nothing,
    Site(String),
    Do(Act),
}

/// The sites an answer is from, or what else can be done with it: a small sheet at the place that was pressed.
pub(super) struct Pop {
    lines: Vec<Line>,
    /// What was pressed, and which answer it belongs to.
    at: Rect,
    pub of: usize,
    born: Instant,
    gone: Option<Instant>,
    /// Where the sheet and its lines were drawn last.
    r: Rect,
    rows: Vec<Rect>,
}

const SHEET_W: f32 = 284.0;
const HEAD: f32 = 32.0;
const PAD: f32 = 5.0;
const ROW: f32 = 24.0;

impl Pop {
    pub fn new(lines: Vec<Line>, at: Rect, of: usize) -> Pop {
        Pop { lines, at, of, born: Instant::now(), gone: None, r: Rect::default(), rows: Vec::new() }
    }

    pub fn open(&self) -> bool {
        self.gone.is_none()
    }

    pub fn close(&mut self) {
        self.gone.get_or_insert_with(Instant::now);
    }

    fn shows(&self) -> f32 {
        match self.gone {
            Some(t) => 1.0 - (t.elapsed().as_secs_f32() / 0.13).min(1.0),
            None => (self.born.elapsed().as_secs_f32() / 0.12).min(1.0),
        }
    }

    /// It has faded away (`calm`: nothing moves, it is gone at once).
    pub fn over(&self, calm: bool) -> bool {
        self.gone.is_some() && (calm || self.shows() <= 0.0)
    }

    pub fn moving(&self) -> bool {
        self.gone.is_some() || self.born.elapsed().as_secs_f32() < 0.14
    }

    /// A click. A line chosen, or a click beside it, puts it away.
    pub fn press(&mut self, x: f32, y: f32) -> Hit {
        if !self.r.contains(x, y) {
            self.close();
            return Hit::Beside;
        }
        let Some(i) = self.rows.iter().position(|r| r.contains(x, y)) else { return Hit::Nothing };
        let hit = match self.lines.get(i) {
            Some(Line::Site(s)) if text::is_web(&s.url) => Hit::Site(s.url.clone()),
            Some(Line::Do(_, a)) => Hit::Do(*a),
            _ => return Hit::Nothing,
        };
        self.close();
        hit
    }

    /// Draws it within `room`: under what was pressed, or over it where there is no room below.
    pub fn paint(&mut self, p: &mut Painter, room: Rect, feel: Feel, calm: bool) {
        let sites = matches!(self.lines.first(), Some(Line::Site(_)));
        let w = if sites { SHEET_W.min(room.w - 16.0) } else { 150.0 };
        let name = |s: &Src| s.name.clone();
        let small = TextStyle::new(11.0, Color::white(0.56));
        let bold = TextStyle::new(13.0, Color::white(0.95)).semibold().top().wrap();
        // (each line's height: a site's name over the title of its page, two lines of it at most)
        let inner = w - 2.0 * PAD - 20.0;
        let mut tall: Vec<(f32, f32)> = Vec::new();
        for l in self.lines.iter_mut() {
            // (a title too long for two lines ends with a whole word and three dots; done once)
            if let Line::Site(s) = l {
                let two = 2.0 * p.measure("Ag", &bold).1 + 1.0;
                while s.title.len() > 24 && p.measure_wrapped(&s.title, &bold, inner) > two {
                    let words = s.title.trim_end_matches('\u{2026}');
                    let Some((rest, _)) = words.rsplit_once(' ') else { break };
                    s.title =
                        format!("{}\u{2026}", rest.trim_end_matches([' ', ',', ':', ';', '-', '\u{2013}', '\u{2014}']));
                }
            }
            tall.push(match l {
                Line::Site(s) if !s.title.is_empty() => {
                    let one = p.measure("Ag", &bold).1;
                    let t = p.measure_wrapped(&s.title, &bold, inner).min(2.0 * one + 1.0);
                    (t + 32.0, t)
                }
                Line::Site(_) => (36.0, 0.0),
                Line::Do(..) => (ROW, 0.0),
            });
        }
        let head = if sites { HEAD } else { 0.0 };
        // (no more of them than there is room for)
        let mut h = head + 2.0 * PAD;
        let fits = tall.iter().take_while(|t| {
            h += t.0;
            h <= room.h - 8.0
        });
        let n = fits.count();
        let h = head + 2.0 * PAD + tall.iter().take(n).map(|t| t.0).sum::<f32>();
        let below = self.at.bottom() + 6.0 + h <= room.bottom() - 4.0;
        let y = if below { self.at.bottom() + 6.0 } else { (self.at.y - 6.0 - h).max(room.y + 4.0) };
        let x = (self.at.x - 4.0).clamp(room.x + 8.0, (room.right() - w - 8.0).max(room.x + 8.0));
        self.r = Rect::new(x, y, w, h);
        let k = if calm && self.gone.is_none() { 1.0 } else { self.shows() };
        let base = p.alpha;
        p.alpha = base * k;
        // (it grows the last bit out of what was pressed as it fades in; going, it only fades)
        let e = if self.gone.is_some() || calm { 1.0 } else { 1.0 - (1.0 - k) * (1.0 - k) };
        let from = (self.at.cx().clamp(x, x + w), if below { y } else { y + h });
        let grown = p.push_scale(0.94 + 0.06 * e, from.0, from.1);
        sheet(p, self.r);
        if sites {
            let st = TextStyle::new(13.0, Color::white(0.95)).semibold();
            p.text("Sources", Rect::new(x + PAD + 10.0, y + 3.0, inner, HEAD), &st);
        }
        self.rows.clear();
        let mut at = y + PAD + head;
        for (i, (l, t)) in self.lines.iter().zip(&tall).take(n).enumerate() {
            let r = Rect::new(x + PAD, at, w - 2.0 * PAD, t.0);
            let (lit, down) = feel(p, r);
            let tr = Rect::new(r.x + 10.0, r.y, inner, r.h);
            match l {
                Line::Site(s) => {
                    if i > 0 {
                        let line = Rect::new(tr.x, r.y, tr.w, 0.75);
                        p.fill_rect(p.snap_px(line), Color::white(0.10 * (1.0 - lit)));
                    }
                    if text::is_web(&s.url) {
                        p.fill_rounded(r, 8.0, Color::white(0.08 * lit + 0.06 * down));
                    }
                    if s.title.is_empty() {
                        p.text(&name(s), tr, &TextStyle::new(13.0, Color::white(0.95)).semibold());
                    } else {
                        p.text(&name(s), Rect::new(tr.x, r.y + 8.0, tr.w, 14.0), &small);
                        p.push_clip(Rect::new(tr.x, r.y + 23.0, tr.w, t.1));
                        p.text(&s.title, Rect::new(tr.x, r.y + 23.0, tr.w, t.1 + 1.0), &bold);
                        p.pop_clip();
                    }
                }
                Line::Do(words, _) => {
                    let light = crate::gfx::grey_flip();
                    if lit > 0.01 {
                        p.fill_rounded(r, 8.0, crate::gfx::accent().alpha(lit));
                        // (white words on the accent colour in light mode too)
                        crate::gfx::set_grey_flip(light && lit < 0.5);
                    }
                    p.text(words, tr, &TextStyle::new(13.0, Color::white(0.95)));
                    crate::gfx::set_grey_flip(light);
                }
            }
            self.rows.push(r);
            at += t.0;
        }
        p.pop_local(grown);
        p.alpha = base;
    }
}

// -- a picture of the window's answers, large -------------------------------------------------------------------

/// p635: a picture of an answer, large over the Siri window: it grows out of its place in the answer, and back into it. (The panel uses the
/// launcher's Quick Look for this.)
pub(super) struct Big {
    img: ImageData,
    name: String,
    url: String,
    from: Rect,
    born: Instant,
    gone: Option<Instant>,
    /// Its button, as drawn last.
    page: Rect,
}

const BIG_IN: f32 = 0.30;
const BIG_OUT: f32 = 0.20;

impl Big {
    pub fn new(img: ImageData, tag: &str, from: Rect) -> Big {
        let (name, url) = pic_about(tag);
        Big { img, name, url, from, born: Instant::now(), gone: None, page: Rect::default() }
    }

    pub fn open(&self) -> bool {
        self.gone.is_none()
    }

    pub fn close(&mut self) {
        self.gone.get_or_insert_with(Instant::now);
    }

    pub fn over(&self, calm: bool) -> bool {
        self.gone.is_some_and(|t| calm || t.elapsed().as_secs_f32() >= BIG_OUT)
    }

    pub fn moving(&self) -> bool {
        self.gone.is_some() || self.born.elapsed().as_secs_f32() < BIG_IN + 0.02
    }

    /// A click: on its button the page opens (its address), anywhere else it goes.
    pub fn press(&mut self, x: f32, y: f32) -> Option<String> {
        self.close();
        (self.page.contains(x, y) && text::is_web(&self.url)).then(|| self.url.clone())
    }

    /// Draws it over `body`, a pixel of the picture being `1 / px` points.
    pub fn paint(&mut self, p: &mut Painter, body: Rect, px: f32, feel: Feel, calm: bool) {
        // (how far it is out: quickly at first, softly at the end, and no further than its size)
        let out = |t: f32| 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4);
        let k = match self.gone {
            Some(t) => 1.0 - out(t.elapsed().as_secs_f32() / BIG_OUT),
            None if calm => 1.0,
            None => out(self.born.elapsed().as_secs_f32() / BIG_IN),
        };
        let base = p.alpha;
        p.fill_rect(body, Color::black(0.62 * k));
        let (iw, ih) = (self.img.width.max(1) as f32, self.img.height.max(1) as f32);
        let room = Rect::new(body.x + 40.0, body.y + 52.0, body.w - 80.0, (body.h - 52.0 - 112.0).max(60.0));
        // (not blown up past half again its own size)
        let s = (room.w / iw).min(room.h / ih).min(1.5 / px.max(0.5));
        let to = Rect::centered(room.cx(), room.cy(), iw * s, ih * s);
        let mix = |a: f32, b: f32| a + (b - a) * k;
        let f = self.from;
        let r = Rect::new(mix(f.x, to.x), mix(f.y, to.y), mix(f.w, to.w), mix(f.h, to.h));
        // (small, it fades into its place in the answer; large, it is solid)
        p.alpha = base * (k * 4.0).min(1.0);
        p.shadow(r, 12.0, 0.45 * k);
        p.image(&self.img, r, mix(CORNER, 12.0), 1.0);
        p.alpha = base * ((k - 0.6) / 0.4).clamp(0.0, 1.0);
        if !self.name.is_empty() {
            let st = TextStyle::new(13.0, Color::white(0.92)).semibold().center();
            p.text(&self.name, Rect::new(room.x, to.bottom() + 8.0, room.w, 20.0), &st);
        }
        let b = Rect::centered(room.cx(), to.bottom() + if self.name.is_empty() { 26.0 } else { 48.0 }, 132.0, 28.0);
        let (lit, down) = feel(p, b);
        p.fill_rounded(b, 14.0, Color::white(0.14 + 0.07 * lit + 0.07 * down));
        p.text("Open in Browser", b, &TextStyle::new(13.0, Color::white(0.95)).center());
        self.page = b;
        p.alpha = base;
    }
}

// -- a chat's card with a picture -----------------------------------------------------------------------------

/// A card of the list of chats (in points, each a dip here; measured on two pictures of macOS 27's Siri app, six cards, all the same): its size,
/// its corner, the room between two and how much lower the second column begins; where its words begin and the picture beside them.
pub(super) const CARD: (f32, f32) = (144.0, 192.0);
pub(super) const CARD_R: f32 = 36.0;
pub(super) const CARD_GAP: f32 = 16.0;
pub(super) const CARD_LOWER: f32 = 50.0;
pub(super) const CARD_IN: f32 = 19.4;
/// The picture's upper corners.
const PIC_R: f32 = 24.0;
/// The card is thick glass, and its rounded edge bends what lies on it: at the very edge it shows what is 13.7 points further in, and the less so
/// the further in, until 16 points from the edge nothing is moved (the white beside the picture ends in a round tip where the glass
/// carries the picture out into the corner: that tip gives the numbers in four places).
const BEND: (f32, f32, f32) = (13.7, 16.0, 2.5);

/// How far inside a box of `w` by `h` with Apple's smooth corners (`r`) the point is, and which way in is from the edge that is nearest.
fn inside(x: f32, y: f32, w: f32, h: f32, r: f32) -> (f32, f32, f32) {
    const N: f32 = 3.2;
    let e = (1.528 * r).min(w * 0.5).min(h * 0.5).max(1.0);
    let (sx, sy) = (if x < w * 0.5 { 1.0 } else { -1.0 }, if y < h * 0.5 { 1.0 } else { -1.0 });
    let (dx, dy) = (x.min(w - x), y.min(h - y));
    let (u, v) = (1.0 - dx / e, 1.0 - dy / e);
    if u <= 0.0 && v <= 0.0 {
        return if dx < dy { (dx, sx, 0.0) } else { (dy, 0.0, sy) };
    }
    if u <= 0.0 {
        return (dy, 0.0, sy);
    }
    if v <= 0.0 {
        return (dx, sx, 0.0);
    }
    let f = (u.powf(N) + v.powf(N)).powf(1.0 / N);
    let (gx, gy) = ((u / f).powf(N - 1.0), (v / f).powf(N - 1.0));
    let len = gx.hypot(gy).max(1e-4);
    ((1.0 - f) * e / len, sx * gx / len, sy * gy / len)
}

/// How far the glass's edge carries what lies `d` inside it.
fn carry(d: f32) -> f32 {
    BEND.0 * (1.0 - d.max(0.0) / BEND.1).clamp(0.0, 1.0).powf(BEND.2)
}

/// The picture of a card as its glass shows it: from `top` down to the card's foot, `side` in from both sides, its upper corners round, bent at
/// the card's edge. Made once for each card and kept, so a frame costs one picture, as before (all in pixels; `px`: how many a point has). The
/// first row is clear, so nothing of it is drawn above.
fn bend(img: &ImageData, w: usize, h: usize, top: f32, side: f32, px: f32) -> ImageData {
    let (iw, ih) = (img.width.max(1) as f32, img.height.max(1) as f32);
    let (pw, ph) = ((w as f32 - 2.0 * side).max(1.0), (h as f32 - top).max(1.0));
    let k = (pw / iw).max(ph / ih);
    // (where the picture's own corner lies: in the middle across, and a third of what is too much cut off above)
    let (ox, oy) = (side + (pw - iw * k) * 0.5, top + (ph - ih * k) * 0.33);
    let y0 = top as usize;
    let rows = h - y0;
    let mut out = vec![0u8; w * (rows + 1) * 4];
    let at = |x: i32, y: i32| {
        let (x, y) = (x.clamp(0, img.width as i32 - 1), y.clamp(0, img.height as i32 - 1));
        let i = (y as usize * img.width as usize + x as usize) * 4;
        [img.pixels[i] as f32, img.pixels[i + 1] as f32, img.pixels[i + 2] as f32, img.pixels[i + 3] as f32]
    };
    for y in 0..rows {
        for x in 0..w {
            let mut sum = [0.0f32; 4];
            for (jx, jy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let (mut cx, mut cy) = (x as f32 + jx, (y + y0) as f32 + jy);
                let (d, nx, ny) = inside(cx / px, cy / px, w as f32 / px, h as f32 / px, CARD_R);
                if d < BEND.1 {
                    let c = carry(d) * px;
                    (cx, cy) = (cx + nx * c, cy + ny * c);
                }
                // (the picture goes on under the card's foot, so its lower corners are square)
                if cx < side || cx > w as f32 - side || cy < top {
                    continue;
                }
                if inside((cx - side) / px, (cy - top) / px, pw / px, ph * 2.0 / px, PIC_R).0 < 0.0 {
                    continue;
                }
                let (sx, sy) = ((cx - ox) / k - 0.5, (cy - oy) / k - 0.5);
                let (fx, fy) = (sx - sx.floor(), sy - sy.floor());
                let (ix, iy) = (sx.floor() as i32, sy.floor() as i32);
                let (a, b, c, e) = (at(ix, iy), at(ix + 1, iy), at(ix, iy + 1), at(ix + 1, iy + 1));
                for n in 0..4 {
                    let (t, u) = (a[n] + (b[n] - a[n]) * fx, c[n] + (e[n] - c[n]) * fx);
                    sum[n] += (t + (u - t) * fy) * 0.25;
                }
            }
            let i = ((y + 1) * w + x) * 4;
            for n in 0..4 {
                out[i + n] = (sum[n] + 0.5) as u8;
            }
        }
    }
    ImageData::from_pbgra(w as u32, rows as u32 + 1, out)
}

thread_local! {
    /// The cards' pictures as their glass shows them: of which picture, for which card (width, height and top, in pixels).
    static BENT: std::cell::RefCell<Vec<((u64, usize, usize, usize), ImageData)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn bent_free() {
    BENT.take();
}

/// Draws the picture of the card `r` from `top` down (`sc`: pixels in a dip, `k`: dips in one of the card's points).
pub(super) fn card_pic(p: &mut Painter, img: &ImageData, r: Rect, top: f32, sc: f32, k: f32) {
    let px = |v: f32| (v * sc).round().max(1.0) as usize;
    let key = (img.id, px(r.w), px(r.h), px(top).min(px(r.h) - 1));
    let pic = BENT.with(|b| {
        let mut b = b.borrow_mut();
        if let Some(i) = b.iter().position(|e| e.0 == key) {
            return b[i].1.clone();
        }
        let made = bend(img, key.1, key.2, key.3 as f32, CARD_IN * k * sc, sc * k);
        // (a card that changed its size leaves nothing behind)
        b.retain(|e| e.0 .0 != img.id);
        if b.len() >= 24 {
            b.remove(0);
        }
        b.push((key, made.clone()));
        made
    });
    let dot = r.h / key.2 as f32;
    let to = Rect::new(r.x, r.y + (key.3 as f32 - 1.0) * dot, r.w, pic.height as f32 * dot);
    p.image_window(&pic, to, r, CARD_R * k, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cards_glass_bends_its_picture() {
        // a green picture, 320 by 200, on a card of two pixels a point
        let img = ImageData::from_pbgra(320, 200, [0u8, 200, 0, 255].repeat(320 * 200));
        let (w, h, top) = (288usize, 384usize, 170.0f32);
        let b = bend(&img, w, h, top, CARD_IN * 2.0, 2.0);
        let a = |x: f32, y: f32| b.pixels[(((y * 2.0) as usize - 170 + 1) * w + (x * 2.0) as usize) * 4 + 3];
        // (the row above the picture is clear; its middle is there; the white beside it is white, at the card's edge too)
        assert_eq!(b.pixels[w * 2 + 3], 0);
        assert_eq!((a(72.0, 130.0), a(72.0, 191.0)), (255, 255));
        assert_eq!((a(10.0, 130.0), a(0.5, 130.0), a(18.0, 130.0)), (0, 0, 0));
        // in the lower corners it reaches the card's edge, as on Apple's card from 13.4 above the foot on
        assert_eq!((a(13.0, 184.0), a(131.0, 184.0)), (255, 255));
        assert_eq!(a(13.7, 192.0 - 14.5), 0);
        // what the glass does: most at the edge, nothing 16 points in
        assert!((carry(0.0) - 13.7).abs() < 0.01 && carry(16.0) == 0.0 && (6.5..8.3).contains(&carry(3.4)));
    }

    #[test]
    fn what_is_said_about_an_answer() {
        let a = "It is 42, the bench says so.\n[[source: https://a.b/c | a.b | T]]";
        assert_eq!(rated(a), None);
        rate(a, false);
        assert_eq!(rated("It is 42, the bench says so."), Some(false));
        rate(a, true);
        assert_eq!(rated(a), Some(true));
        rate(a, true);
        assert_eq!(rated(a), None);
    }

    #[test]
    fn what_a_picture_is_of() {
        assert_eq!(pic_about("auto:New York"), ("New York".into(), "https://en.wikipedia.org/wiki/New_York".into()));
        assert_eq!(pic_about("site:https://www.nasa.gov/x").1, "https://nasa.gov");
        assert_eq!(pic_about("web:https://x.y/z.jpg").0, "");
    }
}
