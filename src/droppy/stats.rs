//! p636: processor and memory in the Droppy look (a part of `stats`): two cards, their past as columns of small squares.

use super::*;
use crate::droppy::{self, Glyph, LILAC, MINT};

const SIZE: (f32, f32) = (450.0, 200.0);
const SLIM: f32 = 214.0;
/// The columns of squares: from one to the next across and down, and the size of a square.
const CELL: (f32, f32) = (6.45, 9.0);
const DOT: (f32, f32) = (4.9, 6.6);

/// How much is in use, and how much there is (GB).
fn memory() -> (f32, f32) {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() || m.ullTotalPhys == 0 {
        return (0.0, 0.0);
    }
    let gb = |b: u64| b as f32 / 1_073_741_824.0;
    (gb(m.ullTotalPhys - m.ullAvailPhys), gb(m.ullTotalPhys))
}

/// A line of squares, lit up to `frac`.
fn squares(ui: &mut Ui, x: f32, y: f32, w: f32, frac: f32, c: Color) {
    let n = ((w + CELL.0 - DOT.0) / CELL.0).floor() as usize;
    let lit = (frac.clamp(0.0, 1.0) * n as f32).round() as usize;
    for i in 0..n {
        let q = Rect::new(x + i as f32 * CELL.0, y - DOT.1 * 0.5, DOT.0, DOT.1);
        ui.p.fill_rounded(q, 1.2, if i < lit { c } else { Color::white(0.1) });
    }
}

/// "Idle 72%": a grey word and a white figure, ending at `right`.
fn pair(ui: &mut Ui, word: &str, value: &str, right: f32, cy: f32, ink: Color) {
    let v = TextStyle::new(11.5, ink).semibold();
    let (w, _) = ui.p.measure(value, &v);
    ui.p.text(value, Rect::new(right - w - 1.0, cy - 8.0, w + 2.0, 16.0), &v);
    let st = TextStyle::new(11.5, Color::white(0.55)).semibold().right();
    ui.p.text(word, Rect::new(right - w - 104.0, cy - 8.0, 100.0, 16.0), &st);
}

fn percent(v: f32) -> String {
    format!("{:.0}%", (v * 100.0).round())
}

impl Stats {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        Some(if alone { SIZE } else { (SLIM, droppy::ROW_H) })
    }

    /// The head of a card: its symbol and name, how it is, and the big figure.
    fn droppy_head(ui: &mut Ui, c: Rect, g: Glyph, name: &str, ink: Color, how: &str, v: Option<f32>) {
        let y = c.y + 16.3;
        droppy::draw(ui.p, g, Rect::centered(c.x + 18.5, y, 13.0, 12.0), ink);
        ui.p.text(name, Rect::new(c.x + 31.5, y - 9.0, 60.0, 18.0), &TextStyle::new(12.5, ink).semibold());
        if !how.is_empty() {
            let st = TextStyle::new(11.5, Color::white(0.55)).semibold().right();
            ui.p.text(how, Rect::new(c.x + 80.0, y - 9.0, c.w - 92.5, 18.0), &st);
        }
        let st = TextStyle::new(25.0, Color::white(0.97)).weight(650);
        let word = v.map_or("\u{2013}".into(), |v| format!("{:.0}", (v * 100.0).round()));
        let (w, _) = ui.p.measure(&word, &st);
        ui.p.text(&word, Rect::new(c.x + 11.5, c.y + 28.0, w + 3.0, 32.0), &st);
        let st = TextStyle::new(14.0, Color::white(0.55)).semibold();
        ui.p.text("%", Rect::new(c.x + 12.5 + w, c.y + 38.0, 20.0, 20.0), &st);
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        let s = self.sample;
        let (cpu, ram) = (s.map(|s| s.cpu), s.map(|s| s.ram));
        let how = |v: Option<f32>, words: [&'static str; 3]| match v {
            None => "",
            Some(v) if v < 0.7 => words[0],
            Some(v) if v < 0.9 => words[1],
            _ => words[2],
        };
        let white = Color::white(0.95);
        if !alone {
            // side by side with others: both in one card's room, one under the other
            let x = r.x + 16.0;
            let w = r.w - 32.0;
            for (i, (g, name, ink, v)) in
                [(Glyph::Chip, "CPU", LILAC, cpu), (Glyph::Memory, "RAM", MINT, ram)].into_iter().enumerate()
            {
                let y = r.y + 24.0 + i as f32 * 62.0;
                droppy::draw(ui.p, g, Rect::centered(x + 7.0, y, 13.0, 12.0), ink);
                ui.p.text(name, Rect::new(x + 20.0, y - 9.0, 60.0, 18.0), &TextStyle::new(12.5, ink).semibold());
                let word = v.map_or("\u{2013}".into(), percent);
                let st = TextStyle::new(19.0, white).semibold().right();
                ui.p.text(&word, Rect::new(x + w - 90.0, y - 13.0, 90.0, 26.0), &st);
                squares(ui, x, y + 23.0, w, v.unwrap_or(0.0), ink);
            }
            return;
        }
        let card = Rect::new(r.x + 16.3, r.y + 42.0, 204.8, 143.0);
        for (i, c) in [card, card.translate(212.6, 0.0)].into_iter().enumerate() {
            ui.p.fill_rounded(c, 14.0, Color::white(0.065));
            let right = c.right() - 12.5;
            let (x, w) = (c.x + 12.0, c.w - 24.0);
            let hist = &self.history[i];
            let peak = hist.iter().copied().fold(0.0, f32::max);
            let mean = hist.iter().sum::<f32>() / hist.len().max(1) as f32;
            if i == 0 {
                Self::droppy_head(ui, c, Glyph::Chip, "CPU", LILAC, how(cpu, ["Normal", "Busy", "Very busy"]), cpu);
                if let Some(v) = cpu {
                    pair(ui, "Idle", &percent(1.0 - v), right, c.y + 36.5, white);
                    let low = hist.iter().copied().fold(1.0, f32::min);
                    pair(ui, "Low", &percent(low), right, c.y + 50.5, white);
                }
                let (n, rows) = (28usize, 6usize);
                for k in 0..n {
                    let v = hist.len().checked_sub(n - k).map_or(0.0, |j| hist[j]);
                    let lit = (v * rows as f32).ceil().max(0.0) as usize;
                    for row in 0..rows {
                        let y = c.y + 67.5 + (rows - 1 - row) as f32 * CELL.1;
                        let q = Rect::new(x + k as f32 * CELL.0, y - DOT.1 * 0.5, DOT.0, DOT.1);
                        let newest = Color::white(0.97);
                        let ink = match row < lit && hist.len() + k >= n {
                            true if k + 1 == n => newest,
                            true => LILAC.alpha(0.62 + 0.38 * k as f32 / n as f32),
                            false => Color::white(0.07),
                        };
                        ui.p.fill_rounded(q, 1.2, ink);
                    }
                }
            } else {
                let words = ["Normal pressure", "High pressure", "Nearly full"];
                Self::droppy_head(ui, c, Glyph::Memory, "RAM", MINT, how(ram, words), ram);
                let (used, all) = memory();
                let gb = |v: f32| format!("{v:.1} GB");
                pair(ui, "Total", &format!("{:.0} GB", all.ceil()), right, c.y + 50.5, white);
                let st = TextStyle::new(11.5, Color::white(0.62)).semibold();
                for (k, (word, v)) in [("Used", used), ("Available", all - used)].into_iter().enumerate() {
                    let y = c.y + 73.0 + k as f32 * 26.5;
                    ui.p.text(word, Rect::new(x, y - 8.0, 90.0, 16.0), &st);
                    pair(ui, "", &gb(v), right, y, white);
                    squares(ui, x, y + 12.5, w, v / all.max(0.1), MINT.alpha(if k == 0 { 1.0 } else { 0.8 }));
                }
            }
            // ---- the foot
            let y = c.y + 127.6;
            let dim = TextStyle::new(11.5, Color::white(0.45)).semibold();
            let (pw, _) = ui.p.measure("Peak", &dim);
            ui.p.text("Peak", Rect::new(x, y - 8.0, 40.0, 16.0), &dim);
            let st = TextStyle::new(11.5, Color::white(0.7)).semibold();
            ui.p.text(&percent(peak), Rect::new(x + pw + 3.0, y - 8.0, 50.0, 16.0), &st);
            pair(ui, "Avg", &percent(mean), right, y, Color::white(0.7));
        }
    }
}
