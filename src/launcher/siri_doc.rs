//! The pieces the Siri window is put together from: an answer laid out as the document it is (headings, lists, code,
//! tables), a box to type in, a scroll that glides, and the menu of the right mouse button.

use std::time::Instant;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Matrix3x2;

use super::text::{self, Block, Edit, Rich};
use crate::gfx::{Gfx, Painter, TextLayout, TextStyle};
use crate::util::{utf16, Color, Rect};

/// The blue of a chosen row, and of the words selected in the window in front.
pub const BLUE: Color = crate::gfx::WORDS_BLUE;

/// An answer's words: their size, and from one line to the next.
pub const BODY: f32 = 15.0;
const LINE: f32 = 22.0;
/// How far a list's point is set in, and a code box's edge.
const STEP: f32 = 22.0;
const CODE_PAD: f32 = 14.0;

/// One piece of text in a document.
struct Item {
    r: Rect,
    lay: TextLayout,
    text: String,
    /// What goes before it when it is copied together with the piece before (a line break, a tab, a bullet).
    lead: String,
    /// Its bullet or number, drawn left of it.
    mark: Option<(TextLayout, f32)>,
    k: f32,
}

/// Text laid out at one width: kept until its words or its width change, so nothing is measured while it only shows.
pub struct Doc {
    w: i32,
    pub h: f32,
    items: Vec<Item>,
    /// Boxes drawn under the words: where, how round, how light.
    boxes: Vec<(Rect, f32, f32)>,
    /// The code boxes, each with its piece of text.
    pub codes: Vec<(Rect, usize)>,
}

/// A place in a document: which piece, and where in it (UTF-16).
pub type Spot = (u32, u32);

/// Makes layouts, keeping the few looks one document uses.
struct Maker<'a> {
    gfx: &'a Gfx,
    looks: Vec<((bool, u32, u16, u32), IDWriteTextFormat)>,
}

impl Maker<'_> {
    fn make(&mut self, r: &Rich, mono: bool, size: f32, weight: u16, line: f32, w: f32) -> Option<TextLayout> {
        let key = (mono, (size * 10.0) as u32, weight, (line * 10.0) as u32);
        let face = |mono: bool| PCWSTR(if mono { self.gfx.fonts.mono.as_ptr() } else { self.gfx.fonts.text.as_ptr() });
        unsafe {
            if !self.looks.iter().any(|l| l.0 == key) {
                let f = self
                    .gfx
                    .dwrite
                    .CreateTextFormat(
                        face(mono),
                        self.gfx.letters.as_ref().filter(|_| !mono),
                        DWRITE_FONT_WEIGHT(weight as i32),
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        windows::core::w!("en-us"),
                    )
                    .ok()?;
                // (every line as tall as the next, whatever letters it has: the baseline sits so the words are in the
                // middle of it)
                let _ = f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, line * 0.5 + size * 0.37);
                self.looks.push((key, f));
            }
            let f = &self.looks.iter().find(|l| l.0 == key)?.1;
            let words = utf16(&r.text);
            let lay = self.gfx.dwrite.CreateTextLayout(&words, f, w.max(1.0), 100_000.0).ok()?;
            // (p634: spaced as every other word, see `gfx::spacing`)
            if let (false, Some(_), Ok(l)) =
                (mono, &self.gfx.letters, windows::core::Interface::cast::<IDWriteTextLayout1>(&lay))
            {
                let all = DWRITE_TEXT_RANGE { startPosition: 0, length: words.len() as u32 };
                let _ = l.SetCharacterSpacing(0.0, crate::gfx::spacing(size) * size, 0.0, all);
            }
            for &(at, len, look) in &r.spans {
                let range = DWRITE_TEXT_RANGE { startPosition: at, length: len };
                if look & text::BOLD != 0 {
                    let _ = lay.SetFontWeight(DWRITE_FONT_WEIGHT(weight.max(600) as i32), range);
                }
                if look & text::ITALIC != 0 {
                    let _ = lay.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range);
                }
                if look & text::CODE != 0 {
                    // (the code's letters are among Windows' own)
                    let _ = lay.SetFontCollection(None, range);
                    let _ = lay.SetFontFamilyName(face(true), range);
                    let _ = lay.SetFontSize(size * 0.9, range);
                }
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = lay.GetMetrics(&mut m);
            Some(TextLayout { layout: lay, width: m.widthIncludingTrailingWhitespace, height: m.height, fade: None })
        }
    }
}

/// The boxes round a stretch of a layout's text (one for each line it is on).
fn stretch(l: &TextLayout, at: u32, len: u32, mut each: impl FnMut(Rect)) {
    if len == 0 {
        return;
    }
    let mut n = 0u32;
    let mut few = [DWRITE_HIT_TEST_METRICS::default(); 16];
    unsafe {
        if l.layout.HitTestTextRange(at, len, 0.0, 0.0, Some(&mut few), &mut n).is_ok() {
            few.iter().take(n as usize).for_each(|m| each(Rect::new(m.left, m.top, m.width, m.height)));
        } else if n > 16 {
            let mut many = vec![DWRITE_HIT_TEST_METRICS::default(); n as usize];
            if l.layout.HitTestTextRange(at, len, 0.0, 0.0, Some(&mut many), &mut n).is_ok() {
                many.iter().take(n as usize).for_each(|m| each(Rect::new(m.left, m.top, m.width, m.height)));
            }
        }
    }
}

/// The place in a layout nearest to a point in it.
fn point(l: &TextLayout, x: f32, y: f32) -> u32 {
    let (mut after, mut inside) = (BOOL(0), BOOL(0));
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    unsafe {
        let _ = l.layout.HitTestPoint(x, y, &mut after, &mut inside, &mut m);
    }
    m.textPosition + if after.as_bool() { m.length } else { 0 }
}

impl Doc {
    /// Is it still right for this width?
    pub fn fits(&self, w: f32) -> bool {
        self.w == key(w)
    }

    /// Plain words (a question), `w` wide at most.
    pub fn plain(gfx: &Gfx, s: &str, w: f32) -> Doc {
        let mut mk = Maker { gfx, looks: Vec::new() };
        let mut d = Doc { w: key(w), h: 0.0, items: Vec::new(), boxes: Vec::new(), codes: Vec::new() };
        d.push(&mut mk, Rich { text: s.to_string(), spans: Vec::new() }, 0.0, 14.0, 400, 20.0, w, String::new(), 0.96);
        d
    }

    /// How wide its widest line is.
    pub fn widest(&self) -> f32 {
        self.items.iter().map(|i| i.r.x + i.lay.width).fold(0.0, f32::max)
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        mk: &mut Maker,
        r: Rich,
        x: f32,
        size: f32,
        weight: u16,
        line: f32,
        w: f32,
        lead: String,
        k: f32,
    ) {
        let Some(lay) = mk.make(&r, false, size, weight, line, w) else { return };
        for &(at, len, look) in &r.spans {
            if look & text::CODE != 0 {
                let y = self.h;
                stretch(&lay, at, len, |c| {
                    let c = Rect::new(x + c.x - 2.5, y + c.y + 2.0, c.w + 5.0, c.h - 3.0);
                    self.boxes.push((c, 5.0, 0.09));
                });
            }
        }
        let h = lay.height;
        self.items.push(Item { r: Rect::new(x, self.h, w, h), lay, text: r.text, lead, mark: None, k });
        self.h += h;
    }

    /// An answer, as the blocks it is written in.
    pub fn answer(gfx: &Gfx, s: &str, w: f32) -> Doc {
        let mut mk = Maker { gfx, looks: Vec::new() };
        let mut d = Doc { w: key(w), h: 0.0, items: Vec::new(), boxes: Vec::new(), codes: Vec::new() };
        let mut last: Option<u8> = None;
        for b in text::blocks(s) {
            // (what it is: 0 words, 1 a heading, 2 a point of a list, 3 the rest)
            let is = match &b {
                Block::Text(_) => 0u8,
                Block::Head(..) => 1,
                Block::Item(..) => 2,
                _ => 3,
            };
            d.h += match (last, is) {
                (None, _) => 0.0,
                (Some(2), 2) => 5.0,
                (Some(1), _) => 5.0,
                (_, 1) => 18.0,
                (Some(0), 2) => 7.0,
                _ => 12.0,
            };
            let lead = match (last, is) {
                (None, _) => String::new(),
                (Some(2), 2) => "\n".to_string(),
                _ => "\n\n".to_string(),
            };
            last = Some(is);
            match b {
                Block::Text(r) => d.push(&mut mk, r, 0.0, BODY, 400, LINE, w, lead, 0.93),
                Block::Head(n, r) => {
                    let (size, weight, line) = match n {
                        1 => (20.0, 700, 26.0),
                        2 => (17.0, 700, 23.0),
                        _ => (15.0, 600, 21.0),
                    };
                    d.push(&mut mk, r, 0.0, size, weight, line, w, lead, 0.97);
                }
                Block::Item(deep, mark, r) => {
                    let x = STEP * (deep as f32 + 1.0);
                    let words = Rich { text: mark.clone(), spans: Vec::new() };
                    let ml = mk.make(&words, false, BODY, 400, LINE, 100.0);
                    // (a long number starts further left, never over the words)
                    let mx = ml.as_ref().map_or(0.0, |m| if mark.len() > 1 && m.width <= 9.0 { 0.0 } else { m.width });
                    d.push(&mut mk, r, x, BODY, 400, LINE, (w - x).max(40.0), format!("{lead}{mark} "), 0.93);
                    if let (Some(i), Some(m)) = (d.items.last_mut(), ml) {
                        i.mark = Some((m, x - 8.0 - mx));
                    }
                }
                Block::Quote(r) => {
                    let y = d.h;
                    d.push(&mut mk, r, 16.0, BODY, 400, LINE, (w - 16.0).max(40.0), lead, 0.72);
                    d.boxes.push((Rect::new(0.0, y + 2.0, 3.0, (d.h - y - 4.0).max(1.0)), 1.5, 0.28));
                }
                Block::Rule => {
                    d.h += 4.0;
                    d.boxes.push((Rect::new(0.0, d.h, w, 1.0), 0.0, 0.14));
                    d.h += 5.0;
                }
                Block::Code(c) => {
                    let y = d.h;
                    let cw = (w - CODE_PAD - 44.0).max(40.0);
                    let r = Rich { text: c, spans: Vec::new() };
                    let Some(lay) = mk.make(&r, true, 12.5, 400, 18.0, cw) else { continue };
                    let h = lay.height;
                    let bx = Rect::new(0.0, y, w, h + 2.0 * (CODE_PAD - 2.0));
                    d.boxes.insert(0, (bx, 14.0, 0.07));
                    d.codes.push((bx, d.items.len()));
                    let r0 = Rect::new(CODE_PAD, y + CODE_PAD - 2.0, cw, h);
                    d.items.push(Item { r: r0, lay, text: r.text, lead, mark: None, k: 0.92 });
                    d.h = bx.bottom();
                }
                Block::Table(rows) => d.table(&mut mk, rows, w, lead),
            }
        }
        d
    }

    /// A table: columns as wide as their words need, sharing what there is when it is too little.
    fn table(&mut self, mk: &mut Maker, rows: Vec<Vec<Rich>>, w: f32, lead: String) {
        const GAP: f32 = 20.0;
        let n = rows.first().map_or(0, |r| r.len()).max(1);
        let mut want = vec![0.0f32; n];
        for (ri, r) in rows.iter().enumerate() {
            for (c, cell) in r.iter().enumerate() {
                let l = mk.make(cell, false, 14.0, if ri == 0 { 600 } else { 400 }, 20.0, 4000.0);
                want[c] = want[c].max(l.map_or(0.0, |l| l.width.ceil() + 1.0));
            }
        }
        let ws = share(&want, (w - GAP * (n - 1) as f32).max(20.0));
        let whole = ws.iter().sum::<f32>() + GAP * (n - 1) as f32;
        let many = rows.len();
        for (ri, r) in rows.into_iter().enumerate() {
            let (y, mut x, mut tall) = (self.h + 7.0, 0.0, 20.0f32);
            for (c, cell) in r.into_iter().enumerate() {
                self.h = y;
                let lead = match (ri, c) {
                    (0, 0) => lead.clone(),
                    (_, 0) => "\n".into(),
                    _ => "\t".into(),
                };
                let (weight, k) = if ri == 0 { (600, 0.96) } else { (400, 0.90) };
                self.push(mk, cell, x, 14.0, weight, 20.0, ws[c], lead, k);
                tall = tall.max(self.h - y);
                x += ws[c] + GAP;
            }
            self.h = y + tall + 7.0;
            if ri + 1 < many {
                self.boxes.push((Rect::new(0.0, self.h - 0.5, whole, 1.0), 0.0, if ri == 0 { 0.24 } else { 0.10 }));
            }
        }
    }

    /// Draws it with its corner at (`x`, `y`): only what lies between `top` and `bot` (in its own units), and the
    /// words between the two places of `sel` marked.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &self,
        p: &Painter,
        x: f32,
        y: f32,
        col: Option<Color>,
        top: f32,
        bot: f32,
        sel: Option<(Spot, Spot)>,
        mark: Color,
    ) {
        let shows = |r: &Rect| r.bottom() >= top && r.y <= bot;
        for (r, rad, a) in self.boxes.iter().filter(|b| shows(&b.0)) {
            let r = r.translate(x, y);
            if *rad > 0.0 {
                p.fill_rounded_live(r, *rad, Color::white(*a));
            } else {
                p.fill_rect(p.snap_px(r), Color::white(*a));
            }
        }
        for (n, i) in self.items.iter().enumerate().filter(|(_, i)| shows(&i.r)) {
            let n = n as u32;
            let (ix, iy) = (x + i.r.x, y + i.r.y);
            if let Some((a, b)) = sel.filter(|(a, b)| a.0 <= n && b.0 >= n) {
                let from = if a.0 == n { a.1 } else { 0 };
                let to = if b.0 == n { b.1 } else { u32::MAX };
                let len = text::to16(&i.text, i.text.len());
                stretch(&i.lay, from.min(len), to.min(len).saturating_sub(from), |r| {
                    p.fill_rect(r.translate(ix, iy), mark)
                });
            }
            let c = col.unwrap_or(Color::white(i.k));
            if let Some((m, mx)) = &i.mark {
                p.draw_layout(m, x + mx, iy, c.alpha(0.7));
            }
            p.draw_layout(&i.lay, ix, iy, c);
        }
    }

    /// The place nearest to a point in it.
    pub fn hit(&self, x: f32, y: f32) -> Spot {
        let far = |i: &Item| {
            let dy = (i.r.y - y).max(y - i.r.bottom()).max(0.0);
            let dx = (i.r.x - x).max(x - i.r.right()).max(0.0);
            dy * 1000.0 + dx
        };
        let Some((n, i)) = self.items.iter().enumerate().min_by(|a, b| far(a.1).total_cmp(&far(b.1))) else {
            return (0, 0);
        };
        // (above it all is its start, below it all its end)
        if y < i.r.y {
            return (n as u32, 0);
        }
        if y > i.r.bottom() {
            return (n as u32, text::to16(&i.text, i.text.len()));
        }
        (n as u32, point(&i.lay, x - i.r.x, y - i.r.y))
    }

    /// Is there text at this point (not only empty room beside it)?
    pub fn on_text(&self, x: f32, y: f32) -> bool {
        self.items.iter().any(|i| Rect::new(i.r.x - 2.0, i.r.y, i.lay.width + 4.0, i.r.h).contains(x, y))
    }

    pub fn end(&self) -> Spot {
        self.items.last().map_or((0, 0), |i| (self.items.len() as u32 - 1, text::to16(&i.text, i.text.len())))
    }

    /// The word at a place (or, `all`, the whole piece of text it is in).
    pub fn word(&self, s: Spot, all: bool) -> (Spot, Spot) {
        let Some(i) = self.items.get(s.0 as usize) else { return (s, s) };
        let (a, b) = if all { (0, i.text.len()) } else { text::word_at(&i.text, text::from16(&i.text, s.1)) };
        ((s.0, text::to16(&i.text, a)), (s.0, text::to16(&i.text, b)))
    }

    /// The words between two places, as they are copied.
    pub fn words(&self, a: Spot, b: Spot) -> String {
        let mut out = String::new();
        for (n, i) in self.items.iter().enumerate().take(b.0 as usize + 1).skip(a.0 as usize) {
            let from = if n as u32 == a.0 { text::from16(&i.text, a.1) } else { 0 };
            let to = if n as u32 == b.0 { text::from16(&i.text, b.1) } else { i.text.len() };
            if n as u32 != a.0 {
                out.push_str(&i.lead);
            } else if from == 0 && i.mark.is_some() && b != (a.0, b.1) {
                out.push_str(i.lead.trim_start_matches('\n'));
            }
            out.push_str(i.text.get(from..to.max(from)).unwrap_or(""));
        }
        out
    }

    pub fn code(&self, item: usize) -> &str {
        self.items.get(item).map_or("", |i| &i.text)
    }

    /// The words that are coming in (from `edge` above `shown` down to it), set aside so `paint_front` can draw them
    /// out of focus. To be called before anything is clipped, only while an answer comes in.
    pub fn front(&self, p: &Painter, shown: f32, edge: f32) -> Option<ID2D1CommandList> {
        unsafe {
            let was = p.dc.GetTarget().ok()?;
            let list = p.dc.CreateCommandList().ok()?;
            p.dc.SetTarget(&list);
            self.paint(p, 0.0, 0.0, None, shown - edge - 24.0, shown, None, BLUE);
            p.dc.SetTarget(&was);
            list.Close().ok()?;
            Some(list)
        }
    }

    /// p608: where each line of the document starts, from its top (what stands side by side counts as one line).
    fn lines(&self) -> Vec<f32> {
        let mut at: Vec<(f32, f32)> = Vec::new();
        for i in &self.items {
            let mut n = 0u32;
            let mut m = [DWRITE_LINE_METRICS::default(); 256];
            let ok = unsafe { i.lay.layout.GetLineMetrics(Some(&mut m), &mut n) }.is_ok();
            let mut y = i.r.y;
            for l in m.iter().take(if ok { n as usize } else { 0 }) {
                at.push((y, y + l.height));
                y += l.height;
            }
            if !ok || n == 0 {
                at.push((i.r.y, i.r.bottom()));
            }
        }
        at.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out = vec![0.0f32];
        let mut end = at.first().map_or(0.0, |l| l.1);
        for (a, b) in at.into_iter().skip(1) {
            if a >= end - 2.0 {
                out.push(a);
            }
            end = end.max(b);
        }
        out
    }

    /// Draws the document as it comes in, as far as `shown` from its top: the same motion as `draw_reveal`'s, line after
    /// line, for all that an answer holds.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_front(&self, p: &mut Painter, list: &ID2D1CommandList, x: f32, y: f32, w: f32, shown: f32, edge: f32) {
        let lines = self.lines();
        let still = lines.iter().position(|l| *l > shown - edge).unwrap_or(lines.len());
        let solid = lines.get(still).copied().unwrap_or(self.h);
        if solid > 0.0 {
            p.push_clip(Rect::new(x - 4.0, y - 4.0, w + 8.0, solid + 4.0));
            self.paint(p, x, y, None, 0.0, solid, None, BLUE);
            p.pop_clip();
        }
        let at = p.placed(Rect::new(x, y, 1.0, 1.0));
        let sc = p.scale;
        for (i, t0) in lines.iter().copied().enumerate().skip(still) {
            if t0 >= shown {
                break;
            }
            let t1 = lines.get(i + 1).copied().unwrap_or(self.h);
            let (a, dy, sigma) = super::super::line_in(shown, t0);
            if a <= 0.004 || t1 <= t0 {
                continue;
            }
            p.push_clip(Rect::new(x - 4.0, y + t0 + dy, w + 8.0, t1 - t0));
            unsafe {
                let m = Matrix3x2::translation(at.x * sc, (at.y + dy) * sc);
                p.dc.SetTransform(&m);
                let fx = faint(p, list, if sigma > 0.35 && sigma * sc >= 0.6 { sigma * sc } else { 0.0 }, p.alpha * a);
                if let Ok(out) = fx {
                    let (mode, over) = (D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                    p.dc.DrawImage(&out, None, None, mode, over);
                }
            }
            // (back to the window's own transform)
            let own = p.push_move(0.0, 0.0);
            p.pop_local(own);
            p.pop_clip();
        }
    }
}

/// The picture `list` out of focus by `sigma` pixels, and as faint as `a`.
unsafe fn faint(p: &Painter, list: &ID2D1CommandList, sigma: f32, a: f32) -> windows::core::Result<ID2D1Image> {
    let fade = p.dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
    // (five rows of four: the colours as they are, the alpha times `a`)
    let mut m = [0u8; 80];
    for (n, v) in [(0, 1.0), (5, 1.0), (10, 1.0), (15, a)] {
        m[n * 4..n * 4 + 4].copy_from_slice(&f32::to_le_bytes(v));
    }
    fade.SetValue(D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &m)?;
    if sigma > 0.0 {
        let blur = p.dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
        blur.SetValue(0, D2D1_PROPERTY_TYPE_FLOAT, &sigma.to_le_bytes())?;
        blur.SetInput(0, list, true);
        fade.SetInput(0, &blur.GetOutput()?, true);
    } else {
        fade.SetInput(0, list, true);
    }
    fade.GetOutput()
}

fn key(w: f32) -> i32 {
    (w * 4.0).round() as i32
}

/// Columns that want `want`, in `room`: the narrow ones get what they want, the wide ones share the rest.
pub fn share(want: &[f32], room: f32) -> Vec<f32> {
    let mut out = want.to_vec();
    let (mut left, mut open) = (room, vec![true; want.len()]);
    loop {
        let n = open.iter().filter(|o| **o).count();
        if n == 0 {
            return out;
        }
        let each = (left / n as f32).max(24.0);
        let small: Vec<usize> = (0..want.len()).filter(|&i| open[i] && want[i] <= each).collect();
        if small.is_empty() {
            (0..want.len()).filter(|&i| open[i]).for_each(|i| out[i] = each);
            return out;
        }
        for i in small {
            open[i] = false;
            left -= want[i];
        }
    }
}

// -- a box to type in ---------------------------------------------------------------------------------------

/// A box to type in: the text, and how it was last drawn (where a click lands, which line is above).
pub struct Field {
    pub ed: Edit,
    lay: Option<TextLayout>,
    /// Where it is in the window, and how far it is scrolled.
    pub r: Rect,
    off: (f32, f32),
    /// Up and down keep to the column they began in.
    goal: Option<f32>,
}

impl Field {
    pub fn new(many: bool, most: usize) -> Self {
        Self { ed: Edit::new(many, most), lay: None, r: Rect::default(), off: (0.0, 0.0), goal: None }
    }

    fn at(&self, i: usize) -> (f32, f32, f32) {
        let (mut x, mut y) = (0.0, 0.0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        if let Some(l) = &self.lay {
            unsafe {
                let _ = l.layout.HitTestTextPosition(text::to16(&self.ed.text, i), false, &mut x, &mut y, &mut m);
            }
        }
        (x, m.top, m.height)
    }

    /// How tall its text is in `w`, and how tall one line is.
    pub fn tall(&self, p: &mut Painter, st: &TextStyle, w: f32) -> (f32, f32) {
        let one = p.measure("Ag", st).1;
        (p.measure_wrapped(&self.ed.text, st, w).max(one), one)
    }

    /// Draws it in `r` (its first line at the top): the words, what is selected, and the caret (`pulse`: how lit; `on`:
    /// it is the one typed in). The caret is always in view.
    pub fn paint(&mut self, p: &mut Painter, r: Rect, st: &TextStyle, hint: &str, pulse: f32, on: bool) {
        self.r = p.placed(r);
        let wide = if self.ed.many { r.w } else { 10_000.0 };
        let st = TextStyle { wrap: self.ed.many, ..st.top() };
        self.lay = p.layout(&self.ed.text, &st, wide, 100_000.0);
        let one = p.measure("Ag", &st).1;
        let (cx, cy, ch) = if self.ed.is_empty() { (0.0, 0.0, one) } else { self.at(self.ed.at) };
        let ch = if ch > 0.0 { ch } else { one };
        let (tw, th) = self.lay.as_ref().map_or((0.0, 0.0), |l| (l.width, l.height));
        if self.ed.many {
            self.off = (0.0, self.off.1.max(cy + ch - r.h).min(cy).clamp(0.0, (th - r.h).max(0.0)));
        } else {
            self.off = (self.off.0.max(cx + 3.0 - r.w).min(cx).clamp(0.0, (tw + 3.0 - r.w).max(0.0)), 0.0);
        }
        let (x, y) = (r.x - self.off.0, r.y - self.off.1);
        if self.ed.is_empty() {
            p.text(
                hint,
                Rect::new(r.x, r.y, r.w, r.h.min(one + 2.0)),
                &TextStyle { wrap: false, ..st }.color(Color::white(0.56)),
            );
        }
        // (p614: what is typed fades out where there is more of it than the box shows)
        let view = Rect::new(r.x - 2.0, r.y, r.w + 4.0, r.h);
        if self.ed.many {
            p.push_scroll_clip(view, self.off.1, th - r.h - self.off.1);
        } else {
            p.push_row_clip(view, self.off.0, tw - r.w - self.off.0);
        }
        if let Some(l) = &self.lay {
            let (a, b) = self.ed.sel();
            if a != b {
                let (a, b) = (text::to16(&self.ed.text, a), text::to16(&self.ed.text, b));
                let c = if on { BLUE.alpha(0.55) } else { Color::white(0.16) };
                stretch(l, a, b - a, |s| p.fill_rect(Rect::new(x + s.x, y + s.y, s.w.max(4.0), s.h), c));
            }
            p.draw_layout(l, x, y, st.color);
        }
        p.pop_clip();
        // (the caret's glow reaches past the box: it is drawn unclipped)
        if on && self.ed.at == self.ed.from {
            super::super::caret(p, x + cx + 0.5, y + cy + ch * 0.5, ch + 2.0, pulse);
        }
    }

    /// The place at a point of the window.
    pub fn hit(&self, x: f32, y: f32) -> usize {
        let Some(l) = &self.lay else { return self.ed.text.len() };
        text::from16(&self.ed.text, point(l, x - self.r.x + self.off.0, y - self.r.y + self.off.1))
    }

    /// The caret a line up or down. False when there is none.
    pub fn line(&mut self, down: bool, keep: bool) -> bool {
        let (x, y, h) = self.at(self.ed.at);
        let Some(l) = &self.lay else { return false };
        let to = if down { y + h * 1.5 } else { y - h * 0.5 };
        if to < 0.0 || to > l.height {
            return false;
        }
        let x = self.goal.unwrap_or(x);
        let i = text::from16(&self.ed.text, point(l, x, to));
        self.ed.go(i, keep);
        self.goal = Some(x);
        true
    }

    /// The caret to the start or the end of its line.
    pub fn edge(&mut self, end: bool, keep: bool) {
        let (_, y, h) = self.at(self.ed.at);
        let Some(l) = &self.lay else { return };
        let i = text::from16(&self.ed.text, point(l, if end { 1e6 } else { -1.0 }, y + h * 0.5));
        self.ed.go(i, keep);
    }

    /// The caret moved another way: up and down start from its new column.
    pub fn moved(&mut self) {
        self.goal = None;
    }
}

// -- a scroll that glides -----------------------------------------------------------------------------------

/// How long the scroll bar stays after a scroll, and how long it takes to fade (as the Siri panel's).
const BAR_STAY: f32 = 0.8;
const BAR_FADE: f32 = 0.3;

/// How far something is scrolled. p612: the app's one way of scrolling (`motion::Scroll`): a notch of the wheel glides
/// and keeps its speed when the next one comes, a touchpad is followed closely, and it comes to rest softly at its
/// ends; with the bar that shows for a moment.
#[derive(Default)]
pub struct Scroll {
    roll: crate::motion::Scroll,
    pub max: f32,
    at: Option<Instant>,
}

impl Scroll {
    /// The wheel: `raw` as Windows sends it (120 a notch; a trackpad sends finer steps).
    pub fn wheel(&mut self, raw: i32, calm: bool) {
        if self.max <= 0.5 {
            return;
        }
        let d = -(raw as f32) / 120.0 * 54.0;
        if calm {
            self.by(d, true);
            return;
        }
        self.roll.turn(d, raw % 120 != 0, self.max);
        self.show();
    }

    /// By `d`, and no further than its ends (the keys, a button): it glides there, or is there at once (`calm`, and what
    /// follows the pointer).
    pub fn by(&mut self, d: f32, calm: bool) {
        let to = (self.roll.to() + d).clamp(0.0, self.max);
        if calm {
            self.roll.jump(to);
        } else {
            self.roll.go(to, self.max);
        }
        self.show();
    }

    /// It glides to `v`.
    pub fn go(&mut self, v: f32) {
        self.roll.go(v, self.max);
    }

    /// The bar shows for a moment.
    pub fn show(&mut self) {
        self.at = Some(Instant::now());
    }

    /// Straight to `v`, with no glide.
    pub fn jump(&mut self, v: f32) {
        self.roll.jump(v);
    }

    pub fn step(&mut self, dt: f32, calm: bool) {
        if calm {
            self.roll.jump(self.roll.to());
        } else if !self.roll.rests() {
            self.roll.step(dt);
        }
    }

    /// It can go this far now (the content or the window changed).
    pub fn fit(&mut self, max: f32) {
        self.max = max.max(0.0);
        self.roll.fit(self.max);
    }

    /// Where it is going.
    pub fn to(&self) -> f32 {
        self.roll.to()
    }

    /// Where the content is drawn.
    pub fn shown(&self) -> f32 {
        self.roll.at(1.0)
    }

    pub fn moving(&self) -> bool {
        !self.roll.rests()
            || self.max > 1.0 && self.at.is_some_and(|t| t.elapsed().as_secs_f32() < BAR_STAY + BAR_FADE + 0.05)
    }

    /// How far the edges fade above and below, for a view `h` tall.
    pub fn fades(&self, most: f32) -> (f32, f32) {
        (self.shown().clamp(0.0, most), (self.max - self.shown()).clamp(0.0, most))
    }

    /// The bar, at the right edge `x` of a view: it shows while it moves and fades soon after.
    pub fn bar(&self, p: &mut Painter, x: f32, y: f32, h: f32) {
        let a = self.at.map_or(0.0, |t| 1.0 - ((t.elapsed().as_secs_f32() - BAR_STAY) / BAR_FADE).clamp(0.0, 1.0));
        self.bar_at(p, x, y, h, a);
    }

    /// The bar, `a` strong (1: it stays, for what has to be read to its end).
    pub fn bar_at(&self, p: &mut Painter, x: f32, y: f32, h: f32, a: f32) {
        if self.max <= 1.0 || a <= 0.01 {
            return;
        }
        let pos = self.shown().clamp(0.0, self.max);
        let len = (h * h / (h + self.max)).max(30.0);
        let y = y + (h - len) * pos / self.max;
        p.fill_rounded_live(Rect::new(x - 7.0, y, 5.0, len), 2.5, Color::white(0.45 * a));
    }
}

// -- the menu of the right button ---------------------------------------------------------------------------

/// What a row of the menu does.
#[derive(Clone, Copy, PartialEq)]
pub enum Do {
    Undo,
    Cut,
    Copy,
    Paste,
    All,
    AllWords,
    /// The answer (or question) of this turn.
    CopyAnswer(usize),
    CopyAsked(usize),
    AskAgain(usize),
    /// A chat of the lists.
    Open(u64),
    CopyChat(u64),
    Delete(u64),
}

pub struct Row {
    pub label: &'static str,
    pub hint: &'static str,
    pub what: Do,
    pub on: bool,
    /// A line above it.
    pub line: bool,
}

pub fn row(label: &'static str, hint: &'static str, what: Do, on: bool) -> Row {
    Row { label, hint, what, on, line: false }
}

/// The menu, open at a point of the window.
pub struct Menu {
    pub r: Rect,
    rows: Vec<Row>,
    pub hot: Option<usize>,
    born: Instant,
    /// p612: where it was asked for (it grows out of there).
    from: (f32, f32),
    /// Going: since when, and the row that was chosen (it blinks once).
    gone: Option<(Instant, bool)>,
}

const ROW: f32 = 24.0;
const PAD: f32 = 5.0;
const SEP: f32 = 11.0;

impl Menu {
    pub fn new(rows: Vec<Row>, x: f32, y: f32, w: f32, h: f32) -> Menu {
        let mw = if rows.iter().any(|r| !r.hint.is_empty()) { 216.0 } else { 184.0 };
        let mh = rows.iter().map(|r| ROW + if r.line { SEP } else { 0.0 }).sum::<f32>() + 2.0 * PAD;
        // (it opens to the other side where there is no room)
        let mx = if x + mw > w - 8.0 { x - mw } else { x };
        let my = if y + mh > h - 8.0 { y - mh } else { y };
        let r = Rect::new(mx.clamp(8.0, (w - mw - 8.0).max(8.0)), my.clamp(8.0, (h - mh - 8.0).max(8.0)), mw, mh);
        let from = (x.clamp(r.x, r.right()), y.clamp(r.y, r.bottom()));
        Menu { r, rows, hot: None, born: Instant::now(), from, gone: None }
    }

    fn row_r(&self, n: usize) -> Rect {
        let above: f32 = self.rows[..n].iter().map(|r| ROW + if r.line { SEP } else { 0.0 }).sum();
        let sep = if self.rows[n].line { SEP } else { 0.0 };
        Rect::new(self.r.x + PAD, self.r.y + PAD + above + sep, self.r.w - 2.0 * PAD, ROW)
    }

    pub fn open(&self) -> bool {
        self.gone.is_none()
    }

    /// The row under a point. True when that changed.
    pub fn point(&mut self, x: f32, y: f32) -> bool {
        let hot = (0..self.rows.len()).find(|&n| self.rows[n].on && self.row_r(n).contains(x, y));
        hot != std::mem::replace(&mut self.hot, hot)
    }

    /// Up or down a row with the keys.
    pub fn step(&mut self, down: bool) {
        let n = self.rows.len();
        let mut i = self.hot.unwrap_or(if down { n - 1 } else { 0 });
        for _ in 0..n {
            i = if down { (i + 1) % n } else { (i + n - 1) % n };
            if self.rows[i].on {
                self.hot = Some(i);
                return;
            }
        }
    }

    /// The row that is lit is chosen: what it does.
    pub fn choose(&mut self) -> Option<Do> {
        let what = self.rows[self.hot?].what;
        self.gone = Some((Instant::now(), true));
        Some(what)
    }

    pub fn close(&mut self) {
        if self.gone.is_none() {
            self.gone = Some((Instant::now(), false));
        }
    }

    /// How much of it shows (0: it is over).
    fn shows(&self) -> f32 {
        match self.gone {
            // (a chosen row blinks once before the menu fades)
            Some((t, chose)) => {
                1.0 - ((t.elapsed().as_secs_f32() - if chose { 0.09 } else { 0.0 }) / 0.13).clamp(0.0, 1.0)
            }
            None => (self.born.elapsed().as_secs_f32() / 0.12).min(1.0),
        }
    }

    pub fn over(&self, calm: bool) -> bool {
        self.gone.is_some() && (calm || self.shows() <= 0.0)
    }

    pub fn moving(&self) -> bool {
        self.gone.is_some() || self.born.elapsed().as_secs_f32() < 0.14
    }

    pub fn paint(&self, p: &mut Painter) {
        let base = p.alpha;
        let k = self.shows();
        p.alpha = base * k;
        // p612: it grows the last bit out of where it was asked for as it fades in; going, it only fades
        let in_k = if self.gone.is_some() || crate::anim::still() { 1.0 } else { 1.0 - (1.0 - k) * (1.0 - k) };
        let grow = p.push_scale(0.94 + 0.06 * in_k, self.from.0, self.from.1);
        p.shadow(self.r, 13.0, 0.45);
        let light = crate::gfx::grey_flip();
        crate::gfx::set_grey_flip(false);
        let back = if light { Color::rgba(0.97, 0.97, 0.98, 1.0) } else { Color::rgba(0.17, 0.17, 0.18, 1.0) };
        p.fill_rounded(self.r, 13.0, back);
        crate::menubar::cc_rim_on(p, self.r, 13.0, light);
        crate::gfx::set_grey_flip(light);
        let blink = matches!(self.gone, Some((t, true)) if (0.03..0.075).contains(&t.elapsed().as_secs_f32()));
        for (n, m) in self.rows.iter().enumerate() {
            let r = self.row_r(n);
            if m.line {
                let y = r.y - SEP * 0.5;
                p.fill_rect(p.snap_px(Rect::new(r.x + 9.0, y, r.w - 18.0, 1.0)), Color::white(0.13));
            }
            let lit = self.hot == Some(n) && !blink;
            if lit {
                p.fill_rounded(r, 8.0, BLUE);
                // (white words on the blue in light mode too)
                crate::gfx::set_grey_flip(false);
            }
            let a = if m.on { 0.95 } else { 0.32 };
            let st = TextStyle::new(13.0, Color::white(if lit { 1.0 } else { a }));
            p.text(m.label, Rect::new(r.x + 10.0, r.y, r.w - 20.0, r.h), &st);
            if !m.hint.is_empty() {
                let c = Color::white(if lit { 0.85 } else { a * 0.6 });
                p.text(m.hint, Rect::new(r.x + 10.0, r.y, r.w - 20.0, r.h), &st.color(c).right());
            }
            crate::gfx::set_grey_flip(light);
        }
        p.pop_local(grow);
        p.alpha = base;
    }
}
