//! Mission Control: press Win+Tab (or swipe three fingers up on the touchpad) and every open window shrinks
//! out of where it is into a tidy grid over a dimmed screen. Click one to bring it to the front, click the
//! cross on it to close it, click the empty space (or press Esc) to go back.
//!
//! The pictures of the windows are taken on a thread of their own right after the grid opens, so it never
//! waits for them; a window that has no picture yet shows its program's icon.
//!
//! Cost: nothing exists until the first use. While it is closed there is no timer and no drawing; while it
//! is open the 15 ms timer runs only as long as something moves.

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
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::gfx::{Gfx, Icon, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::quick::{Glide, Rest};
use crate::switcher::Win;
use crate::util::{Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.Mission");
const T_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
/// A picture of a window is ready.
const WM_SHOT: u32 = WM_APP + 7;
/// The pace of the grid opening (nearly there after 0.22 s) and closing (all the way back after 0.32 s).
const OPEN_W: f32 = 22.0;
const CLOSE_W: f32 = 24.0;
/// How long a window that was told to close is waited for (seconds), before its picture is as the others again.
const CLOSING_SECS: f32 = 3.0;
/// Space around the grid, the strip under each window for its name, and the gap between windows (dips).
const SIDE: f32 = 70.0;
const TOP: f32 = 64.0;
const BOTTOM: f32 = 70.0;
const LABEL: f32 = 34.0;
const GAP: f32 = 26.0;
const TILE_R: f32 = 10.0;
/// What a window is taken to measure when it is minimised (so nothing is known about its size).
const ASSUMED: (f32, f32) = (960.0, 600.0);

/// Pure helpers (no Windows in here).
mod logic {
    use crate::util::Rect;

    pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
        a + (b - a) * t
    }

    pub fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
        Rect::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.w, b.w, t), lerp(a.h, b.h, t))
    }

    /// Places for `sizes` (each window's own width and height) in a `w` x `h` box: a grid whose columns
    /// are picked so the windows come out as large as they can, the last row centred. Every window is
    /// shrunk to fit its cell, keeps its shape and is never made larger than it really is. `label` is the
    /// strip kept under each one.
    pub fn grid(sizes: &[(f32, f32)], w: f32, h: f32, gap: f32, label: f32) -> Vec<Rect> {
        let n = sizes.len();
        if n == 0 || w <= 0.0 || h <= 0.0 {
            return Vec::new();
        }
        let fit = |cols: usize| -> (f32, f32, f32) {
            let rows = n.div_ceil(cols);
            let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
            let ch = (h - gap * (rows as f32 - 1.0)) / rows as f32 - label;
            // how much picture the cells give, all windows taken as 16:10
            let tw = cw.min(ch * 1.6).max(1.0);
            (tw * tw / 1.6, cw, ch.max(1.0))
        };
        let mut best = 1;
        for cols in 1..=n {
            if fit(cols).0 > fit(best).0 {
                best = cols;
            }
        }
        let cols = best;
        let rows = n.div_ceil(cols);
        let (_, cw, ch) = fit(cols);
        let mut out = Vec::with_capacity(n);
        for (i, &(ww, wh)) in sizes.iter().enumerate() {
            let (r, c) = (i / cols, i % cols);
            let in_row = if r == rows - 1 { n - r * cols } else { cols };
            let shift = (cols - in_row) as f32 * (cw + gap) * 0.5;
            let k = (cw / ww.max(1.0)).min(ch / wh.max(1.0)).min(1.0);
            let (tw, th) = (ww * k, wh * k);
            let cx = shift + c as f32 * (cw + gap) + cw * 0.5;
            let cy = r as f32 * (ch + label + gap) + ch * 0.5;
            out.push(Rect::new(cx - tw * 0.5, cy - th * 0.5, tw, th));
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn grid_fits_and_keeps_shape() {
            let sizes = [(1200.0, 800.0), (800.0, 600.0), (400.0, 300.0), (1600.0, 900.0), (900.0, 900.0)];
            let g = grid(&sizes, 1800.0, 900.0, 26.0, 34.0);
            assert_eq!(g.len(), 5);
            for (r, s) in g.iter().zip(sizes) {
                assert!(r.x >= -0.5 && r.right() <= 1800.5 && r.y >= -0.5 && r.bottom() <= 900.5);
                assert!((r.w / r.h - s.0 / s.1).abs() < 0.02);
                assert!(r.w <= s.0 + 0.01);
            }
        }

        #[test]
        fn one_window_is_centred() {
            let g = grid(&[(500.0, 300.0)], 1000.0, 600.0, 20.0, 30.0);
            assert!((g[0].cx() - 500.0).abs() < 0.5);
        }

        #[test]
        fn nothing_in_nothing_out() {
            assert!(grid(&[], 100.0, 100.0, 1.0, 1.0).is_empty());
        }
    }
}

use logic::*;

/// One window of the grid.
struct Item {
    win: Win,
    /// Where the window really is, and where the grid puts it (dips, from the screen's corner).
    from: Rect,
    to: Rect,
    /// Its place in the grid now (it glides to `to` when the others make room).
    at: Rect,
    /// Glow under the pointer, 0..1.
    hov: f32,
    /// It was told to close then; it stays, dimmed, until it is really gone.
    closing: Option<Instant>,
}

/// What the pointer can press.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Tile(isize),
    Cross(isize),
}

type Slot = Arc<Mutex<Vec<(isize, ImageData)>>>;

pub struct Mission {
    hwnd: HWND,
    host: Host,
    res: Res,
    ui_scale: f32,
    open: bool,
    visible: bool,
    scale: f32,
    win_px: (i32, i32, i32, i32),
    /// The screen in dips.
    size: (f32, f32),
    /// 0 = windows where they are, 1 = the grid.
    anim: Glide,
    /// The window that was picked (it flies back in front of the others).
    front: Option<isize>,
    /// What the button went down on, and the cross under the pointer.
    press: Option<Part>,
    hot: Option<isize>,
    /// Where the pointer lay when the grid opened.
    rest: Rest,
    /// Windows' animations are off: the grid fades instead of flying.
    still: bool,
    items: Vec<Item>,
    sel: usize,
    mouse: (f32, f32),
    shots: HashMap<isize, ImageData>,
    icons: HashMap<String, Option<ImageData>>,
    slot: Slot,
    cancel: Arc<AtomicBool>,
    timer_on: bool,
    tracking: bool,
    last_tick: Instant,
}

impl Mission {
    pub fn new(gfx: &Gfx, compositor: Compositor) -> windows::core::Result<Self> {
        let hwnd = create_window()?;
        let host = Host::new_shared(hwnd, gfx, 64, 64, compositor)?;
        let res = Res::new(gfx)?;
        Ok(Self {
            hwnd,
            host,
            res,
            ui_scale: 1.0,
            open: false,
            visible: false,
            scale: 1.0,
            win_px: (0, 0, 0, 0),
            size: (0.0, 0.0),
            anim: Glide::at(0.0),
            front: None,
            press: None,
            hot: None,
            rest: Rest::default(),
            still: false,
            items: Vec::new(),
            sel: 0,
            mouse: (-1.0, -1.0),
            shots: HashMap::new(),
            icons: HashMap::new(),
            slot: Arc::new(Mutex::new(Vec::new())),
            cancel: Arc::new(AtomicBool::new(false)),
            timer_on: false,
            tracking: false,
            last_tick: Instant::now(),
        })
    }

    pub fn recover(&mut self, gfx: &Gfx) {
        let _ = self.host.set_rendering_device(gfx);
        if let Ok(r) = Res::new(gfx) {
            self.res = r;
        }
        self.draw(gfx);
    }

    pub fn toggle(&mut self, gfx: &Gfx, ui_scale: f32) {
        self.ui_scale = ui_scale;
        if self.open {
            self.hide();
        } else {
            self.show(gfx);
        }
    }

    /// Put the window over the screen the pointer is on. Returns the screen's top-left corner in pixels.
    fn place(&mut self) -> Option<(i32, i32)> {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let scale = dx as f32 / 96.0 * self.ui_scale;
            let m = mi.rcMonitor;
            let (wpx, hpx) = (m.right - m.left, m.bottom - m.top);
            if wpx < 300 || hpx < 300 {
                return None;
            }
            let resized = (wpx, hpx) != (self.win_px.2, self.win_px.3) || (scale - self.scale).abs() > 0.001;
            self.scale = scale;
            self.size = (wpx as f32 / scale, hpx as f32 / scale);
            self.win_px = (m.left, m.top, wpx, hpx);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), m.left, m.top, wpx, hpx, SWP_NOACTIVATE);
            if resized {
                let _ = self.host.resize(wpx, hpx);
            }
            Some((m.left, m.top))
        }
    }

    fn show(&mut self, gfx: &Gfx) {
        let Some((ox, oy)) = self.place() else { return };
        let scale = self.scale;
        let wins = crate::switcher::list();
        let (sw, sh) = self.size;
        // where each window is now, on this screen, in dips
        let mut sizes = Vec::new();
        let mut froms = Vec::new();
        for w in &wins {
            let mut r = RECT::default();
            let ok = !w.minimized && unsafe { GetWindowRect(HWND(w.hwnd as *mut _), &mut r).is_ok() };
            if ok && r.right > r.left && r.bottom > r.top {
                let f = Rect::new(
                    (r.left - ox) as f32 / scale,
                    (r.top - oy) as f32 / scale,
                    (r.right - r.left) as f32 / scale,
                    (r.bottom - r.top) as f32 / scale,
                );
                sizes.push((f.w, f.h));
                froms.push(f);
            } else {
                sizes.push(ASSUMED);
                froms.push(Rect::centered(sw * 0.5, sh * 0.5, ASSUMED.0 * 0.4, ASSUMED.1 * 0.4));
            }
        }
        let area_w = sw - 2.0 * SIDE;
        let area_h = sh - TOP - BOTTOM;
        let spots = grid(&sizes, area_w, area_h, GAP, LABEL);
        self.items = wins
            .into_iter()
            .zip(froms)
            .zip(spots)
            .map(|((win, from), t)| {
                let to = Rect::new(t.x + SIDE, t.y + TOP, t.w, t.h);
                Item { win, from, to, at: to, hov: 0.0, closing: None }
            })
            .collect();
        self.shots.clear();
        if self.icons.len() > 96 {
            self.icons.clear();
        }
        self.sel = 0;
        self.mouse = (-1.0, -1.0);
        self.front = None;
        self.press = None;
        self.hot = None;
        self.rest = Rest::here();
        self.still = crate::quick::still();
        let again = self.visible;
        self.open = true;
        self.visible = true;
        if !again {
            self.anim = Glide::at(0.0);
        }
        // the pictures, one after the other, on a thread of their own
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut s) = self.slot.lock() {
            s.clear();
        }
        let order: Vec<isize> = self.items.iter().filter(|i| !i.win.minimized).map(|i| i.win.hwnd).collect();
        spawn_shots(order, self.slot.clone(), self.cancel.clone(), self.hwnd.0 as isize);
        unsafe {
            if !again {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            if !SetForegroundWindow(self.hwnd).as_bool() || GetForegroundWindow() != self.hwnd {
                // Windows only lets the window in front take the focus: a harmless key tap unlocks it
                let inputs = [key_input(VK_MENU, false), key_input(VK_MENU, true)];
                SendInput(&inputs, size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(self.hwnd);
            }
            let _ = SetFocus(Some(self.hwnd));
        }
        self.draw(gfx);
        self.kick();
    }

    /// Start closing: the windows glide back, then `finish_hide` puts the window away.
    pub fn hide(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.press = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.kick();
    }

    fn finish_hide(&mut self) {
        self.visible = false;
        self.tracking = false;
        self.items = Vec::new();
        self.shots.clear();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_ANIM);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.timer_on = false;
    }

    fn kick(&mut self) {
        if self.timer_on {
            return;
        }
        self.timer_on = true;
        self.last_tick = Instant::now();
        unsafe {
            SetTimer(Some(self.hwnd), T_ANIM, 15, None);
        }
    }

    /// One step of the animation. True while something still moves.
    fn tick(&mut self) -> bool {
        let dt = self.last_tick.elapsed().as_secs_f32().min(0.05);
        self.last_tick = Instant::now();
        let goal = if self.open { 1.0 } else { 0.0 };
        // it goes on from where it is, as fast as it was going: closing it while it opens never jumps
        let mut busy = self.anim.step(goal, dt, if self.open { OPEN_W } else { CLOSE_W }, 0.004);
        busy |= self.watch_closing();
        let k = if self.still { 1.0 } else { 1.0 - (-dt * 14.0).exp() };
        let m = self.mouse;
        for (i, it) in self.items.iter_mut().enumerate() {
            let on = self.open && (i == self.sel || it.to.contains(m.0, m.1));
            let goal = if on { 1.0 } else { 0.0 };
            if (it.hov - goal).abs() > 0.004 {
                it.hov += (goal - it.hov) * (dt * 14.0).min(1.0);
                busy = true;
            } else {
                it.hov = goal;
            }
            // the others glide into the room a closed window leaves
            let d = [it.to.x - it.at.x, it.to.y - it.at.y, it.to.w - it.at.w, it.to.h - it.at.h];
            if d.iter().any(|d| d.abs() > 0.3) {
                it.at = lerp_rect(it.at, it.to, k);
                busy = true;
            } else {
                it.at = it.to;
            }
        }
        // a few icons per step, so opening never waits for them
        let mut loaded = 0;
        let want: Vec<(String, String)> = self
            .items
            .iter()
            .filter(|i| !i.win.exe.is_empty() && !self.icons.contains_key(&i.win.exe))
            .map(|i| (i.win.exe.clone(), i.win.app()))
            .collect();
        for (exe, name) in want {
            if loaded >= 3 {
                busy = true;
                break;
            }
            loaded += 1;
            let img = crate::dock::icon_for_path(&exe, &name);
            self.icons.insert(exe, img);
        }
        busy
    }

    /// The pictures that arrived from the thread.
    fn take_shots(&mut self) {
        let got = match self.slot.lock() {
            Ok(mut s) => std::mem::take(&mut *s),
            Err(_) => return,
        };
        for (h, img) in got {
            self.shots.insert(h, img);
        }
    }

    fn at(&self, x: f32, y: f32) -> Option<usize> {
        // the one in front wins where two overlap (the grid keeps them apart, but the lift can touch)
        self.items.iter().position(|i| i.to.contains(x, y))
    }

    /// The cross of a window's corner: all of it can be pressed, the half outside the window too.
    fn cross(r: Rect) -> Rect {
        Rect::centered(r.x + 4.0, r.y + 4.0, 28.0, 28.0)
    }

    /// The cross under a point (every window has one at its corner, shown while the pointer is on the window).
    fn cross_at(&self, x: f32, y: f32) -> Option<usize> {
        self.items.iter().position(|i| i.closing.is_none() && Self::cross(i.to).contains(x, y))
    }

    fn part_at(&self, x: f32, y: f32) -> Option<Part> {
        let id = |i: usize| self.items[i].win.hwnd;
        self.cross_at(x, y).map(|i| Part::Cross(id(i))).or_else(|| self.at(x, y).map(|i| Part::Tile(id(i))))
    }

    fn pick(&mut self, i: usize) {
        let Some(it) = self.items.get(i) else { return };
        let h = it.win.hwnd;
        self.front = Some(h);
        self.hide();
        crate::sys::activate_window(h);
    }

    /// Ask a window to close, as its own cross would. Its picture stays, dimmed, until the window is really gone: it may
    /// want to know first whether to save.
    fn close_window(&mut self, i: usize) {
        let Some(it) = self.items.get_mut(i) else { return };
        if it.closing.is_some() {
            return;
        }
        it.closing = Some(Instant::now());
        unsafe {
            let _ = PostMessageW(Some(HWND(it.win.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        self.kick();
    }

    /// The windows that were told to close: gone ones leave the grid; one that asks something (whether to save) comes to
    /// the front with its question. True while one is still waited for.
    fn watch_closing(&mut self) -> bool {
        if !self.open || !self.items.iter().any(|i| i.closing.is_some()) {
            return false;
        }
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
                it.closing = None;
            }
        }
        if let Some((win, question)) = asks {
            self.front = Some(win);
            self.hide();
            crate::sys::activate_window(question);
            return true;
        }
        for h in gone {
            self.remove(h);
        }
        self.open && self.items.iter().any(|i| i.closing.is_some())
    }

    /// A window is gone: the rest take the room.
    fn remove(&mut self, h: isize) {
        let Some(i) = self.items.iter().position(|i| i.win.hwnd == h) else { return };
        self.items.remove(i);
        self.hot = None;
        if self.items.is_empty() {
            self.hide();
            return;
        }
        let sizes: Vec<(f32, f32)> = self.items.iter().map(|i| (i.from.w, i.from.h)).collect();
        let (sw, sh) = self.size;
        let spots = grid(&sizes, sw - 2.0 * SIDE, sh - TOP - BOTTOM, GAP, LABEL);
        for (it, t) in self.items.iter_mut().zip(spots) {
            it.to = Rect::new(t.x + SIDE, t.y + TOP, t.w, t.h);
        }
        if i < self.sel {
            self.sel -= 1;
        }
        self.sel = self.sel.min(self.items.len() - 1);
        self.kick();
    }

    fn key(&mut self, vk: u16, held: bool) {
        let n = self.items.len();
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
        match vk {
            ESC => self.hide(),
            ENTER | SPACE => {
                let i = self.sel;
                self.pick(i);
            }
            TAB if n > 0 && shift => self.sel = (self.sel + n - 1) % n,
            HOME if n > 0 => self.sel = 0,
            END if n > 0 => self.sel = n - 1,
            RIGHT | TAB if n > 0 => self.sel = (self.sel + 1) % n,
            LEFT if n > 0 => self.sel = (self.sel + n - 1) % n,
            DOWN | UP if n > 0 => {
                // the window below or above: the nearest one in that direction
                let cur = self.items[self.sel].to;
                let down = vk == DOWN;
                let best = self
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| if down { o.to.cy() > cur.cy() + 8.0 } else { o.to.cy() < cur.cy() - 8.0 })
                    .min_by(|a, b| {
                        let da = (a.1.to.cx() - cur.cx()).abs() + (a.1.to.cy() - cur.cy()).abs() * 2.0;
                        let db = (b.1.to.cx() - cur.cx()).abs() + (b.1.to.cy() - cur.cy()).abs() * 2.0;
                        da.total_cmp(&db)
                    })
                    .map(|(i, _)| i);
                if let Some(i) = best {
                    self.sel = i;
                }
            }
            // (a held key closes one window, not all of them)
            DEL if n > 0 && !held => {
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
        match msg {
            WM_ACTIVATE => {
                // it is a pop-up: clicking anywhere else puts it away
                if (wp.0 & 0xFFFF) == 0 && self.open {
                    self.hide();
                }
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_SHOT => {
                self.take_shots();
                self.draw(gfx);
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if self.open => {
                self.key(wp.0 as u16, (lp.0 >> 30) & 1 != 0);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.open => {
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
                let cross = self.cross_at(x, y);
                self.hot = cross.map(|i| self.items[i].win.hwnd);
                if let Some(i) = cross.or_else(|| self.at(x, y)) {
                    self.sel = i;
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
            WM_LBUTTONDOWN if self.open => {
                let (x, y) = pos(self);
                self.press = self.part_at(x, y);
                self.draw(gfx);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.open => {
                let (x, y) = pos(self);
                let (press, part) = (self.press.take(), self.part_at(x, y));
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
                    None => self.hide(),
                }
                self.draw(gfx);
                Some(LRESULT(0))
            }
            WM_RBUTTONUP if self.open => {
                self.hide();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_ANIM => {
                self.take_shots();
                let more = self.tick();
                if !more && !self.open {
                    self.finish_hide();
                    return Some(LRESULT(0));
                }
                self.draw(gfx);
                if !more {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_ANIM);
                    }
                    self.timer_on = false;
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        if !self.visible || self.win_px.2 == 0 {
            return;
        }
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(err) => {
                crate::log!("mission: begin_draw failed: {err}");
                return;
            }
        };
        let e = self.anim.x.clamp(0.0, 1.0);
        // (Windows' animations off: everything is in its place at once and fades)
        let fly = if self.still { 1.0 } else { e };
        let scale = self.scale;
        {
            let Self { res, items, shots, icons, sel, size, front, press, hot, still, .. } = &mut *self;
            let still = *still;
            // the window in front is drawn last, as on the screen, and the one that was picked over all of them
            let top = front.and_then(|h| items.iter().position(|i| i.win.hwnd == h));
            let order = (0..items.len()).rev().filter(|&i| Some(i) != top).chain(top);
            let mut p = Painter::new(dc, gfx, res, scale, 0.0, 0.0);
            p.clear();
            p.alpha = 1.0;
            p.fill_rect(Rect::new(0.0, 0.0, size.0, size.1), Color::rgba(0.02, 0.03, 0.06, 0.62 * e));
            for i in order {
                let it = &items[i];
                let down = *press == Some(Part::Tile(it.win.hwnd));
                let lift = if down || still { 0.0 } else { it.hov * 0.035 };
                let base = lerp_rect(it.from, it.at, fly);
                let r = Rect::centered(base.cx(), base.cy(), base.w * (1.0 + lift), base.h * (1.0 + lift));
                let on = i == *sel;
                // (a window that is closing is dimmed until it is gone)
                let dim = if it.closing.is_some() { 0.40 } else { 1.0 };
                p.alpha = if still { e } else { 0.35 + 0.65 * e } * dim;
                p.shadow(r, TILE_R, 0.55 * e);
                match shots.get(&it.win.hwnd) {
                    Some(img) => p.image(img, r, TILE_R, 1.0),
                    None => {
                        p.fill_rounded(r, TILE_R, Color::rgba(0.10, 0.11, 0.14, 0.96));
                        if let Some(Some(ic)) = icons.get(&it.win.exe) {
                            let s = (r.w.min(r.h) * 0.4).clamp(24.0, 72.0);
                            p.image(ic, Rect::centered(r.cx(), r.cy(), s, s), 0.0, 0.9);
                        }
                    }
                }
                let lw = 1.0 + it.hov * 2.0;
                if down {
                    p.fill_rounded(r, TILE_R, Color::black(0.18));
                }
                let rim = if on { Color::rgba(0.45, 0.68, 1.0, 0.95) } else { Color::white(0.18) };
                p.stroke_rounded(r.inset(lw * 0.5), TILE_R - lw * 0.5, lw, rim);
                // the name under the window, with the program's icon in front
                p.alpha = e * e * dim;
                let ly = r.bottom() + 8.0;
                let title = if it.win.title.is_empty() { it.win.app() } else { it.win.title.clone() };
                let ic = icons.get(&it.win.exe).and_then(|o| o.as_ref());
                let label = Rect::new(r.x, ly, r.w, 18.0);
                let st = TextStyle::new(12.0, Color::white(0.94)).semibold();
                p.push_clip(label);
                if let Some(ic) = ic {
                    let (tw, _) = p.measure(&title, &st);
                    let tw = tw.min(r.w - 26.0).max(0.0);
                    let x0 = r.cx() - (tw + 22.0) * 0.5;
                    p.image(ic, Rect::new(x0, ly - 1.0, 18.0, 18.0), 0.0, 1.0);
                    p.text(&title, Rect::new(x0 + 22.0, ly, (r.right() - x0 - 22.0).max(10.0), 18.0), &st);
                } else {
                    p.text(&title, label, &st.center());
                }
                p.pop_clip();
                // the cross to close it, while the pointer is on it
                if it.hov > 0.02 && it.closing.is_none() {
                    p.alpha = e * it.hov;
                    let c = Self::cross(r);
                    // (lighter under the pointer, darker while it is pressed)
                    let g = if *press == Some(Part::Cross(it.win.hwnd)) {
                        0.02
                    } else if *hot == Some(it.win.hwnd) {
                        0.34
                    } else {
                        0.10
                    };
                    p.fill_circle(c.cx(), c.cy(), 12.0, Color::white(0.55));
                    p.fill_circle(c.cx(), c.cy(), 11.0, Color::rgba(g, g, g + 0.02, 1.0));
                    p.icon(Icon::Close, Rect::centered(c.cx(), c.cy(), 12.0, 12.0), Color::white(0.95));
                }
            }
            p.alpha = e;
            if items.is_empty() {
                let (cx, cy) = (size.0 * 0.5, size.1 * 0.5);
                let st = TextStyle::new(20.0, Color::white(0.96)).semibold().center();
                p.text("No Open Windows", Rect::new(cx - 200.0, cy - 26.0, 400.0, 28.0), &st);
                let st = TextStyle::new(13.0, Color::white(0.92)).center();
                p.text("Click anywhere or press Esc to go back", Rect::new(cx - 200.0, cy + 6.0, 400.0, 20.0), &st);
            } else {
                // on a dark capsule, so it reads over whatever lies behind (10:1 over white)
                let hint = "Click a window to open it  \u{b7}  \u{2715} closes it  \u{b7}  Esc goes back";
                let st = TextStyle::new(12.0, Color::white(0.92)).center();
                let (tw, _) = p.measure(hint, &st);
                let cap = Rect::centered(size.0 * 0.5, size.1 - 35.0, tw + 28.0, 26.0);
                p.fill_rounded(cap, 13.0, Color::rgba(0.07, 0.07, 0.09, 0.60));
                p.text(hint, cap, &st);
            }
        }
        if let Err(err) = self.host.end_draw() {
            crate::log!("mission: end_draw failed: {err}");
        }
        self.res.end_frame();
    }
}

impl Drop for Mission {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_ANIM);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The pictures of the windows, one after the other, each handed over with `WM_SHOT`.
fn spawn_shots(order: Vec<isize>, slot: Slot, cancel: Arc<AtomicBool>, hwnd: isize) {
    let _ = std::thread::Builder::new().name("mission-shots".into()).spawn(move || {
        for h in order {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Some(img) = crate::switcher::capture(h, 640) {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(mut g) = slot.lock() {
                    g.push((h, img));
                }
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_SHOT, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(mission_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Dynamic Notch Mission Control"),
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
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        Ok(hwnd)
    }
}

extern "system" fn mission_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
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
