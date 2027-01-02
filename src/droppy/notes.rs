//! p636: the notes as a small list beside other widgets in the Droppy look (a part of `notes`).

use super::*;
use crate::droppy;

const SLIM: f32 = 212.0;

impl Notes {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        (!alone).then_some((SLIM, droppy::ROW_H))
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, _alone: bool) {
        let x = r.x + 16.0;
        let w = r.w - 32.0;
        let yellow = Color::hex(0xF2CF4A);
        ui.p.text("Notes", Rect::new(x, r.y + 9.0, w, 20.0), &TextStyle::new(12.5, yellow).semibold());
        if self.items.is_empty() {
            let st = TextStyle::new(12.0, Color::white(0.45)).medium();
            ui.p.text("Click to write one", Rect::new(x, r.y + 34.0, w, 20.0), &st);
        }
        for (i, it) in self.items.iter().take(4).enumerate() {
            let row = Rect::new(x, r.y + 34.0 + i as f32 * 27.0, w, 23.5);
            ui.p.fill_rounded(row, 6.5, Color::white(0.1));
            ui.p.fill_rounded(Rect::new(row.x + 4.0, row.y + 4.0, 3.0, row.h - 8.0), 1.5, yellow);
            let st = TextStyle::new(11.5, Color::white(0.96)).semibold();
            droppy::words(ui, it, Rect::new(row.x + 13.0, row.y, row.w - 20.0, row.h), &st);
        }
        // (they are written and thrown away on their own page)
        if ui.clicked(r) {
            ui.fx.open_page = Some(ID);
        }
    }
}
