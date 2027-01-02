//! p636: the last things copied in the Droppy look (a part of `clipboard`): a list, small beside other widgets, larger by itself.

use super::*;
use crate::droppy::{self, Glyph};

const SLIM: f32 = 212.0;
const W: f32 = 404.0;
const MOST: usize = 7;

#[derive(Default)]
pub(super) struct Extra {
    off: f32,
}

impl Clipboard {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        if !alone {
            return Some((SLIM, droppy::ROW_H));
        }
        let n = self.items.len().clamp(2, MOST);
        Some((W, 52.0 + n as f32 * 37.0 + 16.0))
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        let pad = if alone { 17.5 } else { 16.0 };
        let (x, w) = (r.x + pad, r.w - 2.0 * pad);
        let (top, rh, pitch, rad) = if alone { (52.0, 32.0, 37.0, 9.0) } else { (34.0, 23.5, 27.0, 6.5) };
        let head = Rect::new(x, r.y + if alone { 15.5 } else { 9.0 }, w - 80.0, if alone { 28.0 } else { 20.0 });
        let st = TextStyle::new(if alone { 14.0 } else { 12.5 }, Color::white(0.97)).semibold();
        ui.p.text("Clipboard", head, &st);
        if !alone && ui.clicked(head) {
            ui.fx.open_page = Some(ID);
        }
        if alone {
            let b = Rect::new(r.right() - 13.5 - 28.0, r.y + 15.5, 28.0, 28.0);
            let (plate, ink) = (Color::white(0.13), Color::white(0.93));
            if self.undo.offered(ui.now) {
                let b = Rect::new(b.x - 56.0, b.y + 2.0, 50.0, 24.0);
                if droppy::capsule(ui, b, "Undo", plate, ink, 12.0, "drop-clip-undo") {
                    return self.put_back(ui);
                }
            }
            if !self.items.is_empty() && droppy::round_button(ui, b, Glyph::Trash, plate, ink, "drop-clip-trash") {
                return self.clear(ui);
            }
        }
        if self.items.is_empty() {
            let st = TextStyle::new(if alone { 13.0 } else { 12.0 }, Color::white(0.45)).medium();
            return ui.p.text("Nothing copied yet", Rect::new(x, r.y + top, w, 20.0), &st);
        }
        let area = Rect::new(x, r.y + top, w, r.h - top - if alone { 16.0 } else { 6.0 });
        let n = self.items.len();
        let full = n as f32 * pitch;
        let off = if alone && full > area.h + 6.0 {
            crate::alcove::scroll_rows(ui, area, &mut self.drop.off, full, pitch, "drop-clips")
        } else {
            0.0
        };
        if alone {
            ui.p.push_scroll_clip(area, off, full - area.h - off);
        }
        let mut pick = None;
        for (i, it) in self.items.iter().enumerate() {
            let row = Rect::new(x, area.y + i as f32 * pitch - off, w, rh);
            if row.bottom() < area.y || row.y > area.bottom() || (!alone && i > 3) {
                continue;
            }
            let (h, p) = ui.touch(row, "drop-clip");
            let was = ui.press_begin(row, p);
            ui.p.fill_rounded(row, rad, Color::white(0.1 + 0.06 * h));
            let s = if alone { 20.0 } else { 15.0 };
            let at = Rect::centered(row.x + rh * 0.56, row.cy(), s, s);
            match &it.thumb {
                Some(img) => ui.p.image(img, at, s * 0.2, 1.0),
                None => ui.p.icon_keep(it.icon(), at.inset(if alone { 1.5 } else { 0.0 }), Color::white(0.75)),
            }
            let age = fmt_age(it.at.elapsed());
            let st = TextStyle::new(if alone { 11.5 } else { 10.5 }, Color::white(0.55)).semibold().right();
            let (aw, _) = ui.p.measure(&age, &st);
            ui.p.text(&age, Rect::new(row.right() - aw - 11.0, row.y, aw + 2.0, row.h), &st);
            let st = TextStyle::new(if alone { 13.0 } else { 11.5 }, Color::white(0.96)).semibold();
            let tx = at.right() + if alone { 9.0 } else { 5.0 };
            droppy::words(ui, &it.summary(), Rect::new(tx, row.y, row.right() - aw - 20.0 - tx, row.h), &st);
            ui.press_end(was);
            if ui.clicked(row) && area.contains(row.cx(), row.cy()) {
                pick = Some(i);
            }
        }
        if alone {
            ui.p.pop_clip();
        }
        if let Some(i) = pick {
            self.copy_back(i, &mut ui.fx.peeks);
        }
    }
}
