//! The right-click menu of a desktop widget: its three sizes, its settings, and taking it off the desktop.
//!
//! A small window of its own with the same glass and rows as the dock's menu. It takes the keyboard while it is open
//! (arrows, Home, End, Return, Esc) and goes away as soon as anything else is clicked.

use std::time::Instant;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_RBUTTON, VK_RETURN, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::anim::Spring;
use crate::gfx::{Gfx, Icon, Painter, Res, TextStyle};
use crate::host::Host;
use crate::util::{Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.DeskMenu");
/// While it is open: has something else been pressed?
const T_WATCH: usize = 2;

/// The look of the right-click menus of the dock, of the widgets and of the tray, in one place. p631: as macOS 27's own menus,
/// measured on them: a row's height, the room round the rows, what a line between two groups of them takes, the corners (dips),
/// where a row's words begin, and how long (a spring's response, seconds) one takes to come, to go, and its lit row to fade.
// (p634: in Apple's own points: 24 a row, corners of 12.5, words of 13; 25, 13.5 and 13.5 before)
pub(crate) const ROW: f32 = 24.0;
pub(crate) const PAD: f32 = 5.0;

/// p635: the soft shadow of a menu, only round it (its glass is not darkened): Apple's, measured on ten menus over a white window and on nine dark
/// ones, within a quarter of a step of 255: a quarter black, 8 points soft, 4 points down.
pub(crate) const SHADE: (f32, f32, f32) = (0.25, 8.0 * 1.377, 4.0 * 1.377);

pub(crate) fn shade(p: &mut Painter, r: Rect, rad: f32) {
    let big = r.expand(SHADE.1 * 3.0 + SHADE.2);
    let Some(g) = p.path(|b| {
        b.rounded_rect(big, 0.0, true);
        b.smooth_rounded_rect_ccw(r, rad);
    }) else {
        return;
    };
    p.push_geo_clip(&g, big);
    p.shadow_soft(r.translate(0.0, SHADE.2), rad, SHADE.1, SHADE.0);
    p.pop_round_clip();
}

pub(crate) const SEP: f32 = 11.0;
pub(crate) const RAD: f32 = 12.5;
pub(crate) const WORDS: f32 = 37.0;
pub(crate) const COME: f32 = 0.26;
pub(crate) const GO: f32 = 0.20;
pub(crate) const GLOW: f32 = 0.18;
/// How large one is as it starts to come (it grows out of the place it was asked for).
pub(crate) const SMALL: f32 = 0.90;
/// The corners of a lit row (one centre with the menu's own).
pub(crate) const RAD_ROW: f32 = RAD - PAD;
/// The corners of the dock's list of apps, and of its lit row.
pub(crate) const LIST_RAD: f32 = 24.0;
pub(crate) const LIST_ROW: f32 = 13.0;
/// How dark a menu is where there is no live glass under it (clear glass without it, and the frosted look over Windows' own blur),
/// so that its words read. p610: on the live glass it has no dark of its own.
const DARK_FLAT: f32 = 0.70;
const DARK_FROST: f32 = 0.74;

/// The glass of a menu in `r` with corners of `rad`, and its rim: `clear` (the clear look), `solid` (no glass at all is set).
pub(crate) fn glass(p: &Painter, r: Rect, rad: f32, clear: bool, solid: bool) {
    if clear {
        if !crate::glasscap::running() {
            p.fill_rounded(r, rad, Color::black(DARK_FLAT));
        }
        crate::gfx::with_edge(crate::gfx::Edge::Menu, || crate::menubar::glass_skin(p, r, rad));
    } else {
        p.fill_rounded(r, rad, Color::rgba(0.08, 0.08, 0.10, if solid { 0.96 } else { DARK_FROST }));
        crate::gfx::with_edge(crate::gfx::Edge::Menu, || crate::menubar::cc_rim(p, r, rad));
    }
}

/// How tall a menu of so many rows in so many groups is.
pub(crate) fn tall(rows: usize, groups: usize) -> f32 {
    2.0 * PAD + rows as f32 * ROW + groups.saturating_sub(1) as f32 * SEP
}

/// p631: the line between two groups of rows of the menu `r`, in the middle of the room that begins at `y`: one point thick, from
/// where the words begin to as far from the other side (they were cards on the glass; Apple's menus are one sheet).
pub(crate) fn line(p: &Painter, r: Rect, y: f32) {
    let l = Rect::new(r.x + 16.5, y + SEP * 0.5 - 0.5, r.w - 33.0, 1.0);
    let c = crate::gfx::either(Color::white(0.14), Color::black(0.10));
    p.fill_rect(crate::modules::widgets::px_snap(l, p.scale), c);
}

/// The row that is pointed at, `k` (0 - 1) of its light: the accent, `red` for one that can lose something.
pub(crate) fn lit(p: &Painter, r: Rect, k: f32, red: bool) {
    let c = if red { Color::rgba(0.80, 0.20, 0.20, 1.0) } else { crate::gfx::accent() };
    p.fill_rounded(r, RAD_ROW, c.alpha(k));
}

/// The words of a row (p631: 85 of 100 of black, or of white over something dark, as Apple's).
pub(crate) fn words() -> TextStyle {
    TextStyle::new(13.0, Color::white(0.85))
}

/// p609: the words of a row, `lit` while it is pointed at: white on its blue or red on any glass.
pub(crate) fn words_on(lit: bool) -> TextStyle {
    let st = words();
    if lit {
        TextStyle { color: crate::gfx::keep(Color::white(1.0)), ..st }
    } else {
        st
    }
}

/// Where the sign in front of a row's words is.
pub(crate) fn sign(row: Rect) -> Rect {
    Rect::new(row.x + 8.0, row.y, 24.0, row.h)
}

/// Its rows' width, and the room round the whole for its shadow (dips).
const WIDTH: f32 = 190.0;
const ROOM: f32 = 22.0;

/// What a row does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    Size(u8),
    Edit,
    Remove,
}

/// The rows, and how many of them are in the first group.
const ROWS: [(Cmd, &str); 5] = [
    (Cmd::Size(0), "Small"),
    (Cmd::Size(1), "Medium"),
    (Cmd::Size(2), "Large"),
    (Cmd::Edit, "Edit Widgets\u{2026}"),
    (Cmd::Remove, "Remove Widget"),
];
const FIRST: usize = 3;

pub struct Menu {
    pub hwnd: HWND,
    host: Host,
    res: Res,
    scale: f32,
    /// The widget it is for (its window), and that widget's size (the row with the check mark).
    pub widget: isize,
    size: u8,
    /// The corner it unfolds from: where the pointer was (0 - 1 of its width and height).
    from: (f32, f32),
    show: Spring,
    /// The row under the pointer or chosen with the keys, the last one that was, and how lit its highlight is.
    sel: Option<usize>,
    lit: usize,
    glow: Spring,
    last_ptr: (i32, i32),
    closing: bool,
    /// p629: when a row was picked: it blinks before the menu goes.
    picked: Option<Instant>,
    /// The window that had the keyboard before it.
    back: HWND,
    beat_at: Option<Instant>,
    still: bool,
}

/// The menu's own size (dips).
fn face() -> (f32, f32) {
    (WIDTH, tall(ROWS.len(), 2))
}

/// Row `i` inside the menu (dips, from the menu's top left).
fn row_rect(i: usize) -> Rect {
    let second = if i >= FIRST { SEP } else { 0.0 };
    Rect::new(PAD, PAD + i as f32 * ROW + second, WIDTH - 2.0 * PAD, ROW)
}

impl Menu {
    /// Opens it at (`x`, `y`) (screen pixels) for a widget of size `size`.
    pub fn open(gfx: &Gfx, comp: &Compositor, widget: HWND, size: u8, x: i32, y: i32, scale: f32) -> Option<Menu> {
        let (mw, mh) = face();
        let px = |v: f32| (v * scale).round() as i32;
        let (ww, wh) = (px(mw + 2.0 * ROOM), px(mh + 2.0 * ROOM));
        // beside the pointer, turned round where the screen ends
        let area = screen_at(x, y);
        let (fx, wx) = if x + px(mw) + px(4.0) <= area.right { (0.0, x) } else { (1.0, x - px(mw)) };
        let (fy, wy) = if y + px(mh) + px(4.0) <= area.bottom { (0.0, y) } else { (1.0, y - px(mh)) };
        let (wx, wy) = (wx.max(area.left + px(4.0)) - px(ROOM), wy.max(area.top + px(4.0)) - px(ROOM));
        let hwnd = create_window().ok()?;
        let (Ok(host), Ok(res)) = (Host::new_shared(hwnd, gfx, ww, wh, comp.clone()), Res::new(gfx)) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return None;
        };
        let mut show = Spring::unit(0.0, COME, 1.0);
        show.set_target(1.0);
        let mut m = Menu {
            hwnd,
            host,
            res,
            scale,
            widget: widget.0 as isize,
            size,
            from: (fx, fy),
            show,
            sel: None,
            lit: 0,
            glow: Spring::unit(0.0, GLOW, 1.0),
            last_ptr: (x, y),
            closing: false,
            picked: None,
            back: unsafe { GetForegroundWindow() },
            beat_at: None,
            still: false,
        };
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), wx, wy, ww, wh, SWP_NOACTIVATE);
        }
        m.draw(gfx);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // (the keys go to it while it is open)
            let _ = SetForegroundWindow(hwnd);
            SetTimer(Some(hwnd), T_WATCH, 50, None);
        }
        m.wake();
        Some(m)
    }

    /// It has faded out: it can be dropped.
    pub fn gone(&self) -> bool {
        self.closing && self.show.value <= 0.0
    }

    pub fn close(&mut self) {
        if !self.closing {
            self.closing = true;
            self.show.set_params(GO, 1.0);
            self.show.set_target(0.0);
            // (the keyboard goes back to the window it was taken from, unless another one has it by now)
            unsafe {
                if GetForegroundWindow() == self.hwnd && IsWindowVisible(self.back).as_bool() {
                    let _ = SetForegroundWindow(self.back);
                }
            }
            self.wake();
        }
    }

    fn wake(&mut self) {
        if self.beat_at.is_none() {
            self.beat_at = Some(Instant::now());
            self.still = !super::animations_on();
            crate::pacer::beat(self.hwnd);
        }
    }

    fn select(&mut self, to: Option<usize>) {
        if to == self.sel {
            return;
        }
        self.sel = to;
        match to {
            Some(i) => {
                // (from row to row the highlight is there at once, as in any menu; only leaving the rows it fades)
                self.lit = i;
                self.glow.snap(1.0);
                self.glow.velocity = 0.0;
            }
            None => self.glow.set_target(0.0),
        }
        self.wake();
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (x as f32 / self.scale - ROOM, y as f32 / self.scale - ROOM);
        (0..ROWS.len()).find(|&i| row_rect(i).contains(x, y))
    }

    /// A message for its window: the answer for Windows, and what was chosen.
    pub fn handle(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, Option<Cmd>) {
        let done = Some(LRESULT(0));
        let at = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        match msg {
            WM_ERASEBKGND => (Some(LRESULT(1)), None),
            crate::window::WM_APP_FRAME => {
                if self.beat_at.is_some() {
                    self.step(gfx);
                    crate::pacer::drawn(self.hwnd);
                }
                (done, None)
            }
            WM_TIMER if wp.0 == T_WATCH => {
                self.watch();
                (done, None)
            }
            crate::glasscap::WM_INK => {
                self.draw(gfx);
                (done, None)
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => {
                self.close();
                (None, None)
            }
            _ if self.closing => (None, None),
            WM_MOUSEMOVE => {
                // (only a pointer that really moved: one lying still must not take the choice from the keys)
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                if (pt.x, pt.y) != self.last_ptr {
                    self.last_ptr = (pt.x, pt.y);
                    self.select(self.row_at(at.0, at.1));
                }
                (done, None)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let cmd = self.row_at(at.0, at.1).map(|i| ROWS[i].0);
                if cmd.is_some() {
                    self.picked = Some(Instant::now());
                    self.close();
                }
                (done, cmd)
            }
            WM_KEYDOWN => {
                let (k, last) = (wp.0 as u16, ROWS.len() - 1);
                if k == VK_DOWN.0 {
                    self.select(Some(self.sel.map_or(0, |i| if i == last { 0 } else { i + 1 })));
                } else if k == VK_UP.0 {
                    self.select(Some(self.sel.map_or(last, |i| if i == 0 { last } else { i - 1 })));
                } else if k == VK_HOME.0 {
                    self.select(Some(0));
                } else if k == VK_END.0 {
                    self.select(Some(last));
                } else if k == VK_ESCAPE.0 {
                    self.close();
                } else if k == VK_RETURN.0 || k == VK_SPACE.0 {
                    if let Some(i) = self.sel {
                        self.picked = Some(Instant::now());
                        self.close();
                        return (done, Some(ROWS[i].0));
                    }
                }
                (done, None)
            }
            _ => (None, None),
        }
    }

    /// Every 50 ms while it is open: a press anywhere else closes it, and the highlight goes with the pointer.
    fn watch(&mut self) {
        let (mut pt, mut r) = (POINT::default(), RECT::default());
        let down = |k: u16| unsafe { GetAsyncKeyState(k as i32) as u16 & 0x8000 != 0 };
        unsafe {
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.hwnd, &mut r).is_err() {
                return;
            }
        }
        let room = (ROOM * self.scale) as i32;
        let over = pt.x >= r.left + room && pt.x < r.right - room && pt.y >= r.top + room && pt.y < r.bottom - room;
        if !over {
            if down(VK_LBUTTON.0) || down(VK_RBUTTON.0) {
                self.close();
            } else if (pt.x, pt.y) != self.last_ptr {
                self.last_ptr = (pt.x, pt.y);
                self.select(None);
            }
        }
    }

    fn step(&mut self, gfx: &Gfx) {
        let now = crate::pacer::now();
        let dt = self.beat_at.map_or(0.016, |t| now.duration_since(t).as_secs_f32()).clamp(0.001, 0.05);
        self.beat_at = Some(now);
        if self.still {
            self.show.snap(self.show.target);
            self.glow.snap(self.glow.target);
        }
        // (p629: the row that was picked blinks once, then the menu goes, as the other menus)
        self.picked = self.picked.filter(|t| !self.still && t.elapsed().as_secs_f32() < 2.0 * crate::popmenu::BLINK);
        let moving = self.picked.is_some() || self.show.step(dt) | self.glow.step(dt);
        // (drawn once more as it comes to rest: a row just chosen is there at once, with no movement of its own)
        self.draw(gfx);
        if !moving {
            self.beat_at = None;
            crate::pacer::rest(self.hwnd);
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        let sc = self.scale;
        let k = self.show.value.clamp(0.0, 1.0);
        let grown = SMALL + (1.0 - SMALL) * k;
        let (w, h) = face();
        let card = Rect::new(ROOM, ROOM, w, h);
        // it unfolds out of the corner at the pointer
        let (ox, oy) = (card.x + card.w * self.from.0, card.y + card.h * self.from.1);
        let now = Rect::new(ox + (card.x - ox) * grown, oy + (card.y - oy) * grown, w * grown, h * grown);
        let clear = crate::menubar::clear_glass();
        self.host.set_glass_styles(&[9]);
        self.host.set_glass_bend(crate::host::bend_level());
        self.host.set_glass(&[(Rect::new(now.x * sc, now.y * sc, now.w * sc, now.h * sc), RAD * grown * sc, k)]);
        let Ok((dc, _)) = self.host.begin_draw() else { return };
        {
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            p.smooth = true;
            p.clear();
            crate::gfx::set_ink(crate::menubar::menu_sheet(self.hwnd.0 as isize));
            p.alpha = k;
            p.push_scale(grown, ox, oy);
            shade(&mut p, card, RAD);
            glass(&p, card, RAD, clear, false);
            line(&p, card, card.y + row_rect(FIRST).y - SEP);
            let dark = self.picked.is_some_and(|t| t.elapsed().as_secs_f32() < crate::popmenu::BLINK);
            let glow = if dark { 0.0 } else { self.glow.value.clamp(0.0, 1.0) };
            for (i, (cmd, name)) in ROWS.iter().enumerate() {
                let row = row_rect(i).translate(card.x, card.y);
                if i == self.lit && glow > 0.0 {
                    lit(&p, row, glow, *cmd == Cmd::Remove);
                }
                let st = words_on(i == self.lit && glow > 0.5);
                let sign = sign(row);
                match cmd {
                    Cmd::Size(z) if *z == self.size => {
                        p.icon(Icon::Check, Rect::centered(sign.cx(), row.cy(), 13.0, 13.0), st.color)
                    }
                    Cmd::Size(_) => {}
                    Cmd::Edit => p.glyph('\u{E70F}', sign, 14.5, st.color),
                    Cmd::Remove => p.glyph('\u{E738}', sign, 14.5, st.color),
                }
                p.text(name, Rect::new(row.x + WORDS, row.y, row.w - WORDS - 4.0, row.h), &st);
            }
        }
        let _ = self.host.end_draw();
        self.res.end_frame();
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            crate::pacer::rest(self.hwnd);
            let _ = KillTimer(Some(self.hwnd), T_WATCH);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The free part of the screen with the point on it.
fn screen_at(x: i32, y: i32) -> RECT {
    unsafe {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return mi.rcWork;
        }
    }
    RECT { left: x - 640, top: y - 480, right: x + 640, bottom: y + 480 }
}

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(super::desk_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("Widget Menu"),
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
        let no_round = DWMWCP_DONOTROUND;
        let size = std::mem::size_of_val(&no_round) as u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as _, size);
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        Ok(hwnd)
    }
}
