//! p636: the player in the Droppy look (a part of `media`): the cover, a thick round line, big white buttons; under it, when asked for,
//! the devices the sound can go to (each a capsule filled to its level) or the words of the song.

use std::sync::mpsc::Receiver;

use super::*;
use crate::droppy::{self, Glyph, GREY};

/// What is open under the buttons.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum More {
    #[default]
    None,
    Outputs,
    Words,
}

type Out = (String, String, bool, f32);

#[derive(Default)]
pub(super) struct Extra {
    more: More,
    outs: Vec<Out>,
    /// The devices are being asked for (on a thread of its own), and when they last were.
    rx: Option<Receiver<Vec<Out>>>,
    asked: Option<Instant>,
}

const SIZE: (f32, f32) = (286.0, droppy::ROW_H);
/// Side by side with others.
const SLIM: f32 = 212.0;
const ROW: f32 = 44.5;
const LINES: usize = 5;
const LINE: f32 = 25.0;
const INK: Color = Color::rgba(0.86, 0.86, 0.86, 1.0);

impl Extra {
    fn ask(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.rx = Some(rx);
        self.asked = Some(Instant::now());
        let _ = std::thread::Builder::new().name("droppy-outputs".into()).spawn(move || {
            let _ = tx.send(super::super::osd::outputs());
        });
    }
}

impl Media {
    pub(super) fn droppy_size(&self, alone: bool) -> Option<(f32, f32)> {
        if !alone {
            return Some((SLIM, SIZE.1));
        }
        let more = match self.drop.more {
            More::Outputs => 26.0 + self.drop.outs.len().clamp(1, 5) as f32 * ROW + 6.0,
            More::Words if !self.lyrics.is_empty() => 30.0 + LINES as f32 * LINE + 12.0,
            _ => 0.0,
        };
        Some((SIZE.0, SIZE.1 + more))
    }

    pub(super) fn droppy_draw(&mut self, ui: &mut Ui, r: Rect, alone: bool) {
        self.last_draw = Some(ui.now);
        // (calm: the line and the times move on once a second, the wave by itself)
        self.page_view = true;
        let live = self.snap.active;
        let playing = live && self.playing();
        let at = |x: f32, y: f32| (r.x + x, r.y + y);

        // ---- the cover, the title and the artist, the wave
        let (x, y) = at(16.0, 15.5);
        droppy::cover(ui.p, self.snap.art.as_ref().filter(|_| live), Rect::new(x, y, 50.0, 50.0), 12.0);
        let wave = Rect::new(r.right() - 39.5, r.y + 32.5, 21.5, 16.0);
        let (x, _) = at(76.0, 0.0);
        let w = wave.x - 8.0 - x;
        let title = match (live, self.snap.title.as_str()) {
            (false, _) => "Not Playing",
            (_, "") => "Unknown title",
            (_, t) => t,
        };
        let sub = match (live, self.snap.artist.as_str()) {
            (false, _) => "Play something",
            (_, "") => &self.snap.app,
            (_, a) => a,
        };
        let name = TextStyle::new(13.5, Color::white(if live { 0.95 } else { 0.7 })).semibold();
        droppy::words(ui, title, Rect::new(x, r.y + 33.0, w, 19.0), &name);
        droppy::words(ui, sub, Rect::new(x, r.y + 49.0, w, 19.0), &TextStyle::new(13.0, GREY));
        if live {
            droppy::set_wave(wave, self.snap.art.as_ref(), playing);
        }

        // ---- the time gone, the line, the time left
        let dur = self.snap.duration;
        let cy = r.y + 84.0;
        let bar = Rect::new(r.x + 47.0, cy - 5.0, r.w - 101.0, 10.0);
        let hit = bar.inset_xy(-3.0, -8.0);
        let pos = self.position();
        let pos = if live { self.scrub(ui, bar, hit, pos, dur) } else { 0.0 };
        let hover = live && self.snap.can_seek && dur > 0.0 && (ui.hovered(hit) || ui.drag_along(bar, hit).is_some());
        let frac = if dur > 0.0 { (pos / dur) as f32 } else { 0.0 };
        droppy::scrub_bar(ui, bar, if live { frac } else { 0.0 }, hover);
        let ts = TextStyle::new(11.0, GREY).medium();
        let (a, b) = if live && dur > 0.0 {
            (format_duration(pos), format!("\u{2212}{}", format_duration((dur - pos).max(0.0))))
        } else {
            ("0:00".into(), "\u{2212}0:00".into())
        };
        ui.p.text(&a, Rect::new(r.x + 16.0, cy - 8.0, 34.0, 16.0), &ts);
        ui.p.text(&b, Rect::new(r.right() - 54.0, cy - 8.0, 38.0, 16.0), &ts.right());

        // ---- the buttons
        let cy = r.y + 121.0;
        let k = ((r.w - 82.0) / 204.0).clamp(0.66, 1.23);
        let mid = r.cx();
        let ink = |on: bool| if live && on { INK } else { Color::white(0.3) };
        let side = |on: bool| if on { Color::white(0.95) } else { Color::white(0.55) };
        let words = !self.lyrics.is_empty();
        let open = |m: More, me: &Self| alone && me.drop.more == m;
        let o = open(More::Words, self);
        let list = if words { side(o) } else { Color::white(0.28) };
        let at = (mid - 102.0 * k, cy);
        if droppy::bare_button(ui, at, Glyph::List, (16.0, 12.5), list, o, "drop-list") && words {
            self.droppy_more(ui, More::Words, alone);
        }
        if droppy::bare_button(
            ui,
            (mid - 50.5 * k, cy),
            Glyph::Prev,
            (28.5, 16.5),
            ink(self.snap.can_prev),
            false,
            "drop-prev",
        ) && live
        {
            self.send(Cmd::Prev);
        }
        let (g, size) = if playing { (Glyph::Pause, (21.0, 27.5)) } else { (Glyph::Play, (23.0, 26.0)) };
        if droppy::bare_button(ui, (mid, cy), g, size, ink(true), false, "drop-play") && live {
            self.toggle();
        }
        if droppy::bare_button(
            ui,
            (mid + 50.5 * k, cy),
            Glyph::Next,
            (28.5, 16.5),
            ink(self.snap.can_next),
            false,
            "drop-next",
        ) && live
        {
            self.send(Cmd::Next);
        }
        let o = open(More::Outputs, self);
        let (g, size) =
            if self.out_headphones() { (Glyph::Headphones, (18.0, 18.0)) } else { (Glyph::Laptop, (22.0, 14.0)) };
        if droppy::bare_button(ui, (mid + 102.0 * k, cy), g, size, side(o), o, "drop-out") {
            self.droppy_more(ui, More::Outputs, alone);
        }
        if !alone {
            return;
        }

        // ---- what is open under them
        match self.drop.more {
            More::None => {}
            More::Outputs => self.droppy_outputs(ui, r),
            More::Words if words => self.droppy_words(ui, r, pos),
            More::Words => {}
        }
        if self.drop.more != More::None {
            ui.p.fill_rounded(Rect::centered(r.cx(), r.y + 166.0, 72.0, 1.0), 0.5, Color::white(0.17));
        }
    }

    /// Open `m` under the buttons, or close it again. Beside other widgets there is no room for it: the player's own page opens.
    fn droppy_more(&mut self, ui: &mut Ui, m: More, alone: bool) {
        self.drop.more = if alone && self.drop.more == m { More::None } else { m };
        if self.drop.more == More::Outputs {
            self.drop.ask();
        }
        ui.fx.layout_changed = true;
        ui.fx.redraw = true;
        if !alone {
            ui.fx.open_page = Some(ID);
        }
    }

    fn droppy_outputs(&mut self, ui: &mut Ui, r: Rect) {
        if let Some(list) = self.drop.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.drop.rx = None;
            ui.fx.layout_changed |= list.len() != self.drop.outs.len();
            self.drop.outs = list;
        }
        if self.drop.rx.is_some() {
            ui.fx.animate_slow = true;
        }
        let top = r.y + SIZE.1 + 26.0;
        let list: Vec<Out> = self.drop.outs.iter().take(5).cloned().collect();
        let mut asked = false;
        for (i, (id, name, on, vol)) in list.iter().enumerate() {
            let row = Rect::new(r.cx() - 130.75, top + i as f32 * ROW, 261.5, 41.0);
            if row.bottom() > r.bottom() {
                break;
            }
            // (the one in use is filled to its level, which can be dragged; the others are a faint plate)
            let now = if *on { super::super::osd::volume_now().unwrap_or(*vol) } else { *vol };
            let dragged = if *on { ui.drag_along(row, row) } else { None };
            if let Some(v) = dragged {
                ui.hot = true;
                ui.fx.set_volume = Some(v);
            }
            let (h, p) = ui.touch(row, "drop-outrow");
            let was = if dragged.is_none() && !*on { ui.press_begin(row, p) } else { None };
            ui.p.fill_rounded(row, 20.5, Color::white(if *on { 0.19 } else { 0.06 + 0.05 * h }));
            if *on {
                let v = ui.glide(0x0D20_0200 + i as u64, dragged.unwrap_or(now));
                droppy::level(ui.p, row, 20.5, Rect::new(row.x, row.y, row.w * v, row.h), Color::white(0.26));
            }
            let heads = {
                let n = name.to_lowercase();
                ["head", "ear", "buds", "pods", "airpod"].iter().any(|w| n.contains(w))
            };
            let (g, s) = if heads { (Glyph::Headphones, (19.0, 19.0)) } else { (Glyph::Laptop, (20.0, 13.0)) };
            droppy::draw(ui.p, g, Rect::centered(row.x + 23.0, row.cy(), s.0, s.1), Color::white(0.92));
            let st = TextStyle::new(14.5, Color::white(0.96)).semibold();
            droppy::words(ui, name, Rect::new(row.x + 43.0, row.y, row.w - 86.0, row.h), &st);
            let (cx, cy) = (row.right() - 22.0, row.cy());
            if *on {
                ui.p.fill_circle(cx, cy, 8.0, Color::white(0.95));
                droppy::draw(ui.p, Glyph::Check, Rect::centered(cx, cy, 8.0, 7.0), Color::black(0.9));
            } else {
                ui.p.fill_circle(cx, cy, 7.5, Color::white(0.28 + 0.15 * h));
            }
            ui.press_end(was);
            if !*on && ui.clicked(row) {
                super::super::osd::use_output(id.clone());
                for o in &mut self.drop.outs {
                    o.2 = o.0 == *id;
                }
                asked = true;
            }
        }
        // (the list is looked at again a moment after a choice, and now and then while it is open)
        if asked || (self.drop.rx.is_none() && self.drop.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(4))) {
            if asked {
                self.drop.asked = Some(Instant::now());
            } else {
                self.drop.ask();
            }
        }
    }

    fn droppy_words(&mut self, ui: &mut Ui, r: Rect, pos: f64) {
        let now = self.lyrics.iter().rposition(|l| l.0 <= pos + 0.15).unwrap_or(0);
        let area = Rect::new(r.x + 22.0, r.y + SIZE.1 + 26.0, r.w - 44.0, LINES as f32 * LINE);
        // (the line that is sung stands second; the others move up under it)
        let at = ui.spring(0x0D20_0300, now as f32, 0.5, 1.0);
        if (at - now as f32).abs() > 0.002 {
            ui.animate();
        }
        let was = ui.p.alpha;
        for (i, (_, line)) in self.lyrics.iter().enumerate() {
            let y = area.y + (i as f32 - at + 1.0) * LINE;
            // (each line fades as it nears an end: no clip, and nothing runs into the line above them)
            let edge = ((y - area.y + LINE * 0.5) / (LINE * 0.5)).min((area.bottom() - y - LINE * 0.3) / (LINE * 0.7));
            if edge <= 0.01 {
                continue;
            }
            ui.p.alpha = was * edge.min(1.0);
            let near = (1.0 - (i as f32 - at).abs()).clamp(0.0, 1.0);
            let st = TextStyle::new(14.0, Color::white(0.34 + 0.6 * near)).semibold();
            droppy::words(ui, line, Rect::new(area.x, y, area.w, LINE), &st);
        }
        ui.p.alpha = was;
    }
}
