//! The app switcher in the macOS 26 look (Alt+Tab): a row of big app icons on liquid glass, one for each open app, the
//! chosen one inside a dark rounded outline with its name under it. It shows at once, Tab (with Shift: back) or the arrow
//! keys move the outline while Alt is held, letting go of Alt opens the app, and it fades away in a fifth of a second.
//! A quick tap of the keys goes straight to the app before, with nothing shown. Keys with nothing to hold (an F key) leave
//! it open with the keyboard: Tab or the arrows, Enter opens the app, Esc puts it away.
//!
//! The icons are the dock's own pictures (its dock-icons folder) and, where it has none, the ones the launcher shows. They
//! are looked up on a helper thread the first time and kept, so the switcher never waits for them.
//!
//! Cost: nothing exists until Alt+Tab is pressed for the first time. While it is hidden there is no timer and no drawing.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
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
use crate::quick::Rest;
use crate::switcher::Win;
use crate::util::{Color, Rect, SendHwnd};

const CLASS: PCWSTR = w!("DynamicNotch.AppSwitch");
const T_ANIM: usize = 1;
const T_ALT: usize = 2;
/// The helper thread found icons.
const WM_ICONS: u32 = WM_APP + 0x51;
/// Room round the glass for its shadow (dips).
const M: f32 = 26.0;
/// The icons, the space between them, the glass's padding and its corner (dips).
const ICON: f32 = 84.0;
/// The smallest the icons get when there are very many apps (still easy to hit).
const ICON_MIN: f32 = 24.0;
/// The row's size when no app is open: room for the words.
const EMPTY_W: f32 = 260.0;
const EMPTY_H: f32 = 76.0;
const GAP: f32 = 22.0;
const PADX: f32 = 26.0;
const PADY: f32 = 22.0;
const NAME_H: f32 = 22.0;
const RAD: f32 = 34.0;
/// How long it takes to show, and to fade away (seconds).
const IN_S: f32 = 0.09;
const OUT_S: f32 = 0.18;

/// Icons the helper thread found, waiting to be taken: the program's file, its picture.
static FOUND: Mutex<Vec<(String, Option<ImageData>)>> = Mutex::new(Vec::new());

pub struct AppSwitch {
    hwnd: HWND,
    host: Host,
    res: Res,
    ui_scale: f32,
    scale: f32,
    /// The apps (each once, its window in front), the chosen one, and how often Tab was pressed since it opened.
    wins: Vec<Win>,
    sel: usize,
    tabs: u32,
    /// Each program's picture (kept between openings).
    icons: HashMap<String, Option<ImageData>>,
    asked: std::collections::HashSet<String>,
    /// The icon size this time (smaller when there are many apps) and how many fit.
    icon: f32,
    shown: bool,
    closing: bool,
    /// How much of it shows (0 to 1), and when that last moved: it turns round from where it is.
    level: f32,
    last: Instant,
    /// Windows' animations are off: it only fades.
    still: bool,
    /// The keys that hold it open (`lowkeys`' bits; 0: none, it stays open with the keyboard).
    hold: u32,
    /// The icon the button went down on, and where the pointer lay when it opened.
    press: Option<usize>,
    rest: Rest,
    /// Where each icon is (dips), for the pointer.
    slots: Vec<Rect>,
    /// The arrow keys and Escape as they were last time (they are watched while Alt is held).
    keys: [bool; 3],
    tracking: bool,
}

impl AppSwitch {
    pub fn new(gfx: &Gfx, compositor: Compositor) -> windows::core::Result<Self> {
        let hwnd = create_window()?;
        let host = Host::new_shared(hwnd, gfx, 64, 64, compositor)?;
        let res = Res::new(gfx)?;
        Ok(Self {
            hwnd,
            host,
            res,
            ui_scale: 1.0,
            scale: 1.0,
            wins: Vec::new(),
            sel: 0,
            tabs: 0,
            icons: HashMap::new(),
            asked: std::collections::HashSet::new(),
            icon: ICON,
            shown: false,
            closing: false,
            level: 0.0,
            last: Instant::now(),
            still: false,
            hold: 0,
            press: None,
            rest: Rest::default(),
            slots: Vec::new(),
            keys: [false; 3],
            tracking: false,
        })
    }

    pub fn is_open(&self) -> bool {
        self.shown && !self.closing
    }

    /// Alt+Tab: opens on the app before the one in front (Alt+Shift+Tab: the last one); pressed again, the outline moves on.
    /// `hold`: the modifier keys of the hotkey (`lowkeys`' bits); letting go of them opens the chosen app.
    pub fn step(&mut self, gfx: &Gfx, ui_scale: f32, back: bool, hold: u32) {
        if self.is_open() {
            self.tabs += 1;
            self.rest = Rest::here();
            self.move_by(if back { -1 } else { 1 });
            self.draw(gfx);
            return;
        }
        self.ui_scale = ui_scale;
        self.wins = apps();
        self.hold = hold;
        let n = self.wins.len();
        self.sel = if n < 2 {
            0
        } else if back {
            n - 1
        } else {
            1
        };
        self.tabs = 0;
        if hold != 0 && !held(hold) {
            // a quick tap: the keys are up already, so the app before comes up at once
            self.commit();
            return;
        }
        self.ask_icons();
        if !self.place() {
            return;
        }
        self.still = crate::quick::still();
        if !self.shown {
            self.level = 0.35;
        }
        self.last = Instant::now();
        self.closing = false;
        self.shown = true;
        self.press = None;
        self.rest = Rest::here();
        self.keys = [key_down(VK_LEFT), key_down(VK_RIGHT), key_down(VK_ESCAPE)];
        self.draw(gfx);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            SetTimer(Some(self.hwnd), T_ANIM, 15, None);
            if hold != 0 {
                // (Alt let go: the chosen app opens; while it is held, the arrows and Escape are watched)
                SetTimer(Some(self.hwnd), T_ALT, 25, None);
            } else {
                // (nothing to let go of: it takes the keyboard until an app is chosen)
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
    }

    fn move_by(&mut self, d: i32) {
        let n = self.wins.len() as i32;
        if n > 0 {
            self.sel = (self.sel as i32 + d).rem_euclid(n) as usize;
        }
    }

    /// The chosen app comes to the front, and the switcher fades away.
    fn commit(&mut self) {
        let h = self.wins.get(self.sel).map(|w| w.hwnd);
        self.close();
        if let Some(h) = h {
            crate::sys::activate_window(h);
        }
    }

    fn close(&mut self) {
        if !self.shown || self.closing {
            return;
        }
        self.closing = true;
        self.press = None;
        self.last = Instant::now();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_ALT);
            SetTimer(Some(self.hwnd), T_ANIM, 15, None);
        }
    }

    /// The pictures not looked up yet are looked up on a helper thread (the switcher shows at once without them).
    fn ask_icons(&mut self) {
        let todo: Vec<(String, String)> = self
            .wins
            .iter()
            .filter(|w| !w.exe.is_empty() && !self.asked.contains(&w.exe))
            .map(|w| (w.exe.clone(), app_name(w)))
            .collect();
        if todo.is_empty() {
            return;
        }
        for (e, _) in &todo {
            self.asked.insert(e.clone());
        }
        let hwnd = SendHwnd::new(self.hwnd);
        let _ = std::thread::Builder::new().name("switcher-icons".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                );
            }
            for (exe, name) in todo {
                let img = std::panic::catch_unwind(|| crate::dock::icon_for_path(&exe, &name)).ok().flatten();
                if let Ok(mut g) = FOUND.lock() {
                    g.push((exe, img));
                }
                unsafe {
                    let _ = PostMessageW(Some(hwnd.hwnd()), WM_ICONS, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    /// The size of the row for this many apps, on the screen under the pointer, the window in its middle. False when it
    /// cannot be placed.
    fn place(&mut self) -> bool {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return false;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            self.scale = dx as f32 / 96.0 * self.ui_scale;
            let work = mi.rcWork;
            let room = (work.right - work.left) as f32 / self.scale - 2.0 * M - 60.0;
            let n = self.wins.len().max(1) as f32;
            // (many apps: the icons get smaller so the row fits the screen)
            let full = 2.0 * PADX + n * ICON + (n - 1.0) * GAP;
            // (the space between them gets smaller with them)
            self.icon =
                if full > room { ((room - 2.0 * PADX) / (n + (n - 1.0) * GAP / ICON)).max(ICON_MIN) } else { ICON };
            let (w, h) = self.dims();
            let (wpx, hpx) = ((w * self.scale).ceil() as i32, (h * self.scale).ceil() as i32);
            let x = (work.left + work.right) / 2 - wpx / 2;
            let y = (work.top + work.bottom) / 2 - hpx / 2;
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, wpx, hpx, SWP_NOACTIVATE);
            let _ = self.host.resize(wpx, hpx);
        }
        true
    }

    /// The glass (dips, inside the window) and the window's size.
    fn panel(&self) -> Rect {
        if self.wins.is_empty() {
            return Rect::new(M, M, EMPTY_W, EMPTY_H);
        }
        let n = self.wins.len().max(1) as f32;
        let gap = GAP * self.icon / ICON;
        let w = 2.0 * PADX + n * self.icon + (n - 1.0) * gap;
        let h = PADY + self.icon + NAME_H + PADY * 0.55;
        Rect::new(M, M, w, h)
    }

    fn dims(&self) -> (f32, f32) {
        let p = self.panel();
        (p.w + 2.0 * M, p.h + 2.0 * M)
    }

    fn draw(&mut self, gfx: &Gfx) {
        if !self.shown {
            return;
        }
        let sc = self.scale;
        // showing: in at once with a breath of growth; going: a quick fade
        let a = self.level;
        let a = a * a * (3.0 - 2.0 * a);
        let grow = if self.still { 1.0 } else { 0.97 + 0.03 * self.level };
        let pr = self.panel();
        let gr = Rect::new(pr.cx() - pr.w * grow * 0.5, pr.cy() - pr.h * grow * 0.5, pr.w * grow, pr.h * grow);
        // the liquid glass behind the row
        self.host.set_glass_styles(&[8]);
        self.host.set_glass_bend(crate::host::bend_level());
        self.host.set_glass(&[(Rect::new(gr.x * sc, gr.y * sc, gr.w * sc, gr.h * sc), RAD * grow * sc, a)]);
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(e) => {
                crate::log!("switcher: begin_draw failed: {e}");
                return;
            }
        };
        let n = self.wins.len();
        let gap = GAP * self.icon / ICON;
        let light = crate::glasscap::ink(self.hwnd.0 as isize);
        let mut slots = Vec::with_capacity(n);
        {
            let Self { res, wins, icons, sel, icon, press, .. } = &mut *self;
            let mut p = Painter::new(dc, gfx, res, sc, 0.0, 0.0);
            p.smooth = true;
            p.clear();
            p.alpha = a;
            let prev = p.push_scale(grow, pr.cx(), pr.cy());
            p.shadow(pr, RAD, 0.22);
            // (p609: over something light the glass stays light; its icons and the name's capsule are the same on both)
            crate::gfx::set_ink(light);
            crate::menubar::glass_skin(&p, pr, RAD);
            crate::gfx::set_ink(0.0);
            // a breath of dark, so the icons stand out
            p.fill_rounded(pr, RAD, Color::black(0.07 * (1.0 - light)));
            let ic = *icon;
            let rr = ic * 0.225;
            for (i, w) in wins.iter().enumerate() {
                let ir = Rect::new(pr.x + PADX + i as f32 * (ic + gap), pr.y + PADY, ic, ic);
                slots.push(ir.expand(gap * 0.5));
                if i == *sel {
                    // the chosen app: a dark rounded outline round its icon, with a fine light line inside it (the dark one
                    // shows on a light screen, the light one on a dark screen)
                    let o = ir.expand(7.0 * ic / ICON);
                    let ow = 5.5 * ic / ICON;
                    p.stroke_rounded(o.inset(ow * 0.5), rr + 7.0 * ic / ICON - ow * 0.5, ow, Color::black(0.48));
                    p.stroke_rounded(o.inset(ow + 0.5), rr + 7.0 * ic / ICON - ow - 0.5, 1.0, Color::white(0.36));
                }
                // (it sinks a little while the button is down on it)
                let at = if *press == Some(i) { ir.inset(ic * 0.04) } else { ir };
                match icons.get(&w.exe).and_then(|o| o.as_ref()) {
                    Some(img) => p.image(img, at, 0.0, 1.0),
                    None => {
                        p.fill_rounded(at, rr, Color::white(0.16));
                        p.icon(Icon::Grid, at.inset(ic * 0.28), Color::white(0.80));
                    }
                }
                if w.minimized {
                    let y = ir.bottom() + NAME_H - 5.0;
                    p.fill_circle(ir.cx(), y, 3.4, Color::black(0.38));
                    p.fill_circle(ir.cx(), y, 2.2, Color::white(0.95));
                }
            }
            // the chosen app's name, over everything else and never past the glass: on a dark capsule, so it reads over a
            // white page too (6.5:1)
            if let (Some(w), Some(s)) = (wins.get(*sel), slots.get(*sel)) {
                let name = app_name(w);
                let st = TextStyle::new(13.0, Color::white(0.96)).semibold().center();
                let tw = (p.measure(&name, &st).0 + 1.0).min(200.0);
                let cw = tw + 18.0;
                let x = (s.cx() - cw * 0.5).clamp(pr.x + 10.0, (pr.right() - 10.0 - cw).max(pr.x + 10.0));
                let cap = Rect::new(x, pr.y + PADY + ic + 8.5, cw, NAME_H - 2.0);
                p.fill_rounded(cap, cap.h * 0.5, Color::black(0.55));
                p.text(&name, cap.inset_xy(9.0, 0.0), &st);
            } else {
                p.fill_rounded(pr.inset_xy(34.0, 21.0), (pr.h - 42.0) * 0.5, Color::black(0.55));
                p.text("No Open Windows", pr, &TextStyle::new(14.0, Color::white(0.96)).semibold().center());
            }
            p.pop_local(prev);
        }
        self.slots = slots;
        if let Err(e) = self.host.end_draw() {
            crate::log!("switcher: present failed: {e}");
        }
    }

    /// One animation step; false once nothing moves any more.
    fn tick(&mut self, gfx: &Gfx) -> bool {
        let dt = self.last.elapsed().as_secs_f32().min(0.05);
        self.last = Instant::now();
        if self.closing {
            self.level -= dt / OUT_S;
            if self.level <= 0.0 {
                self.level = 0.0;
                self.shown = false;
                self.closing = false;
                self.host.set_glass(&[]);
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                self.wins.clear();
                return false;
            }
        } else {
            self.level = (self.level + dt / IN_S).min(1.0);
        }
        self.draw(gfx);
        self.closing || self.level < 1.0
    }

    /// The keys while it has the keyboard (nothing to hold down).
    fn key(&mut self, gfx: &Gfx, vk: VIRTUAL_KEY) {
        let n = self.wins.len();
        match vk {
            VK_ESCAPE => return self.close(),
            VK_RETURN | VK_SPACE => return self.commit(),
            VK_TAB => self.move_by(if key_down(VK_SHIFT) { -1 } else { 1 }),
            VK_LEFT => self.move_by(-1),
            VK_RIGHT => self.move_by(1),
            VK_HOME => self.sel = 0,
            VK_END => self.sel = n.saturating_sub(1),
            _ => return,
        }
        self.rest = Rest::here();
        self.draw(gfx);
    }

    fn slot_at(&self, lp: LPARAM) -> Option<usize> {
        let (x, y) = self.point(lp);
        self.slots.iter().position(|r| r.contains(x, y))
    }

    fn point(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    pub fn handle(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp.0 == T_ANIM => {
                if !self.tick(gfx) {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_ANIM);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_ALT => {
                if !self.is_open() {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_ALT);
                    }
                    return Some(LRESULT(0));
                }
                if !held(self.hold) {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_ALT);
                    }
                    self.commit();
                    return Some(LRESULT(0));
                }
                // while Alt is held: the arrows move the outline, Escape puts it away
                let now = [key_down(VK_LEFT), key_down(VK_RIGHT), key_down(VK_ESCAPE)];
                if now[0] && !self.keys[0] || now[1] && !self.keys[1] {
                    self.rest = Rest::here();
                }
                if now[2] && !self.keys[2] {
                    self.close();
                } else if now[0] && !self.keys[0] {
                    self.move_by(-1);
                    self.draw(gfx);
                } else if now[1] && !self.keys[1] {
                    self.move_by(1);
                    self.draw(gfx);
                }
                self.keys = now;
                Some(LRESULT(0))
            }
            crate::glasscap::WM_INK => {
                if self.shown {
                    self.draw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_ICONS => {
                let got: Vec<(String, Option<ImageData>)> =
                    FOUND.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default();
                if !got.is_empty() {
                    for (k, v) in got {
                        self.icons.insert(k, v);
                    }
                    if self.icons.len() > 80 {
                        let keep: std::collections::HashSet<String> = self.wins.iter().map(|w| w.exe.clone()).collect();
                        self.icons.retain(|k, _| keep.contains(k));
                        self.asked.retain(|k| keep.contains(k));
                    }
                    if self.is_open() {
                        self.draw(gfx);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking = true;
                }
                // (a pointer nobody moved does not change what is chosen)
                if !self.rest.resting() {
                    if let Some(i) = self.slot_at(lp) {
                        if i != self.sel && self.is_open() {
                            self.sel = i;
                            self.draw(gfx);
                        }
                    }
                }
                Some(LRESULT(0))
            }
            0x02A3 => {
                self.tracking = false;
                if self.press.take().is_some() {
                    self.draw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.is_open() => {
                self.press = self.slot_at(lp);
                if let Some(i) = self.press {
                    self.sel = i;
                }
                self.draw(gfx);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.is_open() => {
                let press = self.press.take();
                let over = self.slot_at(lp);
                let (x, y) = self.point(lp);
                if over.is_some() && over == press {
                    self.commit();
                } else if press.is_none() && !self.panel().contains(x, y) {
                    self.close();
                }
                self.draw(gfx);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => Some(LRESULT(0)),
            WM_KEYDOWN | WM_SYSKEYDOWN if self.is_open() => {
                self.key(gfx, VIRTUAL_KEY(wp.0 as u16));
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                // it had the keyboard and another window took it: it goes
                if (wp.0 & 0xFFFF) == 0 && self.hold == 0 && self.is_open() {
                    self.close();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            _ => None,
        }
    }
}

impl Drop for AppSwitch {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_ANIM);
            let _ = KillTimer(Some(self.hwnd), T_ALT);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The open apps, each once (its window in front), the one in front first.
fn apps() -> Vec<Win> {
    let mut seen = std::collections::HashSet::new();
    let mut v = crate::switcher::list();
    v.retain(|w| {
        let exe = w.exe.to_ascii_lowercase();
        // (apps from the Store all run in one host program: told apart by their titles)
        let key = if exe.is_empty() || exe.ends_with("applicationframehost.exe") {
            format!("{exe}|{}", w.title)
        } else {
            exe
        };
        seen.insert(key)
    });
    v
}

/// The name under the chosen icon: the program's own name ("Chrome"), or the window's title for Store apps.
fn app_name(w: &Win) -> String {
    let exe = w.exe.to_ascii_lowercase();
    if exe.is_empty() || exe.ends_with("applicationframehost.exe") {
        return w.title.chars().take(28).collect();
    }
    let a = w.app();
    let mut c = a.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => w.title.chars().take(28).collect(),
    }
}

/// Whether all of these modifier keys (`lowkeys`' bits) are down.
fn held(mods: u32) -> bool {
    use crate::lowkeys::{ALT, CTRL, SHIFT, WIN};
    let win = || key_down(VK_LWIN) || key_down(VK_RWIN);
    (mods & ALT == 0 || key_down(VK_MENU))
        && (mods & CTRL == 0 || key_down(VK_CONTROL))
        && (mods & SHIFT == 0 || key_down(VK_SHIFT))
        && (mods & WIN == 0 || win())
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(switch_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("Dynamic Notch Switcher"),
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

extern "system" fn switch_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(|| crate::window::with_app(|a| a.appswitch_message(msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
