//! Mission Control: press Win+Tab or swipe three fingers up on the touchpad and every open window shrinks out of where it
//! is into a place of its own, on the desktop picture. Click one to bring it to the front, click the cross on it to close
//! it, click the desktop (or press Esc, or swipe three fingers down) to go back. p612: typing leaves only the windows
//! whose name or program has those letters; Esc brings them all back.
//!
//! p617: as on a Mac. The windows are live (what happens in them is seen as it happens), they keep their places to each
//! other, the desktop picture stays as bright as it is while its icons, the widgets and the menu bar fade, and the dock
//! stays. A slow swipe is followed by the windows, a small flick is enough to open or close it. Along the top stand the
//! desktops: their names, and small live pictures of them when the pointer comes there; a click goes to one, the plus adds
//! one.
//!
//! How: three windows over each other. The lowest has the desktop picture, the shadows and the bar; the middle one has
//! nothing of its own, Windows' compositor puts the live pictures of the windows into it (the ones the taskbar's previews
//! use); the top one has what lies over the windows (the ring, the name, the cross) and takes the mouse and the keys.
//!
//! Cost: nothing exists until the first use. While it is closed there is no timer and no drawing, and the desktop picture is
//! not kept in memory; while it is open it draws only as long as something moves (the live pictures cost no drawing here).

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::gfx::{Gfx, Icon, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::live::{self, Live, Px};
use crate::paper::{self, Paper};
use crate::quick::{Glide, Rest};
use crate::spaces::{self, Space};
use crate::switcher::Win;
use crate::util::{Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.Mission");
const UNDER: PCWSTR = w!("DynamicNotch.MissionUnder");
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Something looked up on another thread is there (the desktop picture, an icon, the windows of the other desktops).
const WM_SHOT: u32 = WM_APP + 7;
/// The pace of the windows parting and going back (p635: macOS 27's, one window followed frame by frame through two openings and one
/// closing: there after about a quarter of a second, and it comes to rest softly).
const OPEN_W: f32 = 23.5;
const CLOSE_W: f32 = 25.0;
/// The pace at which they follow the fingers (a breath of softness, so the steps of the touchpad are not seen).
const HAND_W: f32 = 75.0;
/// How far up the pad (share of its height) the fingers go from closed to open, and the speed (pad heights a second) from
/// which it is a flick: then it goes all the way by itself. (p618: 0.55 before; a softer one often did not count.)
const HAND: f32 = 0.42;
const FLICK: f32 = 0.40;
/// The bar growing when the pointer comes to it.
const BAR_W: f32 = 16.5;
/// p612: a window finding its new place; what lights up or gives under a press, and what goes out again.
const MOVE_W: f32 = 17.0;
const LIT_W: f32 = 38.0;
const OUT_W: f32 = 20.0;
/// p635: the ring and the name of the window under the pointer are there, and gone, within a frame or two on a Mac.
const HOV_W: f32 = 95.0;
/// p612: a look at the windows that were told to close, and at Windows changing desktops (only while one is waited for).
const T_WAIT: usize = 1;
/// The desktop picture has not come in time: it opens without it.
const T_PAPER: usize = 2;
/// p618: nothing was heard from the touchpad for so long (ms) while the fingers held it half way: they are gone.
const T_HAND: usize = 3;
const HAND_GONE: u32 = 350;
/// How long a window that was told to close is waited for (seconds), before its picture is as the others again.
const CLOSING_SECS: f32 = 3.0;
/// How long Windows takes to slide to another desktop (behind this one, unseen), and the longest it is waited for.
const SLIDE_SECS: f32 = 0.34;
const SLIDE_MOST: f32 = 1.2;
/// p635: macOS 27's bar has one size whatever the screen's (three pictures of it: 1050, 881 and 720 points high), so all of it is measured
/// in Mac's points: `PT` dips each, and less on a small screen, where the bar takes no more than a fifth.
const PT: f32 = 1.2417;
const BAR_MOST: f32 = 0.2;
/// The desktops' bar: its height with only the names and with the pictures. (A Mac without a notch has 24 less.)
const BAR_LOW: f32 = 64.0;
const BAR_HIGH: f32 = 170.0;
/// The space at the sides and between two windows (dips).
const SIDE: f32 = 18.0;
const GAP: f32 = 16.0;
/// A window is always a little smaller than it really is.
const MOST: f32 = 0.86;
/// p635: the round corners of a window, for its real size (they shrink with it), at least and at most (points).
const TILE_R: f32 = 17.0;
const TILE_RS: (f32, f32) = (4.0, 11.0);
/// The desktops' pictures (their height, how far down their middle is, the room between two); square corners.
const MINI_H: f32 = 90.0;
const MINI_Y: f32 = 97.0;
const MINI_GAP: f32 = 32.0;
/// p635: the names: how far down their middle is in the small bar and in the large one, and the size of the letters.
const NAME_Y: (f32, f32) = (43.5, 154.7);
const NAME_S: (f32, f32) = (13.8, 11.9);
/// p635: the plus: from the right edge, how far down in the small bar and in the large one, half its length, its thickness.
const PLUS: (f32, f32, f32, f32, f32) = (26.0, 44.0, 101.0, 10.0, 2.0);
/// p635: the next desktop looks in from the edge as the pointer comes near the plus: half of its picture at most (points), from this
/// far off and all of it from this near.
const PEEK: (f32, f32, f32) = (80.0, 144.0, 73.0);
/// p635: the ring round the window under the pointer: its thickness and how far outside the window its middle lies.
const RING: (f32, f32) = (5.5, 4.0);
/// p635: a window's shadow: how dark, how soft, how far down (points): the window in front has a deep one, the others a close, light one.
const SHADE_FRONT: (f32, f32, f32) = (0.43, 12.5, 12.5);
const SHADE_REST: (f32, f32, f32) = (0.24, 5.0, 3.4);
/// What a window is taken to measure when it is minimised (so nothing is known about its size).
const ASSUMED: (f32, f32) = (960.0, 600.0);

/// It lies over the menu bar now.
static COVERS: AtomicBool = AtomicBool::new(false);

/// p617: Mission Control is open (the menu bar stays behind it).
pub fn covers() -> bool {
    COVERS.load(Ordering::Relaxed)
}

/// Pure helpers (no Windows in here).
mod logic {
    use crate::util::{Color, Rect};

    pub use crate::anim::{lerp, smoothstep};

    pub fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
        Rect::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.w, b.w, t), lerp(a.h, b.h, t))
    }

    /// Whether each word typed is somewhere in the window's name or its program's.
    pub fn found(typed: &str, title: &str, app: &str) -> bool {
        let (title, app) = (title.to_lowercase(), app.to_lowercase());
        typed.to_lowercase().split_whitespace().all(|w| title.contains(w) || app.contains(w))
    }

    /// p619: a steady number between 0 and 1 for the `i`th of something, that follows no pattern the eye finds.
    fn own(i: usize) -> f32 {
        ((i + 1) as f32 * 0.618_034).fract()
    }

    /// p619: places for windows that lie on each other (most are maximized on Windows, so none has a place of its own): loose
    /// rows, as on a Mac. All are made smaller by the same amount, so a small window stays a small one; the rows are as wide as
    /// what is in them, each window stands at a height of its own in its row, and who is further up or left stays so. (It was a
    /// grid with each window in the middle of a cell of the same size: that looked like a table.)
    fn loose(from: &[Rect], area: Rect, gap: f32, most: f32) -> Vec<Rect> {
        let n = from.len();
        // (of windows of the same size one is a breath smaller than another)
        let near = |a: f32, b: f32| (a - b).abs() < a * 0.04;
        let size: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let r = from[i];
                let same = from[..i].iter().filter(|q| near(r.w, q.w) && near(r.h, q.h)).count();
                let k = 1.0 - [0.0, 0.07, 0.03, 0.10, 0.05][same % 5];
                (r.w.max(1.0) * k, r.h.max(1.0) * k)
            })
            .collect();
        // (a few points up or down do not count: then the one in front comes first)
        let by = |v: fn(&Rect) -> f32| {
            let key: Vec<i32> = from.iter().map(|r| (v(r) / 40.0).round() as i32).collect();
            move |i: &usize| (key[*i], *i)
        };
        let (up, left) = (by(Rect::cy), by(Rect::cx));
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(up);
        let wide: f32 = size.iter().map(|s| s.0).sum();
        // cut into so many rows of about the same width; how large the windows come out then
        let cut = |rows: usize| {
            let mut v: Vec<Vec<usize>> = vec![Vec::new()];
            let mut sum = 0.0;
            for (at, &i) in order.iter().enumerate() {
                let full = sum + size[i].0 * 0.5 > wide / rows as f32 * v.len() as f32;
                if v.len() < rows && !v[v.len() - 1].is_empty() && (full || n - at <= rows - v.len()) {
                    v.push(Vec::new());
                }
                let last = v.len() - 1;
                v[last].push(i);
                sum += size[i].0;
            }
            let k = v.iter().fold(most, |k, r| {
                let w: f32 = r.iter().map(|&i| size[i].0).sum();
                k.min((area.w - gap * (r.len() - 1) as f32) / w)
            });
            let high: f32 = v.iter().map(|r| r.iter().fold(0.0f32, |h, &i| h.max(size[i].1))).sum();
            (k.min((area.h - gap * (v.len() - 1) as f32) / high).max(0.001), v)
        };
        let mut best = cut(1);
        for rows in 2..=n.min(12) {
            let c = cut(rows);
            if c.0 > best.0 * 1.04 {
                best = c;
            }
        }
        let (k, mut rows) = best;
        // (a little air, so that nobody has to stand in line)
        let k = if n > 1 { k * 0.90 } else { k };
        let high: Vec<f32> = rows.iter().map(|r| r.iter().fold(0.0f32, |h, &i| h.max(size[i].1 * k))).collect();
        let count = rows.len();
        let spare = (area.h - high.iter().sum::<f32>() - gap * (count - 1) as f32).max(0.0);
        let air = (spare / count as f32).min(high.iter().copied().fold(f32::MAX, f32::min) * 0.34);
        let mut top = area.y + (spare - air * count as f32) * 0.5;
        let mut out = vec![area; n];
        for (at, row) in rows.iter_mut().enumerate() {
            row.sort_by_key(&left);
            let gaps = row.len() - 1;
            let w: f32 = row.iter().map(|&i| size[i].0 * k).sum::<f32>() + gap * gaps as f32;
            // (the gaps are not all the same either)
            let more = ((area.w - w).max(0.0) * 0.5).min(gap * 1.6 * gaps as f32);
            let shares: Vec<f32> = (0..gaps).map(|j| 0.6 + own(at * 3 + j)).collect();
            let all = shares.iter().sum::<f32>().max(0.01);
            let room = (area.w - w - more).max(0.0);
            let mean = row.iter().map(|&i| from[i].cx()).sum::<f32>() / row.len() as f32;
            let lean = if n > 1 { (own(at * 2 + row.len()) - 0.5) * 0.5 * room } else { 0.0 };
            let mid = area.cx() + (mean - area.cx()) * 0.5 + lean;
            let mut x = (mid - (w + more) * 0.5).min(area.x + room).max(area.x);
            for (j, &i) in row.iter().enumerate() {
                let (ww, hh) = (size[i].0 * k, size[i].1 * k);
                out[i] = Rect::new(x, top + (high[at] + air - hh) * own(at * 5 + j), ww, hh);
                x += ww + gap + shares.get(j).map_or(0.0, |s| more * s / all);
            }
            top += high[at] + air + gap;
        }
        out
    }

    /// p617: the windows moved apart until none covers another, all in one size to each other, as near to where they are as
    /// that allows, and made just so small that all are in `area`. None when they cannot be parted so.
    fn part(from: &[Rect], area: Rect, gap: f32, most: f32, lean: f32, wide: f32) -> Option<(f32, Vec<Rect>)> {
        // (windows right over each other know no way out: each leans a little toward its place in the loose rows)
        let hint = loose(from, area, gap, most);
        let mut c: Vec<(f32, f32)> = from
            .iter()
            .zip(&hint)
            .map(|(r, g)| (r.cx() + (g.cx() - area.cx()) * lean, r.cy() + (g.cy() - area.cy()) * lean))
            .collect();
        let room = gap * 2.6;
        let mut clear = false;
        for _ in 0..300 {
            clear = true;
            for i in 0..c.len() {
                for j in i + 1..c.len() {
                    let (dx, dy) = (c[j].0 - c[i].0, c[j].1 - c[i].1);
                    let ox = (from[i].w + from[j].w) * 0.5 + room - dx.abs();
                    let oy = (from[i].h + from[j].h) * 0.5 + room - dy.abs();
                    if ox <= 0.5 || oy <= 0.5 {
                        continue;
                    }
                    clear = false;
                    // (sideways or up and down: whichever takes less of the screen)
                    if ox / area.w * wide <= oy / area.h {
                        let s = ox * 0.5 * if dx >= 0.0 { 1.0 } else { -1.0 };
                        c[i].0 -= s;
                        c[j].0 += s;
                    } else {
                        let s = oy * 0.5 * if dy >= 0.0 { 1.0 } else { -1.0 };
                        c[i].1 -= s;
                        c[j].1 += s;
                    }
                }
            }
            if clear {
                break;
            }
        }
        if !clear {
            return None;
        }
        let moved: Vec<Rect> = c.iter().zip(from).map(|(c, r)| Rect::centered(c.0, c.1, r.w, r.h)).collect();
        let all = |v: &[Rect]| v.iter().skip(1).fold(v[0], |a, r| a.union(r));
        let (now, was) = (all(&moved), all(from));
        let k = (area.w / now.w).min(area.h / now.h).min(most);
        // (a little air to the edges of the screen and to the dock)
        let (k, stay) = if from.len() > 1 { (k * 0.93, 0.25) } else { (k, 1.0) };
        // (one alone stays where it was, as far as it is inside; several stand about the middle)
        let (hw, hh) = (now.w * k * 0.5, now.h * k * 0.5);
        let cx = lerp(area.cx(), was.cx(), stay).min(area.right() - hw).max(area.x + hw);
        let cy = lerp(area.cy(), was.cy(), stay).min(area.bottom() - hh).max(area.y + hh);
        let one =
            |r: &Rect| Rect::centered(cx + (r.cx() - now.cx()) * k, cy + (r.cy() - now.cy()) * k, r.w * k, r.h * k);
        Some((k, moved.iter().map(one).collect()))
    }

    /// p617: a place in `area` for each window that is now at `from`, as Mission Control does it: they part, but keep their
    /// places to each other. p619: windows that lie right on each other, and many that would come out too small so, go into
    /// loose rows.
    pub fn spread(from: &[Rect], area: Rect, gap: f32, most: f32) -> Vec<Rect> {
        if from.is_empty() || area.w < 1.0 || area.h < 1.0 {
            return from.iter().map(|_| area).collect();
        }
        let rows = loose(from, area, gap, most);
        let on =
            |a: &Rect, b: &Rect| (a.cx() - b.cx()).abs() < area.w * 0.04 && (a.cy() - b.cy()).abs() < area.h * 0.04;
        if from.iter().enumerate().any(|(i, a)| from[..i].iter().any(|b| on(a, b))) {
            return rows;
        }
        let mut best: Option<(f32, Vec<Rect>)> = None;
        for lean in [0.0, 0.1, 0.3, 0.7] {
            for wide in [0.5, 1.0, 2.0] {
                let Some(p) = part(from, area, gap, most, lean, wide) else { continue };
                // (another way only when it shows much more: the first ones keep the windows nearest to where they are)
                if best.as_ref().is_none_or(|b| p.0 > b.0 * 1.15) {
                    best = Some(p);
                }
            }
        }
        let seen = |v: &[Rect]| v.iter().map(|r| r.w * r.h).sum::<f32>();
        match best {
            Some((_, v)) if seen(&v) >= seen(&rows) * 0.75 => v,
            _ => rows,
        }
    }

    /// p617: how far it is open after the fingers went `up` (from closed: `base` 0, from open: 1).
    pub fn hand(base: f32, up: f32) -> f32 {
        (base + up / super::HAND).clamp(0.0, 1.0)
    }

    /// Whether it goes on to open (or closes) when the fingers are lifted at `at`, going `v` (pad heights a second, up > 0).
    /// `was`: it was open when they came. p618: where it would glide to by itself counts, and a third of the way is enough: a
    /// flick that was a little slow, or slowed down before the fingers were lifted, went back to where it began.
    pub fn opens(at: f32, v: f32, was: bool) -> bool {
        if v.abs() >= super::FLICK {
            return v > 0.0;
        }
        at + v * 0.22 / super::HAND >= if was { 0.68 } else { 0.32 }
    }

    /// p618: the desktops' bar: what is laid over the blurred picture behind it (light or dark: `lit`, as Windows is), and
    /// whether the words on it are dark. `behind`: how light the picture is there. p635: the same light grey whatever is behind it, as on
    /// a Mac (measured in four places of one picture), and more only over a very dark one, for the words.
    pub fn tint(lit: bool, behind: f32) -> (Color, bool) {
        let l = behind.clamp(0.0, 1.0);
        if lit {
            let g = 0.885;
            (Color::rgba(g, g, g, ((0.47 - l) / (g - l).max(0.05)).clamp(0.42, 0.60)), true)
        } else {
            (Color::rgba(0.07, 0.07, 0.09, ((l - 0.27) / (l - 0.07).max(0.05)).clamp(0.34, 0.80)), false)
        }
    }

    /// p635: how much of the next desktop's picture shows (0..1) with the pointer `d` points from the right edge.
    pub fn peeks(d: f32, far: f32, near: f32) -> f32 {
        ((far - d) / (far - near)).clamp(0.0, 1.0)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_by_name_or_program() {
            assert!(found("", "", ""));
            assert!(found("inb", "Inbox - Mail", "chrome"));
            assert!(found("CHROME mail ", "Inbox - Mail", "chrome"));
            assert!(!found("chrome notes", "Inbox - Mail", "chrome"));
        }

        #[test]
        fn nothing_in_nothing_out() {
            assert!(spread(&[], Rect::new(0.0, 0.0, 9.0, 9.0), 1.0, 1.0).is_empty());
        }

        /// p619: maximized windows do not stand like the cells of a table, and a small window stays a small one.
        #[test]
        fn windows_on_each_other_stand_loosely() {
            let area = Rect::new(14.0, 92.0, 1892.0, 896.0);
            let full = Rect::new(0.0, 32.0, 1920.0, 950.0);
            for n in 2..=9 {
                let v = spread(&vec![full; n], area, 16.0, 0.86);
                // (beside each other: not at the same height; under each other: not at the same edge)
                let (mut high, mut wide) = (0.0f32, 0.0f32);
                for (i, a) in v.iter().enumerate() {
                    for b in &v[..i] {
                        assert!((a.y - b.y).abs() > 1.0 || (a.bottom() - b.bottom()).abs() > 1.0, "{n}: {a:?} {b:?}");
                        assert!((a.x - b.x).abs() > 1.0 || (a.right() - b.right()).abs() > 1.0, "{n}: {a:?} {b:?}");
                        if a.y < b.bottom() && b.y < a.bottom() {
                            high = high.max((a.cy() - b.cy()).abs() / a.h);
                        } else {
                            wide = wide.max((a.x - b.x).abs() / a.w);
                        }
                    }
                }
                assert!(high > 0.04 && (n < 3 || wide > 0.05), "{n}: {high} {wide}");
                let (lo, hi) = v.iter().fold((f32::MAX, 0.0f32), |m, r| (m.0.min(r.w), m.1.max(r.w)));
                assert!(lo / hi > 0.85);
            }
            let v = spread(&[full, full, Rect::new(500.0, 300.0, 640.0, 480.0)], area, 16.0, 0.86);
            assert!((v[2].w / v[0].w - 640.0 / 1920.0).abs() < 0.01);
        }

        #[test]
        fn windows_part_and_keep_their_places() {
            let area = Rect::new(14.0, 92.0, 1892.0, 896.0);
            let full = Rect::new(0.0, 32.0, 1920.0, 950.0);
            let r = Rect::new;
            let mut cases = vec![
                vec![r(300.0, 200.0, 1100.0, 700.0)],
                vec![r(100.0, 60.0, 1300.0, 850.0), r(600.0, 250.0, 1200.0, 700.0)],
                vec![full, r(400.0, 200.0, 900.0, 600.0)],
                vec![full; 2],
                vec![full; 6],
                vec![full; 13],
                // (partly off the screen, and one no larger than a dot)
                vec![r(-500.0, 900.0, 900.0, 600.0), r(1800.0, -200.0, 600.0, 400.0), r(5.0, 5.0, 2.0, 2.0)],
            ];
            // (some heap of windows, always the same)
            let mut n = 7u32;
            let mut any = |lo: f32, hi: f32| {
                n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                lo + (n >> 16) as f32 / 65_535.0 * (hi - lo)
            };
            for many in [3, 5, 9, 16, 30] {
                cases.push(
                    (0..many)
                        .map(|_| r(any(-100.0, 1200.0), any(0.0, 600.0), any(300.0, 1500.0), any(200.0, 950.0)))
                        .collect(),
                );
            }
            for from in cases {
                let to = spread(&from, area, 16.0, 0.86);
                assert_eq!(to.len(), from.len());
                for (i, (a, f)) in to.iter().zip(&from).enumerate() {
                    assert!(a.x >= area.x - 0.6 && a.right() <= area.right() + 0.6, "{a:?}");
                    assert!(a.y >= area.y - 0.6 && a.bottom() <= area.bottom() + 0.6, "{a:?}");
                    assert!((a.w / a.h - f.w / f.h).abs() < 0.02 && a.w <= f.w * 0.861);
                    for b in &to[..i] {
                        let apart = a.right() <= b.x + 0.6
                            || b.right() <= a.x + 0.6
                            || a.bottom() <= b.y + 0.6
                            || b.bottom() <= a.y + 0.6;
                        assert!(apart, "{a:?} over {b:?}");
                    }
                }
            }
            // one alone hardly moves; the left one stays left, the upper one no lower
            let one = spread(&[r(300.0, 200.0, 1100.0, 700.0)], area, 16.0, 0.86)[0];
            assert!((one.cx() - 850.0).abs() < 1.0 && (one.w - 946.0).abs() < 1.0);
            let two = spread(&[r(100.0, 60.0, 1300.0, 850.0), r(600.0, 250.0, 1200.0, 700.0)], area, 16.0, 0.86);
            assert!(two[0].cx() < two[1].cx() && two[0].cy() <= two[1].cy());
        }

        #[test]
        fn it_follows_the_hand_and_a_flick_goes_all_the_way() {
            use super::super::{FLICK, HAND};
            assert_eq!((hand(0.0, 0.0), hand(0.0, HAND), hand(0.0, 9.0)), (0.0, 1.0, 1.0));
            assert!((hand(0.0, HAND * 0.5) - 0.5).abs() < 1e-5 && (hand(1.0, -HAND * 0.25) - 0.75).abs() < 1e-5);
            // a small quick flick either way; slowly: by where it is
            assert!(opens(0.05, FLICK * 2.0, false) && !opens(0.95, -FLICK * 2.0, true));
            // (a third of the way there is enough, a third of the way back too)
            assert!(
                opens(0.4, 0.0, false) && !opens(0.2, 0.0, false) && !opens(0.6, 0.0, true) && opens(0.8, 0.0, true)
            );
            // (a slow flick)
            assert!(opens(0.2, FLICK * 0.7, false) && !opens(0.8, -FLICK * 0.7, true));
        }

        /// p618: the words on the desktops' bar can be read on any picture, in light and in dark.
        #[test]
        fn the_bar_is_light_or_dark_as_windows_is() {
            let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
            for lit in [true, false] {
                for i in 0..=20 {
                    let l = i as f32 / 20.0;
                    let (c, dark) = tint(lit, l);
                    assert_eq!(dark, lit);
                    let bar = l + (c.r - l) * c.a;
                    let word = if dark { 0.0 } else { 1.0 };
                    let (a, b) = (lin(bar).max(lin(word)), lin(bar).min(lin(word)));
                    assert!((a + 0.05) / (b + 0.05) >= 4.5, "{lit} on {l}: {bar} {word}");
                }
            }
            // p635: (Apple's own over any picture that is not very dark)
            assert!([0.2, 0.5, 0.8].iter().all(|l| (tint(true, *l).0.a - 0.42).abs() < 1e-3));
        }
    }
}

use logic::*;

/// One window.
struct Item {
    win: Win,
    /// Where the window really is, and where it goes (dips, from the screen's corner).
    from: Rect,
    to: Rect,
    /// Its place now (it glides to `to` when the others make room).
    at: Fly,
    /// Its live picture, the part of it that is the window (without its invisible border), and the one in its desktop's small
    /// picture. None: minimised, or Windows gives none (then a card with its icon stands there).
    live: Option<Live>,
    src: Px,
    whole: (i32, i32),
    small: Option<Live>,
    /// The ring and the name under the pointer, a press on it, 0..1.
    hov: Glide,
    push: Glide,
    /// p612: it is one of those shown (`on`), and how much of it shows.
    on: bool,
    show: Glide,
    /// It was told to close then; it stays, dimmed, until it is really gone.
    closing: Option<Instant>,
}

impl Item {
    /// Its live picture begins (one that is minimised has none).
    fn film(&mut self, onto: HWND) {
        if !self.on {
            return;
        }
        self.live = Live::new(onto, self.win.hwnd);
        if let Some(l) = self.live.as_ref() {
            self.src = l.part(self.whole, self.src);
        }
    }
}

/// p612: a place on its way to another one, with its speed kept when it is sent elsewhere half way.
struct Fly([Glide; 4]);

impl Fly {
    fn at(r: Rect) -> Self {
        Self([Glide::at(r.x), Glide::at(r.y), Glide::at(r.w), Glide::at(r.h)])
    }

    fn rect(&self) -> Rect {
        let [x, y, w, h] = &self.0;
        Rect::new(x.x, y.x, w.x, h.x)
    }

    fn step(&mut self, to: Rect, dt: f32) -> bool {
        let mut busy = false;
        for (g, to) in self.0.iter_mut().zip([to.x, to.y, to.w, to.h]) {
            busy |= g.x != to && g.step(to, dt, MOVE_W, 0.1);
        }
        busy
    }
}

/// What the pointer can press.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Tile(isize),
    Cross(isize),
    /// One of the desktops, the cross that closes it, the plus, and the rest of the bar.
    Space(usize),
    SpaceCross(usize),
    Plus,
    Bar,
}

/// A window on another desktop: its place there (shares of the screen) and its live picture.
struct Away {
    space: usize,
    at: Rect,
    src: Px,
    live: Option<Live>,
}

/// Windows is changing desktops, unseen behind this window.
enum Trip {
    /// To this one, and then this is gone (`there`: since when Windows says it is there).
    Go { to: usize, since: Instant, there: Option<Instant> },
    /// Adding one: Windows goes to the new one, and back to where it was (`home`, of so many before).
    Add { home: usize, before: usize, since: Instant, back: bool },
    /// p618: closing one (`id`): Windows goes there, closes it, and goes back to where it was (`home`, its place then).
    Close { id: [u8; 16], home: usize, before: usize, since: Instant, step: Shut },
}

#[derive(Clone, Copy, PartialEq)]
enum Shut {
    Going,
    Closing,
    Back,
}

/// The programs' icons and the windows of the other desktops, looked up on threads of their own.
type IconSlot = Arc<Mutex<Vec<(String, Option<ImageData>)>>>;
type AwaySlot = Arc<Mutex<Option<Vec<spaces::Far>>>>;

pub struct Mission {
    /// The top window (it takes the mouse and the keys), the one with the live pictures, and the lowest with the desktop.
    hwnd: HWND,
    glass: HWND,
    under: HWND,
    host: Host,
    ground: Host,
    res: Res,
    ui_scale: f32,
    /// What stands in front: the notch and the dock (with its top edge in pixels).
    notch: HWND,
    dock: Option<(HWND, i32)>,
    open: bool,
    visible: bool,
    scale: f32,
    win_px: (i32, i32, i32, i32),
    mon: HMONITOR,
    /// The screen in dips.
    size: (f32, f32),
    /// 0 = windows where they are, 1 = parted.
    anim: Glide,
    /// All of it: 1, and 0 when it fades away over another desktop.
    veil: Glide,
    /// The bar: 0 only the names, 1 with the pictures. (Once it is large it stays so till all closes, as on a Mac.)
    bar: Glide,
    bar_up: bool,
    /// p617: the fingers on the touchpad hold it there (0..1), and where it was when they came.
    hand: Option<f32>,
    base: f32,
    /// It was asked for and waits for the desktop picture (since then); `true`: it opens all the way when that is there.
    want: Option<(Instant, bool)>,
    paper: Option<Paper>,
    slot: paper::Slot,
    fetching: bool,
    spaces: Vec<Space>,
    now: usize,
    names: Vec<f32>,
    lit: Vec<Glide>,
    /// p618: the desktop that is being closed, and how much of it still shows; how far each one was from its place when one
    /// came or went (dips), and how much of that is left.
    leaving: Option<usize>,
    leave: Glide,
    slid: Vec<f32>,
    slide: Glide,
    /// Windows itself is light (else dark): so is the desktops' bar.
    bright: bool,
    /// How far the next desktop looks in from the right edge (0..1); p635: `came`: the last one has just come that way.
    plus: Glide,
    came: bool,
    away: Vec<Away>,
    away_slot: AwaySlot,
    trip: Option<Trip>,
    /// The window that was picked (it flies back in front of the others).
    front: Option<isize>,
    /// What the button went down on, and the cross under the pointer.
    press: Option<Part>,
    hot: Option<isize>,
    /// Where the pointer lay when it opened.
    rest: Rest,
    /// Windows' animations are off: it fades instead of flying.
    still: bool,
    items: Vec<Item>,
    sel: usize,
    /// The keys chose the window that is lit (else only the pointer lights one).
    keyed: bool,
    mouse: (f32, f32),
    icons: HashMap<String, Option<ImageData>>,
    icon_slot: IconSlot,
    cancel: Arc<AtomicBool>,
    /// p612: the letters typed, and how much of their capsule shows.
    typed: String,
    ask: Glide,
    timer_on: bool,
    tracking: bool,
    last_tick: Instant,
    /// The lowest window has to be drawn again.
    stale: bool,
}

impl Mission {
    pub fn new(gfx: &Gfx, compositor: Compositor) -> windows::core::Result<Self> {
        let (hwnd, glass, under) = create_windows()?;
        let host = Host::new_shared(hwnd, gfx, 64, 64, compositor.clone())?;
        let ground = Host::new_shared(under, gfx, 64, 64, compositor)?;
        let res = Res::new(gfx)?;
        Ok(Self {
            hwnd,
            glass,
            under,
            host,
            ground,
            res,
            ui_scale: 1.0,
            notch: HWND::default(),
            dock: None,
            open: false,
            visible: false,
            scale: 1.0,
            win_px: (0, 0, 0, 0),
            mon: HMONITOR::default(),
            size: (0.0, 0.0),
            anim: Glide::at(0.0),
            veil: Glide::at(1.0),
            bar: Glide::at(0.0),
            bar_up: false,
            hand: None,
            base: 0.0,
            want: None,
            paper: None,
            slot: Arc::new(Mutex::new(None)),
            fetching: false,
            spaces: Vec::new(),
            now: 0,
            names: Vec::new(),
            lit: Vec::new(),
            leaving: None,
            leave: Glide::at(1.0),
            slid: Vec::new(),
            slide: Glide::at(0.0),
            bright: true,
            plus: Glide::at(0.0),
            came: false,
            away: Vec::new(),
            away_slot: Arc::new(Mutex::new(None)),
            trip: None,
            front: None,
            press: None,
            hot: None,
            rest: Rest::default(),
            still: false,
            items: Vec::new(),
            sel: 0,
            keyed: false,
            mouse: (-1.0, -1.0),
            icons: HashMap::new(),
            icon_slot: Arc::new(Mutex::new(Vec::new())),
            cancel: Arc::new(AtomicBool::new(false)),
            typed: String::new(),
            ask: Glide::at(0.0),
            timer_on: false,
            tracking: false,
            last_tick: Instant::now(),
            stale: true,
        })
    }

    pub fn recover(&mut self, gfx: &Gfx) {
        let _ = self.host.set_rendering_device(gfx);
        let _ = self.ground.set_rendering_device(gfx);
        if let Ok(r) = Res::new(gfx) {
            self.res = r;
        }
        self.stale = true;
        self.draw(gfx);
    }

    /// What stands in front of it: the notch, and the dock with its top edge (pixels) while that is seen.
    pub fn stand(&mut self, notch: HWND, dock: Option<(HWND, i32)>, ui_scale: f32) {
        self.notch = notch;
        self.ui_scale = ui_scale;
        if !self.visible {
            self.dock = dock;
        }
    }

    /// It is seen, or about to be.
    pub fn busy(&self) -> bool {
        self.visible || self.want.is_some()
    }

    pub fn toggle(&mut self, gfx: &Gfx) {
        if self.open {
            self.hide();
        } else if self.trip.is_none() {
            self.wanted(gfx, true);
        }
    }

    /// p617: three fingers went so far up the touchpad (down: less than 0). `gone`: they were lifted, going that fast.
    pub fn swipe(&mut self, gfx: &Gfx, up: f32, gone: Option<f32>) {
        if self.trip.is_some() {
            return;
        }
        if self.hand.is_none() {
            if let Some(v) = gone {
                // p618: a flick so quick that nothing of it was seen on the way: it goes all the way by itself
                if self.open && !opens(1.0, v, true) {
                    self.hide();
                } else if !self.open && up > 0.0 && opens(hand(0.0, up), v, false) {
                    self.wanted(gfx, true);
                }
                return;
            }
            // (up with everything open: nothing to do)
            if (self.open && up >= 0.0) || (!self.open && up <= 0.0) {
                return;
            }
            // (from where it is: it can be caught half way)
            self.base = if self.visible { self.anim.x - up / HAND } else { 0.0 };
            if !self.visible {
                self.wanted(gfx, false);
            }
        }
        let at = hand(self.base, up);
        self.hand = Some(at);
        match gone {
            Some(v) => self.let_go(at, v),
            None => unsafe {
                // (a touchpad reports for as long as something lies on it)
                SetTimer(Some(self.hwnd), T_HAND, HAND_GONE, None);
            },
        }
        self.kick();
    }

    /// The fingers were lifted: it goes on from `at` to one end or the other, never anywhere between.
    fn let_go(&mut self, at: f32, v: f32) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_HAND);
        }
        self.hand = None;
        let open = opens(at, v, self.base > 0.5);
        if let Some(w) = self.want.as_mut() {
            // (lifted before the desktop picture was there)
            if open {
                w.1 = true;
            } else {
                self.want = None;
            }
            return;
        }
        self.anim.push((v / HAND).clamp(-6.0, 6.0));
        if open {
            self.settle();
        } else {
            self.open = true;
            self.hide();
        }
    }

    /// It is to open: at once when the desktop picture is there, else as soon as it is. `whole`: all the way, not only as far
    /// as the fingers go.
    fn wanted(&mut self, gfx: &Gfx, whole: bool) {
        if self.visible {
            // (still flying back from last time: it turns round)
            if whole {
                self.settle();
                self.kick();
            }
            return;
        }
        if self.want.is_some() {
            return;
        }
        let Some(screen) = self.place() else { return };
        self.take_paper();
        let have = self.paper.as_ref().is_some_and(|p| p.screen == self.win_px);
        self.want = Some((Instant::now(), whole));
        if have {
            self.begin(gfx);
            return;
        }
        if !self.fetching {
            self.fetching = true;
            paper::fetch(screen, self.slot.clone(), self.hwnd.0 as isize, WM_SHOT);
        }
        unsafe {
            SetTimer(Some(self.hwnd), T_PAPER, 260, None);
        }
    }

    fn take_paper(&mut self) {
        let Some(p) = self.slot.lock().ok().and_then(|mut s| s.take()) else { return };
        self.fetching = false;
        self.drop_paper();
        self.paper = Some(p);
        self.stale = true;
    }

    /// The desktop picture goes, its copies on the graphics card too.
    fn drop_paper(&mut self) {
        if let Some(p) = self.paper.take() {
            for i in [&p.full, &p.mini, &p.soft] {
                self.res.forget(i.id);
            }
        }
    }

    /// Put the windows over the screen the pointer is on. Returns the screen in pixels.
    fn place(&mut self) -> Option<RECT> {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(self.mon, &mut mi).as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(self.mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let scale = dx as f32 / 96.0 * self.ui_scale;
            let m = mi.rcMonitor;
            let (wpx, hpx) = (m.right - m.left, m.bottom - m.top);
            if wpx < 300 || hpx < 300 {
                return None;
            }
            self.scale = scale;
            self.size = (wpx as f32 / scale, hpx as f32 / scale);
            self.win_px = (m.left, m.top, wpx, hpx);
            let _ = self.host.resize(wpx, hpx);
            let _ = self.ground.resize(wpx, hpx);
            // the dock in front, then the notch, then these three (and the menu bar behind them)
            let stay = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let top = |h: HWND| GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let mut after = HWND_TOPMOST;
            if IsWindowVisible(self.notch).as_bool() && top(self.notch) {
                let _ = SetWindowPos(self.notch, Some(HWND_TOPMOST), 0, 0, 0, 0, stay);
                after = self.notch;
            }
            if let Some((d, _)) = self.dock {
                let _ = SetWindowPos(d, Some(HWND_TOPMOST), 0, 0, 0, 0, stay);
                if after == HWND_TOPMOST {
                    after = d;
                }
            }
            for h in [self.hwnd, self.glass, self.under] {
                let _ = SetWindowPos(h, Some(after), m.left, m.top, wpx, hpx, SWP_NOACTIVATE);
                after = h;
            }
            Some(m)
        }
    }

    /// p635: how many dips a Mac's point is here.
    fn pt(&self) -> f32 {
        PT.min(self.size.1 * BAR_MOST / BAR_HIGH)
    }

    /// The height of the bar (dips), small and large.
    fn bars(&self) -> (f32, f32) {
        (BAR_LOW * self.pt(), BAR_HIGH * self.pt())
    }

    /// Where the windows may go.
    fn area(&self) -> Rect {
        let (sw, sh) = self.size;
        let floor = match self.dock {
            Some((_, y)) if y > self.win_px.1 + self.win_px.3 / 2 && y < self.win_px.1 + self.win_px.3 => {
                (y - self.win_px.1) as f32 / self.scale - 10.0
            }
            _ => sh - 22.0,
        };
        let top = self.bars().0 + GAP;
        Rect::new(SIDE, top, sw - 2.0 * SIDE, (floor - top).max(80.0))
    }

    /// The windows of the desktop that is shown, on this screen (the one in front first), without their live pictures.
    fn gather(&self) -> Vec<Item> {
        let (ox, oy) = (self.win_px.0, self.win_px.1);
        let scale = self.scale;
        let (sw, sh) = self.size;
        let mut items: Vec<Item> = Vec::new();
        for win in crate::switcher::list_with(true) {
            let h = HWND(win.hwnd as *mut _);
            // (the windows on another screen stay as they are: nothing covers them there)
            if !win.minimized && unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) } != self.mon {
                continue;
            }
            let mid = Rect::centered(sw * 0.5, sh * 0.5, ASSUMED.0 * 0.4, ASSUMED.1 * 0.4);
            let mut whole_px = RECT::default();
            let frame = if win.minimized { None } else { spaces::frame_of(h) };
            let _ = unsafe { GetWindowRect(h, &mut whole_px) };
            let (from, src) = match frame {
                Some(f) => (
                    Rect::new(
                        (f.left - ox) as f32 / scale,
                        (f.top - oy) as f32 / scale,
                        (f.right - f.left) as f32 / scale,
                        (f.bottom - f.top) as f32 / scale,
                    ),
                    Px {
                        l: f.left - whole_px.left,
                        t: f.top - whole_px.top,
                        r: f.right - whole_px.left,
                        b: f.bottom - whole_px.top,
                    },
                ),
                None => (mid, Px::default()),
            };
            let on = frame.is_some();
            items.push(Item {
                win,
                from,
                to: from,
                at: Fly::at(from),
                live: None,
                src,
                whole: (whole_px.right - whole_px.left, whole_px.bottom - whole_px.top),
                small: None,
                hov: Glide::at(0.0),
                push: Glide::at(0.0),
                on,
                show: Glide::at(if on { 1.0 } else { 0.0 }),
                closing: None,
            });
        }
        items
    }

    /// p618: a desktop was closed and its windows are here now: they come to the others, which make room.
    fn regather(&mut self) {
        let mut items = self.gather();
        let mut had = std::mem::take(&mut self.items);
        for it in items.iter_mut().rev() {
            if let Some(i) = had.iter().position(|o| o.win.hwnd == it.win.hwnd) {
                let old = had.swap_remove(i);
                let new = std::mem::replace(it, old);
                (it.win, it.from) = (new.win, new.from);
            } else {
                it.show = Glide::at(0.0);
                it.film(self.glass);
            }
        }
        self.items = items;
        (self.hot, self.press) = (None, None);
        self.arrange();
    }

    /// It begins: the windows as they lie are lifted into this window's pictures, and part.
    fn begin(&mut self, gfx: &Gfx) {
        let Some((_, whole)) = self.want.take() else { return };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_PAPER);
        }
        let mut items = self.gather();
        // (the live pictures: the window in front is made last, so it lies in front here too)
        for it in items.iter_mut().rev() {
            it.film(self.glass);
        }
        self.items = items;
        self.typed.clear();
        self.ask = Glide::at(0.0);
        self.away.clear();
        (self.spaces, self.now) = spaces::list();
        self.names.clear();
        self.lit = vec![Glide::at(0.0); self.spaces.len()];
        self.leaving = None;
        self.leave = Glide::at(1.0);
        self.slide = Glide::at(0.0);
        self.bright = crate::winset::system_light();
        self.plus = Glide::at(0.0);
        self.came = false;
        if self.icons.len() > 96 {
            self.icons.clear();
        }
        self.sel = 0;
        self.keyed = false;
        self.mouse = (-1.0, -1.0);
        self.front = None;
        self.press = None;
        self.hot = None;
        self.trip = None;
        self.bar_up = false;
        self.bar = Glide::at(0.0);
        self.veil = Glide::at(1.0);
        self.anim = Glide::at(0.0);
        self.rest = Rest::here();
        self.still = crate::quick::still();
        self.visible = true;
        self.stale = true;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.arrange();
        for it in self.items.iter_mut() {
            it.at = Fly::at(it.to);
        }
        self.ask_icons();
        self.ask_away();
        // (all of it is ready before it shows, so what was in it last time is never seen)
        self.lay();
        self.draw(gfx);
        COVERS.store(true, Ordering::Relaxed);
        unsafe {
            for h in [self.under, self.glass, self.hwnd] {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            }
        }
        crate::roundscreen::raise();
        if whole {
            self.settle();
        }
        self.kick();
    }

    /// It stays open: it goes all the way and takes the keys.
    fn settle(&mut self) {
        self.open = true;
        self.front = None;
        self.focus();
    }

    fn focus(&self) {
        unsafe {
            if !SetForegroundWindow(self.hwnd).as_bool() || GetForegroundWindow() != self.hwnd {
                // Windows only lets the window in front take the focus: a harmless key tap unlocks it
                let inputs = [key_input(VK_MENU, false), key_input(VK_MENU, true)];
                SendInput(&inputs, size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(self.hwnd);
            }
            let _ = SetFocus(Some(self.hwnd));
        }
        // (p623: the screen's round corners lie over it)
        crate::roundscreen::raise();
    }

    /// p612: the icons not known yet are looked up on a thread of their own (they used to be looked up between two frames).
    /// p617: only for windows without a live picture.
    fn ask_icons(&mut self) {
        let mut todo: Vec<(String, String)> = Vec::new();
        for i in self.items.iter().filter(|i| i.live.is_none()) {
            let exe = &i.win.exe;
            if !exe.is_empty() && !self.icons.contains_key(exe) && todo.iter().all(|t| t.0 != *exe) {
                todo.push((exe.clone(), i.win.app()));
            }
        }
        if todo.is_empty() {
            return;
        }
        let (slot, cancel, hwnd) = (self.icon_slot.clone(), self.cancel.clone(), self.hwnd.0 as isize);
        let _ = std::thread::Builder::new().name("mission-icons".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                );
            }
            for (exe, name) in todo {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let img = std::panic::catch_unwind(|| crate::dock::icon_for_path(&exe, &name)).ok().flatten();
                if let Ok(mut g) = slot.lock() {
                    g.push((exe, img));
                }
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_SHOT, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    /// p617: what is open on the other desktops (asked on a thread of its own).
    fn ask_away(&mut self) {
        if self.spaces.len() < 2 {
            return;
        }
        let (slot, cancel, hwnd) = (self.away_slot.clone(), self.cancel.clone(), self.hwnd.0 as isize);
        let (list, now) = (self.spaces.clone(), self.now);
        let _ = std::thread::Builder::new().name("mission-desktops".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                );
            }
            let far = spaces::far(&list, now);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut s) = slot.lock() {
                *s = Some(far);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_SHOT, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Start closing: the windows glide back, then `finish_hide` puts it away.
    pub fn hide(&mut self) {
        self.want = None;
        self.hand = None;
        if !self.open || self.trip.is_some() {
            return;
        }
        self.open = false;
        self.press = None;
        self.cancel.store(true, Ordering::Relaxed);
        // (windows that were typed away come back on the way)
        self.typed.clear();
        for it in self.items.iter_mut() {
            it.on = !it.win.minimized;
        }
        self.kick();
    }

    fn finish_hide(&mut self) {
        self.visible = false;
        self.open = false;
        self.tracking = false;
        self.trip = None;
        self.hand = None;
        COVERS.store(false, Ordering::Relaxed);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_WAIT);
            let _ = KillTimer(Some(self.hwnd), T_HAND);
            crate::pacer::rest(self.hwnd);
            for h in [self.hwnd, self.glass, self.under] {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
        self.items = Vec::new();
        self.away = Vec::new();
        self.typed.clear();
        self.drop_paper();
        self.timer_on = false;
    }

    fn kick(&mut self) {
        if self.timer_on || !self.visible {
            return;
        }
        self.timer_on = true;
        self.last_tick = Instant::now();
        crate::pacer::beat(self.hwnd);
    }

    /// One step of the animation. True while something still moves.
    fn tick(&mut self) -> bool {
        let now = crate::pacer::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.05);
        self.last_tick = now;
        let goal = match self.hand {
            Some(at) => at,
            None if self.open || self.trip.is_some() => 1.0,
            None => 0.0,
        };
        let pace = if self.hand.is_some() {
            HAND_W
        } else if goal > 0.5 {
            OPEN_W
        } else {
            CLOSE_W
        };
        // it goes on from where it is, as fast as it was going: closing it while it opens never jumps, nothing goes too far
        let was = (self.anim.x, self.veil.x, self.bar.x);
        let mut busy = self.anim.x != goal && self.anim.step(goal, dt, pace, 0.0015);
        self.anim.within(0.0, 1.0);
        let still = self.still;
        // (Windows' animations off: at once, but what fades in or out fades)
        let glide = |g: &mut Glide, to: f32, w: f32| {
            if g.x == to {
                return false;
            }
            if still {
                *g = Glide::at(to);
                return true;
            }
            g.step(to, dt, w, 0.004)
        };
        let unit = |on: bool| if on { 1.0 } else { 0.0 };
        let gone =
            matches!(self.trip, Some(Trip::Go { there: Some(t), .. }) if t.elapsed().as_secs_f32() >= SLIDE_SECS);
        busy |= self.veil.x != unit(!gone) && self.veil.step(unit(!gone), dt, CLOSE_W, 0.004);
        busy |= glide(&mut self.bar, unit(self.bar_up), BAR_W);
        let m = self.mouse;
        let part = self.part_at(m.0, m.1);
        let held = self.press.filter(|p| part == Some(*p));
        let live = self.open && self.trip.is_none();
        for (i, g) in self.lit.iter_mut().enumerate() {
            let on = live && matches!(part, Some(Part::Space(p) | Part::SpaceCross(p)) if p == i);
            let moved = glide(g, unit(on), if on { LIT_W } else { OUT_W });
            self.stale |= moved;
            busy |= moved;
        }
        let moved = glide(&mut self.leave, unit(self.leaving.is_none()), CLOSE_W) | glide(&mut self.slide, 0.0, MOVE_W);
        self.stale |= moved;
        busy |= moved;
        // p635: the next desktop looks in as the pointer comes near the plus (not again right after it has come, till the pointer
        // has been away)
        let at_bar = matches!(part, Some(Part::Bar | Part::Plus | Part::Space(_) | Part::SpaceCross(_)));
        let near = if at_bar { peeks((self.size.0 - m.0) / self.pt(), PEEK.1, PEEK.2) } else { 0.0 };
        self.came &= near > 0.0;
        let near = if live && self.bar_up && !self.came { near } else { 0.0 };
        let moved = glide(&mut self.plus, near, BAR_W * 1.6);
        self.stale |= moved;
        busy |= moved;
        for (i, it) in self.items.iter_mut().enumerate() {
            let h = it.win.hwnd;
            let under = matches!(part, Some(Part::Tile(p) | Part::Cross(p)) if p == h);
            let on = live && it.on && (under || (self.keyed && i == self.sel));
            busy |= glide(&mut it.hov, unit(on), HOV_W);
            let down = held == Some(Part::Tile(h));
            busy |= glide(&mut it.push, unit(down), if down { LIT_W } else { OUT_W });
            let seen = it.show.x;
            busy |= glide(&mut it.show, unit(it.on), if it.on { OPEN_W } else { CLOSE_W });
            // the others glide into the room a closed window leaves
            let moved = if still {
                it.at = Fly::at(it.to);
                false
            } else {
                it.at.step(it.to, dt)
            };
            self.stale |= moved || seen != it.show.x;
            busy |= moved;
        }
        busy |=
            glide(&mut self.ask, unit(!self.typed.is_empty()), if self.typed.is_empty() { CLOSE_W } else { OPEN_W });
        self.stale |= was != (self.anim.x, self.veil.x, self.bar.x);
        busy
    }

    /// What arrived from the threads.
    fn take_found(&mut self) {
        if let Ok(mut s) = self.icon_slot.lock() {
            if !s.is_empty() {
                self.icons.extend(std::mem::take(&mut *s));
                self.stale = true;
            }
        }
        let far = self.away_slot.lock().ok().and_then(|mut s| s.take());
        if let Some(far) = far {
            let (ox, oy, wpx, hpx) = self.win_px;
            let mut away = Vec::new();
            for f in far {
                let mut all = RECT::default();
                let _ = unsafe { GetWindowRect(HWND(f.hwnd as *mut _), &mut all) };
                let at = Rect::new(
                    (f.at.left - ox) as f32 / wpx as f32,
                    (f.at.top - oy) as f32 / hpx as f32,
                    (f.at.right - f.at.left) as f32 / wpx as f32,
                    (f.at.bottom - f.at.top) as f32 / hpx as f32,
                );
                // (one on another screen is not in this one's picture)
                if at.right() <= 0.02 || at.x >= 0.98 || at.bottom() <= 0.02 || at.y >= 0.98 {
                    continue;
                }
                let src = Px {
                    l: f.at.left - all.left,
                    t: f.at.top - all.top,
                    r: f.at.right - all.left,
                    b: f.at.bottom - all.top,
                };
                let live = Live::new(self.glass, f.hwnd);
                let src = live.as_ref().map_or(src, |l| l.part((all.right - all.left, all.bottom - all.top), src));
                away.push(Away { space: f.space, at, src, live });
            }
            self.away = away;
            self.stale = true;
        }
    }

    // -- where things are -------------------------------------------------------------------------------------

    /// p617: with the bar grown large the windows give way (all of them, about the middle of their lowest edge): by how much.
    fn squeeze(&self) -> f32 {
        let area = self.area();
        let top = self.items.iter().filter(|i| i.on).map(|i| i.to.y).fold(f32::MAX, f32::min);
        let need = self.bars().1 + GAP;
        if top >= need || top >= area.bottom() - 1.0 {
            return 1.0;
        }
        ((area.bottom() - need) / (area.bottom() - top)).clamp(0.2, 1.0)
    }

    /// Where a window's place `r` is with the bar as it is now.
    fn eased(&self, r: Rect, k: f32) -> Rect {
        let k = lerp(1.0, k, self.bar.x.clamp(0.0, 1.0));
        let (cx, floor) = (self.size.0 * 0.5, self.area().bottom());
        Rect::new(cx + (r.x - cx) * k, floor + (r.y - floor) * k, r.w * k, r.h * k)
    }

    /// Where a window can be pressed.
    fn spot(&self, it: &Item) -> Rect {
        self.eased(it.to, self.squeeze())
    }

    /// How far the windows have parted, and how solid everything is.
    fn state(&self) -> (f32, f32) {
        let e = self.anim.x.clamp(0.0, 1.0);
        let veil = self.veil.x.clamp(0.0, 1.0);
        // (Windows' animations off: everything is in its place at once and fades)
        if self.still {
            (1.0, e * veil)
        } else {
            (e, veil)
        }
    }

    /// Where a window is drawn now, in whole pixels (as its live picture is), given in dips.
    fn drawn(&self, it: &Item, k: f32) -> Rect {
        let (e, _) = self.state();
        let shown = it.show.x.clamp(0.0, 1.0);
        let r = lerp_rect(it.from, self.eased(it.at.rect(), k), e);
        let grow = if self.still { 1.0 } else { lerp(0.94, 1.0, shown) };
        let r = Rect::centered(r.cx(), r.cy(), r.w * grow, r.h * grow);
        let s = self.scale;
        let p = live::px(Rect::new(r.x * s, r.y * s, r.w * s, r.h * s));
        Rect::new(p.l as f32 / s, p.t as f32 / s, (p.r - p.l) as f32 / s, (p.b - p.t) as f32 / s)
    }

    /// The small picture of a desktop in the large bar.
    fn mini(&self, i: usize) -> Rect {
        let (sw, sh) = self.size;
        let k = self.pt();
        let n = self.spaces.len().max(1) as f32;
        let gap = (MINI_GAP * k).min(sw * 0.3 / n);
        let h = MINI_H * k;
        let w = (h * sw / sh.max(1.0)).min((sw * 0.78 - gap * (n - 1.0)) / n);
        let h = w * sh / sw.max(1.0);
        let all = n * w + (n - 1.0) * gap;
        Rect::new((sw - all) * 0.5 + i as f32 * (w + gap), MINI_Y * k - h * 0.5, w, h)
    }

    /// The next desktop's picture with half of it past the right edge (the plus lies on it; large bar), and the plus's middle.
    fn plus_at(&self) -> (Rect, (f32, f32)) {
        let (k, sw) = (self.pt(), self.size.0);
        let h = MINI_H * k;
        let w = h * sw / self.size.1.max(1.0);
        let r = Rect::new(sw - PEEK.0 * k, MINI_Y * k - h * 0.5, w, h);
        let b = self.bar.x.clamp(0.0, 1.0);
        (r, (sw - PLUS.0 * k, lerp(PLUS.1, PLUS.2, b) * k))
    }

    /// p635: how solid the desktops' pictures are while the bar grows: they are soon there, and glide down with their names.
    fn mini_shown(&self) -> f32 {
        (self.bar.x * 1.3).clamp(0.0, 1.0)
    }

    /// The live pictures go where their windows are now.
    fn lay(&mut self) {
        let k = self.squeeze();
        let s = self.scale;
        let (e, veil) = self.state();
        let places: Vec<Rect> = self.items.iter().map(|it| self.drawn(it, k)).collect();
        for (it, r) in self.items.iter_mut().zip(places) {
            let dim = if it.closing.is_some() { 0.45 } else { 1.0 };
            let op = it.show.x.clamp(0.0, 1.0) * veil * dim;
            if let Some(l) = it.live.as_mut() {
                l.show(live::px(Rect::new(r.x * s, r.y * s, r.w * s, r.h * s)), it.src, op);
            }
        }
        // the small ones, once the bar grows
        let (b, solid) = (self.bar.x.clamp(0.0, 1.0), self.mini_shown());
        if b <= 0.01 && !self.bar_up {
            for l in self.items.iter_mut().filter_map(|i| i.small.as_mut()) {
                l.show(Px::default(), Px::default(), 0.0);
            }
            return;
        }
        let (sw, sh) = self.size;
        let minis: Vec<Rect> = (0..self.spaces.len()).map(|i| self.mini_now(i, e)).collect();
        let glass = self.glass;
        let (leaving, leave) = (self.leaving, self.leave.x.clamp(0.0, 1.0));
        let put = |l: &mut Live, at: Rect, src: Px, m: Rect, i: usize| {
            let veil = if leaving == Some(i) { veil * leave } else { veil };
            let to = Rect::new(m.x + at.x * m.w, m.y + at.y * m.h, at.w * m.w, at.h * m.h);
            let px = |r: Rect| Rect::new(r.x * s, r.y * s, r.w * s, r.h * s);
            match live::cut(px(to), src, px(m)) {
                Some((d, src)) => l.show(d, src, solid * veil),
                None => l.show(Px::default(), Px::default(), 0.0),
            }
        };
        let here = minis.get(self.now).copied();
        for it in self.items.iter_mut().rev().filter(|i| i.live.is_some()) {
            if it.small.is_none() {
                it.small = Live::new(glass, it.win.hwnd);
            }
            let at = Rect::new(it.from.x / sw, it.from.y / sh, it.from.w / sw, it.from.h / sh);
            if let (Some(l), Some(m)) = (it.small.as_mut(), here) {
                put(l, at, it.src, m, self.now);
            }
        }
        for a in self.away.iter_mut() {
            if let (Some(l), Some(m)) = (a.live.as_mut(), minis.get(a.space)) {
                put(l, a.at, a.src, *m, a.space);
            }
        }
    }

    /// The small picture of a desktop where it is now: it slides down out of the edge as the bar grows, and up with it.
    /// p618: one that is being closed shrinks a little as it goes; the others slide to their new places.
    fn mini_now(&self, i: usize, e: f32) -> Rect {
        let (_, high) = self.bars();
        let b = self.bar.x.clamp(0.0, 1.0);
        let aside = self.slid.get(i).copied().unwrap_or(0.0) * self.slide.x;
        // (p635: one piece with its name, which comes down from its place in the small bar)
        let up = (1.0 - b) * (NAME_Y.1 - NAME_Y.0) * self.pt();
        let r = self.mini(i).translate(aside, -up - (1.0 - e) * high * 1.1);
        let k = if self.leaving == Some(i) { lerp(0.88, 1.0, self.leave.x.clamp(0.0, 1.0)) } else { 1.0 };
        Rect::centered(r.cx(), r.cy(), r.w * k, r.h * k)
    }

    /// p618: the cross at the corner of a desktop's small picture.
    fn space_cross(m: Rect) -> Rect {
        Rect::centered(m.x + 2.0, m.y + 2.0, 26.0, 26.0)
    }

    fn at(&self, x: f32, y: f32) -> Option<usize> {
        self.items.iter().position(|i| i.on && self.spot(i).contains(x, y))
    }

    /// The cross of a window's corner: all of it can be pressed, the half outside the window too.
    fn cross(r: Rect) -> Rect {
        Rect::centered(r.x + 4.0, r.y + 4.0, 28.0, 28.0)
    }

    /// The cross under a point (every window has one at its corner, shown while the pointer is on the window).
    fn cross_at(&self, x: f32, y: f32) -> Option<usize> {
        self.items.iter().position(|i| i.on && i.closing.is_none() && Self::cross(self.spot(i)).contains(x, y))
    }

    fn part_at(&self, x: f32, y: f32) -> Option<Part> {
        if x < 0.0 {
            return None;
        }
        let id = |i: usize| self.items[i].win.hwnd;
        let (low, high) = self.bars();
        if y < lerp(low, high, self.bar.x.clamp(0.0, 1.0)) {
            // (p635: and all of the next desktop's picture, as far as it looks in)
            let edge = (2.0 * PLUS.0).max(PEEK.0 * self.plus.x.clamp(0.0, 1.0)) * self.pt();
            if x >= self.size.0 - edge {
                return Some(Part::Plus);
            }
            let on = |i: &usize| self.bar.x > 0.5 && self.mini(*i).expand(6.0).contains(x, y);
            // p618: (the last one cannot be closed)
            let n = if self.spaces.len() > 1 && self.bar.x > 0.5 { self.spaces.len() } else { 0 };
            if let Some(i) = (0..n).find(|i| Self::space_cross(self.mini(*i)).contains(x, y)) {
                return Some(Part::SpaceCross(i));
            }
            return Some((0..self.spaces.len()).find(on).map_or(Part::Bar, Part::Space));
        }
        self.cross_at(x, y).map(|i| Part::Cross(id(i))).or_else(|| self.at(x, y).map(|i| Part::Tile(id(i))))
    }

    // -- doing things -----------------------------------------------------------------------------------------

    fn pick(&mut self, i: usize) {
        let Some(it) = self.items.get_mut(i).filter(|it| it.on) else { return };
        let h = it.win.hwnd;
        self.front = Some(h);
        // (it flies back in front of the others: its picture is made anew, the newest lies in front)
        if it.live.is_some() {
            if let Some(mut l) = Live::new(self.glass, h) {
                if let Some(old) = it.live.as_ref() {
                    l.follow(old);
                }
                it.live = Some(l);
            }
        }
        self.hide();
        crate::sys::activate_window(h);
    }

    /// p617: go to another desktop: Windows slides there behind this one, then this one fades away over it.
    fn go(&mut self, to: usize) {
        if to == self.now {
            self.hide();
            return;
        }
        self.press = None;
        self.hot = None;
        self.trip = Some(Trip::Go { to, since: Instant::now(), there: None });
        spaces::go(to as i32 - self.now as i32);
        unsafe {
            SetTimer(Some(self.hwnd), T_WAIT, 60, None);
        }
        self.kick();
    }

    /// p617: one desktop more. (Windows goes to a new one by itself; it is sent back, all behind this window.)
    fn add_space(&mut self) {
        if self.trip.is_some() {
            return;
        }
        let before = self.spaces.len();
        self.trip = Some(Trip::Add { home: self.now, before, since: Instant::now(), back: false });
        spaces::add();
        unsafe {
            SetTimer(Some(self.hwnd), T_WAIT, 60, None);
        }
    }

    /// p618: close a desktop. Its windows are not closed: Windows takes them to the one beside it.
    fn close_space(&mut self, i: usize) {
        let (list, now) = spaces::list();
        // (only the very one that was pressed, and only if the desktops still are as they are seen here)
        let Some(id) = self.spaces.get(i).map(|s| s.id).filter(|_| list == self.spaces && now == self.now) else {
            return;
        };
        if self.trip.is_some() || list.len() < 2 {
            return;
        }
        let step = if i == now { Shut::Closing } else { Shut::Going };
        self.trip = Some(Trip::Close { id, home: now, before: list.len(), since: Instant::now(), step });
        (self.leaving, self.press, self.hot) = (Some(i), None, None);
        if i == now {
            spaces::close();
        } else {
            spaces::go(i as i32 - now as i32);
        }
        unsafe {
            SetTimer(Some(self.hwnd), T_WAIT, 60, None);
        }
        self.kick();
    }

    /// p618: Windows is done with adding or closing a desktop, and shows number `now` of `list`: so does the bar.
    fn settled(&mut self, list: Vec<Space>, now: usize) {
        let was: Vec<([u8; 16], f32)> =
            self.spaces.iter().enumerate().map(|(i, s)| (s.id, self.mini_now(i, 1.0).cx())).collect();
        let closed = self.leaving.take().filter(|_| list.len() < self.spaces.len());
        self.trip = None;
        self.spaces = list;
        self.now = now;
        self.names.clear();
        self.lit = vec![Glide::at(0.0); self.spaces.len()];
        self.leave = Glide::at(1.0);
        // (each one slides from where it was; p635: a new one from where it looked in at the edge)
        let from = self.plus_at().0.cx();
        let added = self.spaces.len() > was.len();
        if added {
            (self.came, self.plus) = (true, Glide::at(0.0));
        }
        self.slide = Glide::at(0.0);
        self.slid = (0..self.spaces.len())
            .map(|i| {
                let old = was.iter().find(|w| w.0 == self.spaces[i].id);
                old.map_or(if added { from } else { self.mini(i).cx() }, |w| w.1) - self.mini(i).cx()
            })
            .collect();
        self.slide = Glide::at(if self.still { 0.0 } else { 1.0 });
        self.bar_up = true;
        self.stale = true;
        if let Some(i) = closed {
            self.away.retain(|a| a.space != i);
            self.away.iter_mut().filter(|a| a.space > i).for_each(|a| a.space -= 1);
            let now = self.now;
            self.away.retain(|a| a.space != now);
            self.regather();
        }
        self.focus();
        self.ask_away();
    }

    /// Whether Windows has got where it was sent.
    fn watch_trip(&mut self) {
        let Some(trip) = self.trip.as_mut() else { return };
        match trip {
            Trip::Close { id, home, before, since, step } => {
                let (list, now) = spaces::list();
                let gone = since.elapsed().as_secs_f32();
                let late = gone > SLIDE_MOST * 1.5;
                let at = list.iter().position(|s| s.id == *id);
                match step {
                    // (it has to be that very one: Windows closes whichever is shown)
                    Shut::Going if at == Some(now) && gone > 0.12 => {
                        (*step, *since) = (Shut::Closing, Instant::now());
                        spaces::close();
                    }
                    Shut::Closing if list.len() < *before => {
                        // (it was before the one that is to be shown again: that one has moved up)
                        let left = self.leaving.is_some_and(|i| i < *home);
                        let own = self.leaving == Some(*home);
                        let to = if own { now } else { *home - usize::from(left) };
                        (*step, *since, *home) = (Shut::Back, Instant::now(), to);
                        spaces::go(to as i32 - now as i32);
                    }
                    Shut::Back if (now == *home && gone > SLIDE_SECS) || late => self.settled(list, now),
                    _ if late => {
                        // (Windows did not do it: everything is shown as it is)
                        let to = *home as i32 - now as i32;
                        if to != 0 && list.len() == *before {
                            spaces::go(to);
                        }
                        let home = (*home).min(list.len() - 1);
                        self.leaving = None;
                        self.settled(list, home);
                    }
                    _ => {}
                }
            }
            Trip::Go { to, since, there } => {
                if there.is_none() && (spaces::list().1 == *to || since.elapsed().as_secs_f32() > SLIDE_MOST) {
                    *there = Some(Instant::now());
                }
            }
            Trip::Add { home, before, since, back } => {
                let (list, now) = spaces::list();
                let late = since.elapsed().as_secs_f32() > SLIDE_MOST * 1.5;
                if !*back && list.len() > *before {
                    *back = true;
                    spaces::go(*home as i32 - now as i32);
                } else if late || (*back && now == *home && since.elapsed().as_secs_f32() > SLIDE_SECS) {
                    self.settled(list, now);
                }
            }
        }
        self.kick();
    }

    /// Ask a window to close, as its own cross would. Its picture stays, dimmed, until the window is really gone: it may
    /// want to know first whether to save.
    fn close_window(&mut self, i: usize) {
        let Some(it) = self.items.get_mut(i).filter(|it| it.on) else { return };
        if it.closing.is_some() {
            return;
        }
        it.closing = Some(Instant::now());
        self.stale = true;
        unsafe {
            let _ = PostMessageW(Some(HWND(it.win.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            SetTimer(Some(self.hwnd), T_WAIT, 60, None);
        }
        self.kick();
    }

    /// The windows that were told to close: gone ones leave; one that asks something (whether to save) comes to
    /// the front with its question. (p612: looked at 16 times a second by a timer; it used to draw every frame till then.)
    fn watch_closing(&mut self) {
        if self.trip.is_some() {
            self.watch_trip();
            return;
        }
        if !self.open || !self.items.iter().any(|i| i.closing.is_some()) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_WAIT);
            }
            return;
        }
        let mut again = false;
        let mut gone = Vec::new();
        let mut asks = None;
        for it in self.items.iter_mut() {
            let Some(since) = it.closing else { continue };
            let h = HWND(it.win.hwnd as *mut _);
            unsafe {
                if !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() {
                    gone.push(it.win.hwnd);
                    continue;
                }
                let box_ = GetLastActivePopup(h);
                if box_ != h && !box_.is_invalid() && IsWindowVisible(box_).as_bool() && !IsWindowEnabled(h).as_bool() {
                    asks = Some((it.win.hwnd, box_.0 as isize));
                }
            }
            if since.elapsed().as_secs_f32() > CLOSING_SECS {
                // (it is still there: drawn as the others again)
                it.closing = None;
                again = true;
            }
        }
        if again {
            self.stale = true;
            self.kick();
        }
        if let Some((win, question)) = asks {
            self.front = Some(win);
            self.hide();
            crate::sys::activate_window(question);
            return;
        }
        for h in gone {
            self.remove(h);
        }
    }

    /// A window is gone: the rest take the room.
    fn remove(&mut self, h: isize) {
        let Some(i) = self.items.iter().position(|i| i.win.hwnd == h) else { return };
        self.items.remove(i);
        self.hot = None;
        self.stale = true;
        if i < self.sel {
            self.sel -= 1;
        }
        self.arrange();
    }

    /// The windows that have what was typed (all that are open when nothing is) find their places.
    fn arrange(&mut self) {
        let typed = !self.typed.is_empty();
        for it in self.items.iter_mut() {
            // (p617: a minimised window waits in the dock, as on a Mac; typing finds it here too)
            it.on = if typed { found(&self.typed, &it.win.title, &it.win.app()) } else { !it.win.minimized };
        }
        let from: Vec<Rect> = self.items.iter().filter(|i| i.on).map(|i| i.from).collect();
        let spots = spread(&from, self.area(), GAP, MOST);
        for (it, to) in self.items.iter_mut().filter(|i| i.on).zip(spots) {
            it.to = to;
            if it.show.x <= 0.004 {
                // (one that was hidden comes where it belongs)
                it.at = Fly::at(it.to);
            }
        }
        self.sel = self.sel.min(self.items.len().saturating_sub(1));
        if !self.items.get(self.sel).is_some_and(|i| i.on) {
            self.sel = self.items.iter().position(|i| i.on).unwrap_or(0);
        }
        self.kick();
    }

    /// p612: a letter typed (or taken back: None).
    fn type_in(&mut self, c: Option<char>) {
        match c {
            Some(c) if self.typed.chars().count() < 40 => self.typed.push(c),
            Some(_) => return,
            None => {
                if self.typed.pop().is_none() {
                    return;
                }
            }
        }
        self.press = None;
        self.keyed = !self.typed.is_empty();
        self.arrange();
    }

    fn key(&mut self, vk: u16, held: bool) {
        // (only the windows that show are gone through)
        let seen: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].on).collect();
        let n = seen.len();
        // (p617: the first key lights the window that is in front, the next ones go on from it)
        let first = !self.keyed;
        let at = seen.iter().position(|&i| i == self.sel).unwrap_or(0);
        // the keyboard leads now: the window under a pointer that lies still is not lit up as well
        self.rest = Rest::here();
        self.mouse = (-1.0, -1.0);
        self.hot = None;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        const ESC: u16 = VK_ESCAPE.0;
        const ENTER: u16 = VK_RETURN.0;
        const RIGHT: u16 = VK_RIGHT.0;
        const LEFT: u16 = VK_LEFT.0;
        const TAB: u16 = VK_TAB.0;
        const UP: u16 = VK_UP.0;
        const DOWN: u16 = VK_DOWN.0;
        const DEL: u16 = VK_DELETE.0;
        const SPACE: u16 = VK_SPACE.0;
        const HOME: u16 = VK_HOME.0;
        const END: u16 = VK_END.0;
        const BACK: u16 = VK_BACK.0;
        if matches!(vk, RIGHT | LEFT | TAB | UP | DOWN | HOME | END) {
            self.keyed = true;
        }
        match vk {
            // (the letters go first, then all of it)
            ESC if held => {}
            ESC if !self.typed.is_empty() => {
                self.typed.clear();
                self.arrange();
            }
            ESC => self.hide(),
            BACK if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 => {
                self.typed.clear();
                self.arrange();
            }
            BACK => self.type_in(None),
            SPACE if !self.typed.is_empty() => {}
            ENTER | SPACE => {
                let i = self.sel;
                self.pick(i);
            }
            RIGHT | LEFT | TAB | DOWN | UP if n > 0 && first => self.sel = seen[at],
            TAB if n > 0 && shift => self.sel = seen[(at + n - 1) % n],
            HOME if n > 0 => self.sel = seen[0],
            END if n > 0 => self.sel = seen[n - 1],
            TAB if n > 0 => self.sel = seen[(at + 1) % n],
            RIGHT | LEFT | DOWN | UP if n > 0 => {
                // the window that way: the nearest one in that direction
                let cur = self.items[seen[at]].to;
                let (dx, dy) = match vk {
                    RIGHT => (1.0, 0.0),
                    LEFT => (-1.0, 0.0),
                    DOWN => (0.0, 1.0),
                    _ => (0.0, -1.0),
                };
                let way = |r: Rect| ((r.cx() - cur.cx()) * dx + (r.cy() - cur.cy()) * dy, r);
                let off = |r: Rect| ((r.cx() - cur.cx()) * dy).abs() + ((r.cy() - cur.cy()) * dx).abs();
                let best = seen
                    .iter()
                    .map(|&i| (i, way(self.items[i].to)))
                    .filter(|(_, (far, _))| *far > 8.0)
                    .min_by(|a, b| (a.1 .0 + off(a.1 .1) * 2.0).total_cmp(&(b.1 .0 + off(b.1 .1) * 2.0)))
                    .map(|(i, _)| i);
                if let Some(i) = best {
                    self.sel = i;
                }
            }
            // (a held key closes one window, not all of them)
            DEL if n > 0 && !held && self.keyed => {
                let i = self.sel;
                self.close_window(i);
            }
            _ => {}
        }
        self.kick();
    }

    pub fn handle(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let pos = |s: &Self| {
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            (x as f32 / s.scale.max(0.1), y as f32 / s.scale.max(0.1))
        };
        // (nothing is pressed while Windows changes desktops behind it)
        let live = self.open && self.trip.is_none();
        match msg {
            WM_ACTIVATE => {
                // it is a pop-up: clicking anywhere else puts it away
                if (wp.0 & 0xFFFF) == 0 && live {
                    self.hide();
                }
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_SHOT => {
                self.take_paper();
                if self.want.is_some() && self.paper.as_ref().is_some_and(|p| p.screen == self.win_px) {
                    self.begin(gfx);
                }
                if self.visible {
                    self.take_found();
                    self.kick();
                } else if self.want.is_none() {
                    // (it came when it was no longer wanted: nothing is kept)
                    self.drop_paper();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_PAPER => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_PAPER);
                }
                self.begin(gfx);
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_HAND => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_HAND);
                }
                if let Some(at) = self.hand {
                    self.let_go(at, 0.0);
                    self.kick();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_WAIT => {
                self.watch_closing();
                Some(LRESULT(0))
            }
            WM_CHAR if live => {
                let c = char::from_u32(wp.0 as u32).filter(|c| !c.is_control());
                if let Some(c) = c.filter(|c| *c != ' ' || !self.typed.is_empty()) {
                    self.type_in(Some(c));
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if live => {
                self.key(wp.0 as u16, (lp.0 >> 30) & 1 != 0);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if live => {
                if !self.tracking {
                    self.tracking = true;
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                }
                if self.rest.resting() {
                    return Some(LRESULT(0));
                }
                let (x, y) = pos(self);
                self.mouse = (x, y);
                self.keyed = false;
                let part = self.part_at(x, y);
                // the pointer has come to the bar: it grows, and stays so
                if matches!(part, Some(Part::Bar | Part::Plus | Part::Space(_) | Part::SpaceCross(_))) && !self.bar_up {
                    self.bar_up = true;
                }
                self.hot = None;
                if let Some(Part::Cross(h) | Part::Tile(h)) = part {
                    if let Some(i) = self.items.iter().position(|i| i.win.hwnd == h) {
                        self.sel = i;
                    }
                    self.hot = matches!(part, Some(Part::Cross(_))).then_some(h);
                }
                self.kick();
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                self.mouse = (-1.0, -1.0);
                self.hot = None;
                self.press = None;
                self.kick();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if live => {
                let (x, y) = pos(self);
                self.mouse = (x, y);
                self.press = self.part_at(x, y);
                self.stale |= self.press == Some(Part::Plus);
                self.kick();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if live => {
                let (x, y) = pos(self);
                let (press, part) = (self.press.take(), self.part_at(x, y));
                self.stale |= press == Some(Part::Plus);
                let find = |s: &Self, h: isize| s.items.iter().position(|i| i.win.hwnd == h);
                match part {
                    // (let go somewhere else than where the button went down: nothing happens)
                    _ if part != press => {}
                    Some(Part::Cross(h)) => {
                        if let Some(i) = find(self, h) {
                            self.close_window(i);
                        }
                    }
                    Some(Part::Tile(h)) => {
                        if let Some(i) = find(self, h) {
                            self.pick(i);
                        }
                    }
                    Some(Part::Space(i)) => self.go(i),
                    Some(Part::SpaceCross(i)) => self.close_space(i),
                    Some(Part::Plus) => self.add_space(),
                    Some(Part::Bar) => {}
                    None => self.hide(),
                }
                self.kick();
                Some(LRESULT(0))
            }
            WM_RBUTTONUP if live => {
                self.hide();
                Some(LRESULT(0))
            }
            crate::window::WM_APP_FRAME => {
                if !self.timer_on {
                    return Some(LRESULT(0));
                }
                let more = self.tick();
                // (all the way back, or faded away over the other desktop: whatever else still moves is not seen)
                let back = !self.open && self.hand.is_none() && self.trip.is_none() && self.anim.x == 0.0;
                if back || self.veil.x == 0.0 {
                    self.finish_hide();
                    return Some(LRESULT(0));
                }
                self.lay();
                self.draw(gfx);
                if !more {
                    crate::pacer::rest(self.hwnd);
                    self.timer_on = false;
                }
                crate::pacer::drawn(self.hwnd);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    // -- drawing ----------------------------------------------------------------------------------------------

    fn draw(&mut self, gfx: &Gfx) {
        if !self.visible || self.win_px.2 == 0 {
            return;
        }
        if self.stale {
            self.stale = false;
            match self.ground.begin_draw() {
                Ok((dc, _)) => {
                    self.draw_ground(gfx, dc);
                    if let Err(err) = self.ground.end_draw() {
                        crate::log!("mission: end_draw failed: {err}");
                    }
                }
                Err(err) => crate::log!("mission: begin_draw failed: {err}"),
            }
        }
        match self.host.begin_draw() {
            Ok((dc, _)) => {
                self.draw_over(gfx, dc);
                if let Err(err) = self.host.end_draw() {
                    crate::log!("mission: end_draw failed: {err}");
                }
            }
            Err(err) => crate::log!("mission: begin_draw failed: {err}"),
        }
        self.res.end_frame();
    }

    /// The lowest window: the desktop picture, the windows' shadows (and a card for a window without a live picture), the bar.
    fn draw_ground(&mut self, gfx: &Gfx, dc: windows::Win32::Graphics::Direct2D::ID2D1DeviceContext) {
        let k = self.squeeze();
        let (e, veil) = self.state();
        let b = self.bar.x.clamp(0.0, 1.0);
        let (low, high) = self.bars();
        let places: Vec<Rect> = self.items.iter().map(|it| self.drawn(it, k)).collect();
        let minis: Vec<Rect> = (0..self.spaces.len()).map(|i| self.mini_now(i, e)).collect();
        let (peek, plus) = self.plus_at();
        let lit: Vec<f32> = self.lit.iter().map(|g| g.x.clamp(0.0, 1.0)).collect();
        let looks_in = self.plus.x.clamp(0.0, 1.0);
        let plus_down = self.press == Some(Part::Plus);
        let (pt, solid) = (self.pt(), self.mini_shown());
        let scale = self.scale;
        let now = self.now;
        let (leaving, leave) = (self.leaving, self.leave.x.clamp(0.0, 1.0));
        let left = |i: usize| if leaving == Some(i) { leave } else { 1.0 };
        let Self { res, items, icons, size, paper, spaces, names, away, bright, .. } = &mut *self;
        let (sw, sh) = *size;
        let all = Rect::new(0.0, 0.0, sw, sh);
        let mut p = Painter::new(dc, gfx, res, scale, 0.0, 0.0);
        p.clear();
        p.alpha = veil;
        let blank = |a: f32| Color::rgba(0.07, 0.09, 0.13, a);
        // the desktop picture comes over the icons, the widgets and the menu bar
        match paper {
            Some(w) => p.image_window(&w.full, all, all, 0.0, e),
            None => p.fill_rect(all, blank(0.62 * e)),
        }
        // (and is there at once where the windows themselves lie: only their pictures are seen there)
        if e < 1.0 {
            for it in items.iter().filter(|i| i.live.is_some()) {
                let (x, y) = (it.from.x.max(0.0), it.from.y.max(0.0));
                let r = Rect::new(x, y, it.from.right().min(sw) - x, it.from.bottom().min(sh) - y);
                match paper {
                    Some(w) => p.image_window(&w.full, all, r, 0.0, 1.0),
                    None if r.w > 0.0 && r.h > 0.0 => p.fill_rect(r, blank(1.0)),
                    None => {}
                }
            }
        }
        for (i, (it, r)) in items.iter().zip(&places).enumerate().rev() {
            let shown = it.show.x.clamp(0.0, 1.0);
            if shown <= 0.004 {
                continue;
            }
            p.alpha = veil * shown;
            let (dark, soft, down) = shade_of(i);
            p.shadow_soft(r.translate(0.0, down * pt), 8.0, soft * pt, dark);
            if it.live.is_none() {
                p.fill_rounded(*r, tile_r(it, r, pt), Color::rgba(0.13, 0.14, 0.17, 1.0));
                if let Some(Some(ic)) = icons.get(&it.win.exe) {
                    let s = (r.w.min(r.h) * 0.4).clamp(24.0, 96.0);
                    p.image(ic, Rect::centered(r.cx(), r.cy(), s, s), 0.0, 1.0);
                }
            }
        }
        // the bar: the picture behind it blurred (p618: white over it and dark words when Windows is light, dark with light words
        // when Windows is dark). p635: a fine dark line at its foot and only a breath of shadow under that, as on a Mac
        let h = lerp(low, high, b);
        let bar = Rect::new(0.0, -(1.0 - e) * (h + 12.0), sw, h);
        let (over, light) = tint(*bright, paper.as_ref().map_or(if *bright { 0.9 } else { 0.1 }, |w| w.light));
        p.alpha = veil;
        if bar.bottom() > 0.0 {
            let under = Rect::new(0.0, bar.bottom(), sw, 12.0 * pt);
            if let Some(g) = p.path(|b| b.rounded_rect(under, 0.0, true)) {
                let ink = |a: f32| Color::black(a);
                p.fill_geometry_vgrad(
                    &g,
                    under.y,
                    under.bottom(),
                    &[(0.0, ink(0.07)), (0.4, ink(0.03)), (1.0, ink(0.0))],
                );
            }
            p.fill_rect(Rect::new(0.0, bar.bottom(), sw, 1.0 / scale), Color::black(0.16));
            match paper {
                Some(w) => p.image_window(&w.soft, all, bar, 0.0, 1.0),
                None if light => p.fill_rect(bar, Color::rgba(0.82, 0.86, 0.92, 1.0)),
                None => p.fill_rect(bar, Color::rgba(0.13, 0.14, 0.17, 1.0)),
            }
            p.fill_rect(bar, over);
            let ink = |a: f32| if light { Color::black(a) } else { Color::white(a) };
            // p635: the names, side by side in the small bar; as it grows each glides down to its place under its desktop's picture,
            // and its letters go over into the smaller ones there
            let small = |c: Color| TextStyle::new(NAME_S.0 * pt, c).center();
            let large = |c: Color| TextStyle::new(NAME_S.1 * pt, c).center();
            if names.len() != spaces.len() {
                *names = spaces.iter().map(|s| p.measure(&s.name, &small(ink(1.0))).0).collect();
            }
            let (row, under) = ((1.0 - 5.0 * b).max(0.0), smoothstep(0.10, 0.70, b));
            let cy = bar.y + lerp(NAME_Y.0, NAME_Y.1, b) * pt;
            let gap = 34.0 * pt;
            let wide: f32 = names.iter().map(|w| w + gap).sum();
            let mut x = (sw - wide) * 0.5;
            for (i, (s, w)) in spaces.iter().zip(names.iter()).enumerate() {
                let cx = lerp(x + (w + gap) * 0.5, minis[i].cx(), b);
                if i == now && row > 0.0 {
                    p.fill_rounded(Rect::centered(cx, cy, w + 21.0 * pt, 23.0 * pt), 4.0 * pt, ink(0.11 * row));
                }
                if under < 1.0 {
                    let r = Rect::centered(cx, cy, w + 14.0 * pt, 22.0 * pt);
                    p.text(&s.name, r, &small(ink((1.0 - under) * left(i))));
                }
                if under > 0.0 {
                    let r = Rect::centered(cx, cy, minis[i].w + 14.0 * pt, 20.0 * pt);
                    p.text(&s.name, r, &large(ink(under * left(i))));
                }
                x += w + gap;
            }
            // the small pictures of the desktops (the live windows in them lie in the window above this one)
            if b > 0.01 {
                for (i, m) in minis.iter().enumerate() {
                    p.alpha = veil * solid * left(i);
                    match paper {
                        Some(w) => p.image_window(&w.mini, *m, *m, 0.0, 1.0),
                        None => p.fill_rect(*m, blank(1.0)),
                    }
                    // (a window without a live picture: a plain card)
                    for a in away.iter().filter(|a| a.space == i && a.live.is_none()) {
                        let (x, y) = (m.x + a.at.x.max(0.0) * m.w, m.y + a.at.y.max(0.0) * m.h);
                        let (x1, y1) = (m.x + a.at.right().min(1.0) * m.w, m.y + a.at.bottom().min(1.0) * m.h);
                        p.fill_rounded(Rect::new(x, y, x1 - x, y1 - y), 2.0, Color::rgba(0.88, 0.89, 0.91, 1.0));
                    }
                    let l = lit.get(i).copied().unwrap_or(0.0);
                    if i == now {
                        // (a point of air, then three of the accent)
                        p.stroke_rounded(m.expand(2.5 * pt), 2.5 * pt, 3.0 * pt, ring());
                    } else if l > 0.01 {
                        p.stroke_rounded(m.expand(2.5 * pt), 2.5 * pt, 3.0 * pt, Color::white(0.85 * l));
                    }
                }
                // p635: the next desktop looks in from the right edge as the pointer comes near the plus, and is darker while pressed
                if looks_in > 0.003 {
                    p.alpha = veil * solid;
                    let r = peek.translate(PEEK.0 * pt * (1.0 - looks_in), bar.y);
                    match paper {
                        Some(w) => p.image_window(&w.mini, r, r, 0.0, 1.0),
                        None => p.fill_rect(r, blank(1.0)),
                    }
                    if plus_down {
                        p.fill_rect(r, Color::black(0.38));
                    }
                }
            }
            p.alpha = veil;
            // (20 points across, in the small bar and in the large one)
            let c = ink(0.62);
            let (x, y) = (plus.0, plus.1 + bar.y);
            let s = PLUS.3 * pt;
            let w = PLUS.4 * pt;
            p.fill_rect(Rect::centered(x, y, 2.0 * s, w), c);
            p.fill_rect(Rect::new(x - w * 0.5, y - s, w, s - w * 0.5), c);
            p.fill_rect(Rect::new(x - w * 0.5, y + w * 0.5, w, s - w * 0.5), c);
        }
    }

    /// The top window: what lies over the windows' live pictures.
    fn draw_over(&mut self, gfx: &Gfx, dc: windows::Win32::Graphics::Direct2D::ID2D1DeviceContext) {
        let k = self.squeeze();
        let (e, veil) = self.state();
        let places: Vec<Rect> = self.items.iter().map(|it| self.drawn(it, k)).collect();
        let area = self.area();
        let (still, pt, bright, mouse) = (self.still, self.pt(), self.bright, self.mouse);
        // (the window that was picked flies over the others: their corners are not drawn over it)
        let over = self.front.and_then(|h| self.items.iter().position(|i| i.win.hwnd == h)).map(|i| (i, places[i]));
        // p618: the cross of the desktop under the pointer (its small picture's windows lie under this window)
        let b = self.bar.x.clamp(0.0, 1.0);
        let on_cross = match self.part_at(self.mouse.0, self.mouse.1) {
            Some(Part::SpaceCross(i)) => Some(i),
            _ => None,
        };
        let crosses: Vec<(Rect, f32, f32)> = if self.spaces.len() > 1 && b > 0.5 && self.trip.is_none() {
            let of = |i: usize| {
                let shade = if self.press == Some(Part::SpaceCross(i)) {
                    0.02
                } else if on_cross == Some(i) {
                    0.34
                } else {
                    0.10
                };
                (Self::space_cross(self.mini_now(i, e)), self.lit[i].x.clamp(0.0, 1.0) * b, shade)
            };
            (0..self.spaces.len().min(self.lit.len())).map(of).filter(|c| c.1 > 0.01).collect()
        } else {
            Vec::new()
        };
        let Self { res, items, size, press, hot, typed, ask, paper, scale, .. } = &mut *self;
        let all = Rect::new(0.0, 0.0, size.0, size.1);
        let mut p = Painter::new(dc, gfx, res, *scale, 0.0, 0.0);
        p.clear();
        // (the corners are rounded only once the windows have parted: before that something else lies behind them)
        let round = if still { 1.0 } else { smoothstep(0.80, 1.0, e) };
        for (i, (it, r)) in items.iter().zip(&places).enumerate() {
            let shown = it.show.x.clamp(0.0, 1.0) * veil;
            if shown <= 0.004 {
                continue;
            }
            // the live pictures have square corners: the desktop picture (with the window's shadow on it) goes over them
            let covered = over.is_some_and(|(o, f)| {
                o != i
                    && f.right() > r.x - 1.0
                    && f.x < r.right() + 1.0
                    && f.bottom() > r.y - 1.0
                    && f.y < r.bottom() + 1.0
            });
            if let (Some(w), true, true) = (paper.as_ref(), it.live.is_some(), round > 0.01 && !covered) {
                p.alpha = round * shown;
                let g = p.path(|b| {
                    let (c, o) = (tile_r(it, r, pt), 1.0);
                    for (x, y, dx, dy) in [
                        (r.x, r.y, 1.0, 1.0),
                        (r.right(), r.y, -1.0, 1.0),
                        (r.right(), r.bottom(), -1.0, -1.0),
                        (r.x, r.bottom(), 1.0, -1.0),
                    ] {
                        b.move_to(x - o * dx, y - o * dy);
                        b.line_to(x + c * dx, y - o * dy);
                        b.line_to(x + c * dx, y);
                        b.arc_to(x, y + c * dy, c, dx * dy < 0.0);
                        b.line_to(x - o * dx, y + c * dy);
                        b.close();
                    }
                });
                if let Some(g) = g {
                    p.image_in(&w.full, all, &g, 1.0);
                    // (the shadow that lies there: little at the upper corners, more at the lower ones)
                    let (dark, soft, down) = shade_of(i);
                    let (hi, lo) = corner_shade(dark, soft, down);
                    p.fill_geometry_vgrad(&g, r.y, r.bottom(), &[(0.0, Color::black(hi)), (1.0, Color::black(lo))]);
                }
            }
            let (hov, push) = (it.hov.x.clamp(0.0, 1.0), it.push.x.clamp(0.0, 1.0));
            if push > 0.01 {
                p.alpha = shown;
                p.fill_rounded(*r, tile_r(it, r, pt), Color::black(0.16 * push));
            }
            if hov <= 0.01 {
                continue;
            }
            // the ring, and the name in the middle
            p.alpha = e * hov * shown;
            let out = RING.1 * pt;
            p.stroke_rounded(r.expand(out), tile_r(it, r, pt) + out, RING.0 * pt, ring());
            // p635: the name as on a Mac: larger letters in a capsule of light grey (dark while Windows is dark), which may be wider
            // than the window
            let title = if it.win.title.is_empty() { it.win.app() } else { it.win.title.clone() };
            let (word, back) = if bright {
                (Color::black(0.96), Color::rgba(0.886, 0.890, 0.906, 0.96))
            } else {
                (Color::white(0.96), Color::rgba(0.20, 0.20, 0.22, 0.95))
            };
            let st = TextStyle::new(NAME_S.0 * pt, word).medium().center();
            let most = (r.w * 1.12).max(170.0 * pt).min(460.0 * pt);
            let tw = p.measure(&title, &st).0.min(most);
            let pill = Rect::centered(r.cx(), r.cy(), tw + 27.0 * pt, 29.0 * pt);
            p.shadow_wide(pill, 0.08);
            p.fill_rounded(pill, pill.h * 0.5, back);
            p.text(&title, pill.inset_xy(13.0 * pt, 0.0), &st);
            // the cross to close it
            // (p635: a Mac has none here, so it only comes when the pointer is near that corner)
            let c = Self::cross(*r);
            let near = (mouse.0 - c.cx()).hypot(mouse.1 - c.cy()) < (r.w.min(r.h) * 0.42).clamp(44.0, 96.0);
            if it.closing.is_none() && near {
                // (lighter under the pointer, darker while it is pressed)
                let g = if *press == Some(Part::Cross(it.win.hwnd)) {
                    0.02
                } else if *hot == Some(it.win.hwnd) {
                    0.34
                } else {
                    0.10
                };
                draw_cross(&mut p, c, 11.0, g);
            }
        }
        for (c, a, g) in crosses {
            p.alpha = a * e * veil;
            draw_cross(&mut p, c, 9.0, g);
        }
        // p612: what was typed
        let ask = ask.x.clamp(0.0, 1.0);
        if ask > 0.01 {
            p.alpha = e * ask * veil;
            let st = TextStyle::new(15.0, Color::white(0.96)).medium();
            let (tw, _) = p.measure(typed, &st);
            let tw = tw.min(size.0 * 0.5).max(60.0);
            let cap = Rect::centered(size.0 * 0.5, area.bottom() - 22.0, tw + 56.0, 34.0);
            p.shadow_wide(cap, 0.30);
            p.fill_rounded(cap, 17.0, Color::rgba(0.07, 0.07, 0.09, 0.86));
            // (a magnifier)
            let (ix, iy, grey) = (cap.x + 20.0, cap.cy(), Color::white(0.80));
            p.stroke_circle(ix - 1.2, iy - 1.2, 5.0, 1.6, grey);
            p.line(ix + 2.5, iy + 2.5, ix + 6.2, iy + 6.2, 1.7, grey);
            p.text(typed, Rect::new(cap.x + 36.0, cap.y, tw + 4.0, cap.h), &st);
            if !items.iter().any(|i| i.on) {
                let box_ = Rect::centered(area.cx(), area.cy(), 300.0, 84.0);
                p.fill_rounded(box_, 18.0, Color::rgba(0.07, 0.07, 0.09, 0.80));
                let st = TextStyle::new(20.0, Color::white(0.96)).semibold().center();
                p.text("No Matching Windows", Rect::new(box_.x, box_.y + 16.0, box_.w, 28.0), &st);
                let st = TextStyle::new(13.0, Color::white(0.92)).center();
                p.text("Press Esc to see them all", Rect::new(box_.x, box_.y + 46.0, box_.w, 20.0), &st);
            }
        }
    }
}

/// The cross that closes something: a dark button of the radius `r` in the middle of `c`, `g` its shade.
fn draw_cross(p: &mut Painter, c: Rect, r: f32, g: f32) {
    p.fill_circle(c.cx(), c.cy(), r + 1.0, Color::white(0.55));
    p.fill_circle(c.cx(), c.cy(), r, Color::rgba(g, g, g + 0.02, 1.0));
    p.icon(Icon::Close, Rect::centered(c.cx(), c.cy(), r + 1.0, r + 1.0), Color::white(0.95));
}

/// p635: the rings: the chosen accent colour, a fifth lighter (Apple's blue ones are 56, 144, 247 on three pictures).
fn ring() -> Color {
    crate::gfx::accent().lerp(Color::white(1.0), 0.20)
}

/// p635: the shadow of the `i`th window from the front.
fn shade_of(i: usize) -> (f32, f32, f32) {
    if i == 0 {
        SHADE_FRONT
    } else {
        SHADE_REST
    }
}

/// p635: how dark such a shadow (how dark, how soft, how far down) is just outside a window's upper corners and its lower ones.
fn corner_shade(dark: f32, soft: f32, down: f32) -> (f32, f32) {
    // (the bell curve's sum, near enough: 1.7 is what makes the logistic one fit it)
    let sum = |x: f32| 1.0 / (1.0 + (-1.7 * x).exp());
    (dark * 0.5 * sum(-down / soft), dark * 0.5 * sum(down / soft))
}

/// p635: how round a window's corners are as it is drawn in `r`: they shrink with it.
fn tile_r(it: &Item, r: &Rect, pt: f32) -> f32 {
    (TILE_R * r.w / it.from.w.max(1.0)).clamp(TILE_RS.0, TILE_RS.1) * pt
}

impl Drop for Mission {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        COVERS.store(false, Ordering::Relaxed);
        self.items.clear();
        self.away.clear();
        unsafe {
            crate::pacer::rest(self.hwnd);
            for h in [self.hwnd, self.glass, self.under] {
                let _ = DestroyWindow(h);
            }
        }
    }
}

/// The three windows over each other: the top one, the one with the live pictures, the lowest.
fn create_windows() -> windows::core::Result<(HWND, HWND, HWND)> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        for (name, how) in [(CLASS, mission_proc as WndProc), (UNDER, under_proc as WndProc)] {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(how),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: name,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
        let make = |class: PCWSTR, title: PCWSTR, more: WINDOW_EX_STYLE| -> windows::core::Result<HWND> {
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | more,
                class,
                title,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst.into()),
                None,
            )?;
            let no_round = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &no_round as *const _ as _,
                std::mem::size_of_val(&no_round) as u32,
            );
            let on = BOOL(1);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
            // (it comes and goes by itself: Windows does not fade it as well)
            let _ = DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED,
                &on as *const _ as _,
                4,
            );
            let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
            Ok(hwnd)
        };
        let quiet = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        let top = make(CLASS, w!("Dynamic Notch Mission Control"), WINDOW_EX_STYLE(0))?;
        let glass = make(UNDER, w!("Dynamic Notch Mission Control Windows"), quiet)?;
        let under = make(UNDER, w!("Dynamic Notch Mission Control Desktop"), quiet)?;
        Ok((top, glass, under))
    }
}

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

unsafe extern "system" fn under_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn mission_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(|| crate::window::with_app(|a| a.mission_message(msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
