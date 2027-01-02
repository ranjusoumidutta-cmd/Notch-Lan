//! p636: the weather in the Droppy look (a part of `weather`): a card in the colour of the sky, white thin figures, the next six hours.

use super::*;
use crate::droppy;

const SIZE: (f32, f32) = (415.0, 185.0);
const SLIM: f32 = 158.0;

/// The card's two colours, top left and bottom right.
fn sky(cond: Cond, night: bool) -> (Color, Color) {
    let (a, b) = match (cond, night) {
        (Cond::Clear | Cond::PartlyCloudy, false) => (0x517EBF, 0x77A2DC),
        (Cond::Clear | Cond::PartlyCloudy, true) => (0x131C3F, 0x3A4A82),
        (Cond::Cloudy | Cond::Fog, false) => (0x5F7C9C, 0x93A9C0),
        (Cond::Cloudy | Cond::Fog, true) => (0x262F41, 0x4A566B),
        (Cond::Drizzle | Cond::Rain | Cond::Storm, false) => (0x44597A, 0x71869F),
        (Cond::Drizzle | Cond::Rain | Cond::Storm, true) => (0x1E2738, 0x414F66),
        (Cond::Snow, false) => (0x7C99B8, 0xB3C6DA),
        (Cond::Snow, true) => (0x35445E, 0x66788F),
    };
    (Color::hex(a), Color::hex(b))
}

fn cloud(p: &mut Painter, r: Rect, grow: f32, c: Color) {
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    p.fill_rounded(Rect::new(x, y + h * 0.5, w, h * 0.5).expand(grow), h * 0.25 + grow, c);
    p.fill_circle(x + w * 0.29, y + h * 0.5, h * 0.27 + grow, c);
    p.fill_circle(x + w * 0.58, y + h * 0.4, h * 0.4 + grow, c);
}

/// The sky as a white symbol; `back`: the card's colour there (the cloud is cut out of the sun).
fn symbol(p: &mut Painter, cond: Cond, night: bool, r: Rect, back: Color) {
    let c = Color::white(0.98);
    let r = r.center_square(r.w.min(r.h));
    let s = r.w;
    let moon = |p: &mut Painter, cx: f32, cy: f32, rad: f32| {
        p.fill_circle(cx, cy, rad, c);
        p.fill_circle(cx + rad * 0.5, cy - rad * 0.42, rad * 0.86, back);
    };
    let sun = |p: &mut Painter, cx: f32, cy: f32, rad: f32| {
        p.fill_circle(cx, cy, rad, c);
        for i in 0..8 {
            let (sn, cs) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
            let (a, b) = (rad * 1.45, rad * 1.95);
            p.line(cx + cs * a, cy + sn * a, cx + cs * b, cy + sn * b, s * 0.062, c);
        }
    };
    let low = Rect::new(r.x + s * 0.02, r.y + s * 0.3, s * 0.82, s * 0.54);
    match cond {
        Cond::Clear if night => moon(p, r.cx() - s * 0.03, r.cy() + s * 0.03, s * 0.34),
        Cond::Clear => sun(p, r.cx(), r.cy(), s * 0.22),
        Cond::PartlyCloudy => {
            if night {
                moon(p, r.x + s * 0.7, r.y + s * 0.3, s * 0.21);
            } else {
                sun(p, r.x + s * 0.68, r.y + s * 0.36, s * 0.17);
            }
            cloud(p, low, s * 0.06, back);
            cloud(p, low, 0.0, c);
        }
        Cond::Cloudy => cloud(p, Rect::new(r.x + s * 0.04, r.y + s * 0.22, s * 0.92, s * 0.58), 0.0, c),
        Cond::Fog => {
            for (i, (a, b)) in [(0.1, 0.9), (0.02, 0.78), (0.2, 0.98), (0.1, 0.7)].into_iter().enumerate() {
                let y = r.y + s * (0.26 + 0.17 * i as f32);
                p.line(r.x + s * a, y, r.x + s * b, y, s * 0.075, c);
            }
        }
        _ => {
            cloud(p, Rect::new(r.x + s * 0.07, r.y + s * 0.04, s * 0.86, s * 0.54), 0.0, c);
            for i in 0..3 {
                let x = r.x + s * (0.29 + 0.22 * i as f32);
                let y = r.y + s * 0.72;
                match cond {
                    Cond::Snow => p.fill_circle(x, y + s * if i == 1 { 0.13 } else { 0.03 }, s * 0.055, c),
                    Cond::Storm if i == 1 => {
                        p.line(x + s * 0.05, y - s * 0.04, x - s * 0.05, y + s * 0.1, s * 0.07, c);
                        p.line(x - s * 0.05, y + s * 0.1, x + s * 0.05, y + s * 0.1, s * 0.05, c);
                        p.line(x + s * 0.05, y + s * 0.1, x - s * 0.04, y + s * 0.25, s * 0.07, c);
                    }
                    _ => {
                        let l = if cond == Cond::Drizzle { 0.09 } else { 0.19 };
                        p.line(x + s * 0.03, y - s * 0.02, x - s * 0.03, y - s * 0.02 + s * l, s * 0.06, c);
                    }
                }
            }
        }
    }
}

/// "Partly Cloudy".
fn title(c: Cond) -> String {
    c.label().replace(" cloudy", " Cloudy")
}

impl Weather {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        Some(if alone { SIZE } else { (SLIM, droppy::ROW_H) })
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        let card = if alone {
            Rect::new(r.x + 16.5, r.y + 16.0, r.w - 33.0, 152.5)
        } else {
            Rect::new(r.x + 9.0, r.y + 12.0, r.w - 18.0, r.h - 26.0)
        };
        let rad = if alone { 15.0 } else { 22.0 };
        let Some(d) = self.data.clone() else {
            ui.p.fill_rounded(card, rad, Color::white(0.07));
            let word = if ui.cfg.weather.city.trim().is_empty() {
                "Set your city"
            } else if self.error.is_some() {
                "No weather now"
            } else {
                "Loading\u{2026}"
            };
            let st = TextStyle::new(13.0, Color::white(0.6)).semibold().center();
            ui.p.text(word, card, &st);
            if ui.cfg.weather.city.trim().is_empty() && ui.clicked(card) {
                ui.fx.open_page = Some("settings");
            }
            return;
        };
        let (a, b) = sky(d.cond, d.night);
        if let Some(g) = ui.p.path(|p| p.rounded_rect(card, rad, true)) {
            ui.p.fill_geometry_hgrad(&g, card.x, card.right(), &[(0.0, a), (0.5, a.lerp(b, 0.24)), (1.0, b)]);
        }
        let unit = if d.imperial { "\u{00b0}F" } else { "\u{00b0}C" };
        let white = Color::white(0.97);
        let day = d.days.first();
        let hilo = day.map(|t| format!("H:{:.0}{unit} L:{:.0}{unit}", t.hi, t.lo)).unwrap_or_default();
        let pad = 13.6;
        let back = |x: f32| {
            let t = ((x - card.x) / card.w).clamp(0.0, 1.0);
            a.lerp(b, if t < 0.5 { t * 0.48 } else { 0.24 + (t - 0.5) * 1.52 })
        };
        if !alone {
            // ---- the small card
            let (x, w) = (card.x + pad, card.w - 2.0 * pad);
            droppy::words(ui, &d.place, Rect::new(x, card.y + 10.0, w, 18.0), &TextStyle::new(13.0, white).semibold());
            let st = TextStyle::new(35.0, white).weight(200);
            ui.p.text(&format!("{:.0}\u{00b0}", d.temp), Rect::new(x - 2.0, card.y + 27.0, w, 42.0), &st);
            symbol(
                ui.p,
                d.cond,
                d.night,
                Rect::new(card.right() - pad - 23.0, card.y + 37.0, 24.0, 24.0),
                back(card.right()),
            );
            let st = TextStyle::new(12.0, white).semibold();
            droppy::words(ui, &title(d.cond), Rect::new(x, card.bottom() - 44.0, w, 16.0), &st);
            if let Some(t) = day {
                let st = TextStyle::new(12.0, Color::white(0.8)).medium();
                let y = card.bottom() - 27.5;
                ui.p.text(&format!("H:{:.0}\u{00b0} L:{:.0}\u{00b0}", t.hi, t.lo), Rect::new(x, y, w, 16.0), &st);
            }
            if ui.clicked(card) {
                ui.fx.open_page = Some(ID);
            }
            return;
        }
        // ---- the place, the temperature
        let x = card.x + pad;
        let st = TextStyle::new(12.6, white).semibold();
        let (w, _) = ui.p.measure(&d.place, &st);
        let w = w.min(card.w * 0.6);
        droppy::words(ui, &d.place, Rect::new(x, card.y + 7.8, w + 2.0, 19.0), &st);
        if let Some(g) = ui.p.path(|p| {
            // (the arrow of a place that is found by itself)
            let (x, y) = (x + w + 5.5, card.y + 12.4);
            p.move_to(x + 4.0, y);
            p.line_to(x + 8.0, y + 10.4);
            p.line_to(x + 4.0, y + 7.6);
            p.line_to(x, y + 10.4);
            p.close();
        }) {
            ui.p.fill_geometry(&g, Color::white(0.85));
        }
        let st = TextStyle::new(41.0, white).weight(160);
        ui.p.text(&format!("{:.0}{unit}", d.temp), Rect::new(x + 2.0, card.y + 30.0, 170.0, 56.0), &st);
        let right = Rect::new(card.cx(), 0.0, card.w * 0.5 - pad, 0.0);
        symbol(ui.p, d.cond, d.night, Rect::new(right.right() - 22.5, card.y + 6.5, 23.0, 23.0), back(card.right()));
        let st = TextStyle::new(12.2, white).semibold().right();
        ui.p.text(&title(d.cond), Rect::new(right.x, card.y + 44.0, right.w, 19.0), &st);
        let st = TextStyle::new(12.0, Color::white(0.9)).semibold().right();
        ui.p.text(&hilo, Rect::new(right.x, card.y + 60.0, right.w, 18.0), &st);
        // ---- the next hours
        let n = d.hours.len().min(6);
        for (i, h) in d.hours.iter().take(6).enumerate() {
            let cx = card.x + 25.0 + (card.w - 50.0) * i as f32 / (n.max(2) - 1) as f32;
            let st = TextStyle::new(11.5, Color::white(0.78)).semibold().center();
            ui.p.text(&format!("{}", h.hour), Rect::centered(cx, card.y + 94.8, 50.0, 16.0), &st);
            symbol(ui.p, h.cond, h.night, Rect::centered(cx, card.y + 115.0, 20.0, 20.0), back(cx));
            let st = TextStyle::new(10.5, white).weight(700).center();
            ui.p.text(&format!("{:.0}{unit}", h.temp), Rect::centered(cx, card.y + 133.5, 54.0, 16.0), &st);
        }
    }
}
