//! Desktop widgets: small glass cards on the desktop (clock, calendar, weather, now playing, battery and
//! more). Each one is a window of its own that sits behind your programs; drag it anywhere and it stays
//! there. Switch them on in Settings → Widgets; a right-click on one picks its size (small, medium, large)
//! or takes it off again.
//!
//! They are saved as `[desk] items = ["clock|m|120|80", ...]`: the widget, its size (s, m or l) and where
//! it is on the screen (left out: the next free place along the right edge).
//!
//! Cost: nothing exists until a widget is switched on. Each widget has one slow timer (a clock second, a
//! few seconds for the load, a minute for the calendar) and draws only on it.

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

pub(crate) mod menu;

use crate::anim::{smoothstep, Spring};
use crate::gfx::{Gfx, Icon, Painter, Res, RimPic, TextStyle};
use crate::host::Host;
use crate::modules::weather::Tried;
use crate::util::{Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.Desk");
/// (to a Now playing widget, from the thread that asked) something else is playing, or it was paused.
const WM_SONG: u32 = WM_APP + 0x3D1;
/// p612: (to a widget that waits, covered, to be drawn) the window in front changed, or a window begins to move or to go.
const WM_LOOK: u32 = WM_APP + 0x3D2;
const T_TICK: usize = 1;
const T_GLASS: usize = 2;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// The widgets: (id, name, icon for Settings).
pub const CHOICES: [(&str, &str, Icon); 19] = [
    ("clock", "Analog clock", Icon::Timer),
    ("digital", "Digital clock", Icon::Info),
    ("glassclock", "Glass clock", Icon::Timer),
    ("roundclock", "Clock with numbers", Icon::Timer),
    ("worldclock", "World Clock", Icon::Globe),
    ("calendar", "Up next", Icon::Grid),
    ("month", "Month", Icon::Grid),
    ("reminders", "Reminders", Icon::Check),
    ("progress", "Day, month and year", Icon::Pulse),
    ("weather", "Weather", Icon::Cloud),
    ("air", "Air Quality", Icon::Cloud),
    ("photos", "Photos", Icon::Image),
    ("music", "Now playing", Icon::Music),
    ("battery", "Batteries", Icon::Bolt),
    ("screentime", "Screen Time", Icon::Timer),
    ("siri", "Ask Siri", Icon::Sparkle),
    ("cpu", "Processor", Icon::Cpu),
    ("memory", "Memory", Icon::Ram),
    ("disk", "Disk space", Icon::Folder),
];

/// The three sizes in dips (small, medium, large).
pub fn dims(size: u8) -> (f32, f32) {
    match size {
        0 => (158.0, 158.0),
        1 => (334.0, 158.0),
        _ => (334.0, 334.0),
    }
}

/// The Glass clock's fonts: (id in the settings, name in Settings, family).
pub const CLOCK_FONTS: [(&str, &str, &str); 6] = [
    ("modern", "Modern", "Segoe UI Variable Display"),
    ("din", "DIN", "Bahnschrift"),
    ("soft", "Soft", "Corbel"),
    ("serif", "Serif", "Georgia"),
    ("mono", "Mono", "Consolas"),
    ("script", "Script", "Segoe Script"),
];

/// The Glass clock as it is set (see `set_clock`).
#[derive(Clone, Copy, PartialEq)]
struct ClockLook {
    font: u8,
    weight: u16,
    scale: f32,
    h24: bool,
    date: bool,
    glass_digits: bool,
    opacity: f32,
    hue: f32,
    tint: f32,
    sat: f32,
}

static CLOCK: Mutex<ClockLook> = Mutex::new(ClockLook {
    font: 0,
    weight: 400,
    scale: 1.0,
    h24: true,
    date: true,
    glass_digits: true,
    opacity: 0.25,
    hue: 210.0,
    tint: 0.0,
    sat: 1.8,
});
/// Counts the changes of the Glass clock's settings, so its window knows to draw again.
static CLOCK_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn clock_look() -> ClockLook {
    *CLOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn clock_gen_now() -> u32 {
    CLOCK_GEN.load(Ordering::Relaxed)
}

/// The Glass clock's settings, from the config (the next sync makes the window follow them).
pub fn set_clock(c: &crate::config::DeskCfg) {
    let fin = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
    let look = ClockLook {
        font: CLOCK_FONTS.iter().position(|f| f.0 == c.clock_font).unwrap_or(0) as u8,
        weight: fin(c.clock_weight, 100.0, 900.0, 400.0).round() as u16,
        scale: fin(c.clock_scale, 0.5, 2.0, 1.0),
        h24: c.clock_24h,
        date: c.clock_date,
        glass_digits: c.clock_glass_digits,
        opacity: fin(c.clock_opacity, 0.0, 1.0, 0.25),
        hue: fin(c.clock_tint_hue, 0.0, 360.0, 210.0),
        tint: fin(c.clock_tint, 0.0, 1.0, 0.0),
        sat: fin(c.clock_sat, 0.0, 3.0, 1.8),
    };
    let mut g = CLOCK.lock().unwrap_or_else(|p| p.into_inner());
    if *g != look {
        *g = look;
        CLOCK_GEN.fetch_add(1, Ordering::Relaxed);
    }
}

/// A widget's size in dips: the three sizes, or for the Glass clock its own (its size setting on top of them).
pub fn dims_for(id: &str, size: u8) -> (f32, f32) {
    if id == "glassclock" {
        let c = clock_look();
        let k = [0.72, 1.0, 1.45][size.min(2) as usize] * c.scale;
        return (300.0 * k, (if c.date { 128.0 } else { 100.0 }) * k);
    }
    dims(size)
}

/// The corner of a widget's card in dips: the same for all, rounder for a big Glass clock.
fn corner_for(id: &str, size: u8) -> f32 {
    if id == "glassclock" {
        return (dims_for(id, size).1 * 0.22).clamp(CORNER, 46.0);
    }
    CORNER
}

pub const AUTO: i32 = i32::MIN;

/// Pure helpers (no Windows in here, so they can be tested anywhere).
pub mod logic {
    use super::{AUTO, CHOICES};

    #[derive(Clone, PartialEq, Eq, Debug)]
    pub struct Spec {
        pub id: String,
        pub size: u8,
        pub x: i32,
        pub y: i32,
    }

    /// "clock|m|120|80" as a widget (unknown names, and a widget listed twice, are dropped).
    pub fn parse_items(items: &[String]) -> Vec<Spec> {
        let mut out: Vec<Spec> = Vec::new();
        for it in items {
            let mut p = it.split('|').map(str::trim);
            let id = p.next().unwrap_or("");
            if !CHOICES.iter().any(|c| c.0 == id) || out.iter().any(|s| s.id == id) {
                continue;
            }
            let size = match p.next().unwrap_or("m") {
                "s" => 0,
                "l" => 2,
                _ => 1,
            };
            let x = p.next().and_then(|v| v.parse().ok()).unwrap_or(AUTO);
            let y = p.next().and_then(|v| v.parse().ok()).unwrap_or(AUTO);
            out.push(Spec { id: id.to_string(), size, x, y });
        }
        out
    }

    pub fn encode(s: &Spec) -> String {
        let z = ['s', 'm', 'l'][s.size.min(2) as usize];
        if s.x == AUTO || s.y == AUTO {
            format!("{}|{}", s.id, z)
        } else {
            format!("{}|{}|{}|{}", s.id, z, s.x, s.y)
        }
    }

    /// The TOML array the settings file holds.
    pub fn list_value(specs: &[Spec]) -> String {
        format!("[{}]", specs.iter().map(|s| format!("\"{}\"", encode(s))).collect::<Vec<_>>().join(", "))
    }

    /// A free place for a widget of `size` pixels in a `w` x `h` area: the first spot of the grid (`pitch` apart, `margin`
    /// from the edges) that keeps `gap` from every place in `taken` (x, y, w, h), down the right edge and then the next
    /// column to the left. With no room left, the top right corner.
    pub fn free_slot(
        taken: &[(i32, i32, i32, i32)],
        size: (i32, i32),
        (w, h): (i32, i32),
        margin: i32,
        pitch: f32,
        gap: i32,
    ) -> (i32, i32) {
        let (pw, ph) = size;
        let clear = |x: i32, y: i32| {
            !taken
                .iter()
                .any(|t| x < t.0 + t.2 + gap && x + pw + gap > t.0 && y < t.1 + t.3 + gap && y + ph + gap > t.1)
        };
        for c in 0.. {
            let x = w - margin - pw - (c as f32 * pitch).round() as i32;
            if x < margin {
                break;
            }
            for r in 0.. {
                let y = margin + (r as f32 * pitch).round() as i32;
                if y + ph > h - margin {
                    break;
                }
                if clear(x, y) {
                    return (x, y);
                }
            }
        }
        ((w - margin - pw).max(0), margin)
    }

    pub fn days_in_month(y: i32, m: i32) -> i32 {
        match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            _ => {
                if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                    29
                } else {
                    28
                }
            }
        }
    }

    /// 0 = Sunday.
    pub fn weekday(y: i32, m: i32, d: i32) -> i32 {
        const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let y = if m < 3 { y - 1 } else { y };
        (y + y / 4 - y / 100 + y / 400 + T[(m - 1).clamp(0, 11) as usize] + d) % 7
    }

    pub fn day_of_year(y: i32, m: i32, d: i32) -> i32 {
        (1..m).map(|k| days_in_month(y, k)).sum::<i32>() + d
    }

    pub fn clock12(h: i32) -> i32 {
        match h % 12 {
            0 => 12,
            n => n,
        }
    }

    pub fn gb(bytes: u64) -> String {
        let g = bytes as f64 / (1u64 << 30) as f64;
        if g >= 100.0 {
            format!("{g:.0} GB")
        } else {
            format!("{g:.1} GB")
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn items_round_trip() {
            let v = parse_items(&["clock|l|10|20".into(), "weather|s".into(), "nope|m".into(), "clock|s".into()]);
            assert_eq!(v.len(), 2);
            assert_eq!((v[0].size, v[0].x, v[0].y), (2, 10, 20));
            assert_eq!(v[1].x, AUTO);
            assert_eq!(encode(&v[0]), "clock|l|10|20");
            assert_eq!(encode(&v[1]), "weather|s");
            assert_eq!(list_value(&v), "[\"clock|l|10|20\", \"weather|s\"]");
        }

        #[test]
        fn calendar_maths() {
            assert_eq!(days_in_month(2024, 2), 29);
            assert_eq!(days_in_month(2026, 2), 28);
            // 2026-11-23 is a Monday, 2000-01-01 a Saturday
            assert_eq!(weekday(2026, 11, 23), 1);
            assert_eq!(weekday(2000, 1, 1), 6);
            assert_eq!(day_of_year(2026, 3, 1), 60);
        }

        #[test]
        fn slots_keep_clear_of_each_other() {
            let mut taken = Vec::new();
            for size in [(334, 158), (158, 158), (334, 334), (158, 158), (334, 334), (334, 158)] {
                let (x, y) = free_slot(&taken, size, (1440, 860), 8, 176.0, 16);
                assert!(x >= 8 && y >= 8 && x + size.0 <= 1432 && y + size.1 <= 852, "{x} {y}");
                assert!(taken.iter().all(|t: &(i32, i32, i32, i32)| {
                    x >= t.0 + t.2 + 16 || x + size.0 + 16 <= t.0 || y >= t.1 + t.3 + 16 || y + size.1 + 16 <= t.1
                }));
                taken.push((x, y, size.0, size.1));
            }
            // the first one is in the top right corner, the small one in the next gap
            assert_eq!((taken[0].0, taken[0].1), (1098, 8));
            assert_eq!((taken[1].0, taken[1].1), (1274, 184));
        }
    }
}

pub use logic::*;

// -- the windows ------------------------------------------------------------------------------------------

struct Wd {
    spec: Spec,
    hwnd: HWND,
    host: Host,
    res: Res,
    scale: f32,
    px: (i32, i32),
    /// The blurred wallpaper behind the card and the bending glass edge, once they are made.
    blur: Option<RimPic>,
    rim: Option<RimPic>,
    /// How light the wallpaper is in that blur (0 - 1): the tint over it follows it.
    bright: f32,
    /// Fingerprints of the last screen copies (0 = make them again), whether new ones are wanted, and a count
    /// of the glass timer's beats.
    blur_sum: u64,
    rim_sum: u64,
    need: bool,
    beat: u32,
    /// What the settings last said about it (a change there is told from a move made here by this).
    asked: Spec,
    /// Where the card belongs (its top left, screen pixels), and where it is on its way there.
    goal: (i32, i32),
    at: [Spring; 2],
    gliding: bool,
    /// How much of the card is there (0 - 1: it fades and grows in, and out again when it is taken away).
    show: Spring,
    leaving: bool,
    /// The card's size (dips) as it changes, the size it had before, and how far the old contents have given way to
    /// the new ones (0 - 1).
    size: [Spring; 2],
    was: Option<u8>,
    swap: Spring,
    /// The button under the pointer and the one held down (by their place in `zones`), and how lit and how pressed in
    /// each of them is now.
    hot: Option<usize>,
    held: Option<usize>,
    heat: [Spring; BUTTONS],
    push: [Spring; BUTTONS],
    /// The Month widget: the month shown, as months away from this one (between two while it turns over), and since when
    /// it is another one than this.
    month: Spring,
    turned: Option<Instant>,
    /// The Now playing widget: what it shows, what it showed before and how far that has given way (0 - 1), whether its
    /// button says pause (1) or play (0), and since when a press of it waits for the player's answer.
    song: Option<Playing>,
    song_was: Option<Playing>,
    song_in: Spring,
    song_on: Spring,
    pressed: Option<Instant>,
    /// Since when the last frame of a movement was drawn (None: at rest, no frames are asked for).
    beat_at: Option<Instant>,
    /// Windows' animations are off: what moves goes straight to its end.
    still: bool,
    /// The place or the size changed here: the settings are written once the card is at rest.
    save: bool,
    /// The Glass clock settings this window was last drawn with (see `set_clock`).
    clock_gen: u32,
    /// p612: how far it is picked up (0 - 1: it gives a little in the hand while it is dragged).
    lift: Spring,
    /// p612: what it showed when it was last drawn (see `face_of`), and when that was; and whether it waits, covered by a
    /// window, to be drawn when it can be seen again.
    face: Option<u64>,
    drawn: Instant,
    stale: bool,
}

pub struct Desk {
    ws: Vec<Wd>,
    /// While a widget is dragged: the outline of where it will land, the spot (the widget's window and its
    /// top left), and the compositor the outline's window is made with.
    ghost: Option<Ghost>,
    target: Option<(isize, i32, i32)>,
    /// The card's place as the drag began (let go there, or Esc: nothing changed), and how fast it was last dragged
    /// (when, where, pixels a second).
    grabbed: Option<(i32, i32)>,
    /// The right-click menu, while it is there.
    menu: Option<menu::Menu>,
    trail: Option<(Instant, i32, i32, f32, f32)>,
    comp: Option<Compositor>,
}

/// The outline of the spot a dragged widget will land in.
struct Ghost {
    hwnd: HWND,
    host: Host,
    res: Res,
    px: (i32, i32),
    scale: f32,
    corner: f32,
    /// Its place slides from spot to spot, and it fades in and out.
    at: [Spring; 2],
    show: Spring,
    beat_at: Option<Instant>,
    still: bool,
}

impl Drop for Ghost {
    fn drop(&mut self) {
        unsafe {
            crate::pacer::rest(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl Desk {
    pub fn new() -> Self {
        usage_start();
        Self { ws: Vec::new(), ghost: None, target: None, grabbed: None, menu: None, trail: None, comp: None }
    }

    pub fn is_empty(&self) -> bool {
        self.ws.is_empty()
    }

    /// Make the windows match `specs`: new ones fade in, switched-off ones fade out, the size and place follow.
    pub fn sync(&mut self, gfx: &Gfx, comp: &Compositor, specs: Vec<Spec>, ui_scale: f32) {
        self.comp = Some(comp.clone());
        for w in &mut self.ws {
            if !specs.iter().any(|s| s.id == w.spec.id) {
                w.leave();
            }
        }
        let (sw, sh, left, top, dpi) = work_area();
        let scale = dpi * ui_scale;
        let px_of = |s: &Spec| {
            let d = dims_for(&s.id, s.size);
            ((d.0 * scale).round() as i32, (d.1 * scale).round() as i32)
        };
        // (a place on a screen that is not there now counts as none, but it is kept for when the screen comes back)
        let placed = |s: &Spec| {
            let (pw, ph) = px_of(s);
            s.x != AUTO && s.y != AUTO && on_a_screen(s.x + pw / 2, s.y + ph / 2)
        };
        // the places in use: the ones set, and those of the widgets that found theirs earlier and stay
        let mut taken: Vec<(i32, i32, i32, i32)> = Vec::new();
        for s in &specs {
            let (pw, ph) = px_of(s);
            if placed(s) {
                taken.push((s.x - left, s.y - top, pw, ph));
            } else if let Some(w) = self.ws.iter().find(|w| w.spec.id == s.id && w.keeps_place(s, scale)) {
                taken.push((w.goal.0 - left, w.goal.1 - top, pw, ph));
            }
        }
        for spec in &specs {
            let px = px_of(spec);
            let old = self.ws.iter().position(|w| w.spec.id == spec.id);
            let (x, y) = if placed(spec) {
                (spec.x, spec.y)
            } else if let Some(w) = old.map(|i| &self.ws[i]).filter(|w| w.keeps_place(spec, scale)) {
                w.goal
            } else {
                let gap = (GAP * scale) as i32 - 2;
                let (ax, ay) = free_slot(&taken, px, (sw, sh), (EDGE * scale).round() as i32, PITCH * scale, gap);
                taken.push((ax, ay, px.0, px.1));
                (left + ax, top + ay)
            };
            if let Some(i) = old {
                let w = &mut self.ws[i];
                w.come_back();
                let resize = spec.size != w.asked.size && spec.size != w.spec.size;
                let rescaled = (scale - w.scale).abs() > 0.001;
                w.asked = spec.clone();
                // (the Glass clock's settings changed: it is drawn again with them)
                let restyled = w.clock_gen != clock_gen_now();
                w.clock_gen = clock_gen_now();
                if rescaled || (restyled && w.px != px && !resize) {
                    w.spec = spec.clone();
                    w.scale = scale;
                    w.fit_now(x, y);
                    w.draw(gfx);
                } else if resize {
                    self.resize(i, spec.size);
                } else if !w.save {
                    // (a move made here that is not written yet is newer than what the settings say)
                    w.spec = spec.clone();
                    if w.goal != (x, y) {
                        w.glide_to(x, y, (0.0, 0.0));
                    }
                    if restyled {
                        w.draw(gfx);
                    }
                }
                continue;
            }
            let Ok(hwnd) = create_window() else { continue };
            let host = Host::new_shared(hwnd, gfx, px.0.max(8), px.1.max(8), comp.clone());
            let (Ok(host), Ok(res)) = (host, Res::new(gfx)) else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                continue;
            };
            let d = dims_for(&spec.id, spec.size);
            let mut w = Wd {
                spec: spec.clone(),
                asked: spec.clone(),
                hwnd,
                host,
                res,
                scale,
                px: (0, 0),
                blur: None,
                bright: 0.0,
                rim: None,
                blur_sum: 0,
                rim_sum: 0,
                need: true,
                beat: 0,
                goal: (x, y),
                at: [Spring::new(x as f32, GLIDE_S, 1.0), Spring::new(y as f32, GLIDE_S, 1.0)],
                gliding: false,
                show: Spring::unit(0.0, SHOW_S, 1.0),
                leaving: false,
                size: [Spring::new(d.0, SIZE_S, 1.0), Spring::new(d.1, SIZE_S, 1.0)],
                was: None,
                swap: Spring::unit(1.0, SIZE_S, 1.0),
                hot: None,
                held: None,
                heat: [Spring::unit(0.0, 0.24, 1.0); BUTTONS],
                push: [Spring::unit(0.0, 0.18, 1.0); BUTTONS],
                month: Spring::unit(0.0, 0.34, 1.0),
                turned: None,
                song: None,
                song_was: None,
                song_in: Spring::unit(1.0, 0.38, 1.0),
                song_on: Spring::unit(0.0, 0.26, 1.0),
                pressed: None,
                beat_at: None,
                still: false,
                save: false,
                clock_gen: clock_gen_now(),
                lift: Spring::unit(0.0, 0.18, 1.0),
                face: None,
                drawn: Instant::now(),
                stale: false,
            };
            w.fit_now(x, y);
            w.show.set_target(1.0);
            w.draw(gfx);
            unsafe {
                SetTimer(Some(hwnd), T_TICK, interval(&w.spec.id), None);
                SetTimer(Some(hwnd), T_GLASS, GLASS_MS, None);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            w.wake();
            if w.spec.id == "music" {
                w.song_now();
                music_refresh(hwnd, false);
            }
            self.ws.push(w);
        }
        // (put down here from the settings: it takes the nearest free spot, as after a drag on the desktop)
        let mut dropped = DROPPED.lock().unwrap_or_else(|p| p.into_inner());
        let here = |w: &Wd| dropped.as_ref().is_some_and(|d| d.0 == w.spec.id && (d.1, d.2) == (w.spec.x, w.spec.y));
        if let Some(i) = self.ws.iter().position(here) {
            *dropped = None;
            let ((x, y), (pw, ph)) = (self.ws[i].goal, self.ws[i].full_px());
            let there = self.snap_spot(i, &RECT { left: x, top: y, right: x + pw, bottom: y + ph });
            if let Some((x, y)) = there {
                let w = &mut self.ws[i];
                (w.spec.x, w.spec.y) = (x, y);
                w.save = true;
                w.glide_to(x, y, (0.0, 0.0));
            }
        }
        // keep the order of the list
        self.ws.sort_by_key(|w| specs.iter().position(|s| s.id == w.spec.id).unwrap_or(usize::MAX));
    }

    /// Give widget `i` another size: it grows (or shrinks) where it stands, held by the corner nearest to the screen's
    /// own, and moves over to the nearest free spot of the grid when it no longer fits there.
    fn resize(&mut self, i: usize, size: u8) {
        let w = &self.ws[i];
        let (ow, oh) = w.full_px();
        let d = dims_for(&w.spec.id, size);
        let (nw, nh) = ((d.0 * w.scale).round() as i32, (d.1 * w.scale).round() as i32);
        let (gx, gy) = w.goal;
        let (sw, sh, left, top, _) = work_area();
        let x = if gx + ow / 2 > left + sw / 2 { gx + ow - nw } else { gx };
        let y = if gy + oh / 2 > top + sh / 2 { gy + oh - nh } else { gy };
        let (x, y) = self.snap_spot(i, &RECT { left: x, top: y, right: x + nw, bottom: y + nh }).unwrap_or((x, y));
        let w = &mut self.ws[i];
        w.grow_to(size);
        w.spec.x = x;
        w.spec.y = y;
        w.save = true;
        w.glide_to(x, y, (0.0, 0.0));
    }

    /// A button of widget `i` was clicked (`act`: see `zones`).
    fn press(&mut self, i: usize, act: u8) {
        let w = &mut self.ws[i];
        match act {
            10 => w.turn_to(w.month.target as i32 - 1),
            11 => w.turn_to(w.month.target as i32 + 1),
            12 => w.turn_to(0),
            20 => w.play_pause(),
            30..=35 => {
                let i = (act - 30) as usize;
                next_city(if w.spec.size == 0 { cities().iter().position(|c| c != "Local").unwrap_or(0) } else { i });
                w.wake();
            }
            40..=45 => {
                if let Some((secs, what)) = crate::remind::upcoming(6).into_iter().nth((act - 40) as usize) {
                    crate::remind::done(secs, &what);
                }
                w.wake();
            }
            50 => {
                PHOTO_BY.fetch_add(1, Ordering::Relaxed);
                photo_now(PHOTO.lock().ok().and_then(|s| s.as_ref().map(|s| s.of.2)).unwrap_or(900));
                unsafe {
                    SetTimer(Some(w.hwnd), T_TICK, 250, None);
                }
                w.wake();
            }
            _ => {
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(w.hwnd, &mut wr);
                }
                if let Ok(mut g) = ACTION.lock() {
                    *g = Some((act, (wr.left + wr.right) / 2, wr.bottom));
                }
            }
        }
    }

    /// What was chosen in the right-click menu of widget `i`.
    fn menu_do(&mut self, i: usize, cmd: menu::Cmd) {
        match cmd {
            menu::Cmd::Size(z) => {
                if z != self.ws[i].spec.size {
                    self.resize(i, z);
                }
            }
            menu::Cmd::Remove => {
                self.ws[i].leave();
                self.save_all();
            }
            menu::Cmd::Edit => {
                if let Ok(mut g) = ACTION.lock() {
                    *g = Some((4, 0, 0));
                }
            }
        }
    }

    /// Write the widgets, their sizes and places to the settings file.
    fn save_all(&self) {
        let all: Vec<Spec> = self.ws.iter().filter(|w| !w.leaving).map(|w| w.spec.clone()).collect();
        crate::config::set_value("desk", "items", &list_value(&all));
    }

    pub fn recover(&mut self, gfx: &Gfx) {
        for w in &mut self.ws {
            let _ = w.host.set_rendering_device(gfx);
            if let Ok(r) = Res::new(gfx) {
                w.res = r;
            }
            w.blur = None;
            w.rim = None;
            w.invalidate();
            w.draw(gfx);
        }
    }

    pub fn handle(&mut self, gfx: &Gfx, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.menu.as_ref().is_some_and(|m| m.hwnd == hwnd) {
            let m = self.menu.as_mut()?;
            let widget = m.widget;
            let (answer, cmd) = m.handle(gfx, msg, wp, lp);
            if m.gone() {
                self.menu = None;
            }
            if let (Some(cmd), Some(i)) = (cmd, self.ws.iter().position(|w| w.hwnd.0 as isize == widget)) {
                self.menu_do(i, cmd);
            }
            return answer;
        }
        // (the outline of a drag: it only fades and slides)
        if self.ghost.as_ref().is_some_and(|g| g.hwnd == hwnd) {
            return match msg {
                crate::window::WM_APP_FRAME => {
                    self.ghost_step(gfx);
                    crate::pacer::drawn(hwnd);
                    Some(LRESULT(0))
                }
                WM_NCHITTEST => Some(LRESULT(-1)),
                WM_ERASEBKGND => Some(LRESULT(1)),
                _ => None,
            };
        }
        let i = self.ws.iter().position(|w| w.hwnd == hwnd)?;
        match msg {
            // (on its way out: nothing on it can be pressed any more)
            WM_NCHITTEST if self.ws[i].leaving => Some(LRESULT(-1)),
            // the whole card is a handle: Windows moves the window itself
            // (but what can be clicked is clicked)
            WM_NCHITTEST => {
                let w = &self.ws[i];
                let (sx, sy) = ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32);
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut wr);
                }
                let hot = w.button_at((sx - wr.left as f32) / w.scale, (sy - wr.top as f32) / w.scale).is_some();
                Some(LRESULT(if hot { 1 } else { 2 }))
            }
            // the buttons: lit under the pointer, pressed in while held; letting go outside the button does nothing
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                let w = &mut self.ws[i];
                let (cx, cy) = ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32);
                let at = w.button_at(cx / w.scale, cy / w.scale);
                match msg {
                    WM_LBUTTONDOWN => {
                        w.held = at.map(|b| b.0);
                        if at.is_some() {
                            unsafe { SetCapture(hwnd) };
                        }
                    }
                    WM_LBUTTONUP => {
                        let held = w.held.take();
                        if held.is_some() {
                            unsafe {
                                let _ = ReleaseCapture();
                            }
                        }
                        if let Some((_, act)) = at.filter(|b| held == Some(b.0)) {
                            self.press(i, act);
                        }
                    }
                    _ if w.hot.is_none() && at.is_some() => {
                        let mut t = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut t);
                        }
                    }
                    _ => {}
                }
                self.ws[i].light_buttons(at.map(|b| b.0));
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.ws[i].light_buttons(None);
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                let w = &mut self.ws[i];
                if w.held.take().is_some() {
                    w.light_buttons(None);
                }
                Some(LRESULT(0))
            }
            // the right-click menu, wherever on the card the pointer is (the card is a handle, so the presses come as
            // presses on a title bar; Windows would wait for a system menu there)
            WM_NCRBUTTONDOWN | WM_RBUTTONDOWN => Some(LRESULT(0)),
            WM_NCRBUTTONUP | WM_RBUTTONUP => {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                let w = &self.ws[i];
                if let Some(comp) = self.comp.as_ref().filter(|_| !w.leaving) {
                    self.menu = menu::Menu::open(gfx, comp, hwnd, w.spec.size, pt.x, pt.y, w.scale);
                }
                Some(LRESULT(0))
            }
            WM_MOUSEACTIVATE => Some(LRESULT(3)),
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_TIMER if wp.0 == T_GLASS => {
                self.look_again(gfx, i);
                self.ws[i].glass_tick(gfx);
                Some(LRESULT(0))
            }
            WM_LOOK => {
                self.look_again(gfx, i);
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_TICK => {
                // (no drag going on: an outline left over goes)
                let down = unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
                        windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.0 as i32,
                    ) as u16
                        & 0x8000
                        != 0
                };
                if !down {
                    self.target = None;
                    self.ghost_hide();
                }
                // (another month left open goes back to this one by itself: a glance must find today)
                if self.ws[i].turned.is_some_and(|t| t.elapsed().as_secs() >= 90) {
                    self.ws[i].turn_to(0);
                }
                // p612: nobody sees it behind a window that covers all of it: nothing is asked or drawn until it shows
                if self.ws[i].beat_at.is_none() && covered(hwnd) {
                    self.ws[i].stale = true;
                    WAITING.with(|w| {
                        let mut w = w.borrow_mut();
                        if !w.contains(&(hwnd.0 as isize)) {
                            w.push(hwnd.0 as isize);
                        }
                    });
                    watch_cover();
                    return Some(LRESULT(0));
                }
                // (it can be seen again, and no notice came: a window that was made smaller by its button)
                if self.ws[i].stale {
                    self.look_again(gfx, i);
                } else {
                    self.ws[i].tick(gfx);
                }
                Some(LRESULT(0))
            }
            crate::glasscap::WM_INK => {
                self.ws[i].draw(gfx);
                Some(LRESULT(0))
            }
            WM_SONG => {
                self.ws[i].song_now();
                Some(LRESULT(0))
            }
            // being dragged: the glass follows at once
            WM_MOVE => {
                self.ws[i].host.glass_follow();
                None
            }
            WM_MOVING => {
                let prop = unsafe { *(lp.0 as *const RECT) };
                // how fast it is dragged (it is let go with that speed)
                let t = Instant::now();
                self.trail = Some(match self.trail {
                    Some((t0, x0, y0, vx, vy)) => {
                        let dt = t.duration_since(t0).as_secs_f32().max(0.004);
                        let (nx, ny) = ((prop.left - x0) as f32 / dt, (prop.top - y0) as f32 / dt);
                        let k = (dt / 0.04).min(1.0);
                        (t, prop.left, prop.top, vx + (nx - vx) * k, vy + (ny - vy) * k)
                    }
                    None => (t, prop.left, prop.top, 0.0, 0.0),
                });
                match self.snap_spot(i, &prop) {
                    Some((tx, ty)) => {
                        self.target = Some((hwnd.0 as isize, tx, ty));
                        self.ghost_show(gfx, i, tx, ty);
                    }
                    None => {
                        self.target = None;
                        self.ghost_hide();
                    }
                }
                None
            }
            crate::window::WM_APP_FRAME => {
                if self.ws[i].beat_at.is_none() {
                    return Some(LRESULT(0));
                }
                let (rest, gone) = self.ws[i].step(gfx);
                crate::pacer::drawn(hwnd);
                if gone {
                    self.ws.remove(i);
                } else if rest && self.ws[i].save {
                    self.ws[i].save = false;
                    self.save_all();
                }
                Some(LRESULT(0))
            }
            // picked up, even in the middle of a glide: it stays under the pointer, over the other widgets
            WM_ENTERSIZEMOVE => {
                let mut r = RECT::default();
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut r);
                    let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, flags);
                }
                let w = &mut self.ws[i];
                w.gliding = false;
                w.lift.set_params(crate::motion::QUICK.0, 1.0);
                w.lift.set_target(1.0);
                w.wake();
                self.target = None;
                self.trail = None;
                self.grabbed = Some((r.left, r.top));
                None
            }
            // let go: it goes on from where it is, as fast as it was dragged, and settles in its spot
            WM_EXITSIZEMOVE => {
                self.ghost_hide();
                let mut r = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut r);
                    let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                let v = match self.trail.take() {
                    Some((t, _, _, vx, vy)) if t.elapsed().as_millis() < 80 => (vx, vy),
                    _ => (0.0, 0.0),
                };
                let to = self.target.take().map(|t| (t.1, t.2));
                let home = self.grabbed.take() == Some((r.left, r.top));
                let w = &mut self.ws[i];
                w.lift.set_params(crate::motion::SMOOTH.0, 1.0);
                w.lift.set_target(0.0);
                w.wake();
                if home {
                    // (only clicked, or the drag was called off with Esc: it goes on to where it belongs)
                    let (x, y) = w.goal;
                    if (x, y) != (r.left, r.top) {
                        w.glide_to(x, y, (0.0, 0.0));
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = to.unwrap_or((r.left, r.top));
                w.spec.x = x;
                w.spec.y = y;
                w.save = true;
                w.glide_to(x, y, v);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Desk {
    /// The spot of the grid nearest to where widget `i` is being dragged (`prop`, screen pixels), preferring one
    /// that no other widget covers. None off the main screen (no grid there).
    fn snap_spot(&self, i: usize, prop: &RECT) -> Option<(i32, i32)> {
        let (sw, sh, left, top, _) = work_area();
        let (mx, my) = ((prop.left + prop.right) / 2, (prop.top + prop.bottom) / 2);
        if mx < left || mx > left + sw || my < top || my > top + sh {
            return None;
        }
        let s = self.ws[i].scale;
        let (pw, ph) = (prop.right - prop.left, prop.bottom - prop.top);
        // (8 dips from the screen's edges at most; widgets line up in a grid from either side, and with each other)
        let (pitch, m, gap) = (PITCH * s, (EDGE * s).round() as i32, (GAP * s).round() as i32);
        let (x_min, x_max, y_min, y_max) = (left + m, left + sw - m - pw, top + m, top + sh - m - ph);
        let others: Vec<RECT> = self
            .ws
            .iter()
            .enumerate()
            .filter(|(k, w)| *k != i && !w.leaving)
            .map(|(_, w)| {
                let ((x, y), (pw, ph)) = (w.goal, w.full_px());
                RECT { left: x, top: y, right: x + pw, bottom: y + ph }
            })
            .collect();
        let mut xs: Vec<i32> = Vec::new();
        let mut ys: Vec<i32> = Vec::new();
        for c in 0..((sw as f32 / pitch) as i32 + 1) {
            let d = (c as f32 * pitch).round() as i32;
            xs.push(x_max - d);
            xs.push(x_min + d);
        }
        for r in 0..((sh as f32 / pitch) as i32 + 1) {
            let d = (r as f32 * pitch).round() as i32;
            ys.push(y_min + d);
            ys.push(y_max - d);
        }
        for o in &others {
            xs.extend([o.left, o.right - pw, o.right + gap, o.left - gap - pw]);
            ys.extend([o.top, o.bottom - ph, o.bottom + gap, o.top - gap - ph]);
        }
        xs.retain(|x| (x_min..=x_max).contains(x));
        ys.retain(|y| (y_min..=y_max).contains(y));
        xs.push(prop.left.clamp(x_min, x_max.max(x_min)));
        ys.push(prop.top.clamp(y_min, y_max.max(y_min)));
        let near = (2.0 * pitch).powi(2);
        let mut best: Option<(f32, i32, i32, bool)> = None;
        for &x in &xs {
            for &y in &ys {
                // (the free-hand spot is only a last resort: it is not lined up with anything)
                let loose = x == *xs.last().unwrap_or(&x) && !xs[..xs.len() - 1].contains(&x)
                    || y == *ys.last().unwrap_or(&y) && !ys[..ys.len() - 1].contains(&y);
                let free = !others
                    .iter()
                    .any(|o| x < o.right - 2 && x + pw > o.left + 2 && y < o.bottom - 2 && y + ph > o.top + 2);
                let d = ((x - prop.left) as f32).powi(2)
                    + ((y - prop.top) as f32).powi(2)
                    + if loose { 1.0e9 } else { 0.0 };
                let ok = free && d < near;
                let better = match best {
                    None => true,
                    Some((bd, _, _, bok)) => (ok && !bok) || (ok == bok && d < bd),
                };
                if better {
                    best = Some((d, x, y, ok));
                }
            }
        }
        best.map(|b| (b.1, b.2))
    }

    /// p612: a widget that waited behind a window is drawn as soon as it can be seen again.
    fn look_again(&mut self, gfx: &Gfx, i: usize) {
        let w = &mut self.ws[i];
        if !w.stale || covered(w.hwnd) {
            return;
        }
        w.stale = false;
        let hwnd = w.hwnd.0 as isize;
        w.tick(gfx);
        WAITING.with(|v| v.borrow_mut().retain(|h| *h != hwnd));
        watch_cover();
    }

    /// The outline of widget `i` at the spot (just under the widget itself): it fades in there, or slides over from the
    /// spot it was at.
    fn ghost_show(&mut self, gfx: &Gfx, i: usize, x: i32, y: i32) {
        let w = &self.ws[i];
        let (over, scale, corner) = (w.hwnd, w.scale, corner_for(&w.spec.id, w.spec.size));
        let px = w.full_px();
        if self.ghost.is_none() {
            let Some(comp) = self.comp.clone() else { return };
            let Ok(hwnd) = create_window() else { return };
            let host = Host::new_shared(hwnd, gfx, px.0.max(8), px.1.max(8), comp);
            let (Ok(host), Ok(res)) = (host, Res::new(gfx)) else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return;
            };
            let at = [Spring::new(x as f32, 0.30, 1.0), Spring::new(y as f32, 0.30, 1.0)];
            let show = Spring::unit(0.0, 0.26, 1.0);
            self.ghost =
                Some(Ghost { hwnd, host, res, px: (0, 0), scale, corner, at, show, beat_at: None, still: false });
        }
        let Some(g) = self.ghost.as_mut() else { return };
        let goal = (x as f32, y as f32);
        if g.show.target > 0.5 && (g.at[0].target, g.at[1].target) == goal {
            return;
        }
        if px != g.px {
            g.px = px;
            let _ = g.host.resize(px.0, px.1);
        }
        (g.scale, g.corner) = (scale, corner);
        // (from nothing: straight at the spot, so it does not fly in from an old one)
        if g.show.value < 0.02 {
            g.at[0].snap(goal.0);
            g.at[1].snap(goal.1);
        }
        g.at[0].set_target(goal.0);
        g.at[1].set_target(goal.1);
        g.show.set_target(1.0);
        let (gx, gy) = (g.at[0].value.round() as i32, g.at[1].value.round() as i32);
        g.draw(gfx);
        unsafe {
            let _ = SetWindowPos(g.hwnd, Some(over), gx, gy, px.0, px.1, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        g.wake();
    }

    fn ghost_hide(&mut self) {
        if let Some(g) = self.ghost.as_mut() {
            if g.show.target > 0.0 {
                g.show.set_target(0.0);
                g.wake();
            }
        }
    }

    fn ghost_step(&mut self, gfx: &Gfx) {
        let Some(g) = self.ghost.as_mut() else { return };
        let now = crate::pacer::now();
        let dt = g.beat_at.map_or(0.016, |t| now.duration_since(t).as_secs_f32()).clamp(0.001, 0.05);
        g.beat_at = Some(now);
        if g.still {
            for s in g.at.iter_mut().chain([&mut g.show]) {
                s.snap(s.target);
            }
        }
        let (mx, my, fading) = (g.at[0].step(dt), g.at[1].step(dt), g.show.step(dt));
        if mx || my || g.still {
            let (x, y) = (g.at[0].value.round() as i32, g.at[1].value.round() as i32);
            unsafe {
                let _ = SetWindowPos(g.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        if fading || g.still {
            g.draw(gfx);
        }
        if !(mx || my || fading) {
            g.beat_at = None;
            unsafe {
                crate::pacer::rest(g.hwnd);
                if g.show.value <= 0.0 {
                    let _ = ShowWindow(g.hwnd, SW_HIDE);
                }
            }
        }
    }
}

impl Ghost {
    fn wake(&mut self) {
        if self.beat_at.is_none() {
            self.beat_at = Some(Instant::now());
            self.still = !animations_on();
            crate::pacer::beat(self.hwnd);
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        let Ok((dc, _)) = self.host.begin_draw() else { return };
        {
            let sc = self.scale;
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            p.smooth = true;
            p.clear();
            p.alpha = self.show.value.clamp(0.0, 1.0);
            let r = Rect::new(0.0, 0.0, self.px.0 as f32 / sc, self.px.1 as f32 / sc).inset(1.0);
            // (a dark line under the light one: the spot shows on a white wallpaper as on a black one)
            p.fill_rounded(r, self.corner, Color::white(0.10));
            p.stroke_rounded(r, self.corner, 2.0, Color::black(0.16));
            p.stroke_rounded(r.inset(0.5), self.corner - 0.5, 1.0, Color::white(0.55));
        }
        let _ = self.host.end_draw();
        self.res.end_frame();
    }
}

impl Wd {
    /// Its size at rest, in pixels.
    fn full_px(&self) -> (i32, i32) {
        let d = dims_for(&self.spec.id, self.spec.size);
        ((d.0 * self.scale).round() as i32, (d.1 * self.scale).round() as i32)
    }

    /// The place it found by itself still stands: the settings say the same about its place as before.
    fn keeps_place(&self, s: &Spec, scale: f32) -> bool {
        (s.x, s.y) == (self.asked.x, self.asked.y) && (scale - self.scale).abs() < 0.001 && !self.leaving
    }

    /// Straight to its size at rest, with its top left at (`x`, `y`).
    fn fit_now(&mut self, x: i32, y: i32) {
        let d = dims_for(&self.spec.id, self.spec.size);
        self.size[0].snap(d.0);
        self.size[1].snap(d.1);
        self.swap.snap(1.0);
        self.was = None;
        self.gliding = false;
        self.goal = (x, y);
        self.at[0].snap(x as f32);
        self.at[1].snap(y as f32);
        self.window(Some((x, y)), self.full_px());
    }

    /// The window's place (None: where it is) and size.
    fn window(&mut self, at: Option<(i32, i32)>, px: (i32, i32)) {
        let (x, y) = at.unwrap_or_default();
        let flags = if at.is_none() { SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER } else { SWP_NOACTIVATE };
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_BOTTOM), x, y, px.0, px.1, flags);
        }
        if px != self.px {
            let _ = self.host.resize(px.0, px.1);
            // the bent edge is the wrong shape now (the blurred wallpaper serves until the next one is made)
            self.rim = None;
        }
        self.px = px;
        self.invalidate();
    }

    /// Ask for frames until everything is at rest.
    fn wake(&mut self) {
        if self.beat_at.is_none() {
            self.beat_at = Some(Instant::now());
            self.still = !animations_on();
            crate::pacer::beat(self.hwnd);
        }
    }

    /// Glide to (`x`, `y`) from where the window is now, at the speed it already has or the one given (pixels a second).
    fn glide_to(&mut self, x: i32, y: i32, v: (f32, f32)) {
        self.goal = (x, y);
        if !self.gliding {
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut r);
            }
            self.at[0].snap(r.left as f32);
            self.at[1].snap(r.top as f32);
            // (it keeps the hand's speed on its way there; p612: thrown the other way it turns at once, with no swing)
            let keeps = |off: i32, v: f32| if off as f32 * v < 0.0 { v } else { v.clamp(-250.0, 250.0) };
            self.at[0].velocity = keeps(r.left - x, v.0);
            self.at[1].velocity = keeps(r.top - y, v.1);
        }
        self.at[0].set_target(x as f32);
        self.at[1].set_target(y as f32);
        self.gliding = true;
        self.wake();
    }

    /// Grow or shrink to another size: the card's edges move, the old contents give way to the new ones.
    fn grow_to(&mut self, size: u8) {
        if size == self.spec.size {
            return;
        }
        self.was = Some(self.spec.size);
        self.spec.size = size;
        self.swap.snap(0.0);
        self.swap.set_target(1.0);
        let d = dims_for(&self.spec.id, size);
        self.size[0].set_target(d.0);
        self.size[1].set_target(d.1);
        // (the window has room for both while the card changes)
        let room = |s: &Spring| (s.value.max(s.target) * self.scale).ceil() as i32;
        let px = (room(&self.size[0]), room(&self.size[1]));
        self.window(None, px);
        self.wake();
    }

    /// The button at (`x`, `y`) (dips): its place in `zones` and what it does.
    fn button_at(&self, x: f32, y: f32) -> Option<(usize, u8)> {
        let (dw, dh) = dims_for(&self.spec.id, self.spec.size);
        let z = zones(&self.spec.id, self.spec.size, Rect::new(0.0, 0.0, dw, dh));
        let i = z.iter().position(|b| b.0.contains(x, y))?;
        // (the month's name is a button only while another month is shown: it leads back to today)
        // (and with nothing playing there is nothing to pause)
        let there = match z[i].1 {
            12 => self.month.target != 0.0,
            20 => self.song.is_some(),
            _ => true,
        };
        there.then_some((i, z[i].1))
    }

    /// The pointer is over button `at` (None: over none).
    fn light_buttons(&mut self, at: Option<usize>) {
        // (while one is held, no other lights up)
        self.hot = at.filter(|b| self.held.is_none_or(|h| h == *b));
        let mut changed = false;
        for b in 0..BUTTONS {
            let lit = f32::from(u8::from(self.hot == Some(b)));
            let down = if self.held == Some(b) { lit } else { 0.0 };
            changed |= self.heat[b].target != lit || self.push[b].target != down;
            self.heat[b].set_target(lit);
            self.push[b].set_target(down);
        }
        if changed {
            self.wake();
        }
    }

    /// The Now playing widget takes over what the player says: another song fades in over the last one, its button follows.
    fn song_now(&mut self) {
        let new = PLAYING.lock().ok().and_then(|g| g.clone());
        // (just pressed: the player needs a moment before it says so itself)
        let new = match new {
            Some(mut n) if self.pressed.is_some_and(|t| t.elapsed().as_millis() < 500) => {
                n.playing = self.song_on.target > 0.5;
                Some(n)
            }
            n => n,
        };
        self.song_on.set_target(if new.as_ref().is_some_and(|n| n.playing) { 1.0 } else { 0.0 });
        let face =
            |s: &Option<Playing>| s.as_ref().map(|s| (s.title.clone(), s.artist.clone(), s.art.as_ref().map(|a| a.id)));
        if face(&new) != face(&self.song) {
            self.song_was = self.song.take();
            self.song_in.snap(0.0);
            self.song_in.set_target(1.0);
        }
        self.song = new;
        self.wake();
    }

    /// The Now playing widget's button: it changes at once, then the player is asked.
    fn play_pause(&mut self) {
        let on = self.song_on.target < 0.5;
        self.song_on.set_target(if on { 1.0 } else { 0.0 });
        if let Some(s) = self.song.as_mut() {
            s.playing = on;
        }
        self.pressed = Some(Instant::now());
        music_refresh(self.hwnd, true);
        self.wake();
    }

    /// The Month widget turns to the month `off` months away from this one.
    fn turn_to(&mut self, off: i32) {
        self.month.set_target(off.clamp(-1200, 1200) as f32);
        self.turned = (off != 0).then(Instant::now);
        self.wake();
    }

    /// Taken away: it fades out where it stands and is then gone.
    fn leave(&mut self) {
        if !self.leaving {
            self.leaving = true;
            self.show.set_params(LEAVE_S, 1.0);
            self.show.set_target(0.0);
            self.wake();
        }
    }

    /// Wanted again while it was fading out: it turns round where it is.
    fn come_back(&mut self) {
        if self.leaving {
            self.leaving = false;
            self.show.set_params(SHOW_S, 1.0);
            self.show.set_target(1.0);
            self.wake();
        }
    }

    /// One frame of whatever moves: (all at rest now, it has faded out for good).
    fn step(&mut self, gfx: &Gfx) -> (bool, bool) {
        let now = crate::pacer::now();
        let dt = self.beat_at.map_or(0.016, |t| now.duration_since(t).as_secs_f32()).clamp(0.001, 0.05);
        self.beat_at = Some(now);
        if self.still {
            let Self { at, show, size, swap, heat, push, month, song_in, song_on, lift, .. } = &mut *self;
            let few = [show, swap, month, song_in, song_on, lift];
            for s in at.iter_mut().chain(size.iter_mut()).chain(heat.iter_mut()).chain(push.iter_mut()).chain(few) {
                s.snap(s.target);
            }
        }
        if self.gliding {
            self.gliding = self.at[0].step(dt) | self.at[1].step(dt);
            let (x, y) = (self.at[0].value.round() as i32, self.at[1].value.round() as i32);
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            // (the move message comes back while the app is busy here: the glass is told directly)
            self.host.glass_follow();
            if !self.gliding {
                self.invalidate();
            }
        }
        let sizing = self.size[0].step(dt) | self.size[1].step(dt) | self.swap.step(dt);
        let mut redraw = self.show.step(dt) | sizing | self.month.step(dt) | self.lift.step(dt) | self.still;
        for s in self.heat.iter_mut().chain(self.push.iter_mut()) {
            redraw |= s.step(dt);
        }
        redraw |= self.song_in.step(dt) | self.song_on.step(dt);
        if self.song_in.value >= 1.0 && self.song_was.take().is_some() {
            redraw = true;
        }
        if !sizing && self.was.take().is_some() {
            // (the size is reached: the window closes round the card)
            self.window(None, self.full_px());
            redraw = true;
        }
        if redraw {
            self.draw(gfx);
        }
        let rest = self.still || !(self.gliding || redraw);
        if rest {
            self.beat_at = None;
            crate::pacer::rest(self.hwnd);
        }
        (rest, self.leaving && self.show.value <= 0.0)
    }

    /// Its timer: what it shows is looked at again, and drawn when that is something else now (or, whatever it shows,
    /// after a while: the look of everything may have changed in the settings).
    fn tick(&mut self, gfx: &Gfx) {
        // (the Now playing widget is drawn when the answer is another one)
        if self.spec.id == "music" {
            music_refresh(self.hwnd, false);
            return;
        }
        let same = self.face.is_some() && self.face == face_of(&self.spec.id) && self.drawn.elapsed().as_secs() < 30;
        if !same {
            self.draw(gfx);
        }
    }

    /// Make the glass again the next time the card has a clear view of the desktop.
    fn invalidate(&mut self) {
        self.need = true;
        self.blur_sum = 0;
        self.rim_sum = 0;
    }

    /// The glass timer: copy the wallpaper behind the card (blurred, and bent along the rim) when it is wanted and
    /// nothing covers the card, so a window on top never ends up in the blur. Wanted: after a move, a resize, and
    /// every so often (the wallpaper may change). A copy that looks like the last one costs nothing more.
    fn glass_tick(&mut self, gfx: &Gfx) {
        self.beat = self.beat.wrapping_add(1);
        // KEEP_OUT: the card must stay out of screen copies (else its glass copies itself and the cards next to it,
        // which goes dark and messy); if something let it back in, it goes out again and the glass is made afresh
        let mut aff = 0u32;
        let ok =
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity(self.hwnd, &mut aff) }.is_ok();
        // p556: with the clear look and the glass that screenshots can see, the card's glass never films the screen: it
        // stays in screen pictures
        let keep_in = crate::menubar::clear_glass() && crate::glasscap::see_through_on();
        if ok && keep_in && aff != windows::Win32::UI::WindowsAndMessaging::WDA_NONE.0 {
            let _ = unsafe { SetWindowDisplayAffinity(self.hwnd, windows::Win32::UI::WindowsAndMessaging::WDA_NONE) };
        } else if ok && !keep_in && aff != WDA_EXCLUDEFROMCAPTURE.0 {
            let _ = unsafe { SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE) };
            self.invalidate();
        }
        // (the clear look's glass is live: no copies of the wallpaper are needed)
        if crate::menubar::clear_glass() {
            return;
        }
        // p552: the Glass clock has no card: no copies of the wallpaper behind it
        if self.spec.id == "glassclock" {
            return;
        }
        // (never in the middle of a movement: the picture would be of a place the card has already left)
        if self.beat_at.is_some() {
            return;
        }
        if self.beat % 90 == 0 {
            self.need = true;
        }
        if !self.need || self.px.0 == 0 {
            return;
        }
        let mut r = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut r) }.is_err() || !uncovered(self.hwnd, &r, (64.0 * self.scale) as i32)
        {
            return;
        }
        self.need = false;
        let (x, y, w, h) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
        let sc = self.scale;
        let rad = corner_for(&self.spec.id, self.spec.size) * sc;
        let Some(b) = crate::refract::bar_rim(x, y, w, h, rad, sc, glass_tune(), self.rim_sum) else { return };
        self.rim_sum = b.sum;
        let mut changed = false;
        if let Some(rim) = b.rim {
            self.rim = self.res.rim_pic(rim.x0, rim.y0, rim.w, rim.h, rim.step, &rim.px, sc);
            changed = true;
        }
        if let Some(pic) = crate::refract::live_blur(&[(x, y, w, h, rad)], sc, &mut self.blur_sum) {
            self.bright = lightness(&pic.px);
            self.blur = self.res.rim_pic(pic.x0 - x, pic.y0 - y, pic.w, pic.h, pic.step, &pic.px, sc);
            changed = true;
        }
        if changed {
            self.draw(gfx);
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        if self.px.0 == 0 {
            return;
        }
        self.face = face_of(&self.spec.id);
        self.drawn = Instant::now();
        let corner = corner_for(&self.spec.id, self.spec.size);
        // (the Glass clock: its font for the digits, its tint and saturation for the glass behind it, and the next beat when
        // the minute changes: nothing needs drawing in between)
        if self.spec.id == "glassclock" {
            let c = clock_look();
            crate::gfx::set_clock_font(clock_family(gfx, c.font));
            crate::glasscap::set_window_look(self.hwnd.0 as isize, Some([c.hue, c.tint, c.sat]));
        }
        // what shows minutes or days is drawn again just as they change, not at some moment in between
        let next = match self.spec.id.as_str() {
            "glassclock" | "calendar" | "month" | "worldclock" => Some(ms_to_next_minute()),
            // (p635: these ask for what they show: looked at a little more often until it is there)
            "air" => Some(if AIR.lock().is_ok_and(|a| a.as_ref().is_some_and(|a| !a.busy)) {
                interval("air")
            } else {
                1_000
            }),
            "photos" => Some(if PHOTO.lock().is_ok_and(|s| s.as_ref().is_some_and(|s| !s.busy)) {
                interval("photos")
            } else {
                700
            }),
            "digital" => Some(if self.spec.size < 2 { ms_to_next_minute() } else { 1000 }),
            // (still waiting for the first forecast: it is looked for a little more often)
            "weather" => {
                let soon = WEATHER_CITY.load(Ordering::Relaxed) && crate::modules::weather::brief().is_none();
                Some(if soon { 10_000 } else { interval("weather") })
            }
            _ => None,
        };
        if let Some(ms) = next {
            unsafe {
                SetTimer(Some(self.hwnd), T_TICK, ms, None);
            }
        }
        // (the clear look: the card is live liquid glass, like the Control Center's)
        let clear = crate::menubar::clear_glass();
        // p552: the Glass clock is only its digits and date: no card, no blur, no outline
        let bare = self.spec.id == "glassclock";
        // the card as it is now: how much of it is there, a touch smaller while it comes and goes, and its size
        let shown = self.show.value.clamp(0.0, 1.0);
        // (p612: and a touch smaller in the hand)
        let lift = if self.still { 0.0 } else { self.lift.value.clamp(0.0, 1.0) };
        let grown = (0.92 + 0.08 * shown) * (1.0 - 0.03 * lift);
        let card = Rect::new(0.0, 0.0, self.size[0].value, self.size[1].value);
        {
            let sc = self.scale;
            if clear && !bare {
                let g = Rect::centered(card.cx(), card.cy(), (card.w - 2.0) * grown, (card.h - 2.0) * grown);
                // (p609: at rest on whole pixels, under its one-pixel rim)
                let g = if grown > 0.999 { crate::modules::widgets::px_snap(g, sc) } else { g };
                let px = Rect::new(g.x * sc, g.y * sc, g.w * sc, g.h * sc);
                self.host.set_glass_styles(&[8]);
                self.host.set_glass_bend(crate::host::bend_level());
                self.host.set_glass(&[(px, corner * grown * sc, shown)]);
            } else {
                self.host.set_glass(&[]);
            }
        }
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(err) => {
                crate::log!("desk: begin_draw failed: {err}");
                return;
            }
        };
        let hwnd = self.hwnd.0 as isize;
        {
            let Self {
                res,
                spec,
                scale,
                blur,
                rim,
                bright: light_behind,
                was,
                swap,
                heat,
                push,
                month,
                song,
                song_was,
                song_in,
                song_on,
                ..
            } = &mut *self;
            let tint = (TINT.0 + (*light_behind - 0.42) * 0.72).clamp(TINT.0, TINT.1);
            let view = View {
                heat: heat.map(|s| s.value.clamp(0.0, 1.0)),
                push: push.map(|s| s.value.clamp(0.0, 1.0)),
                month: month.value,
                song_in: song_in.value.clamp(0.0, 1.0),
                song_on: song_on.value.clamp(0.0, 1.0),
                song: song.as_ref(),
                song_was: song_was.as_ref(),
            };
            let mut p = Painter::new(dc, gfx, res, *scale, 0.0, 0.0);
            // Apple's smooth corners (the corners ease in instead of being plain quarter circles)
            p.smooth = true;
            p.clear();
            let r = card;
            p.alpha = shown;
            p.push_scale(grown, r.cx(), r.cy());
            // p616: its words are always white, as asked (609 to 615 turned them dark over a light desktop). There they get a
            // thin soft edge, so they can still be read; over anything else nothing is drawn round them
            p.drop = if clear && !bare { crate::glasscap::ink(hwnd) } else { 0.0 };
            // (the Glass clock: the glass behind it as set, how dense and, with no live glass, its tint)
            // (p552: the Glass clock has no card)
            if !bare {
                if spec.id == "glassclock" {
                    clock_veil(&mut p, r.inset(1.0), corner, clear);
                }
                // p617: and the soft dark line down its sides, as the dock and the Control Center have (as asked)
                let pale = crate::glasscap::ink(hwnd);
                if clear {
                    crate::gfx::dark_sides_on(pale, || crate::menubar::glass_skin(&p, r.inset(1.0), corner));
                } else {
                    match blur.as_ref() {
                        // the wallpaper, blurred, under a light dark tint (the words stay readable on any picture)
                        // (macOS 27's widgets: a clearer glass, only lightly darkened, with a bright frost toward the top)
                        Some(b) => {
                            p.fill_rim_rounded(b, r.inset(1.0), corner, 1.0);
                            p.fill_rounded(r.inset(1.0), corner, Color::rgba(0.05, 0.06, 0.09, tint));
                            if let Some(g) = p.path(|pb| pb.smooth_rounded_rect(r.inset(1.0), corner)) {
                                p.fill_geometry_vgrad(
                                    &g,
                                    r.y,
                                    r.bottom(),
                                    &[(0.0, Color::white(0.14)), (0.5, Color::white(0.07)), (1.0, Color::white(0.04))],
                                );
                            }
                        }
                        None => p.fill_rounded(r.inset(1.0), corner, Color::rgba(0.06, 0.07, 0.10, 0.88)),
                    }
                }
                // the wide bending edge, then the thin light along it
                // (the clear look has its own hairline edge; otherwise the wide bending edge, then the thin light along it)
                if !clear {
                    if let Some(g) = rim.as_ref() {
                        p.draw_rim_to(g, g.rect, 1.0);
                    }
                    // (the thick look's rim, or the old thin light)
                    if crate::menubar::thick_glass() {
                        crate::gfx::dark_sides_on(0.0, || crate::menubar::cc_rim(&p, r.inset(1.0), corner));
                    } else {
                        // (p624: from straight above, as every rim)
                        let (e, er) = (r.inset(0.75), corner - 0.75);
                        crate::gfx::round_light(|| {
                            p.stroke_rounded_lit_from(e, er, 1.6, &LIT, e.cx(), e.y - 100_000.0)
                        });
                    }
                }
            }
            // p607: nothing dark round the words themselves (it showed as a dark smudge behind them)
            p.shade = 0.0;
            match *was {
                // changing size: the old contents fade out first, the new ones in after them, both inside the card
                Some(old) => {
                    let t = swap.value.clamp(0.0, 1.0);
                    let clipped = p.push_round_clip(r.inset(1.0), corner - 1.0);
                    for (size, a) in [(old, 1.0 - smoothstep(0.0, 0.5, t)), (spec.size, smoothstep(0.35, 1.0, t))] {
                        let d = dims_for(&spec.id, size);
                        p.alpha = shown * a;
                        paint(&mut p, &spec.id, size, Rect::new(0.0, 0.0, d.0, d.1), &view);
                    }
                    if clipped {
                        p.pop_round_clip();
                    }
                }
                None => paint(&mut p, &spec.id, spec.size, r, &view),
            }
        }
        if let Err(err) = self.host.end_draw() {
            crate::log!("desk: end_draw failed: {err}");
        }
        self.res.end_frame();
    }
}

impl Drop for Wd {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_TICK);
            let _ = KillTimer(Some(self.hwnd), T_GLASS);
            crate::pacer::rest(self.hwnd);
            crate::glasscap::set_window_look(self.hwnd.0 as isize, None);
            let _ = DestroyWindow(self.hwnd);
        }
        if self.stale {
            let me = self.hwnd.0 as isize;
            WAITING.with(|v| v.borrow_mut().retain(|h| *h != me));
            watch_cover();
        }
        // (p635: nor is the photo)
        if self.spec.id == "photos" {
            if let Ok(mut g) = PHOTO.lock() {
                *g = None;
            }
        }
        // (the cover is not kept with nobody to show it)
        if self.spec.id == "music" {
            if let Ok(mut g) = PLAYING.lock() {
                *g = None;
            }
        }
    }
}

/// The white light along the edge of a card, as on the buttons of the control center: bright in the top left and
/// bottom right corners, fading out toward the middle.
const LIT: [(f32, Color); 6] = [
    (0.00, Color::rgba(1.0, 1.0, 1.0, 0.85)),
    (0.14, Color::rgba(1.0, 1.0, 1.0, 0.42)),
    (0.34, Color::rgba(1.0, 1.0, 1.0, 0.08)),
    (0.66, Color::rgba(1.0, 1.0, 1.0, 0.08)),
    (0.86, Color::rgba(1.0, 1.0, 1.0, 0.38)),
    (1.00, Color::rgba(1.0, 1.0, 1.0, 0.75)),
];

/// The corner radius of every card (dips), how often the glass timer looks (ms).
// (p561: rounder, as Apple's widgets)
const CORNER: f32 = 28.0;
/// The room between a card's edge and what is on it: what reaches into a corner has that much less of a radius.
const MARGIN: f32 = 16.0;
const GLASS_MS: u32 = 500;

/// The grid widgets stand on (dips): how far from the screen's edges, the gap between two, and from one small widget to the
/// next (a medium one is two small ones and the gap).
const EDGE: f32 = 8.0;
const GAP: f32 = 18.0;
const PITCH: f32 = 158.0 + GAP;

/// How long the movements take (each a spring's response in seconds; none of them bounces): coming, going, gliding into a
/// spot and changing size; and the time between two frames while something moves.
/// (p629: about a fifth quicker, at the pace of the rest of the app; a widget still takes its time to change its size)
const SHOW_S: f32 = 0.34;
const LEAVE_S: f32 = 0.22;
const GLIDE_S: f32 = 0.32;
const SIZE_S: f32 = 0.37;

/// Windows' "Animation effects" are on (off: everything goes straight to where it belongs).
fn animations_on() -> bool {
    let mut on = BOOL(1);
    let flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    let got = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), flags) };
    got.is_err() || on.as_bool()
}

/// Whether the point is on a screen that is there now.
fn on_a_screen(x: i32, y: i32) -> bool {
    !unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// The look of the glass edge: a wide band (about a quarter of a small card) that pulls the wallpaper in strongly
/// toward the edge, with a little colour fringing and no hard highlight (the thin light is drawn separately).
fn glass_tune() -> crate::refract::Tune {
    let mut t = crate::refract::Tune::from(&crate::config::GlassCfg::default());
    t.edge_light = 0.0;
    t.width = 40.0;
    t.pull = 26.0;
    t.strength = 0.9;
    t.corner = 0.6;
    t
}

/// Whether nothing but the desktop (or another widget) lies over the card, tested at five points: only then is a
/// screen copy of what is behind it really the wallpaper. p569: and no window of another app lies over the card or the
/// margin `m` its glass bends and blurs in from (one over a corner, or just past the edge, slipped between the points).
fn uncovered(me: HWND, r: &RECT, m: i32) -> bool {
    if crate::glasscap::foreign_over([r.left - m, r.top - m, r.right + m, r.bottom + m]) {
        return false;
    }
    let (w, h) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    [(0.5, 0.5), (0.15, 0.15), (0.85, 0.15), (0.15, 0.85), (0.85, 0.85)].iter().all(|&(fx, fy)| unsafe {
        let top = WindowFromPoint(POINT { x: r.left + (w * fx) as i32, y: r.top + (h * fy) as i32 });
        if top.0.is_null() || top == me {
            return true;
        }
        let root = GetAncestor(top, GA_ROOT);
        let mut name = [0u16; 40];
        let n = GetClassNameW(root, &mut name).max(0) as usize;
        matches!(String::from_utf16_lossy(&name[..n]).as_str(), "Progman" | "WorkerW" | "DynamicNotch.Desk")
    })
}

thread_local! {
    /// p612: the widgets that wait behind a window to be drawn again, and Windows' notices they wait for (none: 0).
    static WAITING: std::cell::RefCell<Vec<isize>> = const { std::cell::RefCell::new(Vec::new()) };
    static COVER_HOOKS: std::cell::Cell<[isize; 2]> = const { std::cell::Cell::new([0; 2]) };
}

/// p612: the window in front hides the whole card, as far as that can be told at a glance (a solid window of another app
/// that is as large as the card and more: one that may be see-through does not count).
fn covered(me: HWND) -> bool {
    unsafe {
        let f = GetForegroundWindow();
        if f.is_invalid() || f == me || !IsWindowVisible(f).as_bool() || IsIconic(f).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(f, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP).0 != 0 {
            return false;
        }
        let (mut a, mut b) = (RECT::default(), RECT::default());
        if GetWindowRect(f, &mut a).is_err() || GetWindowRect(me, &mut b).is_err() {
            return false;
        }
        // (a window's round corners and its clear border, about 7 pixels, hide nothing)
        let m = if IsZoomed(f).as_bool() { 0 } else { 8 };
        if a.left + m > b.left || a.top + m > b.top || a.right - m < b.right || a.bottom - m < b.bottom {
            return false;
        }
        let mut name = [0u16; 40];
        let n = GetClassNameW(f, &mut name).max(0) as usize;
        !matches!(String::from_utf16_lossy(&name[..n]).as_str(), "Progman" | "WorkerW")
    }
}

/// Windows tells the waiting widgets when another window comes to the front, or one begins to move or is put away: only
/// while there is one that waits.
fn watch_cover() {
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    let any = WAITING.with(|w| !w.borrow().is_empty());
    let now = COVER_HOOKS.with(|c| c.get());
    unsafe {
        if any && now == [0; 2] {
            let hook =
                |a: u32, b: u32| SetWinEventHook(a, b, None, Some(cover_event), 0, 0, WINEVENT_OUTOFCONTEXT).0 as isize;
            let front = hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND);
            let moves = hook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MINIMIZEEND);
            COVER_HOOKS.with(|c| c.set([front, moves]));
        } else if !any && now != [0; 2] {
            for h in now.into_iter().filter(|h| *h != 0) {
                let _ = UnhookWinEvent(HWINEVENTHOOK(h as _));
            }
            COVER_HOOKS.with(|c| c.set([0; 2]));
        }
    }
}

unsafe extern "system" fn cover_event(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    WAITING.with(|w| {
        for h in w.try_borrow().iter().flat_map(|w| w.iter()) {
            crate::genie::after(HWND(*h as *mut _), WM_LOOK, 0);
        }
    });
}

/// p612: what widget `id` shows now, as one number: the same number, the same picture (None: it cannot be told, or it
/// changes with every beat anyway).
fn face_of(id: &str) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (crate::menubar::clear_glass(), crate::menubar::thick_glass()).hash(&mut h);
    match id {
        "cpu" => (crate::modules::stats::cpu_percent(), ram_status().map(|m| m.0)).hash(&mut h),
        "memory" => {
            ram_status().map(|(pct, total, avail)| (pct, gb(total.saturating_sub(avail)), gb(avail))).hash(&mut h)
        }
        "disk" => disk_status().map(|(free, total)| (gb(free), gb(total.saturating_sub(free)))).hash(&mut h),
        "battery" => battery_cells().hash(&mut h),
        "worldclock" => {
            let t = now();
            (t.d, t.h, t.mi, cities()).hash(&mut h)
        }
        "reminders" => {
            let t = now();
            let start = (t.h * 3600 + t.mi * 60 + t.s) as i64;
            crate::remind::upcoming(200)
                .into_iter()
                .for_each(|(s, what)| ((start + s as i64 + 30) / 60, what).hash(&mut h));
            t.d.hash(&mut h)
        }
        "air" => {
            let a = air_now();
            (a.city, a.aqi, a.busy).hash(&mut h)
        }
        "photos" => {
            let (hour, by) = (crate::remind::now() / 3600, PHOTO_BY.load(Ordering::Relaxed));
            PHOTO.lock().ok()?.as_ref().map(|s| (s.of, s.busy, s.none)).hash(&mut h);
            (hour, by).hash(&mut h)
        }
        // (the rings move by the minute, so do the words)
        "progress" => {
            let t = now();
            (t.y, t.mo, t.d, t.h, t.mi).hash(&mut h)
        }
        "screentime" => {
            // (the times are told in minutes: 5 seconds more are the same picture)
            let g = USAGE.lock().ok()?;
            let u = g.as_ref()?;
            (today_key(), u.day, u.hours.iter().sum::<u32>() / 60).hash(&mut h);
            u.apps.iter().take(6).for_each(|a| (&a.1, a.2 / 60).hash(&mut h));
            APP_ICONS.lock().ok()?.iter().filter(|i| i.1.is_some()).count().hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

/// How often a widget redraws (ms).
fn interval(id: &str) -> u32 {
    match id {
        "clock" | "digital" | "glassclock" | "roundclock" => 1000,
        "reminders" => 15_000,
        "cpu" => 2000,
        "music" => 2500,
        "memory" => 3000,
        "battery" => 15_000,
        "progress" | "weather" | "screentime" => 30_000,
        "siri" => 600_000,
        _ => 60_000,
    }
}

/// The main screen's work area: width, height, left, top, and its scale.
fn work_area() -> (i32, i32, i32, i32, f32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let r = mi.rcWork;
            return (r.right - r.left, r.bottom - r.top, r.left, r.top, dx as f32 / 96.0);
        }
        (1280, 720, 0, 0, dx as f32 / 96.0)
    }
}

/// The pixel size of one dip for widgets (the screen's scale times the look's size).
pub fn scale_for(ui_scale: f32) -> f32 {
    work_area().4 * ui_scale
}

/// A widget just dragged out of the settings (which, and where it was let go), until it has found its spot.
static DROPPED: Mutex<Option<(String, i32, i32)>> = Mutex::new(None);

/// Settings: an icon was pressed. When the mouse button is let go somewhere else, that widget appears
/// there (switched on at its size, or moved if it was already on). The wait is on a thread of its own.
pub fn drag_from_icon(items: Vec<String>, id: String, ui_scale: f32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    let _ = std::thread::Builder::new().name("desk-drag".into()).spawn(move || unsafe {
        let (mut a, mut b) = (POINT::default(), POINT::default());
        let _ = GetCursorPos(&mut a);
        let t0 = std::time::Instant::now();
        while GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000 != 0 && t0.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let _ = GetCursorPos(&mut b);
        if (a.x - b.x).abs() + (a.y - b.y).abs() < 40 {
            return;
        }
        let mut specs = parse_items(&items);
        let dropped = id.clone();
        let size = specs.iter().find(|s| s.id == id).map(|s| s.size).unwrap_or(1);
        let (w, h) = dims_for(&id, size);
        let s = scale_for(ui_scale);
        let (x, y) = (b.x - (w * s / 2.0) as i32, b.y - (h * s / 2.0) as i32);
        match specs.iter_mut().find(|s| s.id == id) {
            Some(sp) => {
                sp.x = x;
                sp.y = y;
            }
            None => specs.push(Spec { id, size, x, y }),
        }
        if let Ok(mut d) = DROPPED.lock() {
            *d = Some((dropped, x, y));
        }
        crate::config::set_value("desk", "items", &list_value(&specs));
    });
}

// -- what is shown ----------------------------------------------------------------------------------------

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

struct Tm {
    y: i32,
    mo: i32,
    d: i32,
    dow: i32,
    h: i32,
    mi: i32,
    s: i32,
}

fn now() -> Tm {
    let t = unsafe { GetLocalTime() };
    Tm {
        y: t.wYear as i32,
        mo: t.wMonth as i32,
        d: t.wDay as i32,
        dow: t.wDayOfWeek as i32,
        h: t.wHour as i32,
        mi: t.wMinute as i32,
        s: t.wSecond as i32,
    }
}

fn txt(p: &mut Painter, s: &str, r: Rect, size: f32, a: f32, bold: bool, center: bool) {
    let mut st = TextStyle::new(size, Color::white(a));
    if bold {
        st = st.semibold();
    }
    if center {
        st = st.center();
    }
    p.text(s, r, &st);
}

/// The family the Glass clock's digits are drawn with (empty when the font is not installed: the display font).
fn clock_family(gfx: &Gfx, font: u8) -> &'static str {
    let fam = CLOCK_FONTS[(font as usize).min(CLOCK_FONTS.len() - 1)].2;
    if font > 0 && gfx.font_installed(fam) {
        fam
    } else {
        ""
    }
}

/// Milliseconds until the minute changes (the clocks without seconds and the calendars need no drawing in between).
fn ms_to_next_minute() -> u32 {
    let t = unsafe { GetLocalTime() };
    ((60 - t.wSecond as i32) * 1000 - t.wMilliseconds as i32 + 30).clamp(30, 60_030) as u32
}

/// A colour of this hue (degrees), fully vivid.
fn hue_rgb(h: f32) -> (f32, f32, f32) {
    let h6 = h.rem_euclid(360.0) / 60.0;
    let x = 1.0 - (h6 % 2.0 - 1.0).abs();
    match h6 as i32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    }
}

/// The Glass clock's card: how dense the glass behind it is (the live glass is behind it at every level), and, where there is no
/// live glass, its tint as a wash.
fn clock_veil(p: &mut Painter, r: Rect, rad: f32, live: bool) {
    let c = clock_look();
    if c.opacity > 0.004 {
        p.fill_rounded(r, rad, Color::rgba(0.03, 0.04, 0.06, 0.70 * c.opacity));
    }
    if !live && c.tint > 0.004 {
        let (cr, cg, cb) = hue_rgb(c.hue);
        p.fill_rounded(r, rad, Color::rgba(cr, cg, cb, 0.45 * c.tint));
    }
}

/// The Glass clock: the date over big digits that look like glass, in the middle of the card.
fn glassclock(p: &mut Painter, _size: u8, r: Rect) {
    let c = clock_look();
    let t = now();
    // everything is laid out for a card 300 x 128 dips (100 high without the date) and grows with it
    let k = r.h / if c.date { 128.0 } else { 100.0 };
    let time = if c.h24 { format!("{:02}:{:02}", t.h, t.mi) } else { format!("{}:{:02}", clock12(t.h), t.mi) };
    let mut top = 0.0;
    if c.date {
        // "15 Sunday": the day, then its name
        let date = format!("{} {}", t.d, DAYS[t.dow as usize]);
        let st = TextStyle::new(15.0 * k, Color::white(0.80)).clock_font().weight(500).center();
        // (p552: a soft shadow, so the date reads on any wallpaper without a card)
        p.text_blurred(
            &date,
            Rect::new(r.x, r.y + 13.0 * k, r.w, 24.0 * k),
            &TextStyle { color: Color::black(0.35), ..st },
            3.0 * k,
        );
        p.text(&date, Rect::new(r.x, r.y + 12.0 * k, r.w, 24.0 * k), &st);
        top = 30.0 * k;
    }
    // the digits: as big as the card allows, smaller when the font is wide
    let mut size = 84.0 * k;
    let mut st = TextStyle::new(size, Color::white(1.0)).clock_font().weight(c.weight).center();
    let (w, _) = p.measure(&time, &st);
    let avail = r.w - 40.0 * k;
    if w > avail && w > 1.0 {
        size *= avail / w;
        st = TextStyle { size, ..st };
    }
    let (_, h) = p.measure(&time, &st);
    let cy = if c.date { r.y + top + (r.h - top - 8.0 * k) * 0.5 } else { r.y + r.h * 0.5 };
    let area = Rect::new(r.x, cy - h * 0.5, r.w, h);
    if c.glass_digits {
        // a soft shadow under them, then the glass lettering (plain white if that cannot be made)
        p.text_blurred(&time, area.translate(0.0, 3.0 * k), &TextStyle { color: Color::black(0.30), ..st }, 4.0 * k);
        if !p.glass_text(&time, area, &st, 1.4 * k.max(0.7), 0.24) {
            p.text(&time, area, &st);
        }
    } else {
        p.text(&time, area, &st);
    }
}

/// What a widget's drawing needs to know beside its size: how lit and how pressed in its buttons are, and the month shown.
struct View<'a> {
    heat: [f32; BUTTONS],
    push: [f32; BUTTONS],
    month: f32,
    /// What is playing, and what gives way to it (see `Wd`).
    song_in: f32,
    song_on: f32,
    song: Option<&'a Playing>,
    song_was: Option<&'a Playing>,
}

/// The most buttons a widget has.
const BUTTONS: usize = 6;

fn paint(p: &mut Painter, id: &str, size: u8, r: Rect, v: &View) {
    match id {
        "clock" => clock(p, size, r),
        "digital" => digital(p, size, r),
        "glassclock" => glassclock(p, size, r),
        "calendar" => calendar(p, size, r),
        "progress" => progress(p, size, r),
        "weather" => weather(p, size, r),
        "music" => music(p, size, r, v),
        "battery" => battery(p, size, r),
        "month" => month(p, size, r, v),
        "screentime" => screentime(p, size, r),
        "roundclock" => roundclock(p, size, r),
        "worldclock" => worldclock(p, size, r, v),
        "reminders" => todo(p, size, r, v),
        "air" => air(p, size, r),
        "photos" => photos(p, size, r),
        "siri" => siri(p, size, r, v),
        "cpu" => {
            let cpu = crate::modules::stats::cpu_percent();
            let ram = ram_status().map(|m| m.0);
            let sub = match ram {
                Some(r) => format!("Memory {r}%"),
                None => String::new(),
            };
            let (f, m) = match cpu {
                Some(c) => (Some(c as f32 / 100.0), format!("{c}%")),
                None => (None, "\u{2014}".to_string()),
            };
            gauge(p, size, r, "Processor", f, &m, "Load right now", &sub, Icon::Cpu);
        }
        "memory" => match ram_status() {
            Some((pct, total, avail)) => {
                let used = total.saturating_sub(avail);
                gauge(
                    p,
                    size,
                    r,
                    "Memory",
                    Some(pct as f32 / 100.0),
                    &format!("{pct}%"),
                    &format!("{} of {} used", gb(used), gb(total)),
                    &format!("{} free", gb(avail)),
                    Icon::Ram,
                );
            }
            None => gauge(p, size, r, "Memory", None, "\u{2014}", "", "", Icon::Ram),
        },
        "disk" => match disk_status() {
            Some((free, total)) => {
                let used = total.saturating_sub(free);
                let pct = if total > 0 { (used as f64 / total as f64 * 100.0).round() as u32 } else { 0 };
                gauge(
                    p,
                    size,
                    r,
                    "Disk (C:)",
                    Some(pct as f32 / 100.0),
                    &format!("{pct}%"),
                    &format!("{} free of {}", gb(free), gb(total)),
                    &format!("{} used", gb(used)),
                    Icon::Folder,
                );
            }
            None => gauge(p, size, r, "Disk", None, "\u{2014}", "", "", Icon::Folder),
        },
        _ => {}
    }
}

/// A ring that fills up (`frac` 0..1), with `main` inside it.
fn ring(p: &mut Painter, cx: f32, cy: f32, rad: f32, width: f32, frac: Option<f32>) {
    p.stroke_circle(cx, cy, rad, width, Color::white(0.14));
    if let Some(f) = frac {
        let f = f.clamp(0.0, 1.0);
        if f > 0.004 {
            p.arc(cx, cy, rad, 0.0, f * std::f32::consts::TAU, width, Color::white(0.95));
        }
    }
}

/// The common face of the load widgets: a ring and words, laid out for each size.
#[allow(clippy::too_many_arguments)]
fn gauge(
    p: &mut Painter,
    size: u8,
    r: Rect,
    title: &str,
    frac: Option<f32>,
    main: &str,
    sub1: &str,
    sub2: &str,
    icon: Icon,
) {
    match size {
        // (p635: laid out as Apple's widgets with one number: its name, the number, two dim lines and a bar)
        0 => level_face(p, r, title, main, [sub1, sub2], frac, false),
        1 => {
            level_face(p, r, title, main, [sub1, sub2], frac, false);
            p.icon(icon, Rect::centered(r.right() - 27.0, r.y + 25.0, 17.0, 17.0), wa(0.95));
        }
        _ => {
            let rad = 98.0;
            let (cx, cy) = (r.cx(), r.y + 26.0 + rad);
            ring(p, cx, cy, rad, 15.0, frac);
            txt(p, main, Rect::centered(cx, cy, rad * 1.6, 56.0), 44.0, 1.0, true, true);
            txt(p, title, Rect::new(r.x, cy + rad + 14.0, r.w, 24.0), 17.0, 0.95, true, true);
            txt(p, sub1, Rect::new(r.x + 10.0, cy + rad + 40.0, r.w - 20.0, 20.0), 13.0, 0.95, false, true);
            txt(p, sub2, Rect::new(r.x + 10.0, cy + rad + 60.0, r.w - 20.0, 20.0), 13.0, DIM, false, true);
        }
    }
}

fn digital(p: &mut Painter, size: u8, r: Rect) {
    let t = now();
    let time = hm(t.h, t.mi);
    // (with 24 hours there is no half of the day to name)
    let half = match (h24(), t.h >= 12) {
        (true, _) => "",
        (_, true) => "PM",
        _ => "AM",
    };
    let (day, month) = (DAYS[t.dow as usize], MONTHS[(t.mo - 1) as usize]);
    let date = format!("{day}, {month} {}", t.d);
    match size {
        0 => {
            // the time in the middle, its half of the day above it, the date below
            txt(p, half, Rect::new(r.x, r.y + MARGIN + 6.0, r.w, 18.0), 13.0, DIM, true, true);
            txt(p, &time, Rect::new(r.x, r.cy() - 29.0, r.w, 56.0), 48.0, 1.0, true, true);
            let short = format!("{} {}", &day[..3], t.d);
            txt(p, &short, Rect::new(r.x, r.bottom() - MARGIN - 24.0, r.w, 18.0), 13.0, DIM, true, true);
        }
        1 => {
            let st = TextStyle::new(72.0, Color::white(1.0)).semibold();
            let (w, _) = p.measure(&time, &st);
            txt(p, &time, Rect::new(r.x + 20.0, r.y + 18.0, r.w - 36.0, 88.0), 72.0, 1.0, true, false);
            txt(p, half, Rect::new(r.x + 28.0 + w, r.y + 71.0, 50.0, 22.0), 16.0, DIM, true, false);
            txt(p, &date, Rect::new(r.x + 24.0, r.bottom() - 46.0, r.w - 40.0, 22.0), 15.0, DIM, true, false);
        }
        _ => {
            txt(p, &time, Rect::new(r.x, r.y + 52.0, r.w, 116.0), 100.0, 1.0, true, true);
            let under = if half.is_empty() { format!("{:02} s", t.s) } else { format!("{half}  \u{b7}  {:02} s", t.s) };
            txt(p, &under, Rect::new(r.x, r.y + 164.0, r.w, 24.0), 15.0, DIM, true, true);
            txt(p, &date, Rect::new(r.x, r.y + 216.0, r.w, 26.0), 18.0, 1.0, true, true);
            let doy = day_of_year(t.y, t.mo, t.d);
            let all = if days_in_month(t.y, 2) == 29 { 366 } else { 365 };
            txt(p, &format!("Day {doy} of {all}"), Rect::new(r.x, r.y + 244.0, r.w, 22.0), 13.0, DIM, false, true);
        }
    }
}

fn progress(p: &mut Painter, size: u8, r: Rect) {
    let t = now();
    let day = (t.h * 3600 + t.mi * 60 + t.s) as f32 / 86400.0;
    let dim = days_in_month(t.y, t.mo) as f32;
    let month = ((t.d - 1) as f32 + day) / dim;
    let ylen = if days_in_month(t.y, 2) == 29 { 366.0 } else { 365.0 };
    let year = ((day_of_year(t.y, t.mo, t.d) - 1) as f32 + day) / ylen;
    let pct = |f: f32| format!("{}%", (f * 100.0).floor() as i32);
    let rows = [("Day", day), ("Month", month), ("Year", year)];
    match size {
        0 => gauge(p, 0, r, "Today", Some(day), &pct(day), "", "", Icon::Pulse),
        1 => {
            let rad = 34.0;
            for (i, (name, f)) in rows.iter().enumerate() {
                let cx = r.x + r.w / 6.0 + i as f32 * r.w / 3.0;
                let cy = r.y + 62.0;
                ring(p, cx, cy, rad, 8.0, Some(*f));
                txt(p, &pct(*f), Rect::centered(cx, cy, rad * 1.6, 24.0), 16.0, 1.0, true, true);
                txt(p, name, Rect::new(cx - 50.0, cy + rad + 14.0, 100.0, 20.0), 13.0, DIM, false, true);
            }
        }
        _ => {
            let rad = 44.0;
            for (i, (name, f)) in rows.iter().enumerate() {
                let cx = r.x + r.w / 6.0 + i as f32 * r.w / 3.0;
                let cy = r.y + 70.0;
                ring(p, cx, cy, rad, 10.0, Some(*f));
                txt(p, &pct(*f), Rect::centered(cx, cy, rad * 1.6, 28.0), 19.0, 1.0, true, true);
                txt(p, name, Rect::new(cx - 50.0, cy + rad + 12.0, 100.0, 20.0), 13.0, DIM, false, true);
            }
            let lines = [
                format!("{} of {} hours left today", 24 - t.h - i32::from(t.mi > 0 || t.s > 0), 24),
                format!("Day {} of {}", t.d, days_in_month(t.y, t.mo)),
                format!("Day {} of {}", day_of_year(t.y, t.mo, t.d), ylen as i32),
            ];
            for (i, l) in lines.iter().enumerate() {
                let y = r.y + 196.0 + i as f32 * 36.0;
                p.fill_circle(r.x + 30.0, y + 12.0, 5.0, Color::white(0.9));
                txt(p, rows[i].0, Rect::new(r.x + 46.0, y, 80.0, 24.0), 14.0, 0.95, true, false);
                txt(p, l, Rect::new(r.x + 120.0, y, r.w - 134.0, 24.0), 13.0, DIM, false, false);
            }
        }
    }
}

fn ram_status() -> Option<(u32, u64, u64)> {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m).ok()? };
    Some((m.dwMemoryLoad, m.ullTotalPhys, m.ullAvailPhys))
}

fn disk_status() -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(w!("C:\\"), Some(&mut free as *mut u64), Some(&mut total as *mut u64), None).ok()? };
    Some((free, total))
}

/// "Up for 3 d 4 h" (the time since the computer started).
#[allow(dead_code)]
fn uptime_text() -> String {
    let s = unsafe { GetTickCount64() } / 1000;
    format!("{} d {} h", s / 86400, s % 86400 / 3600)
}

// -- 513: the widgets drawn after macOS's own, in white only (the glass under them stays ours) -------------

/// How white the quieter words are (a label, a unit, a time): clearly second, still easy to read.
const DIM: f32 = 0.88;
/// With the clear look off: how dark the tint over the wallpaper is, over a dark one and over a white one.
const TINT: (f32, f32) = (0.20, 0.56);

/// How light a blurred piece of wallpaper is where words may lie on it (0 - 1): its mean, drawn toward its lightest spot.
fn lightness(px: &[u32]) -> f32 {
    let (mut sum, mut top) = (0.0f32, 0.0f32);
    for v in px {
        let part = |s: u32| (v >> s & 0xFF) as f32 / 255.0;
        let l = 0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0);
        sum += l;
        top = top.max(l);
    }
    0.4 * sum / px.len().max(1) as f32 + 0.6 * top
}

/// White at `a` (the widgets are monochrome).
fn wa(a: f32) -> Color {
    Color::white(a)
}

/// A line of text whose capitals are centred on `cy`: starting at `x` (`al` 0), centred on it (1) or ending at it (2);
/// `w` is the weight (400 regular, 600 semibold).
#[allow(clippy::too_many_arguments)]
fn tl(p: &mut Painter, s: &str, x: f32, cy: f32, size: f32, a: f32, w: u16, al: u8) {
    tl_in(p, s, x, cy, size, a, w, al, 420.0);
}

/// Like `tl`, at most `bw` wide (longer words end in three dots).
#[allow(clippy::too_many_arguments)]
fn tl_in(p: &mut Painter, s: &str, x: f32, cy: f32, size: f32, a: f32, w: u16, al: u8, bw: f32) {
    // (a line's box is centred on the whole line; capitals sit a little above that)
    let y = cy + size * 0.09 - size;
    let mut st = TextStyle::new(size, wa(a)).weight(w);
    let r = match al {
        1 => {
            st = st.center();
            Rect::new(x - bw * 0.5, y, bw, size * 2.0)
        }
        2 => {
            st = st.right();
            Rect::new(x - bw, y, bw, size * 2.0)
        }
        _ => Rect::new(x, y, bw, size * 2.0),
    };
    p.text(s, r, &st);
}

/// A widget with nothing to show: a sign, what it is, and what makes it fill up.
fn empty(p: &mut Painter, r: Rect, icon: Icon, title: &str, lines: [&str; 2]) {
    let cy = r.cy();
    p.icon(icon, Rect::centered(r.cx(), cy - 31.0, 30.0, 30.0), wa(DIM));
    tl_in(p, title, r.cx(), cy + 5.0, 14.0, 1.0, 600, 1, r.w - 2.0 * MARGIN);
    for (i, l) in lines.iter().enumerate() {
        tl_in(p, l, r.cx(), cy + 24.0 + i as f32 * 15.0, 11.5, DIM, 400, 1, r.w - 2.0 * MARGIN);
    }
}

/// Windows shows the time with 24 hours.
fn h24() -> bool {
    crate::app::clock_parts().3.is_empty()
}

/// "14:05" or "2:05", as Windows shows the time.
fn hm(h: i32, mi: i32) -> String {
    format!("{}:{mi:02}", if h24() { h } else { clock12(h) })
}

/// The hour alone, for a scale: "14" or "2".
fn hour_name(h: i32) -> String {
    (if h24() { h.rem_euclid(24) } else { clock12(h) }).to_string()
}

/// The day the week starts with, as set in Windows (0 = Sunday).
pub(crate) fn week_start() -> i32 {
    // (LOCALE_IFIRSTDAYOFWEEK: "0" is Monday, "6" Sunday)
    let mut b = [0u16; 4];
    let n = unsafe { windows::Win32::Globalization::GetLocaleInfoEx(PCWSTR::null(), 0x100C, Some(&mut b)) };
    match b[0] {
        c @ 0x30..=0x36 if n > 0 => (c as i32 - 0x30 + 1) % 7,
        _ => 0,
    }
}

/// "12°" (never "-0°").
fn deg(v: f32) -> String {
    let n = v.round() as i32;
    format!("{}\u{b0}", if n == 0 { 0 } else { n })
}

/// "3h 52m", "24m".
fn dur(secs: u32) -> String {
    let m = secs / 60;
    if m >= 60 {
        format!("{}h {}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

/// What can be clicked on a widget (dips inside the card) and what it does: 1 the Siri pill, 2 Siri listening,
/// 3 a part of the screen to Siri, 10 / 11 the month before / after, 12 back to this month, 20 play
/// or pause. The rest of a card is a handle to drag it by.
fn zones(id: &str, size: u8, r: Rect) -> Vec<(Rect, u8)> {
    match id {
        "siri" => siri_parts(size, r).into_iter().map(|(z, a, _)| (z, a)).collect(),
        "month" => {
            let f = month_face_rect(size, r);
            let k = f.w / 158.0;
            vec![
                (Rect::centered(f.x + 116.0 * k, f.y + 23.0 * k, 24.0 * k, 26.0 * k), 10),
                (Rect::centered(f.x + 139.0 * k, f.y + 23.0 * k, 22.0 * k, 26.0 * k), 11),
                (Rect::centered(f.x + 56.0 * k, f.y + 23.0 * k, 92.0 * k, 26.0 * k), 12),
            ]
        }
        "music" => vec![(music_parts(size, r).3, 20)],
        // p635: a city (another one takes its place), a reminder's circle (it is done), the photo (the next one)
        "worldclock" => city_rows(size, r).into_iter().zip(30..).collect(),
        "reminders" => {
            let n = crate::remind::upcoming(6).len();
            let at = todo_rows(size, r).into_iter().take(n);
            at.zip(40..).map(|((cx, cy), a)| (Rect::centered(cx, cy, 26.0, 26.0), a)).collect()
        }
        "photos" => vec![(r.inset(34.0), 50)],
        _ => Vec::new(),
    }
}

/// A click the app has to answer (Siri lives in the app): what, and the card's bottom centre on the screen.
static ACTION: Mutex<Option<(u8, i32, i32)>> = Mutex::new(None);

/// A widget asked for Siri: 1 the pill, 2 listening, 3 a part of the screen (with the card's bottom centre); or, from its
/// menu, 4 for the Widgets page of the settings.
pub fn take_action() -> Option<(u8, i32, i32)> {
    ACTION.lock().ok().and_then(|mut a| a.take())
}

// -- the weather's symbols (drawn like Apple's, filled white) ---------------------------------------------

/// A cloud `s` wide around (cx, cy), as one shape (so nothing shows twice where its parts overlap).
fn cloud(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let (cx, cy) = (cx - 0.025 * s, cy + 0.075 * s);
    if let Some(g) = p.path(|b| {
        b.circle(cx - 0.20 * s, cy + 0.02 * s, 0.19 * s, true);
        b.circle(cx + 0.03 * s, cy - 0.10 * s, 0.26 * s, true);
        b.circle(cx + 0.27 * s, cy + 0.05 * s, 0.17 * s, true);
        b.rounded_rect(Rect::new(cx - 0.39 * s, cy, 0.83 * s, 0.215 * s), 0.105 * s, true);
    }) {
        p.fill_geometry(&g, c);
    }
}

fn sun(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    p.fill_circle(cx, cy, 0.19 * s, c);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4;
        let (dx, dy) = (a.cos(), a.sin());
        p.line(cx + dx * 0.31 * s, cy + dy * 0.31 * s, cx + dx * 0.44 * s, cy + dy * 0.44 * s, 0.075 * s, c);
    }
}

/// A crescent moon of radius `r`, its bite toward the top right.
fn crescent(p: &Painter, cx: f32, cy: f32, r: f32, c: Color) {
    let (ox, oy, r2) = (0.46 * r, -0.46 * r, 0.80 * r);
    let d = (ox * ox + oy * oy).sqrt();
    let phi = oy.atan2(ox);
    let d0 = ((r * r + d * d - r2 * r2) / (2.0 * r * d)).clamp(-1.0, 1.0).acos();
    let p0 = ((r2 * r2 + d * d - r * r) / (2.0 * r2 * d)).clamp(-1.0, 1.0).acos();
    let n = 40;
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(2 * n + 2);
    for i in 0..=n {
        let a = phi + d0 + (std::f32::consts::TAU - 2.0 * d0) * i as f32 / n as f32;
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
    // back along the bite (the part of the second circle inside the first)
    let back = phi + std::f32::consts::PI;
    for i in 0..=n {
        let a = back + p0 - 2.0 * p0 * i as f32 / n as f32;
        pts.push((cx + ox + r2 * a.cos(), cy + oy + r2 * a.sin()));
    }
    if let Some(g) = p.path(|b| {
        b.move_to(pts[0].0, pts[0].1);
        for q in &pts[1..] {
            b.line_to(q.0, q.1);
        }
        b.close();
    }) {
        p.fill_geometry(&g, c);
    }
}

/// A four-pointed sparkle.
fn sparkle(p: &Painter, cx: f32, cy: f32, r: f32, c: Color) {
    if let Some(g) = p.path(|b| {
        b.move_to(cx, cy - r);
        b.quad_to(cx + r * 0.12, cy - r * 0.12, cx + r, cy);
        b.quad_to(cx + r * 0.12, cy + r * 0.12, cx, cy + r);
        b.quad_to(cx - r * 0.12, cy + r * 0.12, cx - r, cy);
        b.quad_to(cx - r * 0.12, cy - r * 0.12, cx, cy - r);
        b.close();
    }) {
        p.fill_geometry(&g, c);
    }
}

fn moon_stars(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    crescent(p, cx - 0.06 * s, cy + 0.06 * s, 0.31 * s, c);
    sparkle(p, cx + 0.23 * s, cy - 0.27 * s, 0.13 * s, c);
    sparkle(p, cx + 0.36 * s, cy - 0.06 * s, 0.075 * s, c);
}

fn drops(p: &Painter, cx: f32, top: f32, s: f32, c: Color, n: usize, len: f32) {
    for i in 0..n {
        let x = cx + (i as f32 - (n as f32 - 1.0) * 0.5) * 0.17 * s;
        p.line(x + 0.03 * s, top, x - 0.03 * s, top + len * s, 0.06 * s, c);
    }
}

fn bolt(p: &Painter, cx: f32, top: f32, s: f32, c: Color) {
    let pts = [(0.05, 0.0), (-0.09, 0.17), (-0.01, 0.17), (-0.05, 0.31), (0.10, 0.12), (0.02, 0.12), (0.07, 0.0)];
    if let Some(g) = p.path(|b| {
        b.move_to(cx + pts[0].0 * s, top + pts[0].1 * s);
        for q in &pts[1..] {
            b.line_to(cx + q.0 * s, top + q.1 * s);
        }
        b.close();
    }) {
        p.fill_geometry(&g, c);
    }
}

/// The sun going down (`up` false) or coming up over the horizon.
fn sun_edge(p: &Painter, cx: f32, cy: f32, s: f32, up: bool, c: Color) {
    let hy = cy + 0.20 * s;
    p.line(cx - 0.42 * s, hy, cx + 0.42 * s, hy, 0.06 * s, c);
    if let Some(g) = p.path(|b| {
        b.move_to(cx - 0.19 * s, hy - 0.04 * s);
        b.arc_to(cx + 0.19 * s, hy - 0.04 * s, 0.19 * s, true);
        b.close();
    }) {
        p.fill_geometry(&g, c);
    }
    for a in [-160.0f32, -125.0, -55.0, -20.0] {
        let a = a.to_radians();
        let (dx, dy) = (a.cos(), a.sin());
        let (x0, y0) = (cx + dx * 0.27 * s, hy - 0.04 * s + dy * 0.27 * s);
        p.line(x0, y0, x0 + dx * 0.10 * s, y0 + dy * 0.10 * s, 0.06 * s, c);
    }
    // the arrow
    let (t, b) = (cy - 0.44 * s, cy - 0.16 * s);
    p.line(cx, t, cx, b, 0.06 * s, c);
    let (tip, wing) = if up { (t, t + 0.10 * s) } else { (b, b - 0.10 * s) };
    p.line(cx, tip, cx - 0.09 * s, wing, 0.06 * s, c);
    p.line(cx, tip, cx + 0.09 * s, wing, 0.06 * s, c);
}

/// A weather symbol in `r`: 0 clear, 1 partly cloudy, 2 cloudy, 3 fog, 4 drizzle, 5 rain, 6 snow, 7 storm, 8 sunset,
/// 9 sunrise.
fn sym(p: &Painter, kind: u8, night: bool, r: Rect, a: f32) {
    let (cx, cy, s) = (r.cx(), r.cy(), r.w.min(r.h));
    let c = wa(a);
    match kind {
        0 if night => moon_stars(p, cx, cy, s, c),
        0 => sun(p, cx, cy, s, c),
        1 => {
            if night {
                crescent(p, cx - 0.16 * s, cy - 0.18 * s, 0.20 * s, wa(a * 0.6));
            } else {
                sun(p, cx - 0.17 * s, cy - 0.17 * s, 0.62 * s, wa(a * 0.6));
            }
            cloud(p, cx + 0.07 * s, cy + 0.08 * s, 0.84 * s, c);
        }
        2 => cloud(p, cx, cy, s, c),
        3 => {
            cloud(p, cx, cy - 0.12 * s, 0.86 * s, c);
            p.line(cx - 0.36 * s, cy + 0.26 * s, cx + 0.30 * s, cy + 0.26 * s, 0.06 * s, c);
            p.line(cx - 0.26 * s, cy + 0.40 * s, cx + 0.38 * s, cy + 0.40 * s, 0.06 * s, c);
        }
        4 | 5 => {
            cloud(p, cx, cy - 0.14 * s, 0.86 * s, c);
            drops(p, cx, cy + 0.22 * s, s, c, 3, if kind == 4 { 0.08 } else { 0.14 });
        }
        6 => {
            cloud(p, cx, cy - 0.14 * s, 0.86 * s, c);
            for i in 0..3 {
                let x = cx + (i as f32 - 1.0) * 0.18 * s;
                p.fill_circle(x, cy + 0.27 * s + (i % 2) as f32 * 0.09 * s, 0.045 * s, c);
            }
        }
        7 => {
            cloud(p, cx, cy - 0.14 * s, 0.86 * s, c);
            bolt(p, cx, cy + 0.14 * s, s, c);
            p.line(cx - 0.20 * s, cy + 0.24 * s, cx - 0.24 * s, cy + 0.33 * s, 0.06 * s, c);
            p.line(cx + 0.22 * s, cy + 0.24 * s, cx + 0.18 * s, cy + 0.33 * s, 0.06 * s, c);
        }
        8 | 9 => sun_edge(p, cx, cy, s, kind == 9, c),
        _ => cloud(p, cx, cy, s, c),
    }
}

/// The place, then the small location arrow after it.
fn place_line(p: &mut Painter, place: &str, x: f32, cy: f32, size: f32, room: f32) {
    let st = TextStyle::new(size, wa(1.0)).weight(600);
    let (w, _) = p.measure(place, &st);
    let w = w.min(room);
    tl_in(p, place, x, cy, size, 1.0, 600, 0, w + 0.5);
    let (ax, ay, s) = (x + w + size * 0.62, cy, size * 0.66);
    let pts = [(0.45, -0.45), (-0.45, -0.06), (-0.04, 0.04), (0.06, 0.45)];
    if let Some(g) = p.path(|b| {
        b.move_to(ax + pts[0].0 * s, ay + pts[0].1 * s);
        for q in &pts[1..] {
            b.line_to(ax + q.0 * s, ay + q.1 * s);
        }
        b.close();
    }) {
        p.fill_geometry(&g, wa(1.0));
    }
}

/// "8PM", "12AM", "8:23PM".
/// (with 24 hours: "20", "0", "20:23")
fn ampm(h: u32, m: Option<u32>) -> String {
    if h24() {
        return match m {
            Some(m) => format!("{}:{m:02}", h % 24),
            None => format!("{:02}", h % 24),
        };
    }
    let h12 = match h % 12 {
        0 => 12,
        n => n,
    };
    let half = if h % 24 >= 12 { "PM" } else { "AM" };
    match m {
        Some(m) => format!("{h12}:{m:02}{half}"),
        None => format!("{h12}{half}"),
    }
}

/// A city is set for the forecast (else the Weather widget says that one is missing).
static WEATHER_CITY: AtomicBool = AtomicBool::new(true);

pub fn set_weather_city(set: bool) {
    WEATHER_CITY.store(set, Ordering::Relaxed);
}

/// The Weather widget before its first forecast: its own layout, with soft shapes where the words and numbers will be.
fn weather_soon(p: &mut Painter, size: u8, r: Rect) {
    let (x, y) = (r.x + MARGIN, r.y + MARGIN);
    let right = r.right() - MARGIN;
    let bar =
        |p: &mut Painter, x: f32, y: f32, w: f32, h: f32| p.fill_rounded(Rect::new(x, y, w, h), h * 0.5, wa(0.16));
    bar(p, x, y + 1.0, 78.0, 12.0);
    p.fill_rounded(Rect::new(x, y + 23.0, 54.0, 32.0), 10.0, wa(0.16));
    if size == 0 {
        tl_in(p, "Waiting for the", x, r.bottom() - 38.0, 12.0, DIM, 500, 0, right - x);
        tl_in(p, "forecast\u{2026}", x, r.bottom() - 22.0, 12.0, DIM, 500, 0, right - x);
        return;
    }
    tl(p, "Waiting for the forecast\u{2026}", right, y + 7.0, 12.0, DIM, 500, 2);
    p.fill_rect(Rect::new(x, r.y + 79.2, right - x, 1.0), wa(0.18));
    for i in 0..6 {
        let cx = r.x + 28.0 + i as f32 * (r.w - 56.0) / 5.0;
        bar(p, cx - 11.0, r.y + 91.0, 22.0, 8.0);
        p.fill_circle(cx, r.y + 118.8, 9.0, wa(0.16));
        bar(p, cx - 9.0, r.y + 138.0, 18.0, 9.0);
    }
    if size > 1 {
        p.fill_rect(Rect::new(x, r.y + 157.7, right - x, 1.0), wa(0.18));
        for i in 0..5 {
            let cy = r.y + 185.1 + i as f32 * 29.55;
            bar(p, x, cy - 5.0, 30.0, 10.0);
            p.fill_circle(r.x + 75.0, cy, 9.0, wa(0.16));
            bar(p, r.x + 128.0, cy - 5.0, right - r.x - 128.0, 10.0);
        }
    }
}

/// "3 hr. ago" under a forecast that is no longer fresh: the last try failed, or none was made for two hours.
fn forecast_age() -> Option<String> {
    let (tried, age) = crate::modules::weather::brief_state();
    let m = age?.as_secs() / 60;
    if m < 2 || (tried == Tried::Fine && m < 120) {
        return None;
    }
    Some(match m {
        0..=59 => format!("{m} min. ago"),
        60..=1439 => format!("{} hr. ago", m / 60),
        1440..=2879 => "1 day ago".to_string(),
        _ => format!("{} days ago", m / 1440),
    })
}

fn weather(p: &mut Painter, size: u8, r: Rect) {
    let Some(b) = crate::modules::weather::brief() else {
        let tried = crate::modules::weather::brief_state().0;
        if WEATHER_CITY.load(Ordering::Relaxed) && tried == Tried::Failed {
            empty(p, r, Icon::Cloud, "No Forecast", ["It could not be loaded.", "Open the notch to retry."]);
        } else if WEATHER_CITY.load(Ordering::Relaxed) && tried == Tried::NoSuchCity {
            empty(p, r, Icon::Cloud, "City Not Found", ["Check it in Settings,", "under Weather"]);
        } else if WEATHER_CITY.load(Ordering::Relaxed) {
            weather_soon(p, size, r);
        } else {
            empty(p, r, Icon::Cloud, "No City Set", ["Set one in Settings,", "under Weather"]);
        }
        return;
    };
    let (lo, hi) = b.days.first().map(|d| (d.lo, d.hi)).unwrap_or((b.temp, b.temp));
    let (x, y) = (r.x, r.y);
    let (kind, night) = b.sym();
    let old = forecast_age();
    if size == 0 {
        if let Some(t) = &old {
            tl_in(p, t, x + 17.0, y + 82.0, 10.6, DIM, 500, 0, r.w - 30.0);
        }
        // (p635: macOS 27's, measured on nine pictures: the temperature is thin, the high comes before the low)
        place_line(p, &b.place, x + 17.0, y + 22.0, 14.5, r.w - 52.0);
        tl(p, &deg(b.temp), x + 15.6, y + 53.4, 43.5, 1.0, 300, 0);
        sym(p, kind, night, Rect::centered(x + 25.8, y + 99.5, 16.0, 16.0), 1.0);
        tl_in(p, b.label, x + 17.0, y + 119.0, 13.0, 1.0, 600, 0, r.w - 30.0);
        tl(p, &format!("H:{} L:{}", deg(hi), deg(lo)), x + 17.0, y + 135.6, 13.0, 1.0, 600, 0);
        return;
    }
    // the top: the place and the temperature; the sky, its name and today's highs and lows on the right
    // (p635: macOS 27's: a larger, thinner temperature, no line under it, the hours evenly apart from edge to edge)
    place_line(p, &b.place, x + 17.3, y + 23.1, 14.5, r.w - 90.0);
    tl(p, &deg(b.temp), x + 16.0, y + 53.5, 42.5, 1.0, 300, 0);
    if let Some(t) = &old {
        tl_in(p, &format!("Updated {t}"), x + 104.0, y + 64.0, 10.6, DIM, 500, 0, r.w - 224.0);
    }
    sym(p, kind, night, Rect::centered(r.right() - 25.8, y + 27.0, 16.6, 16.6), 1.0);
    tl(p, b.label, r.right() - 17.5, y + 49.0, 13.0, 1.0, 600, 2);
    tl(p, &format!("H:{} L:{}", deg(hi), deg(lo)), r.right() - 17.5, y + 64.6, 13.0, 1.0, 600, 2);
    // the coming hours, with the sunset (or sunrise) among them
    let mut cols: Vec<(String, u8, bool, String)> = Vec::new();
    for (i, h) in b.hours.iter().enumerate() {
        let (k, n) = h.sym();
        cols.push((hour_label(h.hour, None), k, n, deg(h.temp)));
        let next = b.hours.get(i + 1).map(|n| n.temp).unwrap_or(h.temp);
        for (edge, up) in [(b.sun.1, false), (b.sun.0, true)] {
            if let Some((eh, em)) = edge {
                if eh == h.hour && em > 0 {
                    cols.push((hour_label(eh, Some(em)), if up { 9 } else { 8 }, false, deg((h.temp + next) * 0.5)));
                }
            }
        }
    }
    cols.truncate(6);
    let st = TextStyle::new(10.8, wa(1.0)).weight(600);
    let wide: Vec<f32> = cols.iter().map(|c| p.measure(&c.0, &st).0).collect();
    let gap = (r.w - 35.0 - wide.iter().sum::<f32>()) / (cols.len().max(2) - 1) as f32;
    let mut left = x + 17.5;
    for ((t, k, n, temp), w) in cols.iter().zip(&wide) {
        let cx = left + w * 0.5;
        left += w + gap;
        tl(p, t, cx, y + 89.6, 10.8, 0.80, 600, 1);
        sym(p, *k, *n, Rect::centered(cx, y + 112.4, 18.0, 18.0), 1.0);
        tl(p, temp, cx + 1.4, y + 135.8, 13.0, 1.0, 600, 1);
    }
    if size < 2 {
        return;
    }
    // the coming days: the day, its sky, its low, a bar from low to high (on one scale for all), its high
    p.fill_rect(Rect::new(x + 15.5, y + 157.7, r.w - 31.0, 1.0), wa(0.18));
    let days = &b.days[..b.days.len().min(5)];
    let lo_all = days.iter().map(|d| d.lo).fold(f32::MAX, f32::min);
    let hi_all = days.iter().map(|d| d.hi).fold(f32::MIN, f32::max);
    let span = (hi_all - lo_all).max(1.0);
    let today = now().dow as usize;
    let (bx0, bx1) = (x + 161.9, r.right() - 54.0);
    for (i, d) in days.iter().enumerate() {
        let ry = y + 185.1 + i as f32 * 29.55;
        tl(p, &DAYS[(today + i) % 7][..3], x + 15.5, ry, 13.3, 1.0, 600, 0);
        sym(p, d.sym(), false, Rect::centered(x + 75.0, ry, 18.6, 18.6), 1.0);
        tl(p, &deg(d.lo), x + 152.0, ry, 13.3, DIM, 600, 2);
        let a = bx0 + (d.lo - lo_all) / span * (bx1 - bx0);
        let e = bx0 + (d.hi - lo_all) / span * (bx1 - bx0);
        p.line(a, ry, e.max(a + 1.0), ry, 3.1, wa(0.9));
        tl(p, &deg(d.hi), r.right() - 17.1, ry, 13.3, 1.0, 600, 2);
    }
}

// -- calendars --------------------------------------------------------------------------------------------

/// What waits today and tomorrow: the day (0 today, 1 tomorrow), the hour and minute, and what it is.
fn reminders(t: &Tm) -> Vec<(i32, i32, i32, String)> {
    let start = (t.h * 3600 + t.mi * 60 + t.s) as i64;
    let mut v = crate::remind::upcoming(24);
    v.retain(|r| start + (r.0 as i64) < 2 * 86400);
    v.into_iter()
        .map(|(secs, what)| {
            let at = (start + secs as i64) as i32;
            (at / 86400, at % 86400 / 3600, at % 3600 / 60, what)
        })
        .collect()
}

/// The time of a reminder: "14:05" or "2:05 PM".
fn when(h: i32, mi: i32) -> String {
    match (h24(), h >= 12) {
        (true, _) => hm(h, mi),
        (_, true) => format!("{} PM", hm(h, mi)),
        _ => format!("{} AM", hm(h, mi)),
    }
}

/// Up next: the day and the date, then the next reminders of today and tomorrow, as many as there is room for.
fn up_next(p: &mut Painter, t: &Tm, x: f32, y: f32) {
    let w = 158.0 - 17.0 - 12.0;
    tl(p, &DAYS[t.dow as usize].to_uppercase(), x + 17.0, y + 25.6, 11.0, 1.0, 600, 0);
    tl(p, &t.d.to_string(), x + 15.8, y + 50.8, 34.0, 1.0, 400, 0);
    let list = reminders(t);
    if list.is_empty() {
        tl_in(p, "No reminders", x + 17.0, y + 85.0, 13.0, 1.0, 600, 0, w);
        tl_in(p, "today or tomorrow", x + 17.0, y + 101.0, 12.0, DIM, 500, 0, w);
        return;
    }
    let (mut cy, mut day) = (y + 82.0, 0);
    for (d, h, mi, what) in list {
        // (a reminder of tomorrow says so once, over the first of them)
        let head = if d > day { 16.0 } else { 0.0 };
        if cy + head + 15.0 > y + 146.0 {
            break;
        }
        if d > day {
            tl(p, "TOMORROW", x + 17.0, cy, 11.0, DIM, 600, 0);
            day = d;
            cy += head;
        }
        tl_in(p, &what, x + 17.0, cy, 12.5, 1.0, 600, 0, w);
        tl_in(p, &when(h, mi), x + 17.0, cy + 15.0, 11.5, DIM, 500, 0, w);
        cy += 34.0;
    }
}

fn calendar(p: &mut Painter, size: u8, r: Rect) {
    let t = now();
    match size {
        0 => up_next(p, &t, r.x, r.y),
        1 => {
            up_next(p, &t, r.x, r.y);
            month_grid(p, Rect::new(r.x + 172.0, r.y + 14.0, r.w - 186.0, r.h - 28.0), &t, 11.0);
        }
        _ => day_view(p, &t, r),
    }
}

/// Today from this hour on, and tomorrow from 9 to 4, with the reminders in their place and a line at the time now.
fn day_view(p: &mut Painter, t: &Tm, r: Rect) {
    let (x, y) = (r.x, r.y);
    tl(p, &DAYS[t.dow as usize].to_uppercase(), x + 16.8, y + 22.8, 11.0, 1.0, 600, 0);
    tl(p, &t.d.to_string(), x + 15.6, y + 47.1, 34.3, 1.0, 400, 0);
    tl(p, "TOMORROW", x + 186.2, y + 22.8, 11.0, DIM, 600, 0);
    for i in 0..5 {
        let ly = y + 83.6 + i as f32 * 56.4;
        tl(p, &hour_name(t.h + i), x + 28.0, ly, 11.0, DIM, 600, 2);
        p.fill_rect(Rect::new(x + 31.8, ly - 0.5, 131.0, 1.0), wa(0.12));
    }
    for i in 0..8 {
        let ly = y + 47.4 + i as f32 * 37.4;
        tl(p, &hour_name(9 + i), x + 182.5, ly, 11.0, DIM, 600, 2);
        p.fill_rect(Rect::new(x + 186.2, ly - 0.5, 131.0, 1.0), wa(0.12));
    }
    // each reminder hangs at its time (one that would lie on the last is put just under it)
    let mut free = [f32::MIN; 2];
    for (d, h, mi, what) in reminders(t) {
        let day = d.clamp(0, 1) as usize;
        let hours = (h - if day == 0 { t.h } else { 9 }) as f32 + mi as f32 / 60.0;
        let (left, top, step, last) = [(x + 33.0, y + 83.6, 56.4, 4.35), (x + 187.4, y + 47.4, 37.4, 7.2)][day];
        if !(0.0..=last).contains(&hours) {
            continue;
        }
        let box_ = Rect::new(left, (top + hours * step).max(free[day]), 129.0, 19.0);
        if box_.bottom() > r.bottom() - 8.0 {
            continue;
        }
        free[day] = box_.bottom() + 2.0;
        p.fill_rounded(box_, 6.0, wa(0.24));
        p.fill_rounded(Rect::new(box_.x + 4.0, box_.y + 4.0, 3.0, box_.h - 8.0), 1.5, wa(0.95));
        tl_in(p, &what, box_.x + 12.0, box_.cy(), 11.5, 1.0, 600, 0, box_.w - 17.0);
    }
    let ny = y + 83.6 + t.mi as f32 / 60.0 * 56.4;
    p.line(x + 19.3, ny, x + 162.8, ny, 1.9, wa(0.92));
    p.fill_circle(x + 19.3, ny, 2.6, wa(1.0));
}

/// A month: weekday letters, then the days, today in a white square.
fn month_grid(p: &mut Painter, area: Rect, t: &Tm, font: f32) {
    let start = week_start();
    let first = (weekday(t.y, t.mo, 1) - start).rem_euclid(7);
    let n = days_in_month(t.y, t.mo);
    let rows = ((first + n + 6) / 7) as f32;
    let cw = area.w / 7.0;
    let ch = area.h / (rows + 1.0);
    for i in 0..7 {
        let l = &DAYS[(start as usize + i) % 7][..1];
        tl(p, l, area.x + (i as f32 + 0.5) * cw, area.y + ch * 0.5, font, DIM, 500, 1);
    }
    for d in 1..=n {
        let slot = first + d - 1;
        let (c, rw) = (slot % 7, slot / 7);
        let (cx, cy) = (area.x + (c as f32 + 0.5) * cw, area.y + (rw as f32 + 1.5) * ch);
        let today = d == t.d;
        if today {
            let s = ch.min(cw) * 0.96;
            p.fill_rounded(Rect::centered(cx, cy, s, s), s * 0.2, wa(0.92));
        }
        let st = TextStyle::new(font, if today { Color::black(0.85) } else { wa(1.0) }).weight(600).center();
        p.text(&d.to_string(), Rect::centered(cx, cy + font * 0.09, cw, font * 2.0), &st);
    }
}

/// Where the Month widget's month sits: the whole small card, the right of the medium one, all of the large one.
fn month_face_rect(size: u8, r: Rect) -> Rect {
    match size {
        1 => Rect::new(r.right() - 158.0, r.y, 158.0, 158.0),
        _ => Rect::new(r.x, r.y, r.w.min(r.h), r.w.min(r.h)),
    }
}

fn month(p: &mut Painter, size: u8, r: Rect, v: &View) {
    let t = now();
    if size == 1 {
        tl(p, &DAYS[t.dow as usize].to_uppercase(), r.x + 17.0, r.y + 25.6, 11.0, 1.0, 600, 0);
        tl(p, &t.d.to_string(), r.x + 15.8, r.y + 50.8, 34.0, 1.0, 400, 0);
        tl(p, &format!("{} {}", MONTHS[(t.mo - 1) as usize], t.y), r.x + 17.0, r.bottom() - 22.0, 12.5, DIM, 500, 0);
    }
    let f = month_face_rect(size, r);
    let k = f.w / 158.0;
    let (x, y) = (f.x, f.y);
    // what the pointer is on is lit, and shrinks a touch while it is held
    let lit = |p: &mut Painter, b: usize, z: Rect| {
        let a = 0.10 * v.heat[b] + 0.10 * v.push[b];
        if a > 0.0 {
            p.fill_rounded(z, z.h * 0.5, wa(a));
        }
        p.push_scale(1.0 - 0.08 * v.push[b], z.cx(), z.cy())
    };
    // the arrows and the month's name
    // (p635: Apple's has none: they show while the pointer is at the top)
    let near = v.heat[..3].iter().copied().fold(0.0f32, f32::max);
    for (b, cx, dir) in [(0, x + 116.0 * k, -1.0f32), (1, x + 138.0 * k, 1.0)] {
        if near < 0.004 {
            break;
        }
        let cy = y + 23.4 * k;
        let (ex, ey) = (1.9 * k, 3.8 * k);
        let was = lit(p, b, Rect::centered(cx, cy, 20.0 * k, 20.0 * k));
        p.line(cx - dir * ex, cy - ey, cx + dir * ex, cy, 1.5 * k, wa(0.95 * near));
        p.line(cx + dir * ex, cy, cx - dir * ex, cy + ey, 1.5 * k, wa(0.95 * near));
        p.pop_local(was);
    }
    let start = week_start();
    for i in 0..7 {
        let day = (start as usize + i) % 7;
        let a = if day == 0 || day == 6 { WEEKEND } else { 1.0 };
        tl(p, &DAYS[day][..1], x + (21.9 + i as f32 * 18.97) * k, y + 40.9 * k, 9.7 * k, a, 600, 1);
    }
    // the month, or the two it is turning between: the days slide by, one name gives way to the other
    let was = lit(p, 2, Rect::centered(x + 52.0 * k, y + 23.4 * k, 84.0 * k, 20.0 * k));
    let (first, part) = (v.month.floor(), v.month - v.month.floor());
    let pages = [(first as i32, 1.0 - part), (first as i32 + 1, part)];
    for (off, a) in pages.into_iter().filter(|q| q.1 > 0.001) {
        let (yy, mm) = month_of(&t, off);
        // (p635: the month alone, in capitals; another year is told)
        let name = MONTHS[(mm - 1) as usize].to_uppercase();
        let words = if yy == t.y { name } else { format!("{} {yy}", &name[..3]) };
        tl(p, &words, x + 17.8 * k, y + 23.4 * k, 10.8 * k, smoothstep(0.25, 1.0, a), 700, 0);
    }
    p.pop_local(was);
    let days = Rect::new(x + 8.0 * k, y + 48.0 * k, 142.0 * k, 110.0 * k);
    let turning = part > 0.001;
    if turning {
        p.push_clip(days);
    }
    for (off, a) in pages.into_iter().filter(|q| q.1 > 0.001) {
        let was = p.push_move((off as f32 - v.month) * days.w, 0.0);
        let old = p.alpha;
        p.alpha = old * smoothstep(0.0, 0.7, a);
        month_days(p, &t, month_of(&t, off), x, y, k);
        p.alpha = old;
        p.pop_local(was);
    }
    if turning {
        p.pop_clip();
    }
}

/// The year and month (1 - 12) `off` months away from today's.
fn month_of(t: &Tm, off: i32) -> (i32, i32) {
    let m0 = t.y * 12 + (t.mo - 1) + off;
    (m0.div_euclid(12), m0.rem_euclid(12) + 1)
}

/// How bright a Saturday or a Sunday is, beside a day of the week.
const WEEKEND: f32 = 0.60;

/// The days of one month on the Month widget's face at (`x`, `y`), `k` as big as the small one. (p635: macOS 27's: only its own days, the
/// weekends dimmer, today in a disc.)
fn month_days(p: &mut Painter, t: &Tm, (yy, mm): (i32, i32), x: f32, y: f32, k: f32) {
    let first = (weekday(yy, mm, 1) - week_start()).rem_euclid(7);
    let n = days_in_month(yy, mm);
    let step = if first + n > 35 { 15.6 } else { 18.43 };
    for d in 1..=n {
        let cell = first + d - 1;
        let (cx, cy) = (x + (21.9 + (cell % 7) as f32 * 18.97) * k, y + (60.0 + (cell / 7) as f32 * step) * k);
        let today = yy == t.y && mm == t.mo && d == t.d;
        if today {
            p.fill_circle(cx, cy, (step * 0.5).min(8.65) * k, wa(0.95));
        }
        let dow = weekday(yy, mm, d);
        let a = if dow == 0 || dow == 6 { WEEKEND } else { 1.0 };
        let st = TextStyle::new(10.8 * k, if today { Color::black(0.85) } else { wa(a) }).weight(600).center();
        p.text(&d.to_string(), Rect::centered(cx, cy + 10.8 * k * 0.09, 19.0 * k, 24.0 * k), &st);
    }
}

// -- p635: the widgets of macOS 27 ------------------------------------------------------------------------
// Measured on Apple's own widgets in pictures of its desktop (512 Pixels, 9to5Mac, MacStories), 1 pt = 0.9634 dips: a small one is 158.

/// A label of an hour: "8 PM" with a thin gap, "8:40PM", "20:00" with 24 hours.
fn hour_label(h: u32, m: Option<u32>) -> String {
    let s = ampm(h, m);
    match (h24(), m) {
        (true, None) => s,
        (false, None) => s.replace("AM", "\u{2009}AM").replace("PM", "\u{2009}PM"),
        _ => s,
    }
}

/// The face of what has one number: its name, the number, two dim lines and a bar at the foot, as Apple's Air Quality. With `knob` a knob on
/// a light bar says where it is; without, the bar fills up.
#[allow(clippy::too_many_arguments)]
fn level_face(p: &mut Painter, r: Rect, title: &str, main: &str, lines: [&str; 2], frac: Option<f32>, knob: bool) {
    let (x, y, w) = (r.x + 17.3, r.y, r.w - 34.6);
    tl_in(p, title, x, y + 23.6, 12.5, 1.0, 600, 0, w);
    tl_in(p, main, x - 0.8, y + 52.0, 34.0, 1.0, 400, 0, w);
    for (l, cy) in lines.into_iter().zip([106.5, 118.6]) {
        tl_in(p, l, x, y + cy, 10.8, 0.72, 500, 0, w);
    }
    let bar = Rect::new(x, y + 131.6, w, 7.7);
    let f = frac.unwrap_or(0.0).clamp(0.0, 1.0);
    if knob {
        p.fill_rounded(bar, bar.h * 0.5, wa(0.62));
        if frac.is_some() {
            let cx = bar.x + 5.8 + (bar.w - 11.6) * f;
            p.fill_circle(cx, bar.cy(), 7.0, Color::black(0.16));
            p.fill_circle(cx, bar.cy(), 5.8, wa(1.0));
        }
        return;
    }
    p.fill_rounded(bar, bar.h * 0.5, wa(0.24));
    if f > 0.004 {
        p.fill_rounded(Rect::new(bar.x, bar.y, (bar.w * f).max(bar.h), bar.h), bar.h * 0.5, wa(0.95));
    }
}

/// A battery lying down, about 20 wide, `f` full.
fn cell_glyph(p: &mut Painter, right: f32, cy: f32, f: f32, charging: bool) {
    let body = Rect::new(right - 19.3, cy - 4.6, 17.4, 9.2);
    p.stroke_rounded(body.inset(0.5), 2.7, 1.0, wa(0.55));
    p.fill_rounded(Rect::new(body.right() + 0.7, cy - 1.6, 1.3, 3.2), 0.6, wa(0.55));
    let inner = body.inset(1.9);
    p.fill_rounded(Rect::new(inner.x, inner.y, (inner.w * f.clamp(0.0, 1.0)).max(1.8), inner.h), 1.3, wa(0.95));
    if charging {
        bolt(p, body.cx(), cy - 5.8, 26.0, Color::black(0.45));
        bolt(p, body.cx(), cy - 4.8, 21.0, wa(1.0));
    }
}

/// What a battery belongs to, `s` wide.
fn device_icon(p: &mut Painter, kind: u8, cx: f32, cy: f32, s: f32) {
    let box_ = Rect::centered(cx, cy, s, s);
    match kind {
        255 => laptop(p, cx, cy, s * 0.92),
        0 => p.icon(Icon::Headphones, box_, wa(0.95)),
        1 => p.icon(Icon::Mouse, box_, wa(0.95)),
        2 => p.icon(Icon::Keyboard, box_, wa(0.95)),
        3 => p.icon(Icon::Gamepad, box_, wa(0.95)),
        4 => p.icon(Icon::Phone, box_, wa(0.95)),
        _ => p.icon(Icon::Bluetooth, box_, wa(0.95)),
    }
}

/// The round clock: a pale disc with the twelve numbers, black hands on a Mac and white ones here (the words of the desktop are always
/// white), and a thin orange hand for the seconds.
fn roundclock(p: &mut Painter, size: u8, r: Rect) {
    let t = now();
    let side = r.w.min(r.h);
    let f = if size == 1 { Rect::new(r.x, r.y, r.h, r.h) } else { r.center_square(side) };
    let k = f.w / 158.0;
    let (cx, cy) = (f.cx(), f.cy());
    p.fill_circle(cx, cy, 67.6 * k, wa(0.16));
    let at = |frac: f32| {
        let a = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        (a.cos(), a.sin())
    };
    for i in 0..60 {
        let (dx, dy) = at(i as f32 / 60.0);
        let major = i % 5 == 0;
        let (a, b, w) = if major { (65.6, 60.2, 1.9) } else { (65.6, 61.6, 0.9) };
        p.line(
            cx + dx * a * k,
            cy + dy * a * k,
            cx + dx * b * k,
            cy + dy * b * k,
            w * k,
            wa(if major { 0.95 } else { 0.55 }),
        );
    }
    for h in 1..=12 {
        let (dx, dy) = at(h as f32 / 12.0);
        tl(p, &h.to_string(), cx + dx * 50.2 * k, cy + dy * 50.2 * k, 14.6 * k, 1.0, 600, 1);
    }
    let hand = |frac: f32, len: f32| {
        let (dx, dy) = at(frac);
        p.line(cx, cy, cx + dx * 9.0 * k, cy + dy * 9.0 * k, 1.7 * k, wa(1.0));
        p.line(cx + dx * 10.5 * k, cy + dy * 10.5 * k, cx + dx * len * k, cy + dy * len * k, 4.6 * k, wa(1.0));
    };
    let (hh, mi, s) = (t.h as f32, t.mi as f32, t.s as f32);
    hand(((hh % 12.0) + mi / 60.0) / 12.0, 35.0);
    hand((mi + s / 60.0) / 60.0, 61.0);
    let (dx, dy) = at(s / 60.0);
    let orange = Color::hex(0xFF9F0A);
    p.line(cx - dx * 9.5 * k, cy - dy * 9.5 * k, cx + dx * 64.0 * k, cy + dy * 64.0 * k, 1.2 * k, orange);
    p.fill_circle(cx, cy, 3.4 * k, wa(1.0));
    p.fill_circle(cx, cy, 2.4 * k, orange);
    if size == 1 {
        let x = r.x + r.h + 10.0;
        tl(p, &hm(t.h, t.mi), x, r.y + 62.0, 40.0, 1.0, 300, 0);
        tl(p, &DAYS[t.dow as usize].to_uppercase(), x + 2.0, r.y + 98.0, 11.0, 1.0, 600, 0);
        tl(p, &format!("{} {}", MONTHS[(t.mo - 1) as usize], t.d), x + 2.0, r.y + 116.0, 12.5, DIM, 500, 0);
    }
}

/// The cities of the World Clock, in order ("Local" is this computer's own time).
static CITIES: Mutex<Vec<String>> = Mutex::new(Vec::new());
const CITIES_AT_FIRST: [&str; 6] = ["Local", "New York", "London", "Tokyo", "Sydney", "Los Angeles"];

/// The cities from the settings (none, or one that is not known: the usual ones in their place).
pub fn set_cities(list: &[String]) {
    let known = |c: &String| c == "Local" || crate::launcher::city_offset(c, 0).is_some();
    let v = (0..CITIES_AT_FIRST.len())
        .map(|i| list.get(i).filter(|c| known(c)).cloned().unwrap_or_else(|| CITIES_AT_FIRST[i].to_string()))
        .collect();
    if let Ok(mut c) = CITIES.lock() {
        *c = v;
    }
}

fn cities() -> Vec<String> {
    let c = CITIES.lock().map(|c| c.clone()).unwrap_or_default();
    if c.len() == CITIES_AT_FIRST.len() {
        c
    } else {
        CITIES_AT_FIRST.iter().map(|s| s.to_string()).collect()
    }
}

/// A click on city `i`: the next one of the list takes its place, and is kept.
fn next_city(i: usize) {
    let mut v = cities();
    let all: Vec<&str> = std::iter::once("Local").chain(crate::launcher::city_names()).collect();
    let Some(c) = v.get_mut(i) else { return };
    let at = all.iter().position(|n| *n == c.as_str()).unwrap_or(0);
    *c = all[(at + 1) % all.len()].to_string();
    let words = format!("[{}]", v.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", "));
    if let Ok(mut g) = CITIES.lock() {
        *g = v;
    }
    crate::config::set_value("desk", "cities", &words);
}

/// What time it is in a city: the hour, the minute, by how many days it is on (or back) from here, and by how many minutes.
fn city_time(name: &str, t: &Tm, utc: i64) -> (i32, i32, i32, i32) {
    let here = (t.h * 60 + t.mi) as i64;
    // (this computer's own difference from UTC, to the quarter of an hour)
    let own = (here - utc.div_euclid(60).rem_euclid(1440) + 720).rem_euclid(1440) - 720;
    let own = ((own as f32 / 15.0).round() * 15.0) as i64;
    let Some(off) = crate::launcher::city_offset(name, utc) else { return (t.h, t.mi, 0, 0) };
    let by = off as i64 - own;
    // (across the date line: 23 hours behind is 1 ahead the day before, told as it is)
    let by = if by > 26 * 60 { by - 1440 } else { by };
    let at = here + by;
    let m = at.rem_euclid(1440);
    ((m / 60) as i32, (m % 60) as i32, at.div_euclid(1440) as i32, by as i32)
}

/// "Today, +5:00".
fn city_line(day: i32, by: i32) -> String {
    let d = match day {
        0 => "Today",
        1 => "Tomorrow",
        _ => "Yesterday",
    };
    match by {
        0 => d.to_string(),
        _ => format!("{d}, {}{}:{:02}", if by < 0 { "\u{2212}" } else { "+" }, by.abs() / 60, by.abs() % 60),
    }
}

/// Where the rows of the World Clock are: their middle.
fn city_rows(size: u8, r: Rect) -> Vec<Rect> {
    match size {
        0 => vec![Rect::new(r.x + 6.0, r.y + 6.0, r.w - 12.0, r.h - 12.0)],
        1 => (0..3).map(|i| Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 50.0, r.w - 12.0, 47.6)).collect(),
        _ => (0..6).map(|i| Rect::new(r.x + 6.0, r.y + 5.0 + i as f32 * 54.4, r.w - 12.0, 52.0)).collect(),
    }
}

/// A clock's big light time, its half of the day small beside it, the whole ending at `right` (or beginning at it, `left`).
fn big_time(p: &mut Painter, h: i32, mi: i32, at: f32, cy: f32, size: f32, left: bool) {
    let time = hm(h, mi);
    let half = if h24() {
        ""
    } else if h >= 12 {
        "PM"
    } else {
        "AM"
    };
    let hs = size * 0.34;
    let room =
        if half.is_empty() { 0.0 } else { size * 0.12 + p.measure(half, &TextStyle::new(hs, wa(1.0)).weight(600)).0 };
    // (both stand on one line: a capital is 0.72 of its size)
    let low = cy + (size - hs) * 0.36;
    let w = p.measure(&time, &TextStyle::new(size, wa(1.0)).weight(300)).0;
    let end = if left { at + w + room } else { at };
    tl(p, half, end, low, hs, 0.86, 600, 2);
    tl(p, &time, end - room, cy, size, 1.0, 300, 2);
}

fn worldclock(p: &mut Painter, size: u8, r: Rect, v: &View) {
    let t = now();
    let utc = crate::remind::now() as i64;
    let all = cities();
    for (i, z) in city_rows(size, r).into_iter().enumerate() {
        // (the small one shows the first that is not here)
        let n = if size == 0 { all.iter().position(|c| c != "Local").unwrap_or(0) } else { i };
        let Some(name) = all.get(n) else { break };
        let lit = 0.08 * v.heat[i] + 0.08 * v.push[i];
        if lit > 0.002 {
            p.fill_rounded(z, if size == 0 { CORNER - 6.0 } else { 14.0 }, wa(lit));
        }
        let (h, mi, day, by) = city_time(name, &t, utc);
        let night = !(6..18).contains(&h);
        if size == 0 {
            let (x, y) = (r.x + 17.3, r.y);
            tl_in(p, name, x, y + 23.6, 12.5, 1.0, 600, 0, r.w - 62.0);
            sym(p, 0, night, Rect::centered(r.right() - 25.5, y + 23.6, 17.0, 17.0), 1.0);
            big_time(p, h, mi, x - 1.5, y + 78.0, 38.0, true);
            tl_in(p, &city_line(day, by), x, y + 130.0, 11.5, 0.78, 500, 0, r.w - 34.6);
            continue;
        }
        let cy = z.cy();
        p.fill_circle(r.x + 28.6, cy, 15.1, wa(0.22));
        sym(p, 0, night, Rect::centered(r.x + 28.6, cy, 17.0, 17.0), 1.0);
        tl_in(p, name, r.x + 55.7, cy - 6.9, 12.5, 1.0, 600, 0, 120.0);
        tl_in(p, &city_line(day, by), r.x + 55.7, cy + 8.3, 10.6, 0.72, 500, 0, 130.0);
        big_time(p, h, mi, r.right() - 16.2, cy, 34.0, false);
    }
}

/// The list's own sign: three dots with a line each, `s` wide.
fn list_sign(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    for i in -1..=1 {
        let y = cy + i as f32 * s * 0.36;
        p.fill_circle(cx - s * 0.42, y, s * 0.085, c);
        p.line(cx - s * 0.16, y, cx + s * 0.46, y, s * 0.12, c);
    }
}

/// Where the rows of the Reminders are: the circle to tick, and the words.
fn todo_rows(size: u8, r: Rect) -> Vec<(f32, f32)> {
    match size {
        0 => Vec::new(),
        1 => (0..4).map(|i| (r.x + 127.7, r.y + 23.1 + i as f32 * 36.65)).collect(),
        _ => (0..6).map(|i| (r.x + 28.0, r.y + 118.0 + i as f32 * 36.65)).collect(),
    }
}

/// The reminders that wait: how many, the list's name, and the next of them with a circle each: a click on it, and it is done.
fn todo(p: &mut Painter, size: u8, r: Rect, v: &View) {
    let t = now();
    let list = crate::remind::upcoming(200);
    let (x, y) = (r.x, r.y);
    p.fill_circle(x + 33.4, y + 33.4, 16.4, wa(0.95));
    list_sign(p, x + 33.4, y + 33.4, 15.4, Color::black(0.72));
    let n = list.len().to_string();
    if size == 2 {
        tl(p, &n, r.right() - 19.0, y + 33.4, 30.0, 1.0, 700, 2);
        tl(p, "Reminders", x + 17.3, y + 76.0, 17.0, 1.0, 700, 0);
    } else {
        tl(p, &n, x + 16.6, y + 106.0, 30.0, 1.0, 700, 0);
        tl(p, "Reminders", x + 17.3, y + 131.4, 14.2, 1.0, 700, 0);
    }
    let start = (t.h * 3600 + t.mi * 60 + t.s) as i64;
    let rows = todo_rows(size, r);
    if list.is_empty() && !rows.is_empty() {
        let (cx, cy) = if size == 1 { (x + 226.0, r.cy()) } else { (r.cx(), y + 206.0) };
        tl_in(p, "All Done", cx, cy - 7.0, 13.0, 1.0, 600, 1, 180.0);
        tl_in(p, "Ask for one in the launcher", cx, cy + 9.0, 10.8, 0.72, 500, 1, 190.0);
        return;
    }
    for (i, ((cx, cy), (secs, what))) in rows.into_iter().zip(&list).enumerate() {
        let at = start + *secs as i64;
        let (day, h, mi) = (at / 86400, (at % 86400 / 3600) as i32, (at % 3600 / 60) as i32);
        p.stroke_circle(cx, cy, 9.4, 1.5, wa(0.55 + 0.4 * v.heat[i]));
        if v.push[i] > 0.01 {
            p.fill_circle(cx, cy, 6.6 * v.push[i], wa(0.95));
        }
        let w = r.right() - 14.0 - (cx + 20.7);
        tl_in(p, what, cx + 20.7, cy - 7.0, 12.5, 1.0, 500, 0, w);
        let on = match day {
            0 => when(h, mi),
            1 => format!("Tomorrow, {}", when(h, mi)),
            d => format!("In {d} days, {}", when(h, mi)),
        };
        tl_in(p, &on, cx + 20.7, cy + 7.4, 10.6, 0.72, 500, 0, w);
    }
}

/// The air of the city the forecast is for: the US index, and when it was asked for.
#[derive(Clone, Default)]
struct Air {
    city: String,
    aqi: Option<u32>,
    asked: Option<Instant>,
    busy: bool,
}

static AIR: Mutex<Option<Air>> = Mutex::new(None);
static AIR_CITY: Mutex<String> = Mutex::new(String::new());

pub fn set_air_city(city: &str) {
    if let Ok(mut c) = AIR_CITY.lock() {
        if *c != city.trim() {
            *c = city.trim().to_string();
        }
    }
}

/// The air as it is known now; asked for again when it is an hour old (or five minutes after it could not be had). Only the Air Quality
/// widget calls this: without it nothing is ever asked.
fn air_now() -> Air {
    let city = AIR_CITY.lock().map(|c| c.clone()).unwrap_or_default();
    let Ok(mut g) = AIR.lock() else { return Air::default() };
    if g.as_ref().is_none_or(|a| a.city != city && !a.busy) {
        *g = Some(Air { city: city.clone(), ..Air::default() });
    }
    let a = g.as_mut().unwrap();
    let old = a.asked.is_none_or(|t| t.elapsed().as_secs() > if a.aqi.is_some() { 3600 } else { 300 });
    if old && !a.busy && !city.is_empty() {
        a.busy = true;
        a.asked = Some(Instant::now());
        let _ = std::thread::Builder::new().name("air".into()).spawn(move || {
            let got = crate::modules::weather::air(&city);
            if let Ok(mut g) = AIR.lock() {
                if let Some(a) = g.as_mut() {
                    a.busy = false;
                    if let Ok(v) = got {
                        a.aqi = Some(v);
                    }
                }
            }
        });
    }
    a.clone()
}

/// What the index means.
fn air_words(aqi: u32) -> &'static str {
    match aqi {
        0..=50 => "Good",
        51..=100 => "Moderate",
        101..=150 => "Unhealthy for some",
        151..=200 => "Unhealthy",
        201..=300 => "Very unhealthy",
        _ => "Hazardous",
    }
}

fn air(p: &mut Painter, size: u8, r: Rect) {
    let a = air_now();
    if a.city.is_empty() {
        empty(p, r, Icon::Cloud, "No City Set", ["Set one in Settings,", "under Weather"]);
        return;
    }
    let place = a.city.split(',').next().unwrap_or("").to_string();
    let (num, words) = match a.aqi {
        Some(v) => (v.to_string(), air_words(v)),
        None => ("\u{2014}".to_string(), if a.busy { "Loading\u{2026}" } else { "No answer yet" }),
    };
    let r = if size == 2 { Rect::new(r.x, r.cy() - 79.0, r.w, 158.0) } else { r };
    level_face(p, r, "Air Quality", &num, [words, &place], a.aqi.map(|v| v as f32 / 300.0), true);
}

/// The Photos widget: a picture of the Pictures folder, another one each hour (or at a click).
#[derive(Default)]
struct Photo {
    img: Option<crate::gfx::ImageData>,
    /// which hour and which click it is for, and how large it was made
    of: (i64, i64, u32),
    busy: bool,
    none: bool,
}

static PHOTO: Mutex<Option<Photo>> = Mutex::new(None);
static PHOTO_BY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// The pictures there are: in the folder, and in the folders in it.
fn photo_files(dir: &std::path::Path, deep: u8, out: &mut Vec<std::path::PathBuf>) {
    use std::os::windows::fs::MetadataExt;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten().take(4000) {
        let Ok(m) = e.metadata() else { continue };
        // (one that is only in the cloud is left there: opening it would fetch it)
        if out.len() >= 4000 || m.file_attributes() & (0x1000 | 0x40_0000 | 0x2) != 0 {
            continue;
        }
        let path = e.path();
        if m.is_dir() {
            if deep > 0 {
                photo_files(&path, deep - 1, out);
            }
        } else if m.len() < 40 << 20 {
            let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
            if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp") && m.len() > 40 << 10 {
                out.push(path);
            }
        }
    }
}

/// The picture for now, as large as `side` pixels; read by a thread of its own when there is none for this hour yet.
fn photo_now(side: u32) -> (Option<crate::gfx::ImageData>, bool) {
    let of = ((crate::remind::now() / 3600) as i64, PHOTO_BY.load(Ordering::Relaxed), side);
    let Ok(mut g) = PHOTO.lock() else { return (None, false) };
    let s = g.get_or_insert_with(Photo::default);
    if s.of != of && !s.busy {
        s.busy = true;
        let _ = std::thread::Builder::new().name("photo".into()).spawn(move || {
            let mut all = Vec::new();
            if let Some(dir) = pictures_folder() {
                photo_files(&dir, 2, &mut all);
            }
            all.sort();
            // (a step that goes through all of them, and looks like none)
            let first = (of.0 * 7919 + of.1).rem_euclid(all.len().max(1) as i64) as usize;
            let img = (0..all.len().min(6)).find_map(|k| {
                let bytes = std::fs::read(&all[(first + k) % all.len()]).ok()?;
                crate::gfx::image::decode(&bytes, side)
            });
            if let Ok(mut g) = PHOTO.lock() {
                // (the widget went meanwhile: the picture is not kept)
                if let Some(s) = g.as_mut() {
                    *s = Photo { none: img.is_none(), img, of, busy: false };
                }
            }
        });
    }
    (s.img.clone(), s.none)
}

fn pictures_folder() -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(std::path::PathBuf::from)
    }
}

fn photos(p: &mut Painter, size: u8, r: Rect) {
    // (twice as many dots as dips: sharp on a dense screen, and still small)
    let (img, none) = photo_now(if size == 0 { 480 } else { 900 });
    match img {
        Some(i) => p.image(&i, r, CORNER, 1.0),
        None if none => empty(p, r, Icon::Image, "No Photos", ["Pictures from your", "Pictures folder show here"]),
        None => p.icon(Icon::Image, Rect::centered(r.cx(), r.cy(), 30.0, 30.0), wa(0.5)),
    }
}

// -- the clock --------------------------------------------------------------------------------------------

/// The square clock face: minute and hour marks round the edge, 12, 3, 6 and 9, and two hands.
fn face(p: &mut Painter, f: Rect, t: &Tm) {
    let k = f.w / 158.0;
    let (cx, cy) = (f.cx(), f.cy());
    let h = (79.0 - 6.8) * k;
    for i in 0..60 {
        let a = i as f32 / 60.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        let (dx, dy) = (a.cos(), a.sin());
        // the marks end on a rounded square, not a circle
        let d = h / (dx.abs().powf(4.5) + dy.abs().powf(4.5)).powf(1.0 / 4.5);
        let major = i % 5 == 0;
        let len = if major { 14.3 } else { 7.6 } * k;
        p.line(
            cx + dx * d,
            cy + dy * d,
            cx + dx * (d - len),
            cy + dy * (d - len),
            if major { 1.7 } else { 1.1 } * k,
            wa(if major { 0.95 } else { 0.55 }),
        );
    }
    for (s, ox, oy) in [("12", 0.0, -42.0), ("3", 45.4, 0.6), ("6", 0.0, 42.6), ("9", -45.0, 0.6)] {
        tl(p, s, cx + ox * k, cy + oy * k, 22.2 * k, 1.0, 600, 1);
    }
    let hand = |p: &mut Painter, frac: f32, len: f32, w: f32| {
        let a = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        let (dx, dy) = (a.cos(), a.sin());
        let stub = 7.0 * k;
        p.line(cx, cy, cx + dx * stub, cy + dy * stub, 1.8 * k, wa(1.0));
        p.line(cx + dx * stub, cy + dy * stub, cx + dx * len * k, cy + dy * len * k, w * k, wa(1.0));
    };
    let (hh, mi, s) = (t.h as f32, t.mi as f32, t.s as f32);
    hand(p, ((hh % 12.0) + mi / 60.0) / 12.0, 41.7, 4.4);
    hand(p, (mi + s / 60.0) / 60.0, 72.0, 4.0);
    p.fill_circle(cx, cy, 4.3 * k, wa(1.0));
    p.fill_circle(cx, cy, 1.5 * k, Color::black(0.45));
}

fn clock(p: &mut Painter, size: u8, r: Rect) {
    let t = now();
    if size == 1 {
        face(p, Rect::new(r.x, r.y, r.h, r.h), &t);
        let x = r.x + r.h + 10.0;
        tl(p, &hm(t.h, t.mi), x, r.y + 62.0, 40.0, 1.0, 400, 0);
        tl(p, &DAYS[t.dow as usize].to_uppercase(), x + 2.0, r.y + 98.0, 11.0, 1.0, 600, 0);
        tl(p, &format!("{} {}", MONTHS[(t.mo - 1) as usize], t.d), x + 2.0, r.y + 116.0, 12.5, DIM, 500, 0);
    } else {
        face(p, r.center_square(r.w.min(r.h)), &t);
    }
}

// -- batteries --------------------------------------------------------------------------------------------

/// What has a battery: this computer (kind 255), then the Bluetooth devices that report one.
fn battery_cells() -> Vec<(u8, u8, bool, String)> {
    let mut v = Vec::new();
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s).is_ok() } && s.BatteryFlag != 128 && s.BatteryLifePercent != 255 {
        let pct = s.BatteryLifePercent.min(100);
        let charging = s.BatteryFlag & 8 != 0 || (s.ACLineStatus == 1 && pct < 100);
        v.push((255, pct, charging, "This PC".to_string()));
    }
    if let Ok(b) = crate::modules::bluetooth::BATTERIES.lock() {
        for (name, kind, level) in b.iter() {
            v.push((*kind, *level, false, name.clone()));
        }
    }
    v
}

/// A laptop drawn in white, about `s` (a ring's radius) wide.
fn laptop(p: &Painter, cx: f32, cy: f32, s: f32) {
    let (sw, sh) = (0.92 * s, 0.58 * s);
    let scr = Rect::new(cx - sw * 0.5, cy - sh * 0.6, sw, sh);
    p.fill_rounded(scr, 0.08 * s, wa(0.95));
    p.fill_rounded(scr.inset(0.07 * s), 0.035 * s, Color::black(0.5));
    p.fill_rounded(Rect::centered(cx, scr.y + 0.09 * s, 0.17 * s, 0.05 * s), 0.02 * s, wa(0.95));
    p.fill_rounded(Rect::new(cx - 0.6 * s, scr.bottom() + 0.03 * s, 1.2 * s, 0.075 * s), 0.035 * s, wa(0.95));
}

/// A battery ring: the track, the level from 12 o'clock round, and what it belongs to inside.
fn battery_ring(p: &mut Painter, cell: Option<&(u8, u8, bool, String)>, cx: f32, cy: f32, rad: f32, w: f32) {
    p.stroke_circle(cx, cy, rad, w, wa(0.14));
    let Some((kind, level, charging, _)) = cell else { return };
    let f = *level as f32 / 100.0;
    if *charging {
        // a gap at the top for the bolt
        let gap = 0.26;
        if f * std::f32::consts::TAU > gap * 2.0 {
            p.arc(cx, cy, rad, gap, f * std::f32::consts::TAU - gap, w + 0.6, wa(0.95));
        }
        bolt(p, cx, cy - rad - w * 1.4, w * 4.6, wa(0.95));
    } else if f > 0.004 {
        p.arc(cx, cy, rad, 0.0, f * std::f32::consts::TAU, w + 0.6, wa(0.95));
    }
    device_icon(p, *kind, cx, cy, rad * if *kind == 255 { 1.1 } else { 0.95 });
}

fn battery(p: &mut Painter, size: u8, r: Rect) {
    let cells = battery_cells();
    if cells.is_empty() {
        let more = ["Headphones, mice and other", "Bluetooth devices show up here"];
        let more = if size == 0 { ["Bluetooth devices", "show up here"] } else { more };
        empty(p, r, Icon::Bolt, "No Batteries", more);
        return;
    }
    match size {
        0 => {
            for i in 0..4 {
                let (cx, cy) = (r.x + 42.7 + (i % 2) as f32 * 72.6, r.y + 42.7 + (i / 2) as f32 * 72.6);
                battery_ring(p, cells.get(i), cx, cy, 28.2, 4.3);
            }
        }
        1 => {
            for i in 0..4 {
                let cx = r.x + 48.7 + i as f32 * 78.8;
                battery_ring(p, cells.get(i), cx, r.y + 64.3, 28.1, 3.9);
                if let Some(c) = cells.get(i) {
                    tl(p, &format!("{}%", c.1), cx, r.y + 119.5, 15.6, 1.0, 500, 1);
                }
            }
        }
        // (p635: macOS 27's list: a row for each, what it is, its name, how full, and a small battery; a hairline under each row, down to
        // the foot of the card)
        _ => {
            for i in 0..6 {
                let cy = r.y + 27.0 + i as f32 * 55.4;
                if i < 5 {
                    p.fill_rect(Rect::new(r.x + 48.2, cy + 27.4, r.w - 48.2, 0.8), wa(0.22));
                }
                let Some((kind, level, charging, name)) = cells.get(i) else { continue };
                device_icon(p, *kind, r.x + 24.0, cy, 18.6);
                tl_in(p, name, r.x + 48.2, cy, 12.8, 1.0, 500, 0, r.w - 48.2 - 88.0);
                tl(p, &format!("{level}%"), r.right() - 79.0, cy, 12.8, 1.0, 500, 0);
                cell_glyph(p, r.right() - 19.0, cy, *level as f32 / 100.0, *charging);
            }
        }
    }
}

// -- screen time ------------------------------------------------------------------------------------------

/// Today's use of the computer: seconds in each hour, and seconds in each app (name, program, seconds), most first.
#[derive(Clone, Default)]
struct Usage {
    day: i32,
    hours: [u32; 24],
    apps: Vec<(String, String, u32)>,
}

static USAGE: Mutex<Option<Usage>> = Mutex::new(None);
/// The apps' icons, by program (looked up once each, on the counting thread).
static APP_ICONS: Mutex<Vec<(String, Option<crate::gfx::ImageData>)>> = Mutex::new(Vec::new());

fn today_key() -> i32 {
    let t = now();
    t.y * 10000 + t.mo * 100 + t.d
}

fn usage_file() -> std::path::PathBuf {
    crate::util::app_dir().join("screentime.txt")
}

fn usage_load() -> Usage {
    let day = today_key();
    let mut u = Usage { day, ..Default::default() };
    if let Ok(s) = std::fs::read_to_string(usage_file()) {
        let mut lines = s.lines();
        if lines.next().and_then(|l| l.trim().parse::<i32>().ok()) == Some(day) {
            if let Some(h) = lines.next() {
                for (i, v) in h.split(',').enumerate().take(24) {
                    u.hours[i] = v.trim().parse().unwrap_or(0);
                }
            }
            for l in lines {
                let mut f = l.splitn(3, '|');
                if let (Some(secs), Some(name), Some(path)) = (f.next(), f.next(), f.next()) {
                    if let Ok(secs) = secs.parse() {
                        u.apps.push((name.to_string(), path.to_string(), secs));
                    }
                }
            }
        }
    }
    u
}

fn usage_save(u: &Usage) {
    let mut s = format!("{}\n{}\n", u.day, u.hours.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(","));
    for (n, path, secs) in &u.apps {
        s.push_str(&format!("{secs}|{n}|{path}\n"));
    }
    let _ = std::fs::write(usage_file(), s);
}

fn app_name(path: &str) -> String {
    let stem = std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The program of the window in front.
fn foreground_exe() -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid <= 4 {
            return None;
        }
        let ph = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(ph, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len)
            .is_ok();
        let _ = CloseHandle(ph);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Seconds since the keyboard or mouse was last used.
fn idle_secs() -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if !GetLastInputInfo(&mut li).as_bool() {
            return 0;
        }
        windows::Win32::System::SystemInformation::GetTickCount().wrapping_sub(li.dwTime) / 1000
    }
}

fn want_icon(path: &str) {
    let known = APP_ICONS.lock().map(|v| v.iter().any(|i| i.0.eq_ignore_ascii_case(path))).unwrap_or(true);
    if !known {
        let img = crate::dock::icon_for(&app_name(path), path);
        if let Ok(mut v) = APP_ICONS.lock() {
            v.push((path.to_string(), img));
        }
    }
}

/// Counts the time on a thread of its own: every 5 s, the app in front gets 5 s (unless nobody has touched the
/// keyboard or mouse for two minutes). Kept in screentime.txt, so a restart keeps today's count.
fn usage_loop() {
    unsafe {
        let _ =
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    const STEP: u32 = 5;
    let mut u = usage_load();
    for (_, path, _) in u.apps.iter().take(6) {
        want_icon(path);
    }
    if let Ok(mut g) = USAGE.lock() {
        *g = Some(u.clone());
    }
    let (mut since_save, mut unsaved) = (0u32, false);
    loop {
        std::thread::sleep(std::time::Duration::from_secs(STEP as u64));
        let t = now();
        let day = t.y * 10000 + t.mo * 100 + t.d;
        // (with nobody at the PC nothing is counted: nothing is sorted, handed on or written then)
        let mut counted = day != u.day;
        if counted {
            u = Usage { day, ..Default::default() };
        }
        if idle_secs() < 120 {
            if let Some(path) = foreground_exe() {
                let low = path.to_ascii_lowercase();
                if !low.ends_with("\\lockapp.exe") && !low.ends_with("\\dynamic-notch.exe") {
                    u.hours[t.h.clamp(0, 23) as usize] += STEP;
                    match u.apps.iter_mut().find(|a| a.1.eq_ignore_ascii_case(&path)) {
                        Some(a) => a.2 += STEP,
                        None => u.apps.push((app_name(&path), path.clone(), STEP)),
                    }
                    want_icon(&path);
                    counted = true;
                }
            }
        }
        if counted {
            u.apps.sort_by(|a, b| b.2.cmp(&a.2));
            if let Ok(mut g) = USAGE.lock() {
                *g = Some(u.clone());
            }
            unsaved = true;
        }
        since_save += STEP;
        if since_save >= 60 && unsaved {
            since_save = 0;
            unsaved = false;
            usage_save(&u);
        }
    }
}

fn usage_start() {
    static ON: std::sync::Once = std::sync::Once::new();
    ON.call_once(|| {
        let _ = std::thread::Builder::new().name("screen-time".into()).spawn(usage_loop);
    });
}

fn app_icon(path: &str) -> Option<crate::gfx::ImageData> {
    APP_ICONS.lock().ok()?.iter().find(|i| i.0.eq_ignore_ascii_case(path)).and_then(|i| i.1.clone())
}

/// The bars: one per hour from 6 am (later in the evening, the last 15 hours), on a 60-minute scale.
fn usage_chart(p: &mut Painter, hours: &[u32; 24], plot: Rect, lab: f32) {
    let t = now();
    let n = 15;
    let start = if t.h >= 21 { t.h - 14 } else { 6 };
    let cw = plot.w / n as f32;
    p.fill_rect(Rect::new(plot.x, plot.y, plot.w, 1.0), wa(0.14));
    p.fill_rect(Rect::new(plot.x, plot.y + plot.h * 0.5, plot.w, 1.0), wa(0.14));
    p.fill_rect(Rect::new(plot.x, plot.bottom(), plot.w, 1.0), wa(0.22));
    for i in 0..=n {
        let hh = start + i;
        if hh % 6 != 0 {
            continue;
        }
        let vx = plot.x + i as f32 * cw;
        let mut yy = plot.y;
        while yy < plot.bottom() + lab * 1.4 {
            p.fill_rect(Rect::new(vx, yy, 1.0, 2.0), wa(0.18));
            yy += 4.0;
        }
        if i < n {
            let name = match hh % 24 {
                h if h24() => format!("{h:02}"),
                0 => "12 am".to_string(),
                12 => "12 pm".to_string(),
                h if h < 12 => format!("{h} am"),
                h => format!("{} pm", h - 12),
            };
            tl(p, &name, vx + 4.6, plot.bottom() + lab * 1.0 + 0.6, lab, DIM, 500, 0);
        }
    }
    let bw = 5.6 * cw / 11.95;
    for i in 0..n {
        let hh = start + i;
        if hh > 23 {
            break;
        }
        let h = (hours[hh as usize] as f32 / 3600.0).min(1.0) * plot.h;
        if h > 0.5 {
            let bx = plot.x + (i as f32 + 0.5) * cw - bw * 0.5;
            p.fill_rounded(Rect::new(bx, plot.bottom() - h, bw, h), (bw * 0.3).min(h * 0.5), wa(0.95));
        }
    }
    for (s, yy) in [("60m", plot.y), ("30m", plot.y + plot.h * 0.5), ("0", plot.bottom())] {
        tl(p, s, plot.right() + 3.8, yy, lab, DIM, 500, 0);
    }
}

fn app_tile(p: &mut Painter, path: &str, r: Rect) {
    match app_icon(path) {
        Some(img) => p.image(&img, r, r.w * 0.22, 1.0),
        None => p.fill_rounded(r, r.w * 0.22, wa(0.25)),
    }
}

fn screentime(p: &mut Painter, size: u8, r: Rect) {
    let u = USAGE.lock().ok().and_then(|g| g.clone()).filter(|u| u.day == today_key()).unwrap_or_default();
    let total: u32 = u.hours.iter().sum();
    let (x, y) = (r.x, r.y);
    let head = |p: &mut Painter, cx: f32, cy: f32, rad: f32, tx: f32, size: f32| {
        match u.apps.first().and_then(|a| app_icon(&a.1)) {
            Some(img) => p.image_disc(&img, cx, cy, rad, 0.0),
            None => p.fill_circle(cx, cy, rad, wa(0.22)),
        }
        tl(p, &dur(total), tx, cy + 1.0, size, 1.0, 400, 0);
    };
    match size {
        0 => {
            head(p, x + 28.0, y + 28.0, 13.0, x + 49.0, 18.5);
            usage_chart(p, &u.hours, Rect::from_ltrb(x + 14.0, y + 60.0, x + 120.0, y + 122.0), 11.0);
        }
        1 => {
            head(p, x + 30.5, y + 30.2, 14.0, x + 53.3, 19.6);
            usage_chart(p, &u.hours, Rect::from_ltrb(x + 16.5, y + 52.4, x + 195.8, y + 124.7), 11.0);
            for (i, (_, path, secs)) in u.apps.iter().take(4).enumerate() {
                let cy = y + 26.5 + i as f32 * 35.03;
                app_tile(p, path, Rect::centered(x + 258.2, cy, 16.2, 16.2));
                tl(p, &dur(*secs), x + 280.0, cy, 12.0, DIM, 500, 0);
            }
        }
        _ => {
            head(p, x + 30.5, y + 30.2, 14.0, x + 53.3, 19.6);
            usage_chart(p, &u.hours, Rect::from_ltrb(x + 16.5, y + 56.0, r.right() - 44.0, y + 150.0), 11.0);
            for (i, (name, path, secs)) in u.apps.iter().take(6).enumerate() {
                let cy = y + 188.0 + i as f32 * 23.5;
                app_tile(p, path, Rect::centered(x + 26.0, cy, 17.0, 17.0));
                tl_in(p, name, x + 44.0, cy, 13.0, 1.0, 600, 0, r.w - 44.0 - 90.0);
                tl(p, &dur(*secs), r.right() - 17.0, cy, 12.5, DIM, 500, 2);
            }
            if u.apps.is_empty() {
                tl(p, "The apps you use today show up here", r.cx(), y + 240.0, 13.0, DIM, 400, 1);
            }
        }
    }
}

// -- ask Siri ---------------------------------------------------------------------------------------------

/// The Siri widget's parts: where, what a click does, and what is drawn (0 the pill, 1 camera, 2 photo, 3 mic,
/// 4 sound wave).
fn siri_parts(size: u8, r: Rect) -> Vec<(Rect, u8, u8)> {
    let (x, y) = (r.x, r.y);
    match size {
        0 => vec![
            (Rect::new(x + 14.0, y + 16.0, r.w - 28.0, 56.0), 1, 0),
            (Rect::centered(x + 44.0, y + 113.0, 54.0, 54.0), 3, 1),
            (Rect::centered(x + 114.0, y + 113.0, 54.0, 54.0), 2, 3),
        ],
        1 => {
            let mut v = vec![(Rect::new(x + 16.5, y + 17.2, 300.4, 60.2), 1, 0)];
            for (i, (a, g)) in [(3u8, 1u8), (1, 2), (2, 3), (2, 4)].iter().enumerate() {
                v.push((Rect::centered(x + 44.6 + i as f32 * 81.5, y + 113.2, 56.2, 56.2), *a, *g));
            }
            v
        }
        _ => {
            let mut v = vec![(Rect::new(x + 16.5, y + 17.2, 300.4, 60.2), 1, 0)];
            for (i, (a, g)) in [(3u8, 1u8), (1, 2), (2, 3), (2, 4)].iter().enumerate() {
                let (cx, cy) = (x + 90.0 + (i % 2) as f32 * 154.0, y + 150.0 + (i / 2) as f32 * 108.0);
                v.push((Rect::centered(cx, cy, 92.0, 92.0), *a, *g));
            }
            v
        }
    }
}

/// Siri's mark, drawn in white: a ring with three waves through it.
fn siri_glyph(p: &Painter, cx: f32, cy: f32, rad: f32) {
    p.stroke_circle(cx, cy, rad, rad * 0.09, wa(0.9));
    for (amp, ph, a) in [(0.55f32, 0.0f32, 0.95f32), (0.38, 1.3, 0.7), (0.24, 2.4, 0.5)] {
        let n = 18;
        let pt = |i: usize| {
            let u = i as f32 / n as f32 * 2.0 - 1.0;
            let env = (u * std::f32::consts::FRAC_PI_2).cos();
            (cx + u * 0.74 * rad, cy + (ph + u * 2.6 * std::f32::consts::PI).sin() * amp * rad * env)
        };
        for i in 0..n {
            let (a0, a1) = (pt(i), pt(i + 1));
            p.line(a0.0, a0.1, a1.0, a1.1, rad * 0.075, wa(a));
        }
    }
}

fn siri_icon(p: &mut Painter, g: u8, cx: f32, cy: f32, s: f32) {
    let c = wa(0.9);
    let lw = 0.075 * s;
    match g {
        1 => {
            let body = Rect::centered(cx, cy + 0.05 * s, 0.92 * s, 0.66 * s);
            p.stroke_rounded(Rect::centered(cx, body.y - 0.03 * s, 0.34 * s, 0.16 * s), 0.05 * s, lw, c);
            p.stroke_rounded(body, 0.16 * s, lw, c);
            p.stroke_circle(cx, cy + 0.07 * s, 0.17 * s, lw, c);
        }
        2 => {
            let fr = Rect::centered(cx, cy, 0.82 * s, 0.82 * s);
            p.stroke_rounded(fr, 0.15 * s, lw, c);
            p.stroke_circle(cx + 0.17 * s, cy - 0.17 * s, 0.075 * s, lw * 0.9, c);
            p.line(fr.x + 0.05 * s, cy + 0.30 * s, cx - 0.10 * s, cy + 0.04 * s, lw, c);
            p.line(cx - 0.10 * s, cy + 0.04 * s, fr.right() - 0.05 * s, fr.bottom() - 0.04 * s, lw, c);
        }
        3 => {
            p.stroke_rounded(Rect::centered(cx, cy - 0.13 * s, 0.30 * s, 0.52 * s), 0.15 * s, lw, c);
            p.arc(cx, cy - 0.05 * s, 0.30 * s, std::f32::consts::FRAC_PI_2, std::f32::consts::PI, lw, c);
            p.line(cx, cy + 0.25 * s, cx, cy + 0.40 * s, lw, c);
            p.line(cx - 0.16 * s, cy + 0.40 * s, cx + 0.16 * s, cy + 0.40 * s, lw, c);
        }
        _ => {
            for (i, hgt) in [0.24f32, 0.5, 0.86, 0.5, 0.24].iter().enumerate() {
                let x = cx + (i as f32 - 2.0) * 0.18 * s;
                p.line(x, cy - hgt * 0.5 * s, x, cy + hgt * 0.5 * s, lw, c);
            }
        }
    }
}

/// A button on the glass: Apple's glass circle, as measured (a light fill, as 542's, and Apple's fine rim of light).
/// Under the pointer it is a little brighter, held down brighter still.
fn glass_button(p: &mut Painter, z: Rect, rad: f32, heat: f32, push: f32) {
    let fill = wa(0.24 + 0.08 * heat + 0.10 * push);
    if (z.w - z.h).abs() < 0.5 {
        p.fill_circle(z.cx(), z.cy(), z.w * 0.5, fill);
    } else {
        p.fill_rounded(z, rad, fill);
    }
    // p595: the Control Center's rim
    crate::menubar::cc_rim(p, z, rad);
}

fn siri(p: &mut Painter, size: u8, r: Rect, v: &View) {
    for (i, (z, _, g)) in siri_parts(size, r).into_iter().enumerate() {
        let (heat, push) = (v.heat[i], v.push[i]);
        // (held down, a button gives way a little, the whole of it together)
        let was = p.push_scale(1.0 - 0.04 * push, z.cx(), z.cy());
        if g == 0 {
            glass_button(p, z, z.h * 0.5, heat, push);
            siri_glyph(p, z.x + z.h * 0.47, z.cy(), z.h * 0.245);
            let words = if size == 0 { "Ask Siri" } else { "Ask anything" };
            tl(p, words, z.x + z.h * 0.97, z.cy(), z.h * 0.315, DIM, 400, 0);
        } else {
            glass_button(p, z, z.w * 0.5, heat, push);
            siri_icon(p, g, z.cx(), z.cy(), z.w * 0.5);
        }
        p.pop_local(was);
    }
}

// -- now playing ------------------------------------------------------------------------------------------

/// What is playing: the song, who plays it, whether it plays or is paused, and its cover.
#[derive(Clone)]
struct Playing {
    title: String,
    artist: String,
    playing: bool,
    art: Option<crate::gfx::ImageData>,
    /// How often the cover was looked at (a player often sends the last song's first, and the right one a moment later).
    looks: u8,
}

static PLAYING: Mutex<Option<Playing>> = Mutex::new(None);
static MUSIC_BUSY: AtomicBool = AtomicBool::new(false);

/// Ask Windows what is playing (on a thread, so drawing never waits for it), after telling the player to play or pause when
/// `press`. When the answer is another one than the last, the widget is told (`WM_SONG`).
fn music_refresh(widget: HWND, press: bool) {
    // (a press is never dropped: it does not wait for a question that is still open)
    if MUSIC_BUSY.swap(true, Ordering::Relaxed) && !press {
        return;
    }
    let widget = crate::util::SendHwnd::new(widget);
    let started = std::thread::Builder::new().name("desk-music".into()).spawn(move || {
        use windows::Media::Control::{
            GlobalSystemMediaTransportControlsSessionManager as Mgr,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
        };
        unsafe {
            let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
        }
        let last = PLAYING.lock().ok().and_then(|g| g.clone());
        let got = (|| -> windows::core::Result<Playing> {
            let mgr = Mgr::RequestAsync()?.join()?;
            let s = mgr.GetCurrentSession()?;
            if press {
                let _ = s.TryTogglePlayPauseAsync().and_then(|o| o.join());
                // (the player says so itself a moment later)
                std::thread::sleep(std::time::Duration::from_millis(600));
            }
            let props = s.TryGetMediaPropertiesAsync()?.join()?;
            let playing = s.GetPlaybackInfo()?.PlaybackStatus()? == Status::Playing;
            let (title, artist) = (props.Title()?.to_string(), props.Artist()?.to_string());
            // the cover is loaded for a new song only, and looked at again the next few times
            let same = last.as_ref().filter(|l| l.title == title && l.artist == artist);
            let (mut art, looks) = same.map_or((None, 0), |l| (l.art.clone(), l.looks));
            if looks < 4 && !title.is_empty() {
                let new = props.Thumbnail().ok().and_then(|t| crate::modules::media::load_thumbnail(&t));
                let kept = art.as_ref().zip(new.as_ref()).is_some_and(|(a, b)| a.pixels == b.pixels);
                if new.is_some() && !kept {
                    art = new;
                }
            }
            Ok(Playing { title, artist, playing, art, looks: (looks + 1).min(4) })
        })();
        let got = got.ok().filter(|p| !p.title.is_empty());
        let face = |p: &Option<Playing>| {
            p.as_ref().map(|p| (p.title.clone(), p.artist.clone(), p.playing, p.art.as_ref().map(|a| a.id)))
        };
        let news = face(&got) != face(&last);
        if let Ok(mut g) = PLAYING.lock() {
            *g = got;
        }
        MUSIC_BUSY.store(false, Ordering::Relaxed);
        if news || press {
            unsafe {
                let _ = PostMessageW(Some(widget.hwnd()), WM_SONG, WPARAM(0), LPARAM(0));
            }
        }
    });
    if started.is_err() {
        MUSIC_BUSY.store(false, Ordering::Relaxed);
    }
}

/// Where the Now playing widget has its cover, the song's name, who plays it, and its button.
fn music_parts(size: u8, r: Rect) -> (Rect, Rect, Rect, Rect) {
    let (x, y) = (r.x + MARGIN, r.y + MARGIN);
    let w = r.w - 2.0 * MARGIN;
    match size {
        0 => (
            Rect::new(x, y, 76.0, 76.0),
            Rect::new(x, r.bottom() - MARGIN - 37.0, w, 20.0),
            Rect::new(x, r.bottom() - MARGIN - 17.0, w, 17.0),
            Rect::new(r.right() - MARGIN - 36.0, y, 36.0, 36.0),
        ),
        1 => {
            let side = r.h - 2.0 * MARGIN;
            let tx = x + side + MARGIN;
            let tw = r.right() - MARGIN - tx;
            (
                Rect::new(x, y, side, side),
                Rect::new(tx, y + 13.0, tw, 23.0),
                Rect::new(tx, y + 36.0, tw, 19.0),
                Rect::new(tx, y + 69.0, 40.0, 40.0),
            )
        }
        _ => {
            let side = 236.0;
            let ty = y + side + 15.0;
            let ax = r.cx() - side * 0.5;
            (
                Rect::new(ax, y, side, side),
                Rect::new(ax, ty, side - 56.0, 25.0),
                Rect::new(ax, ty + 25.0, side - 56.0, 20.0),
                Rect::new(ax + side - 44.0, ty, 44.0, 44.0),
            )
        }
    }
}

fn music(p: &mut Painter, size: u8, r: Rect, v: &View) {
    let (art, title, artist, button) = music_parts(size, r);
    // (the cover's corners run along the card's own; the large one stands clear of them)
    let rad = if size == 2 { 16.0 } else { CORNER - MARGIN };
    let t = v.song_in;
    let base = p.alpha;
    // the cover: the new one comes in over the old one (p569: with none, a plain light squircle)
    let new_art = v.song.and_then(|s| s.art.as_ref());
    let old_art = v.song_was.and_then(|s| s.art.as_ref());
    if t < 1.0 {
        match old_art {
            Some(img) => p.image(img, art, rad, if new_art.is_some() { 1.0 } else { 1.0 - t }),
            None => {
                p.alpha = base * (1.0 - t);
                p.light_squircle(art, rad);
            }
        }
    }
    match new_art {
        Some(img) => p.image(img, art, rad, t),
        None => {
            p.alpha = base * t;
            p.light_squircle(art, rad);
        }
    }
    p.alpha = base;
    if new_art.is_some() {
        // (a fine light edge, so a dark cover does not sink into the glass)
        p.stroke_rounded(art.inset(0.5), rad - 0.5, 1.0, wa(0.12 * t));
    }
    // the words: the old ones go first, the new ones rise into their place
    let sizes = [(14.0, 12.0), (17.0, 13.5), (18.0, 14.0)][size.min(2) as usize];
    for (song, a, dy) in [
        (v.song_was, if t < 1.0 { 1.0 - smoothstep(0.0, 0.45, t) } else { 0.0 }, 0.0),
        (v.song, smoothstep(0.35, 1.0, t), 5.0 * (1.0 - t)),
    ] {
        if a <= 0.0 {
            continue;
        }
        let (name, who) = match song {
            Some(s) => (s.title.as_str(), s.artist.as_str()),
            None if size == 0 => ("Not Playing", ""),
            None => ("Not Playing", "Play something to see it here"),
        };
        // (with nothing playing there is no button: the words may run on under it)
        let wide = |q: Rect| Rect::new(q.x, q.y, if song.is_none() { r.right() - MARGIN - q.x } else { q.w }, q.h);
        p.alpha = base * a;
        txt(p, name, wide(title).translate(0.0, dy), sizes.0, 1.0, true, false);
        txt(p, who, wide(artist).translate(0.0, dy), sizes.1, DIM, false, false);
    }
    p.alpha = base;
    // play and pause: one sign shrinks away as the other grows in its place
    let there = match (v.song.is_some(), v.song_was.is_some()) {
        (true, true) => 1.0,
        (true, false) => t,
        (false, true) => 1.0 - t,
        _ => 0.0,
    };
    if there > 0.0 {
        p.alpha = base * there;
        let was = p.push_scale(1.0 - 0.06 * v.push[0], button.cx(), button.cy());
        glass_button(p, button, button.w * 0.5, v.heat[0], v.push[0]);
        for (icon, a) in [(Icon::Pause, v.song_on), (Icon::Play, 1.0 - v.song_on)] {
            if a > 0.01 {
                let side = button.w * 0.44 * (0.6 + 0.4 * a);
                p.icon(icon, Rect::centered(button.cx(), button.cy(), side, side), wa(0.97 * a));
            }
        }
        p.pop_local(was);
        p.alpha = base;
    }
}

// -- the window class -------------------------------------------------------------------------------------

/// The window that holds the desktop's icons (Progman, or the WorkerW Windows moves them into): widgets owned by it stay
/// when "Show desktop" hides every other window.
pub fn desktop_owner() -> Option<HWND> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok()?;
        if FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
            return Some(progman);
        }
        let mut wk = FindWindowExW(None, None, w!("WorkerW"), PCWSTR::null()).ok();
        while let Some(h) = wk {
            if FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
                return Some(h);
            }
            wk = FindWindowExW(None, Some(h), w!("WorkerW"), PCWSTR::null()).ok();
        }
        Some(progman)
    }
}

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(desk_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("Dynamic Notch Widget"),
            WS_POPUP,
            0,
            0,
            8,
            8,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        // (owned by the desktop: "Show desktop" leaves it on screen)
        if let Some(owner) = desktop_owner() {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner.0 as isize);
        }
        let no_round = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &no_round as *const _ as _,
            std::mem::size_of_val(&no_round) as u32,
        );
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
        // the card must not show up in the screen copies its own glass is made from
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        Ok(hwnd)
    }
}

extern "system" fn desk_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(|| crate::window::with_app(|a| a.desk_message(hwnd, msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
