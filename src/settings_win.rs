//! Settings in a window of its own: the gear opens it. It is the same page the notch used to show,
//! drawn on a plain dark window with the usual title bar, so it can be moved, minimised and left
//! open next to other programs.
//!
//! Nothing runs while it is not open, and while it is open it only draws when something happens
//! (the pointer moves, a key is pressed, an animation or the caret needs another frame).

use std::time::Instant;

use windows::core::{w, Result, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL,
    VK_MENU, VK_NEXT, VK_PRIOR, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::bus::Bus;
use crate::config::Config;
use crate::gfx::{Gfx, Painter, Res};
use crate::host::Host;
use crate::modules::settings::{self as page_keys, Nav};
use crate::modules::{Effects, Key, Module};
use crate::ui::{Input, Ui};
use crate::util::{Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.Settings");
/// The size of the page area, in logical pixels (smaller screens get a smaller window).
const WIN_W: f32 = 940.0;
const WIN_H: f32 = 660.0;
/// The smallest it can be made (the sidebar and a page still fit side by side).
const MIN_W: f32 = 720.0;
const MIN_H: f32 = 420.0;
/// Room around the page (p590: the sidebar floats this far in, as Apple's).
const PAD: f32 = 10.0;
const TIMER_ID: usize = 1;
const WM_MOUSELEAVE_: u32 = 0x02A3;
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_THICKFRAME.0);

pub struct SettingsWin {
    hwnd: HWND,
    host: Host,
    res: Res,
    /// Device pixels per logical pixel.
    scale: f32,
    /// The size of the drawing area in logical pixels.
    w: f32,
    h: f32,
    mouse: Option<(f32, f32)>,
    down: Option<(f32, f32)>,
    click: Option<((f32, f32), (f32, f32))>,
    wheel: f32,
    tracking: bool,
    high: Option<u16>,
    keys: Vec<Key>,
    dirty: bool,
    /// The animation timer's interval in milliseconds, 0 when it is off.
    timer: u32,
    closed: bool,
    /// p590: whether the window is drawn light (it follows Windows' apps setting), None before the first drawing.
    light: Option<bool>,
    /// Windows' animation effects are off: nothing glides or springs in here.
    still: bool,
    /// The page's name, as the title bar shows it.
    title: String,
}

impl SettingsWin {
    pub fn new(gfx: &Gfx, compositor: Compositor) -> Result<Self> {
        let hwnd = create_window()?;
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let scale = dpi as f32 / 96.0;
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let w = WIN_W.min(sw as f32 / scale - 60.0).max(640.0);
        let h = WIN_H.min(sh as f32 / scale - 120.0).max(480.0);
        let (wpx, hpx) = ((w * scale).round() as i32, (h * scale).round() as i32);
        let mut rc = RECT { left: 0, top: 0, right: wpx, bottom: hpx };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut rc, STYLE, false, WS_EX_NOREDIRECTIONBITMAP, dpi);
            let (ow, oh) = (rc.right - rc.left, rc.bottom - rc.top);
            let (x, y) = (((sw - ow) / 2).max(0), ((sh - oh) / 2).max(0));
            let _ = SetWindowPos(hwnd, None, x, y, ow, oh, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let host = Host::new_shared(hwnd, gfx, wpx, hpx, compositor)?;
        let res = Res::new(gfx)?;
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        page_keys::set_active(true);
        Ok(Self {
            hwnd,
            host,
            res,
            scale,
            w,
            h,
            mouse: None,
            down: None,
            click: None,
            wheel: 0.0,
            tracking: false,
            high: None,
            keys: Vec::new(),
            dirty: true,
            timer: 0,
            closed: false,
            light: None,
            still: !crate::winset::animations(),
            title: String::new(),
        })
    }

    /// Bring the window to the front (it is already open).
    pub fn raise(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(self.hwnd);
        }
        page_keys::set_active(true);
        self.dirty = true;
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn take_keys(&mut self) -> Vec<Key> {
        std::mem::take(&mut self.keys)
    }

    fn point(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    /// Take in one window message; the drawing happens afterwards, once, for everything that came in.
    pub fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(self.hwnd), None);
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_SIZE => {
                let (wpx, hpx) = ((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                if wpx > 0 && hpx > 0 {
                    let _ = self.host.resize(wpx, hpx);
                    self.w = wpx as f32 / self.scale;
                    self.h = hpx as f32 / self.scale;
                    self.dirty = true;
                }
                Some(LRESULT(0))
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xFFFF) as u32;
                self.scale = dpi.max(96) as f32 / 96.0;
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking = true;
                }
                self.mouse = Some(self.point(lp));
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE_ => {
                self.tracking = false;
                if self.down.is_none() {
                    self.mouse = None;
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let p = self.point(lp);
                self.mouse = Some(p);
                self.down = Some(p);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let p = self.point(lp);
                self.mouse = Some(p);
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(d) = self.down.take() {
                    self.click = Some((d, p));
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                let d = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                self.wheel += d / 120.0;
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_GETMINMAXINFO => {
                // (a small screen's window may be smaller than that already)
                let m = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: (MIN_W.min(self.w) * self.scale) as i32,
                    bottom: (MIN_H * self.scale) as i32,
                };
                unsafe {
                    let dpi = (self.scale * 96.0).round() as u32;
                    let _ = AdjustWindowRectExForDpi(&mut rc, STYLE, false, WS_EX_NOREDIRECTIONBITMAP, dpi);
                }
                m.ptMinTrackSize.x = rc.right - rc.left;
                m.ptMinTrackSize.y = rc.bottom - rc.top;
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                page_keys::set_active((wp.0 & 0xFFFF) != 0);
                self.dirty = true;
                None
            }
            // a mouse's back and forward buttons
            WM_XBUTTONUP => {
                page_keys::nav(if (wp.0 >> 16) & 0xFFFF == 1 { Nav::Back } else { Nav::Forward });
                self.dirty = true;
                Some(LRESULT(1))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if let Some(done) = self.shortcut(wp.0 as u16, lp) {
                    return Some(done);
                }
                if let Some(k) = crate::app::translate_key(wp.0 as u32) {
                    self.keys.push(k);
                    self.dirty = true;
                    return Some(LRESULT(0));
                }
                None
            }
            WM_CHAR => {
                let u = wp.0 as u16;
                let ch = if (0xD800..0xDC00).contains(&u) {
                    self.high = Some(u);
                    None
                } else if (0xDC00..0xE000).contains(&u) {
                    self.high.take().and_then(|hi| char::decode_utf16([hi, u]).next()?.ok())
                } else {
                    char::from_u32(u as u32)
                };
                if let Some(c) = ch {
                    if !c.is_control() {
                        // (Space presses the control the keyboard is on; held down it does not press it again)
                        if c == ' ' && lp.0 & (1 << 30) == 0 {
                            page_keys::nav(Nav::Press);
                        }
                        self.keys.push(Key::Char(c));
                        self.dirty = true;
                    }
                }
                Some(LRESULT(0))
            }
            // p590: light or dark may have changed: look again
            WM_SETTINGCHANGE => {
                crate::winset::theme_changed();
                self.still = !crate::winset::animations();
                self.dirty = true;
                None
            }
            WM_TIMER if wp.0 == TIMER_ID => {
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                self.closed = true;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ID);
                    let _ = DestroyWindow(self.hwnd);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    /// The keys that move about in the window (see `Nav`), beside what they do in a box being typed in. Some(..) when
    /// the key is used up.
    fn shortcut(&mut self, vk: u16, lp: LPARAM) -> Option<LRESULT> {
        let down = |k: u16| unsafe { GetKeyState(k as i32) } < 0;
        let (ctrl, shift, alt) = (down(VK_CONTROL.0), down(VK_SHIFT.0), down(VK_MENU.0));
        // (AltGr types letters on many keyboards)
        let only_ctrl = ctrl && !alt;
        let again = lp.0 & (1 << 30) != 0;
        if only_ctrl && vk == b'W' as u16 {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return Some(LRESULT(0));
        }
        use windows::Win32::UI::Input::KeyboardAndMouse as K;
        let key = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk);
        // (used up: the key means nothing else)
        let own = match key {
            K::VK_LEFT if alt => Some(Nav::Back),
            K::VK_RIGHT if alt => Some(Nav::Forward),
            _ if only_ctrl && vk == b'F' as u16 => Some(Nav::Find),
            _ if only_ctrl && vk == b'Z' as u16 => Some(Nav::Undo),
            VK_PRIOR => Some(Nav::PageUp),
            VK_NEXT => Some(Nav::PageDown),
            _ => None,
        };
        if let Some(n) = own {
            page_keys::nav(n);
            self.dirty = true;
            return Some(LRESULT(0));
        }
        if alt || ctrl {
            return None;
        }
        // (a box being typed in may want these too: the page works out whose they are)
        let n = match key {
            K::VK_TAB => Nav::Next { back: shift },
            K::VK_RETURN if !again => Nav::Press,
            K::VK_ESCAPE => Nav::Esc,
            K::VK_LEFT => Nav::Left,
            K::VK_RIGHT => Nav::Right,
            K::VK_UP => Nav::Up,
            K::VK_DOWN => Nav::Down,
            K::VK_HOME => Nav::Home,
            K::VK_END => Nav::End,
            _ => return None,
        };
        page_keys::nav(n);
        self.dirty = true;
        None
    }

    /// Draw the page once. `fx` gets what the page asks for (saved values, a reload...).
    pub fn draw(&mut self, gfx: &Gfx, page: &mut dyn Module, cfg: &Config, bus: &Bus, fx: &mut Effects, accent: Color) {
        self.dirty = false;
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(e) => {
                crate::log!("settings window: begin_draw failed: {e}");
                return;
            }
        };
        let input = Input {
            mouse: self.mouse,
            down: self.down,
            click: self.click.take(),
            right_click: None,
            wheel: std::mem::take(&mut self.wheel),
            hwheel: 0.0,
        };
        crate::ui::reset_wheel_taken();
        // p590: light or dark as Windows' apps are; the title bar takes the page's colour, so it is one surface
        let light = crate::winset::light_now();
        if self.light != Some(light) {
            self.light = Some(light);
            set_bar(self.hwnd, light);
        }
        crate::gfx::set_grey_flip(light);
        crate::ui::set_still(self.still);
        crate::ui::wakes_begin();
        {
            let mut p = Painter::new(dc, gfx, &mut self.res, self.scale, 0.0, 0.0);
            p.clear();
            let base = if light { crate::gfx::DARK_BASE } else { DARK_PAGE };
            p.fill_rounded(Rect::new(0.0, 0.0, self.w, self.h), 0.0, Color::rgba(base, base, base, 1.0));
            let mut ui = Ui {
                p: &mut p,
                input: &input,
                fx: &mut *fx,
                cfg,
                bus,
                now: Instant::now(),
                accent,
                hot: false,
                interactive: true,
            };
            page.draw_page(
                &mut ui,
                Rect::new(PAD, PAD, (self.w - 2.0 * PAD).max(100.0), (self.h - 2.0 * PAD).max(100.0)),
            );
        }
        crate::gfx::set_grey_flip(false);
        crate::ui::set_still(false);
        let wake = crate::ui::wakes_take();
        let title = page_keys::window_title();
        if title != self.title {
            let w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR(w.as_ptr()));
            }
            self.title = title;
        }
        if let Err(e) = self.host.end_draw() {
            crate::log!("settings window: end_draw failed: {e}");
        }
        // a frame timer only while something is moving (a slider settling, the text caret)
        let want = if fx.animate {
            16
        } else if fx.animate_slow {
            33
        } else {
            // (a caret or a message: one drawing when it next changes, none until then)
            wake.unwrap_or(0)
        };
        let once = want != 0 && !fx.animate && !fx.animate_slow;
        if want != self.timer || once {
            unsafe {
                if want == 0 {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ID);
                } else {
                    SetTimer(Some(self.hwnd), TIMER_ID, want, None);
                }
            }
            self.timer = want;
        }
    }
}

impl Drop for SettingsWin {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ID);
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn create_window() -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(settings_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Settings"),
            STYLE,
            0,
            0,
            100,
            100,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, 4);
        Ok(hwnd)
    }
}

/// p631: the page of the window in dark mode, as macOS 27's System Settings (43 of 255; the list of pages is darker, not lighter).
const DARK_PAGE: f32 = 0.1686;

/// p590: the title bar dark or light, in the page's own colour (Windows 11; older Windows keeps its own bar).
fn set_bar(hwnd: HWND, light: bool) {
    unsafe {
        let dark = BOOL(if light { 0 } else { 1 });
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        // (COLORREF: 0x00BBGGRR; the page's grey, `DARK_PAGE`, is 43 of 255, and white in light mode)
        let caption: u32 = if light { 0x00FF_FFFF } else { 0x002B_2B2B };
        let text: u32 = if light { 0x0000_0000 } else { 0x00FF_FFFF };
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(35),
            &caption as *const _ as _,
            4,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(36),
            &text as *const _ as _,
            4,
        );
    }
}

extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(|| crate::window::with_app(|a| a.settings_message(msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
