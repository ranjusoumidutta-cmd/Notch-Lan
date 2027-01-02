//! p636: the calendar in the Droppy look (a part of `calendar`): the day and what is coming at the left, the month at the right.
//! What is coming are the app's own reminders (the calendar accounts of Windows are not open to other apps).

use super::*;
use crate::droppy::{self, Glyph, RED};

const SIZE: (f32, f32) = (395.0, 208.0);
const SLIM: f32 = 284.0;
const SHORT: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
const INKS: [u32; 4] = [0x7C6CF0, 0x3D9BFF, 0xFF7A6B, 0xFFA630];

/// The week of the year as most calendars count it (the week with the year's first Thursday is 1).
fn week_of(d: Ymd) -> i64 {
    let n = day_number(d);
    let thu = n - weekday(d) as i64 + 3;
    // (the year that Thursday is in)
    let y = [d.0 + 1, d.0, d.0 - 1].into_iter().find(|y| day_number((*y, 1, 1)) <= thu).unwrap_or(d.0);
    (thu - day_number((y, 1, 1))) / 7 + 1
}

/// The day a week begins with (0: Monday).
fn first_day() -> usize {
    (crate::desk::week_start() as usize + 6) % 7
}

/// How many places of its first week a month leaves empty.
fn lead_of(y: i32, m: u32) -> usize {
    (weekday((y, m, 1)) + 7 - first_day()) % 7
}

/// How many lines a month takes.
fn weeks_in(y: i32, m: u32) -> usize {
    (lead_of(y, m) + days_in(y, m) as usize).div_ceil(7)
}

impl Calendar {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        if !alone {
            return Some((SLIM, droppy::ROW_H));
        }
        // (a month of five weeks is a line shorter)
        let now = today();
        let (y, m) = self.view.unwrap_or((now.0, now.1));
        Some((SIZE.0, SIZE.1 - if weeks_in(y, m) > 5 { 0.0 } else { 23.5 }))
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        let now = today();
        // sizes: by itself, or in a row with others (the month is drawn a third smaller there)
        let k = if alone { 1.0 } else { 0.69 };
        let left = Rect::new(r.x + 16.5, r.y, if alone { 175.0 } else { 118.0 }, r.h);

        // ---- the day
        let head = TextStyle::new(if alone { 12.5 } else { 11.5 }, RED).semibold();
        let y = r.y + if alone { 14.0 } else { 9.0 };
        let mut x = left.x;
        let day = WEEKDAY_NAMES[(weekday(now) + 1) % 7].to_uppercase();
        for (word, ink) in [
            (day.chars().take(3).collect::<String>(), RED),
            (now.2.to_string(), Color::white(0.97)),
            (format!("W{}", week_of(now)), RED.alpha(0.5)),
        ] {
            let st = head.color(ink);
            let (w, _) = ui.p.measure(&word, &st);
            ui.p.text(&word, Rect::new(x, y, w + 2.0, 19.0), &st);
            x += w + 4.5;
        }

        // ---- what is coming
        let list = crate::remind::upcoming(if alone { 5 } else { 4 });
        let (rh, pitch) = if alone { (22.0, 26.5) } else { (20.0, 23.5) };
        let top = r.y + if alone { 42.0 } else { 34.0 };
        if list.is_empty() {
            let st = TextStyle::new(12.0, Color::white(0.45)).medium();
            ui.p.text("No reminders", Rect::new(left.x, top, left.w, 20.0), &st);
            let st = TextStyle::new(11.0, Color::white(0.28)).top().wrap();
            ui.p.text("Ask Siri to remind you", Rect::new(left.x, top + 20.0, left.w - 6.0, 34.0), &st);
        }
        let st = unsafe { GetLocalTime() };
        let clock = st.wHour as u64 * 3600 + st.wMinute as u64 * 60 + st.wSecond as u64;
        for (i, (secs, what)) in list.iter().enumerate() {
            let row = Rect::new(left.x, top + i as f32 * pitch, left.w, rh);
            ui.p.fill_rounded(row, 6.0, Color::white(0.1));
            let ink = Color::hex(INKS[i % INKS.len()]);
            ui.p.stroke_circle(row.x + 10.5, row.cy(), if alone { 6.8 } else { 5.6 }, 1.7, ink);
            let when = hour_of(clock, *secs);
            let small = TextStyle::new(if alone { 11.5 } else { 10.0 }, Color::white(0.62)).medium().right();
            let (w, _) = ui.p.measure(&when, &small);
            ui.p.text(&when, Rect::new(row.right() - w - 9.0, row.y, w + 2.0, row.h), &small);
            let st = TextStyle::new(if alone { 12.5 } else { 11.0 }, Color::white(0.96)).semibold();
            let x = row.x + if alone { 23.5 } else { 20.5 };
            droppy::words(ui, what, Rect::new(x, row.y, row.right() - w - 14.0 - x, row.h), &st);
        }

        // ---- the month
        let (px, py) = (24.5 * k, 23.5 * if alone { 1.0 } else { 0.72 });
        let gx = r.right() - 17.5 - 24.5 * k * 0.33 - px * 6.5;
        let (vy, vm) = self.view.unwrap_or((now.0, now.1));
        let month = Rect::new(gx, y, px * 7.0, 19.0);
        let mut name = SHORT[(vm as usize - 1).min(11)].to_string();
        if vy != now.0 {
            name = format!("{name} {}", vy.rem_euclid(100));
        }
        let (w, _) = ui.p.measure(&name, &head);
        let end = month.right() - px * 0.16;
        let word = Rect::new(end - w - 1.0, y, w + 2.0, 19.0);
        ui.p.text(&name, word, &head);
        // (a click on its name goes back to this month)
        if self.view.is_some() && ui.clicked(word) {
            self.view = None;
            ui.fx.layout_changed = true;
        }
        for (g, x, dir) in [(Glyph::Left, word.x - 30.0, -1), (Glyph::Right, word.x - 13.0, 1)] {
            let b = Rect::centered(x, word.cy(), 17.0, 20.0);
            let (h, p) = ui.touch(b, "drop-month");
            let was = ui.press_begin(b, p);
            droppy::draw(ui.p, g, Rect::centered(b.cx(), b.cy(), 8.0, 9.0), Color::white(0.55 + 0.4 * h));
            ui.press_end(was);
            if ui.clicked(b) {
                self.step(dir);
                ui.fx.layout_changed = true;
            }
        }
        let first = first_day();
        let size = if alone { 12.5 } else { 9.5 };
        let ty = r.y + if alone { 48.5 } else { 39.0 };
        for c in 0..7 {
            let wd = (c + first) % 7;
            let letter = &WEEKDAY_NAMES[(wd + 1) % 7][..1];
            let ink = Color::white(if wd >= 5 { 0.42 } else { 0.95 });
            let st = TextStyle::new(size, ink).semibold().center();
            ui.p.text(letter, Rect::centered(gx + (c as f32 + 0.5) * px, ty, px, 18.0), &st);
        }
        let lead = lead_of(vy, vm);
        for d in 1..=days_in(vy, vm) {
            let at = lead + d as usize - 1;
            let (c, row) = (at % 7, at / 7);
            let (cx, cy) = (gx + (c as f32 + 0.5) * px, ty + (row as f32 + 1.0) * py - if alone { 1.0 } else { 0.0 });
            let wd = (c + first) % 7;
            let on = (vy, vm, d) == now;
            if on {
                ui.p.fill_circle(cx, cy, 10.5 * if alone { 1.0 } else { 0.76 }, RED);
            }
            let ink = Color::white(if on {
                1.0
            } else if wd >= 5 {
                0.42
            } else {
                0.95
            });
            let st = TextStyle::new(size, ink).semibold().center();
            ui.p.text(&d.to_string(), Rect::centered(cx, cy, px + 6.0, 18.0), &st);
        }
    }
}

/// When something goes off that is `left` seconds from `now` (the second of this day): the time of day, or in how many days.
fn hour_of(now: u64, left: u64) -> String {
    if left >= 86_400 {
        return format!("{} d", left / 86_400);
    }
    let m = (now + left + 30) / 60 % 1440;
    format!("{}:{:02}", m / 60, m % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_something_goes_off() {
        assert_eq!(hour_of(23 * 3600, 2 * 3600), "1:00");
        assert_eq!(hour_of(14 * 3600 + 59 * 60 + 58, 2), "15:00");
        assert_eq!(hour_of(0, 3 * 86_400 + 5), "3 d");
    }

    #[test]
    fn a_month_has_four_to_six_lines() {
        for m in 1..=12 {
            let (lead, days, n) = (lead_of(2027, m), days_in(2027, m) as usize, weeks_in(2027, m));
            assert!((4..=6).contains(&n) && lead < 7);
            assert!((lead + days - 1) / 7 == n - 1, "{m}: {n}");
        }
    }

    #[test]
    fn weeks_are_counted_from_the_first_thursday() {
        assert_eq!(week_of((2026, 11, 25)), 48);
        assert_eq!(week_of((2027, 1, 1)), 53);
        assert_eq!(week_of((2027, 1, 4)), 1);
        assert_eq!(week_of((2024, 12, 30)), 1);
        assert_eq!(week_of((2026, 1, 1)), 1);
    }
}
