//! p636: the tray in the Droppy look (a part of `shelf`): the files side by side with their pictures; a chosen one stands on a blue
//! card. The round buttons at the top act on what is chosen, or on all of them.

use super::*;
use crate::droppy::{self, Glyph, GREY, INDIGO};

const H: f32 = 190.0;
const PITCH: f32 = 124.6;
const MOST: usize = 5;

#[derive(Default)]
pub(super) struct Extra {
    /// What is chosen, by path.
    sel: Vec<String>,
    off: f32,
    /// The last click on a file: which, and when (a second one soon after opens it).
    last: Option<(String, Instant)>,
}

/// "1.4 MB".
fn size_word(n: u64) -> String {
    match n {
        0..=999 => format!("{n} bytes"),
        1_000..=999_499 => format!("{:.0} KB", n as f64 / 1e3),
        999_500..=999_949_999 => {
            let v = format!("{:.1}", n as f64 / 1e6);
            format!("{} MB", v.trim_end_matches(".0"))
        }
        _ => format!("{:.1} GB", n as f64 / 1e9),
    }
}

thread_local! {
    /// What stands under each name (a file's size does not change while it lies here).
    static ABOUT: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
}

fn about(path: &str) -> String {
    ABOUT.with(|a| {
        let mut a = a.borrow_mut();
        if a.len() > 200 {
            a.clear();
        }
        a.entry(path.to_string())
            .or_insert_with(|| match std::fs::metadata(path) {
                Ok(m) if m.is_dir() => "Folder".into(),
                Ok(m) => match ext_of(path) {
                    e if e.is_empty() => size_word(m.len()),
                    e => format!("{} \u{00b7} {}", size_word(m.len()), e.to_uppercase()),
                },
                _ => String::new(),
            })
            .clone()
    })
}

impl Shelf {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        if !alone {
            return None;
        }
        if self.items.is_empty() {
            return Some((286.0, droppy::ROW_H));
        }
        Some((26.6 + PITCH * self.items.len().clamp(3, MOST) as f32, H))
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, _alone: bool) {
        self.drop.sel.retain(|s| self.items.iter().any(|i| i.path == *s));
        let undo = self.undo.offered(ui.now);
        // ---- nothing in it (or something is being dragged here)
        if self.items.is_empty() {
            let glow = ui.glide(0x0D20_0500, if self.drop_hover { 1.0 } else { 0.0 });
            let plate = Rect::new(r.x + 16.0, r.y + 16.0, r.w - 32.0, r.h - 32.0);
            ui.p.fill_rounded(plate, 22.0, Color::white(0.05).lerp(INDIGO.alpha(0.42), glow));
            ui.p.dashed_rounded(plate.inset(1.0), 21.0, 1.4, Color::white(0.16 + 0.5 * glow));
            let at = Rect::centered(r.cx(), plate.cy() - 15.0, 30.0 + 4.0 * glow, 24.0 + 3.0 * glow);
            droppy::draw(ui.p, Glyph::Tray, at, Color::white(0.6 + 0.35 * glow));
            let st = TextStyle::new(13.0, Color::white(0.6 + 0.35 * glow)).semibold().center();
            let word = if self.drop_hover { "Drop to keep them here" } else { "Drop files here" };
            ui.p.text(word, Rect::new(plate.x, plate.cy() + 9.0, plate.w, 20.0), &st);
            if undo && ui.clicked(plate) {
                self.put_back(ui);
            }
            return;
        }
        // ---- the head: choose all, how many, and what can be done with them
        let all = self.drop.sel.len() == self.items.len();
        let plate = Color::white(0.13);
        let y = r.y + 15.5;
        let at = |x: f32| Rect::new(x, y, 28.0, 28.0);
        let ink = Color::white(0.93);
        let fill = if all { INDIGO } else { plate };
        if droppy::round_button(ui, at(r.x + 16.0), Glyph::CheckDisc, fill, ink, "drop-all") {
            self.drop.sel = if all { Vec::new() } else { self.paths() };
        }
        let status = self.status.as_ref().filter(|s| s.1.elapsed().as_secs() < 4).map(|s| s.0.clone());
        let word = match (&status, self.busy, self.drop.sel.len(), self.items.len()) {
            (Some(s), ..) => s.clone(),
            (_, 1.., ..) => "Converting\u{2026}".into(),
            (_, _, 0, 1) => "1 item".into(),
            (_, _, 0, n) => format!("{n} items"),
            (_, _, k, _) => format!("{k} selected"),
        };
        if status.is_some() {
            ui.fx.animate_slow = true;
        }
        let right = r.right() - 16.0 - 28.0;
        let st = TextStyle::new(12.0, GREY).semibold();
        let (ww, _) = ui.p.measure(&word, &st);
        droppy::words(ui, &word, Rect::new(r.x + 52.0, y, (ww + 4.0).min(right - r.x - 90.0), 28.0), &st);
        let chosen: Vec<String> = if self.drop.sel.is_empty() { self.paths() } else { self.drop.sel.clone() };
        if droppy::round_button(ui, at(right), Glyph::Trash, plate, ink, "drop-trash") {
            if self.drop.sel.is_empty() {
                self.clear(ui);
            } else {
                let gone = std::mem::take(&mut self.drop.sel);
                let (out, keep): (Vec<_>, Vec<_>) =
                    std::mem::take(&mut self.items).into_iter().enumerate().partition(|i| gone.contains(&i.1.path));
                self.items = keep.into_iter().map(|i| i.1).collect();
                self.undo.keep(ui.now, out);
                self.save();
                ui.fx.layout_changed = true;
            }
            return;
        }
        if droppy::round_button(ui, at(right - 34.0), Glyph::Basket, plate, ink, "drop-save") {
            self.copy_into(&chosen, "Downloads");
        }
        let mut x = right - 34.0;
        if undo {
            let b = Rect::new(x - 56.0, y + 2.0, 50.0, 24.0);
            if droppy::capsule(ui, b, "Undo", plate, ink, 12.0, "drop-undo") {
                return self.put_back(ui);
            }
            x = b.x;
        }
        // (one file chosen: what it can be turned into)
        if let [one] = &self.drop.sel[..] {
            let one = one.clone();
            let have = ext_of(&one);
            let list: Vec<&'static str> = formats_for(&one)
                .iter()
                .copied()
                .filter(|f| !same_format(f, &have) && (self.has_key || can_local(&one, f)))
                .collect();
            let from = r.x + 56.0 + ww;
            let mut cx = from + 6.0;
            for f in list {
                let b = Rect::new(cx, y + 3.0, 12.0 + 8.2 * f.len() as f32, 22.0);
                if b.right() > x - 6.0 {
                    break;
                }
                if droppy::capsule(ui, b, &f.to_uppercase(), Color::white(0.1), Color::white(0.75), 10.5, f) {
                    self.convert(vec![one.clone()], f);
                }
                cx = b.right() + 5.0;
            }
        }

        // ---- the files
        let n = self.items.len();
        let area = Rect::new(r.x + 13.3, r.y + 52.0, r.w - 26.6, 122.0);
        let fits = n <= MOST;
        let full = n as f32 * PITCH;
        let off = if fits {
            0.0
        } else {
            // (the wheel moves them sideways, one file a step)
            let d = -ui.wheel(area) * PITCH - ui.input.hwheel * PITCH * 0.4;
            ui.scrolled(crate::ui::gkey("drop-tray", 0), &mut self.drop.off, d, (full - area.w).max(0.0), area.w)
        };
        let x0 = if full < area.w { area.cx() - full * 0.5 } else { area.x - off };
        ui.p.push_clip(area.expand(1.0));
        let mut pick = None;
        for (i, it) in self.items.iter().enumerate() {
            let c = Rect::new(x0 + i as f32 * PITCH, area.y, PITCH, area.h);
            if c.right() < area.x || c.x > area.right() {
                continue;
            }
            let on = self.drop.sel.contains(&it.path);
            let plate = Rect::new(c.x + 3.0, c.y, c.w - 6.0, c.h - 2.0);
            let (h, p) = ui.touch(plate, &it.path);
            let k = ui.glide(crate::ui::gkey(&it.path, 7), if on { 1.0 } else { 0.0 });
            let was = ui.press_begin(plate, p);
            ui.p.fill_rounded(plate, 14.0, Color::white(0.08 * h).lerp(INDIGO, k));
            // (pictures keep their shape: at most 68 by 64)
            let (mut w, mut hh) = (46.0, 56.0);
            if let Some(img) = &it.thumb {
                let s = (68.0 / img.width as f32).min(64.0 / img.height as f32);
                (w, hh) = (img.width as f32 * s, img.height as f32 * s);
            }
            // (it pops in when it has just been dropped)
            let t = it.born.map_or(1.0, |b| (ui.now.saturating_duration_since(b).as_secs_f32() / 0.3).clamp(0.0, 1.0));
            if t < 1.0 {
                ui.animate();
            }
            let s = 0.7 + 0.3 * crate::anim::smoothstep(0.0, 1.0, t);
            let at = Rect::centered(c.cx(), r.y + 97.0, w * s, hh * s);
            match &it.thumb {
                Some(img) => ui.p.image(img, at, 4.5, t),
                None => {
                    ui.p.fill_rounded(at, 5.0, Color::white(0.92 * t));
                    let st = TextStyle::new(10.0, Color::black(0.55 * t)).semibold().center();
                    let e = ext_of(&it.path).to_uppercase();
                    ui.p.text(if e.is_empty() { "FILE" } else { &e }, at, &st);
                }
            }
            let st = TextStyle::new(12.5, Color::white(0.97)).semibold().center();
            ui.p.text_fit(&short(&it.name), Rect::new(c.x + 7.0, r.y + 132.0, c.w - 14.0, 18.0), &st);
            let st = TextStyle::new(11.5, Color::white(0.6)).medium().center();
            ui.p.text_fit(&about(&it.path), Rect::new(c.x + 7.0, r.y + 149.0, c.w - 14.0, 17.0), &st);
            ui.press_end(was);
            if drag_started(ui, plate) {
                let list = if on { self.drop.sel.clone() } else { vec![it.path.clone()] };
                ui.fx.drag_files = Some(list);
            } else if ui.clicked(plate) {
                pick = Some(it.path.clone());
            }
        }
        ui.p.pop_clip();
        if let Some(path) = pick {
            let again = self.drop.last.as_ref().is_some_and(|l| l.0 == path && l.1.elapsed().as_millis() < 450);
            if again {
                sys::shell_open(&path);
                self.drop.sel.clear();
            } else if let Some(i) = self.drop.sel.iter().position(|s| *s == path) {
                self.drop.sel.remove(i);
            } else {
                self.drop.sel.push(path.clone());
            }
            self.drop.last = Some((path, Instant::now()));
            ui.fx.redraw = true;
        }
        if self.drop_hover {
            ui.p.dashed_rounded(r.inset(6.0), droppy::PANEL_R - 6.0, 1.6, INDIGO.lerp(Color::white(1.0), 0.35));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::size_word;

    #[test]
    fn sizes_read_as_they_do_in_a_file_list() {
        assert_eq!(size_word(218), "218 bytes");
        assert_eq!(size_word(669_000), "669 KB");
        assert_eq!(size_word(1_000_000), "1 MB");
        assert_eq!(size_word(1_400_000), "1.4 MB");
        assert_eq!(size_word(2_500_000_000), "2.5 GB");
    }
}
