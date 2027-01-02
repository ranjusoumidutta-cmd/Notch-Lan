//! p636: the focus timer in the Droppy look (a part of `timer`): a ruler of minutes that is dragged under its mark, and while it runs
//! one line: pause, stop, the time.

use super::*;
use crate::droppy::{self, Glyph, ORANGE};

const SIZE: (f32, f32) = (405.0, 161.0);
const RUN: (f32, f32) = (405.0, 72.0);
const SLIM: f32 = 212.0;
/// From one minute to the next on the ruler.
const PITCH: f32 = 9.0;
const MOST: f32 = 180.0;
const FOCUS: u64 = 25;
const BREAK: u64 = 5;

#[derive(Default)]
pub(super) struct Extra {
    /// The minutes there were when the ruler was taken hold of.
    held: Option<f32>,
    /// A break, not a stretch of work.
    rest: bool,
    /// The dial's clock: counting up instead of down.
    up: bool,
}

/// "25:00", "1:25:00".
fn big(d: Duration) -> String {
    fmt_countdown(d)
}

impl Timer {
    fn droppy_runs(&self) -> bool {
        self.timer_active() || self.sw_active()
    }

    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        Some(match (alone, self.droppy_runs()) {
            (false, _) => (SLIM, droppy::ROW_H),
            (true, true) => RUN,
            (true, false) => SIZE,
        })
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        if self.droppy_runs() {
            return self.droppy_running(ui, r, alone);
        }
        let slim = !alone;
        let pad = if slim { 15.0 } else { 16.5 };
        // ---- what it is for
        let y = r.y + if slim { 13.0 } else { 15.5 };
        let rest = self.drop.rest;
        let size = if slim { 11.5 } else { 12.5 };
        let (w, h) = if slim { (48.0, 22.0) } else { (53.0, 24.0) };
        let look = |on: bool| {
            if on {
                (ORANGE.alpha(0.24), ORANGE)
            } else {
                (Color::white(0.14), Color::white(0.62))
            }
        };
        let (fill, ink) = look(!rest);
        if droppy::capsule(ui, Rect::new(r.x + pad, y, w, h), "Focus", fill, ink, size, "drop-focus") {
            self.drop.rest = false;
            self.total = Duration::from_secs(FOCUS * 60);
        }
        let (fill, ink) = look(rest);
        if droppy::capsule(
            ui,
            Rect::new(r.right() - pad - w + 1.0, y, w - 1.0, h),
            "Break",
            fill,
            ink,
            size,
            "drop-break",
        ) {
            self.drop.rest = true;
            self.total = Duration::from_secs(BREAK * 60);
        }

        // ---- the ruler
        let k = if slim { 0.72 } else { 1.0 };
        let rule = Rect::new(r.x + pad, r.y + if slim { 42.0 } else { 51.5 }, r.w - 2.0 * pad, 54.0 * k);
        self.droppy_rule(ui, rule, k);

        // ---- start, the sound at its end, the stopwatch
        let cy = r.bottom() - if slim { 27.0 } else { 33.0 };
        let d = if slim { 27.0 } else { 34.0 };
        let mut x = r.x + pad;
        if slim {
            let at = Rect::new(x, cy - d * 0.5, d, d);
            if droppy::round_button(ui, at, Glyph::Play, ORANGE.alpha(0.34), ORANGE, "drop-start") {
                self.droppy_start();
            }
            x += d + 7.0;
        } else {
            let at = Rect::new(x, cy - 16.75, 110.0, 33.5);
            if droppy::capsule(ui, at, "Start Timer", ORANGE.alpha(0.27), ORANGE, 15.0, "drop-start") {
                self.droppy_start();
            }
            x += 118.5;
        }
        let (fill, ink) =
            if self.sound { (ORANGE.alpha(0.24), ORANGE) } else { (Color::white(0.14), Color::white(0.55)) };
        if droppy::round_button(ui, Rect::new(x, cy - d * 0.5, d, d), Glyph::Speaker, fill, ink, "drop-bell") {
            self.sound = !self.sound;
            ui.fx.save_config.push(("timer".into(), "sound".into(), self.sound.to_string()));
        }
        x += d + if slim { 7.0 } else { 8.0 };
        let (fill, ink) =
            if self.drop.up { (ORANGE.alpha(0.24), ORANGE) } else { (Color::white(0.16), Color::white(0.9)) };
        if droppy::round_button(ui, Rect::new(x, cy - d * 0.5, d, d), Glyph::Clock, fill, ink, "drop-up") {
            self.drop.up = !self.drop.up;
        }
        let word = if self.drop.up { "0:00".to_string() } else { big(self.total) };
        let st = TextStyle::new(if slim { 21.0 } else { 31.3 }, ORANGE).medium().right();
        ui.p.text(&word, Rect::new(r.right() - pad - 130.0, cy - 20.0, 130.0, 40.0), &st);
    }

    fn droppy_start(&mut self) {
        if self.drop.up {
            self.mode = Mode::Stopwatch;
            self.sw_toggle();
        } else {
            self.start(self.total);
        }
    }

    /// The minutes as a ruler under a mark: it is dragged, or turned with the wheel.
    fn droppy_rule(&mut self, ui: &mut Ui, r: Rect, k: f32) {
        let mins = self.total.as_secs_f32() / 60.0;
        let pitch = PITCH * k.max(0.8);
        let hit = Rect::new(r.x, r.y - 4.0, r.w, r.h + 8.0);
        let mut live = mins;
        match (ui.input.down, ui.input.mouse) {
            (Some((dx, dy)), Some((mx, _))) if ui.interactive && hit.contains(dx, dy) => {
                let from = *self.drop.held.get_or_insert(mins);
                live = (from - (mx - dx) / pitch).clamp(1.0, MOST);
                self.total = Duration::from_secs(live.round() as u64 * 60);
                ui.hot = true;
                ui.animate();
            }
            _ => self.drop.held = None,
        }
        let wheel = ui.wheel(hit);
        if wheel != 0.0 {
            let to = (mins.round() + if wheel > 0.0 { 1.0 } else { -1.0 }).clamp(1.0, MOST);
            self.total = Duration::from_secs(to as u64 * 60);
            live = to;
        }
        // (a click beside the mark turns that minute under it)
        if let Some(((ax, ay), (bx, _))) = ui.input.click {
            if ui.interactive && hit.contains(ax, ay) && (ax - bx).abs() < 3.0 {
                live = (mins + (bx - r.cx()) / pitch).round().clamp(1.0, MOST);
                self.total = Duration::from_secs(live as u64 * 60);
            }
        }
        let at = if self.drop.held.is_some() { live } else { ui.spring(0x0D20_0400, live, 0.32, 0.82) };
        if (at - live).abs() > 0.004 {
            ui.animate();
        }
        let n = (r.w * 0.5 / pitch).ceil() as i32 + 1;
        let (ty, th) = (r.y + 18.0 * k, 20.0 * k);
        for i in (at.round() as i32 - n)..=(at.round() as i32 + n) {
            if i < 0 || i as f32 > MOST {
                continue;
            }
            let off = i as f32 - at;
            let x = r.cx() + off * pitch;
            // both ends fade away; before the mark it glows, white right at it; after it, it is dim
            let edge = ((r.w * 0.5 - (x - r.cx()).abs()) / (r.w * 0.5 - 130.0).clamp(26.0, 60.0)).clamp(0.0, 1.0);
            if edge <= 0.0 {
                continue;
            }
            let past = off <= 0.35;
            // (as measured in its film, line by line: white goes over to orange within four lines)
            let near = (1.0 - off.abs() / 4.2).clamp(0.0, 1.0);
            let ink = if past {
                ORANGE.alpha(0.8 - 0.004 * off.abs().min(20.0)).lerp(Color::hex(0xFFF4E0), near)
            } else {
                ORANGE.alpha(0.37 - 0.004 * off.min(20.0))
            };
            ui.p.alpha *= edge;
            let was = ui.p.alpha / edge;
            ui.p.fill_rounded_live(Rect::new(x - 1.2 * k, ty, 2.4 * k, th), 1.2 * k, ink);
            if i % 5 == 0 {
                let st = TextStyle::new(13.0 * k.max(0.84), ink).semibold().center();
                ui.p.text(&i.to_string(), Rect::centered(x, r.y + 6.0 * k, 34.0, 16.0), &st);
            }
            ui.p.alpha = was;
        }
        // the mark under it
        let y = ty + th + 5.0 * k;
        if let Some(g) = ui.p.path(|b| {
            b.move_to(r.cx(), y);
            b.line_to(r.cx() + 5.2 * k, y + 7.0 * k);
            b.line_to(r.cx() - 5.2 * k, y + 7.0 * k);
            b.close();
        }) {
            ui.p.fill_geometry(&g, ORANGE);
        }
    }

    /// While it runs: pause, stop, and the time.
    fn droppy_running(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        if alone {
            self.page_at = Some(ui.now);
        }
        let watch = !self.timer_active();
        let goes = if watch { self.sw_start.is_some() } else { self.end.is_some() };
        let d = if alone { 40.0 } else { 36.0 };
        let (x, cy) = if alone { (r.x + 16.5, r.cy()) } else { (r.x + 16.0, r.bottom() - 36.0) };
        let g = if goes { Glyph::Pause } else { Glyph::Play };
        if droppy::round_button(ui, Rect::new(x, cy - d * 0.5, d, d), g, ORANGE.alpha(0.36), ORANGE, "drop-hold") {
            if watch {
                self.sw_toggle()
            } else {
                self.pause_resume()
            }
        }
        let at = Rect::new(x + d + 9.75, cy - d * 0.5, d, d);
        if droppy::round_button(
            ui,
            at,
            Glyph::Cross,
            Color::white(0.17),
            Color::rgba(0.76, 0.76, 0.78, 1.0),
            "drop-stop",
        ) {
            if watch {
                self.sw_reset()
            } else {
                self.reset()
            }
            ui.fx.layout_changed = true;
        }
        let word =
            if watch { fmt_stopwatch(self.sw_elapsed(), false) } else { big(self.remaining().unwrap_or_default()) };
        let st = TextStyle::new(if alone { 31.3 } else { 34.0 }, ORANGE.alpha(if goes { 1.0 } else { 0.6 })).medium();
        let (w, _) = ui.p.measure(&word, &st);
        let name = if watch {
            "Stopwatch"
        } else if self.drop.rest {
            "Break"
        } else {
            "Focus"
        };
        let small = TextStyle::new(13.5, ORANGE.alpha(0.95)).semibold();
        if alone {
            let x = r.right() - 15.5 - w;
            ui.p.text(&word, Rect::new(x, cy - 22.0, w + 3.0, 44.0), &st);
            ui.p.text(name, Rect::new(x - 110.0, cy - 3.0, 100.5, 20.0), &small.right());
        } else {
            ui.p.text(name, Rect::new(r.x + 16.0, r.y + 13.0, 120.0, 20.0), &small);
            ui.p.text(&word, Rect::new(r.x + 15.0, r.y + 34.0, r.w - 30.0, 44.0), &st);
        }
    }
}
