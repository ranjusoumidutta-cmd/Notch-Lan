//! p636: the volume of each program in the Droppy look (a part of `mixer`): capsules that are filled to their level, and round buttons above
//! them: all sound off, the microphone off, and every program back to full.

use super::*;
use crate::droppy::{self, Glyph};

const W: f32 = 414.0;
const ROW: f32 = 44.0;
const HEAD: f32 = 58.0;
const MOST: usize = 5;

impl Mixer {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        let n = if alone { (self.rows.len() + 1).clamp(2, MOST) } else { 3 };
        Some((if alone { W } else { 236.0 }, if alone { HEAD + n as f32 * ROW + 13.0 } else { droppy::ROW_H }))
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        let now = ui.now;
        if self.seen.is_none_or(|t| now.saturating_duration_since(t) > AWAY) {
            (self.off, self.drag, self.asked) = (0.0, None, None);
        }
        self.seen = Some(now);
        if self.asked.is_none() {
            self.asked = Some(now);
            self.send(ui.bus, Cmd::Scan);
        }
        if alone {
            self.droppy_head(ui, r);
        }
        let (rh, pitch) = if alone { (39.5, ROW) } else { (36.0, 40.0) };
        let (top, side) = if alone { (HEAD, 16.0) } else { (16.0, 12.25) };
        let area = Rect::new(r.x + side, r.y + top, r.w - 2.0 * side, if alone { r.h - HEAD - 17.0 } else { 117.0 });
        let n = self.rows.len() + 1;
        let full = n as f32 * pitch;
        let off = if full > area.h + 4.0 {
            crate::alcove::scroll_rows(ui, area, &mut self.off, full, pitch, "drop-mixer")
        } else {
            0.0
        };
        ui.p.push_scroll_clip(area.expand(6.0), off, full - area.h - off);
        let mut held = false;
        for i in 0..n {
            let row = Rect::new(area.x, area.y + i as f32 * pitch - off, area.w, rh);
            if row.bottom() < area.y || row.y > area.bottom() {
                continue;
            }
            // (the first one is the volume of everything)
            let (name, level, muted, key) = match i {
                0 => ("Everything", super::super::osd::volume_now().unwrap_or(0.0), false, String::new()),
                _ => {
                    let a = &self.rows[i - 1];
                    (a.name.as_str(), a.level, a.muted, a.key.clone())
                }
            };
            let name = name.to_string();
            let hit = Rect::new(row.x, row.y, row.w - 48.0, row.h);
            let drag = ui.drag_along(row, hit);
            let tap =
                ui.clicked(hit).then(|| ui.input.mouse.map(|m| ((m.0 - row.x) / row.w).clamp(0.0, 1.0))).flatten();
            let (h, _) = ui.touch(row, "drop-mix");
            let want = drag.unwrap_or(level);
            let v = ui.glide(crate::ui::gkey(&key, 0x0D20_0600), if muted { 0.0 } else { want });
            // (the one under the pointer swells a little and is lighter)
            let (k, was) = (1.0 + 0.029 * h, row);
            let row = Rect::centered(row.cx(), row.cy(), row.w * k, row.h * k);
            let (base, full) = (0.036 + 0.065 * h, 0.243 + 0.05 * h);
            ui.p.fill_rounded_live(row, row.h * 0.5, Color::white(base));
            let ink = Color::white((full - base) / (1.0 - base));
            droppy::level(ui.p, row, row.h * 0.5, Rect::new(row.x, row.y, row.w * v, row.h), ink);
            let at = Rect::centered(row.x + 22.0, row.cy(), 16.0, 16.0);
            match i.checked_sub(1).and_then(|k| self.rows[k].icon.as_ref()) {
                Some(img) => ui.p.image(img, at, 4.0, if muted { 0.4 } else { 1.0 }),
                None => droppy::draw(ui.p, Glyph::Speaker, at.inset(0.5), Color::white(0.92)),
            }
            let st = TextStyle::new(if alone { 14.0 } else { 13.0 }, Color::white(if muted { 0.45 } else { 0.96 }));
            droppy::words(ui, &name, Rect::new(row.x + 42.0, row.y, row.w - 88.0, row.h), &st.semibold());
            let b = Rect::new(was.right() - 48.0, was.cy() - 15.0, 48.0, 30.0);
            let st = TextStyle::new(12.5, Color::white(0.72)).semibold().right();
            let word = if muted { "Off".to_string() } else { format!("{:.0}%", want * 100.0) };
            ui.p.text(&word, Rect::new(row.right() - 73.0, row.y, 60.0, row.h), &st);
            if let Some(v) = drag.or(tap) {
                if i == 0 {
                    ui.fx.set_volume = Some(v);
                } else {
                    let a = &mut self.rows[i - 1];
                    (a.level, a.muted) = (v, false);
                    if tap.is_some() || now.saturating_duration_since(self.sent) >= SEND_EVERY {
                        self.sent = now;
                        self.send(ui.bus, Cmd::Set(key.clone(), v));
                    }
                    if drag.is_some() {
                        held = true;
                        self.drag = Some((key.clone(), v));
                    }
                }
            }
            if i > 0 && ui.clicked(b) {
                let m = !muted;
                self.rows[i - 1].muted = m;
                self.send(ui.bus, Cmd::Mute(key, m));
            }
        }
        ui.p.pop_clip();
        if !held {
            if let Some((key, v)) = self.drag.take() {
                self.send(ui.bus, Cmd::Set(key, v));
            }
        }
    }

    /// The round buttons at the top.
    fn droppy_head(&mut self, ui: &mut Ui, r: Rect) {
        let at = |x: f32| Rect::new(x, r.y + 16.0, 28.0, 28.0);
        let ink = Color::white(0.93);
        for (i, g) in [Glyph::Speaker, Glyph::Page(Icon::Mic)].into_iter().enumerate() {
            let Some(off) = self.off_all[i] else { continue };
            // (orange: it is off)
            let fill = if off { droppy::ORANGE.alpha(0.6) } else { Color::white(0.14) };
            let b = at(r.x + 16.0 + 34.0 * i as f32);
            if droppy::round_button(ui, b, g, fill, ink, if i == 0 { "drop-mute" } else { "drop-mic" }) {
                self.off_all[i] = Some(!off);
                self.send(ui.bus, Cmd::MuteAll(i == 1, !off));
            }
        }
        if droppy::round_button(ui, at(r.right() - 44.0), Glyph::Reset, Color::white(0.14), ink, "drop-full") {
            for a in &mut self.rows {
                (a.level, a.muted) = (1.0, false);
            }
            let keys: Vec<String> = self.rows.iter().map(|a| a.key.clone()).collect();
            for k in keys {
                self.send(ui.bus, Cmd::Set(k, 1.0));
            }
        }
    }
}
