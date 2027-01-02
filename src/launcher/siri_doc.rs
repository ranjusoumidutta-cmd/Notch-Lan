//! The pieces the Siri window is put together from: an answer laid out as the document it is (headings, lists, code,
//! tables), a box to type in, a scroll that glides, and the menu of the right mouse button.

use std::time::Instant;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Matrix3x2;

use super::text::{self, Block, Edit, Rich, Src};
use crate::gfx::{Gfx, Painter, TextLayout, TextStyle};
use crate::util::{utf16, Color, Rect};

/// The blue of a chosen row, and of the words selected in the window in front.
pub const BLUE: Color = crate::gfx::WORDS_BLUE;

/// An answer's words: their size.
pub const BODY: f32 = 15.0;

/// p635: how an answer is set, in Siri's panel and in its window alike, as Apple's (read off films of both on the Mac): 15 point words on lines
/// 18 apart, 9 between two blocks, between the points of a list, and between words and a list.
const LINE: f32 = 18.0;
const ROOM: f32 = 9.0;
/// The headings: size, weight, line, the room over one and under it. The two big ones in letters as they are, the small one in capitals.
const HEADS: [(f32, u16, f32, f32, f32); 3] =
    [(21.0, 600, 26.0, 21.0, 9.0), (21.0, 600, 26.0, 21.0, 9.0), (11.5, 700, 16.0, 20.0, 7.0)];
/// The room over a table and under it, and how far its bands (and a picture) reach past the words on both sides.
const APART: f32 = 21.0;
pub const WIDER: f32 = 14.0;
/// The capsule with the sites: how tall, how far its middle is under the last line's, its words' size.
const CAP_H: f32 = 19.0;
const CAP_AT: f32 = 30.0;
const CAP_TYPE: f32 = 10.0;
impl Pics {
    /// How much of its place is open (points from its top), and where that is.
    pub fn place(&self) -> (f32, f32) {
        (self.top, self.tall * self.open)
    }
}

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
    /// (the large ones, under those: a code box, a table's rows)
    bands: Vec<(Rect, f32, f32)>,
    /// The code boxes, each with its piece of text.
    pub codes: Vec<(Rect, usize)>,
    /// The room the heading just set wants under it.
    under: Option<f32>,
    /// p635: the links in its words: where (a box for each line one is on), and the address.
    pub links: Vec<(Rect, String)>,
    /// The sites it is from, and the capsule that names them: where it is, and how wide the part with the first one's name is.
    pub srcs: Vec<Src>,
    pub cap: Option<(Rect, f32)>,
    /// The pictures in it.
    pub pics: Option<Pics>,
    /// The sizes of the pictures it was laid out for.
    sizes: Vec<(u32, u32)>,
}

/// p635: the place of the pictures in an answer, as on macOS 27: one on a card as wide as the panel has room for, in its own shape, with its
/// name under it; several side by side on one card; signs of websites small.
pub struct Pics {
    /// The card, and each picture on it.
    pub card: Rect,
    pub each: Vec<Rect>,
    /// (small ones have no card of their own)
    pub small: bool,
    /// How tall the place is, with the room round it, where it begins, and how far it is open (0 - 1).
    tall: f32,
    top: f32,
    open: f32,
    /// What comes after it: from which piece of text, band, box, code box and link on (and 1: the sites' capsule is over it).
    from: [usize; 6],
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
    /// Is it still right for this width, and these pictures (their sizes)?
    pub fn fits(&self, w: f32, pics: &[(u32, u32)]) -> bool {
        self.w == key(w) && self.sizes == pics
    }

    fn empty(w: f32) -> Doc {
        Doc {
            w: key(w),
            h: 0.0,
            items: Vec::new(),
            boxes: Vec::new(),
            bands: Vec::new(),
            codes: Vec::new(),
            under: None,
            links: Vec::new(),
            srcs: Vec::new(),
            cap: None,
            pics: None,
            sizes: Vec::new(),
        }
    }

    /// Plain words (a question), `w` wide at most: 13 points, a line every 16, as in Apple's bubble.
    pub fn plain(gfx: &Gfx, s: &str, w: f32) -> Doc {
        let mut mk = Maker { gfx, looks: Vec::new() };
        let mut d = Doc::empty(w);
        d.push(&mut mk, words(s.to_string()), 0.0, 13.0, 400, 16.2, w, String::new(), 0.96);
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
        for (at, len, url) in &r.links {
            let y = self.h;
            stretch(&lay, *at, *len, |c| self.links.push((c.translate(x, y), url.clone())));
        }
        let h = lay.height;
        self.items.push(Item { r: Rect::new(x, self.h, w, h), lay, text: r.text, lead, mark: None, k });
        self.h += h;
    }

    /// There is nothing in it to read.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// An answer, as the blocks it is written in, `w` wide, with the pictures that go with it (their sizes; `name`: what the one picture shows).
    /// They come after its first words, as Apple's.
    pub fn answer(gfx: &Gfx, s: &str, w: f32, pics: &[(u32, u32)], name: &str) -> Doc {
        let mut mk = Maker { gfx, looks: Vec::new() };
        let mut d = Doc::empty(w);
        d.sizes = pics.to_vec();
        d.srcs = text::sources(s);
        let all: Vec<Block> = match d.srcs.is_empty() {
            true => text::blocks(s),
            false => text::blocks(&text::without_sources(s)),
        };
        // (the first words: the pictures go under them; when they are all there is, under the sites too)
        let first = all.iter().position(|b| matches!(b, Block::Text(_))).unwrap_or(0);
        let alone = first + 1 >= all.len();
        let mut last: Option<u8> = None;
        for (n, b) in all.into_iter().enumerate() {
            // (what it is: 0 words, 1 a heading, 2 a point of a list, 3 a table, 4 the rest)
            let (is, head) = match &b {
                Block::Text(_) => (0u8, None),
                Block::Head(n, _) => (1, Some(HEADS[(*n).clamp(1, 3) as usize - 1])),
                Block::Item(..) => (2, None),
                Block::Table(_) => (3, None),
                _ => (4, None),
            };
            let before = d.h;
            d.h += match (last, is) {
                (None, _) => 0.0,
                // (under a heading: the room it asked for)
                (Some(1), _) => d.under.take().unwrap_or(ROOM),
                (_, 1) => head.map_or(APART, |h| h.3),
                (Some(3), _) | (_, 3) => APART,
                _ => ROOM,
            };
            // (right under the pictures their own room is enough)
            if last.is_some() && d.pics.as_ref().is_some_and(|p| (p.top + p.tall - before).abs() < 0.5) {
                d.h = before;
            }
            d.under = head.map(|h| h.4);
            let lead = match (last, is) {
                (None, _) => String::new(),
                (Some(2), 2) => "\n".to_string(),
                _ => "\n\n".to_string(),
            };
            last = Some(is);
            match b {
                Block::Text(r) => d.push(&mut mk, r, 0.0, BODY, 400, LINE, w, lead, 0.93),
                Block::Head(n, mut r) => {
                    let (size, weight, line, ..) = head.unwrap_or(HEADS[2]);
                    if n > 2 {
                        r = words(r.text.to_uppercase());
                    }
                    d.push(&mut mk, r, 0.0, size, weight, line, w, lead, 0.97);
                }
                Block::Item(deep, mark, r) => {
                    let x = STEP * (deep as f32 + 1.0);
                    let ml = mk.make(&words(mark.clone()), false, BODY, 400, LINE, 100.0);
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
                    let r = words(c);
                    let Some(lay) = mk.make(&r, true, 12.5, 400, 18.0, cw) else { continue };
                    let h = lay.height;
                    let bx = Rect::new(0.0, y, w, h + 2.0 * (CODE_PAD - 2.0));
                    d.bands.push((bx, 14.0, 0.07));
                    d.codes.push((bx, d.items.len()));
                    let r0 = Rect::new(CODE_PAD, y + CODE_PAD - 2.0, cw, h);
                    d.items.push(Item { r: r0, lay, text: r.text, lead, mark: None, k: 0.92 });
                    d.h = bx.bottom();
                }
                Block::Table(rows) => d.table(&mut mk, rows, w, lead),
            }
            if n == first && !alone {
                d.pictures(&mut mk, w, name, false);
            }
        }
        d.capsule(&mut mk, w);
        if alone {
            d.pictures(&mut mk, w, name, true);
        }
        d
    }

    /// The sites it is from, as Apple's: the first one's name in a small capsule, and how many more in a second one that joins on to it.
    fn capsule(&mut self, mk: &mut Maker, w: f32) {
        let Some(first) = self.srcs.first() else { return };
        let (name, more) = (first.name.clone(), self.srcs.len() - 1);
        let lead = if self.items.is_empty() { "" } else { "\n\n" };
        // (its middle 30 points under the last line's)
        let y = self.h + if self.h > 0.0 { CAP_AT - LINE * 0.5 - CAP_H * 0.5 } else { 0.0 };
        let (x, most) = (-2.0, (w - 60.0).max(40.0));
        self.h = y;
        self.push(mk, words(name), x + 8.0, CAP_TYPE, 600, CAP_H, most, lead.into(), 0.60);
        // (one line of it, however long the name is)
        let (mut nw, mut wide) = (0.0, 0.0);
        if let Some(i) = self.items.last_mut() {
            nw = i.lay.width.min(most);
            wide = nw + 14.5;
            i.r.h = CAP_H;
        }
        let mut whole = Rect::new(x, y, wide, CAP_H);
        if more > 0 {
            self.h = y;
            self.push(mk, words(format!("+{more}")), x + 8.0 + nw + 9.6, CAP_TYPE, 600, CAP_H, 40.0, " ".into(), 0.60);
            let mw = self.items.last().map_or(0.0, |i| i.lay.width);
            whole.w = 8.0 + nw + 9.6 + mw + 6.5;
            self.boxes.push((whole, CAP_H * 0.5, 0.055));
        }
        self.boxes.push((Rect::new(x, y, wide, CAP_H), CAP_H * 0.5, 0.075));
        self.h = y + CAP_H;
        self.cap = Some((whole, wide));
    }

    /// Makes room for the pictures here (`end`: nothing but the buttons comes under them).
    fn pictures(&mut self, mk: &mut Maker, w: f32, name: &str, end: bool) {
        let small = self.sizes.iter().all(|s| s.0 < 200);
        let Some(&(iw, ih)) = self.sizes.first() else { return };
        let top = self.h;
        // (28.8 points from the middle of the line over it; 42 from the capsule's)
        let over = if self.cap.is_some() { 42.0 - CAP_H * 0.5 } else { 28.8 - LINE * 0.5 };
        let y = if top > 0.0 { top + over } else { 0.0 };
        let wide = w + 2.0 * WIDER;
        let n = self.sizes.len() as f32;
        let (card, each) = match (small, self.sizes.len()) {
            (true, _) => {
                let one = |i: usize| Rect::new(i as f32 * 72.0, y, 64.0, 64.0);
                (Rect::new(0.0, y, 72.0 * n - 8.0, 64.0), (0..self.sizes.len()).map(one).collect())
            }
            (_, 1) => {
                let h = (wide * ih.max(1) as f32 / iw.max(1) as f32).clamp(wide * 0.42, (wide * 0.85).min(420.0));
                let r = Rect::new(-WIDER, y, wide, h);
                (r, vec![r])
            }
            // (side by side, a hair apart)
            (_, many) => {
                let cw = (wide - (n - 1.0)) / n;
                let h = cw.min(260.0);
                let one = |i: usize| Rect::new(-WIDER + i as f32 * (cw + 1.0), y, cw, h);
                (Rect::new(-WIDER, y, wide, h), (0..many).map(one).collect::<Vec<_>>())
            }
        };
        self.h = card.bottom();
        if !small && self.sizes.len() == 1 && !name.is_empty() {
            // (its name's middle 12 points under it)
            self.h += 12.0 - 8.0;
            self.push(mk, words(name.to_string()), 0.0, CAP_TYPE + 0.5, 600, 16.0, w, "\n\n".into(), 0.45);
        }
        self.h += if end { 2.0 } else { APART + ROOM };
        let n = [self.items.len(), self.bands.len(), self.boxes.len(), self.codes.len(), self.links.len()];
        let from = [n[0], n[1], n[2], n[3], n[4], self.cap.is_some() as usize];
        self.pics = Some(Pics { card, each, small, tall: self.h - top, top, open: 1.0, from });
    }

    /// Opens the pictures' place as far as `k` (0 - 1): what is under it moves.
    pub fn open(&mut self, k: f32) {
        let Some(p) = self.pics.as_mut().filter(|p| p.open != k) else { return };
        let (d, from) = ((k - p.open) * p.tall, p.from);
        p.open = k;
        self.items.iter_mut().skip(from[0]).for_each(|i| i.r.y += d);
        self.bands.iter_mut().skip(from[1]).for_each(|b| b.0.y += d);
        self.boxes.iter_mut().skip(from[2]).for_each(|b| b.0.y += d);
        self.codes.iter_mut().skip(from[3]).for_each(|c| c.0.y += d);
        self.links.iter_mut().skip(from[4]).for_each(|l| l.0.y += d);
        if let Some(c) = self.cap.as_mut().filter(|_| !from[5..].contains(&1)) {
            c.0.y += d;
        }
        self.h += d;
    }

    /// A table: columns as wide as their words need, sharing what there is when it is too little.
    /// p635: as Apple's: small capitals over the columns, the first column bold, 18 points over and under each row's words, and every other row
    /// on a faint band that reaches past the words instead of lines.
    fn table(&mut self, mk: &mut Maker, rows: Vec<Vec<Rich>>, w: f32, lead: String) {
        const GAP: f32 = 16.0;
        let n = rows.first().map_or(0, |r| r.len()).max(1);
        // (the top row's words as capitals, without a look of their own)
        let rows: Vec<Vec<Rich>> = rows
            .into_iter()
            .enumerate()
            .map(|(ri, r)| match ri {
                0 => r.into_iter().map(|c| words(c.text.to_uppercase())).collect(),
                _ => r,
            })
            .collect();
        let look = |ri: usize, c: usize| match (ri, c) {
            (0, _) => (11.0, 600, 15.0, 0.93),
            (_, 0) => (BODY, 600, LINE, 0.95),
            _ => (BODY, 400, LINE, 0.93),
        };
        let (mut want, mut least) = (vec![0.0f32; n], vec![0.0f32; n]);
        for (ri, r) in rows.iter().enumerate() {
            for (c, cell) in r.iter().enumerate() {
                let (size, weight, line, _) = look(ri, c);
                let l = mk.make(cell, false, size, weight, line, 4000.0);
                want[c] = want[c].max(l.map_or(0.0, |l| l.width.ceil() + 1.0));
                // (its longest word has to fit)
                if let Some(word) = cell.text.split_whitespace().max_by_key(|w| w.chars().count()) {
                    let l = mk.make(&words(word.to_string()), false, size, weight, line, 4000.0);
                    least[c] = least[c].max(l.map_or(0.0, |l| l.width.ceil() + 1.0));
                }
            }
        }
        let room = (w - GAP * (n - 1) as f32).max(20.0);
        let mut ws = share(&want, room);
        // (few words: the columns still go over the whole width, as Apple's)
        let left = (room - ws.iter().sum::<f32>()).max(0.0) / n as f32;
        ws.iter_mut().for_each(|c| *c += left);
        // (p635: and more evenly than their words ask for: Apple's three are 94, 113 and 116 points where this gave 60, 131 and 131)
        let even: Vec<f32> = ws.iter().map(|c| 0.28 * c + 0.72 * room / n as f32).collect();
        let whole = want.iter().sum::<f32>() <= room;
        if (0..n).all(|c| even[c] >= if whole { want[c] } else { least[c] }) {
            ws = even;
        }
        for (ri, r) in rows.into_iter().enumerate() {
            let (pad, under) = if ri == 0 { (0.0, 9.0) } else { (18.0, 18.0) };
            let (top, mut x, mut tall) = (self.h, 0.0, 15.0f32);
            for (c, cell) in r.into_iter().enumerate() {
                self.h = top + pad;
                let lead = match (ri, c) {
                    (0, 0) => lead.clone(),
                    (_, 0) => "\n".into(),
                    _ => "\t".into(),
                };
                let (size, weight, line, k) = look(ri, c);
                self.push(mk, cell, x, size, weight, line, ws[c], lead, k);
                tall = tall.max(self.h - top - pad);
                x += ws[c] + GAP;
            }
            self.h = top + tall + pad + under;
            if ri % 2 == 1 {
                self.bands.push((Rect::new(-WIDER, top, w + 2.0 * WIDER, self.h - top), 6.0, 0.06));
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
        for (r, rad, a) in self.bands.iter().chain(&self.boxes).filter(|b| shows(&b.0)) {
            let r = r.translate(x, y);
            if *rad > 0.0 {
                p.fill_rounded_live(r, *rad, Color::white(*a));
            } else {
                p.fill_rect(p.snap_px(r), Color::white(*a));
            }
        }
        // (p635: a link has a thin line under its words, as Apple's)
        for (r, _) in self.links.iter().filter(|l| shows(&l.0)) {
            let y = y + r.cy() + 6.5;
            p.fill_rect(p.snap_px(Rect::new(x + r.x, y, r.w, 0.75)), col.unwrap_or(Color::white(1.0)).alpha(0.38));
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
                p.words(m, x + mx, iy, c.alpha(0.7));
            }
            p.words(&i.lay, ix, iy, c);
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
    /// out of focus: only while an answer comes in.
    pub fn front(&self, p: &mut Painter, shown: f32, edge: f32) -> Option<ID2D1CommandList> {
        p.aside(|q| self.paint(q, 0.0, 0.0, None, shown - edge - 24.0, shown, None, BLUE))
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

    /// Draws the document as it comes in, as far as `shown` from its top, line after line (see `line_in`).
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
        let (at, sc) = (p.px_of(x, y), p.scale);
        for (i, t0) in lines.iter().copied().enumerate().skip(still) {
            if t0 >= shown {
                break;
            }
            let t1 = lines.get(i + 1).copied().unwrap_or(self.h);
            let (a, dy, sigma) = super::super::line_in(shown, t0, self.h);
            if a <= 0.004 || t1 <= t0 {
                continue;
            }
            p.push_clip(Rect::new(x - 4.0, y + t0 + dy, w + 8.0, t1 - t0));
            unsafe {
                let m = Matrix3x2::translation(at.0, at.1 + dy * sc);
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

/// Words without a look of their own.
fn words(text: String) -> Rich {
    Rich { text, ..Rich::default() }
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
                let c = if on { crate::gfx::accent().alpha(0.55) } else { Color::white(0.16) };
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

/// The sheet of a menu or a small list, at `r`.
pub fn sheet(p: &mut Painter, r: Rect) {
    p.shadow(r, 13.0, 0.45);
    let light = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    let back = if light { Color::rgba(0.97, 0.97, 0.98, 1.0) } else { Color::rgba(0.17, 0.17, 0.18, 1.0) };
    p.fill_rounded(r, 13.0, back);
    crate::menubar::cc_rim_on(p, r, 13.0, light);
    crate::gfx::set_grey_flip(light);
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
        sheet(p, self.r);
        let light = crate::gfx::grey_flip();
        let blink = matches!(self.gone, Some((t, true)) if (0.03..0.075).contains(&t.elapsed().as_secs_f32()));
        for (n, m) in self.rows.iter().enumerate() {
            let r = self.row_r(n);
            if m.line {
                let y = r.y - SEP * 0.5;
                p.fill_rect(p.snap_px(Rect::new(r.x + 9.0, y, r.w - 18.0, 1.0)), Color::white(0.13));
            }
            let lit = self.hot == Some(n) && !blink;
            if lit {
                p.fill_rounded(r, 8.0, crate::gfx::accent());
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
