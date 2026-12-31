//! The app switcher in the macOS 26 look (Alt+Tab): a row of big app icons on liquid glass, one for each open app, the
//! chosen one inside a light rounded outline with its name under it. It shows at once, Tab (with Shift: back) or the arrow
//! keys choose while Alt is held, letting go of Alt opens the app, and it fades away in a fifth of a second.
//! A quick tap of the keys goes straight to the app before, with nothing shown. Keys with nothing to hold (an F key) leave
//! it open with the keyboard: Tab or the arrows, Enter opens the app, Esc puts it away.
//!
//! p612: while it is open, as on a Mac: Q quits the chosen app (it is asked politely: it may still ask to save), H or M
//! minimises its windows and pressed again brings them back.
//!
//! p620: as in the user's video of a Mac: bigger icons, each as in the launcher (a picture of its own whole, Windows' plain icon on
//! the dark tile), the outline and the name fade from one to the next. Three fingers sideways on the touchpad open it too: every
//! swipe is one icon further, fingers that slide on go through them, and lifting them (or no other swipe after a quick one) opens
//! the app. The apps are in the order they were used.
//!
//! The icons are the dock's own pictures (its dock-icons folder) and, where it has none, the ones the launcher shows. They
//! are looked up on a helper thread the first time and kept, so the switcher never waits for them.
//!
//! Cost: nothing exists until Alt+Tab is pressed for the first time. While it is hidden there is no timer and no drawing.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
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

use crate::anim::{lerp, Spring};
use crate::gfx::{Gfx, Icon, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::motion::{Scroll, LEAVE, QUICK, SMOOTH};
use crate::quick::Rest;
use crate::switcher::Win;
use crate::util::{Color, Rect, SendHwnd};

const CLASS: PCWSTR = w!("DynamicNotch.AppSwitch");
const T_ALT: usize = 2;
/// The helper thread found icons.
const WM_ICONS: u32 = WM_APP + 0x51;
/// Room round the glass for its shadow (dips).
const M: f32 = 26.0;
/// The icons, the space between them, the glass's padding and its corner (dips).
/// (p620: 84 and 52 before: too small)
// (p621: 108 before, and more room round them: too big, as asked)
const ICON: f32 = 93.0;
/// The smallest the icons get when there are very many apps (p612: still easy to know and to hit; a row that does not fit
/// even so scrolls along with the outline).
const ICON_MIN: f32 = 60.0;
/// The row's size when no app is open: room for the words.
const EMPTY_W: f32 = 220.0;
const EMPTY_H: f32 = 64.0;
/// p631: the proportions of macOS 27's own switcher, measured on it (there for icons of 104: 30 between two, 36 round the row, the
/// outline 8 round the icon, corners of 57); the icons keep the size that was asked for.
const GAP: f32 = 26.9;
const PADX: f32 = 32.2;
const PADY: f32 = 32.2;
/// The room under the icons, with the name in it, and how far the middle of the name is from the lower edge.
const FOOT: f32 = 31.0;
const NAME_UP: f32 = 13.5;
const NAME_H: f32 = 19.0;
const RAD: f32 = 51.0;
/// p620: how far the outline goes round the chosen icon (dips, for an icon of `ICON`), and how it comes and goes (measured from the
/// video: all but at once, the old one going while the new one comes).
const PLATE: f32 = 7.1;
const NAME: f32 = 13.0;
const LIT: crate::motion::Pace = (0.10, 1.0);
/// p620: after a quick swipe another one may follow; when none does for this long, the chosen app opens. And with nothing heard
/// from the touchpad for this long, the switcher goes.
const NEXT_SWIPE: Duration = Duration::from_millis(900);
const NO_FINGERS: Duration = Duration::from_secs(12);
/// p612: the keys held this long show it (ms); let go sooner, the app before comes up with nothing shown.
const TAP_MS: u128 = 80;
/// How long an app that was asked to quit looks as if it were going (seconds): one that asks to save first stays.
const ASK_S: f32 = 4.0;
/// The keys it answers while the modifiers are held, and what each does.
const HELD: [(VIRTUAL_KEY, Do); 6] = [
    (VK_LEFT, Do::Step(-1)),
    (VK_RIGHT, Do::Step(1)),
    (VK_ESCAPE, Do::Close),
    (VK_Q, Do::Quit),
    (VK_H, Do::Hide),
    (VK_M, Do::Hide),
];

#[derive(Clone, Copy, PartialEq)]
enum Do {
    Step(i32),
    Close,
    Quit,
    Hide,
}

/// p612: how an app's icon stands in the row: where it is (dips from the first one's place), and how solid. p620: and how much of
/// the outline and the name is on it.
struct Cell {
    x: Spring,
    a: Spring,
    lit: Spring,
    /// it was asked to quit, then
    ask: Option<Instant>,
}

impl Cell {
    fn at(x: f32) -> Self {
        Self {
            x: Spring::new(x, SMOOTH.0, SMOOTH.1),
            a: Spring::unit(1.0, QUICK.0, QUICK.1),
            lit: Spring::unit(0.0, LIT.0, LIT.1),
            ask: None,
        }
    }
}

/// Icons the helper thread found, waiting to be taken: whose (`app_key`), its picture.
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
    /// Each app's picture (`app_key`; kept between openings).
    icons: HashMap<String, Option<ImageData>>,
    asked: std::collections::HashSet<String>,
    /// The icon size this time (smaller when there are many apps), and how wide the glass may be.
    icon: f32,
    room: f32,
    shown: bool,
    closing: bool,
    /// p612: the keys went down then and it does not show yet (a quick tap never shows it).
    waiting: Option<Instant>,
    /// How much of it shows (0 to 1): it turns round from where it is.
    level: Spring,
    last: Instant,
    /// Frames are coming.
    ticking: bool,
    /// p612: the icons' places (one for each of `wins`), those that are going (their picture, place and how solid), the
    /// glass's width, a press on an icon (and which), and how far a long row is scrolled.
    cells: Vec<Cell>,
    going: Vec<(String, f32, Spring)>,
    wide: Spring,
    held: Spring,
    held_at: usize,
    scroll: Scroll,
    /// The window's size (dips): the glass is in its middle, and may get narrower.
    size: (f32, f32),
    /// The windows each app had minimised here (they come back together).
    hid: HashMap<String, Vec<isize>>,
    /// Which of the keys (`HELD`) Windows keeps from the app in front, and looks at the clock so far.
    taken: [bool; HELD.len()],
    looks: u32,
    /// Windows' animations are off: it only fades.
    still: bool,
    /// The keys that hold it open (`lowkeys`' bits; 0: none, it stays open with the keyboard).
    hold: u32,
    /// p620: three fingers on the touchpad opened it: it does not take the keyboard. When it ends by itself, and whether the chosen
    /// app opens then.
    fingers: bool,
    until: Option<(Instant, bool)>,
    /// The window in front as they opened it: another one there means the user went on with something else.
    front: isize,
    /// p620: a window that runs as administrator was in front (this one, for when nothing is chosen): Windows tells nothing about
    /// the keys then, so the switcher takes the keyboard for as long as it is open.
    above: Option<isize>,
    /// The icon the button went down on, and where the pointer lay when it opened.
    press: Option<usize>,
    rest: Rest,
    /// Where each icon is (dips), for the pointer.
    slots: Vec<Rect>,
    /// The keys as they were last time (they are watched while Alt is held).
    keys: [bool; HELD.len()],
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
            room: 0.0,
            shown: false,
            closing: false,
            waiting: None,
            level: Spring::unit(0.0, QUICK.0, QUICK.1),
            last: Instant::now(),
            ticking: false,
            cells: Vec::new(),
            going: Vec::new(),
            wide: Spring::new(0.0, SMOOTH.0, SMOOTH.1),
            held: Spring::unit(0.0, QUICK.0, QUICK.1),
            held_at: 0,
            scroll: Scroll::new(),
            size: (0.0, 0.0),
            hid: HashMap::new(),
            taken: [false; HELD.len()],
            looks: 0,
            still: false,
            hold: 0,
            fingers: false,
            until: None,
            front: 0,
            above: None,
            press: None,
            rest: Rest::default(),
            slots: Vec::new(),
            keys: [false; HELD.len()],
            tracking: false,
        })
    }

    pub fn is_open(&self) -> bool {
        self.shown && !self.closing
    }

    /// Alt+Tab: opens on the app before the one in front (Alt+Shift+Tab: the last one); pressed again, the outline moves on.
    /// `hold`: the modifier keys of the hotkey (`lowkeys`' bits); letting go of them opens the chosen app. `above`: a window that
    /// runs as administrator is in front.
    pub fn step(&mut self, gfx: &Gfx, ui_scale: f32, back: bool, hold: u32, above: bool) {
        if self.is_open() {
            if self.fingers && hold != 0 {
                // (p620: opened by the fingers, and now the keys go on with it)
                (self.fingers, self.until, self.hold) = (false, None, hold);
                self.take_keys(true);
            }
            self.tabs += 1;
            self.rest = Rest::here();
            self.move_by(if back { -1 } else { 1 });
            // (Tab again: more than a tap, so it shows now)
            self.present(gfx);
            return;
        }
        let (wins, here) = open_apps();
        let sel = begin_at(wins.len(), here, back);
        let above = above && hold != 0;
        if hold != 0 && !above && !held(hold) {
            // a quick tap: the keys are up already, so the app before comes up at once
            if let Some(w) = wins.get(sel) {
                crate::sys::switch_to(w.hwnd);
            }
            return;
        }
        self.fingers = false;
        self.above = above.then(|| unsafe { GetForegroundWindow() }.0 as isize);
        self.open(gfx, ui_scale, wins, sel, hold);
    }

    /// p620: three fingers sideways on the touchpad: the swipe that opens it chooses the app before the one in front, as Alt+Tab
    /// does; every step after that goes one icon to the right (or to the left, less than 0), up to the last one.
    pub fn swipe(&mut self, gfx: &Gfx, ui_scale: f32, steps: i32) {
        if self.is_open() {
            let last = self.wins.len().saturating_sub(1) as i32;
            self.rest = Rest::here();
            self.choose((self.sel as i32 + steps).clamp(0, last) as usize);
            self.reveal();
        } else {
            let (wins, here) = open_apps();
            let sel = begin_at(wins.len(), here, false);
            self.fingers = true;
            self.above = None;
            self.front = unsafe { GetForegroundWindow() }.0 as isize;
            self.open(gfx, ui_scale, wins, sel, 0);
        }
        self.wait_for_fingers();
    }

    /// The fingers opened it, and it is open.
    pub fn by_fingers(&self) -> bool {
        self.fingers && self.is_open()
    }

    /// p620: three fingers came down again: it waits for what they do.
    pub fn wait_for_fingers(&mut self) {
        self.until = self.fingers.then(|| (Instant::now() + NO_FINGERS, false));
    }

    /// p620: after a quick swipe something else was done with it (an arrow key, the pointer): the wait begins again.
    fn wait_again(&mut self) {
        if self.until.is_some_and(|u| u.1) {
            self.until = Some((Instant::now() + NEXT_SWIPE, true));
        }
    }

    /// p620: the fingers were lifted: the chosen app opens; after a quick swipe only when no other one follows.
    pub fn lifted(&mut self, quick: bool) {
        if !self.by_fingers() {
            return;
        }
        if quick {
            self.until = Some((Instant::now() + NEXT_SWIPE, true));
        } else {
            self.commit();
        }
    }

    /// p620: one of the keys that hold it open was let go (`lowkeys` says so at once).
    pub fn let_go(&mut self, key: u32) {
        if self.is_open() && self.hold & key != 0 {
            self.commit();
        }
    }

    fn open(&mut self, gfx: &Gfx, ui_scale: f32, wins: Vec<Win>, sel: usize, hold: u32) {
        let n = wins.len();
        self.ui_scale = ui_scale;
        self.wins = wins;
        self.hold = hold;
        self.sel = sel;
        self.tabs = 0;
        self.until = None;
        self.going.clear();
        self.hid.clear();
        self.ask_icons();
        if !self.place() {
            return;
        }
        self.still = crate::quick::still();
        let step = self.pitch();
        self.cells = (0..n).map(|i| Cell::at(i as f32 * step)).collect();
        if let Some(c) = self.cells.get_mut(sel) {
            c.lit.snap(1.0);
        }
        self.wide.snap(self.panel_w());
        self.held.snap(0.0);
        self.scroll.jump(0.0);
        self.scroll.fit(self.most());
        self.reveal();
        let to = self.scroll.to();
        self.scroll.jump(to);
        self.closing = false;
        self.press = None;
        self.rest = Rest::here();
        self.looks = 0;
        for (k, (vk, _)) in self.keys.iter_mut().zip(HELD) {
            *k = key_down(vk);
        }
        // (still fading away from last time: it turns round where it is)
        self.waiting = (!self.shown).then(Instant::now);
        self.shown = true;
        if hold != 0 || self.fingers {
            // (Alt let go: the chosen app opens; while it is held, the arrows, Escape, Q, H and M are watched)
            unsafe {
                SetTimer(Some(self.hwnd), T_ALT, 25, None);
            }
        }
        if hold != 0 && self.above.is_none() {
            if self.waiting.is_none() {
                self.take_keys(true);
                self.level_to(true);
                self.draw(gfx);
            }
        } else {
            self.present(gfx);
        }
    }

    /// p612: it shows now (it waited to see whether this was only a tap).
    fn present(&mut self, gfx: &Gfx) {
        let first = self.waiting.take().is_some();
        if !self.is_open() {
            return;
        }
        if first {
            self.level.snap(0.25);
        }
        self.level_to(true);
        self.draw(gfx);
        unsafe {
            if first {
                let top = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, top);
            }
            if (self.hold == 0 && !self.fingers) || self.above.is_some() {
                // (nothing to let go of: it takes the keyboard until an app is chosen)
                crate::sys::switch_to(self.hwnd.0 as isize);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
        if first {
            self.take_keys(true);
        }
    }

    /// It comes (or goes, quicker), from however much of it shows now.
    fn level_to(&mut self, on: bool) {
        let pace = if on { QUICK } else { LEAVE };
        self.level.set_params(pace.0, pace.1);
        self.level.set_target(if on { 1.0 } else { 0.0 });
        self.go();
    }

    /// Frames from now until everything rests.
    fn go(&mut self) {
        if !self.ticking && self.shown && self.waiting.is_none() {
            self.ticking = true;
            self.last = Instant::now();
            crate::pacer::beat(self.hwnd);
        }
    }

    /// p612: while it is open its own keys (with the modifiers that hold it) are its own: Alt and Left must not also turn
    /// a page in the browser in front, nor Alt and Q do something there. A key somebody else has taken is only watched.
    fn take_keys(&mut self, on: bool) {
        for (i, (vk, what)) in HELD.into_iter().enumerate() {
            unsafe {
                if self.taken[i] {
                    let _ = UnregisterHotKey(Some(self.hwnd), i as i32 + 1);
                }
                let mods = self.hold | if matches!(what, Do::Step(_)) { 0 } else { MOD_NOREPEAT.0 };
                // (p620: opened by the fingers there is no Alt with them, and no letter is taken from the app in front)
                let mine = self.hold != 0 || (self.fingers && matches!(what, Do::Step(_) | Do::Close));
                self.taken[i] = on
                    && mine
                    && RegisterHotKey(Some(self.hwnd), i as i32 + 1, HOT_KEY_MODIFIERS(mods), vk.0 as u32).is_ok();
            }
        }
    }

    fn act(&mut self, what: Do) {
        if !self.is_open() {
            return;
        }
        self.rest = Rest::here();
        self.wait_again();
        match what {
            Do::Step(d) => self.move_by(d),
            Do::Close => self.cancel(),
            Do::Quit => self.quit(),
            Do::Hide => self.hide(),
        }
    }

    fn move_by(&mut self, d: i32) {
        let n = self.wins.len() as i32;
        if n > 0 {
            self.choose((self.sel as i32 + d).rem_euclid(n) as usize);
            self.reveal();
        }
    }

    /// The outline and the name go to app `i`: they fade over from where they are.
    fn light(&mut self, i: usize) {
        self.sel = i;
        for (n, c) in self.cells.iter_mut().enumerate() {
            c.lit.set_target(if n == i { 1.0 } else { 0.0 });
        }
        self.go();
    }

    fn choose(&mut self, i: usize) {
        if i != self.sel {
            self.light(i);
        }
    }

    /// The chosen app is asked to quit, as its own Close buttons would: it may still ask to save.
    fn quit(&mut self) {
        let Some(w) = self.wins.get(self.sel) else { return };
        let key = app_key(w);
        for o in crate::switcher::list().iter().filter(|o| app_key(o) == key) {
            unsafe {
                let _ = PostMessageW(Some(HWND(o.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(c) = self.cells.get_mut(self.sel) {
            c.ask = Some(Instant::now());
            c.a.set_target(0.42);
        }
        self.watch();
        self.go();
    }

    /// The chosen app's windows are minimised; when they all are, the ones minimised here come back.
    fn hide(&mut self) {
        let Some(w) = self.wins.get_mut(self.sel) else { return };
        let key = app_key(w);
        let open: Vec<isize> =
            crate::switcher::list().iter().filter(|o| app_key(o) == key && !o.minimized).map(|o| o.hwnd).collect();
        let (list, how) = if open.is_empty() {
            (self.hid.remove(&key).unwrap_or_else(|| vec![w.hwnd]), SW_SHOWNOACTIVATE)
        } else {
            (open, SW_MINIMIZE)
        };
        // (p619: their pictures first, for the way into the dock: nothing has moved then)
        list.iter().filter(|_| how == SW_MINIMIZE).for_each(|h| crate::genie::look(*h));
        for h in &list {
            unsafe {
                let _ = ShowWindowAsync(HWND(*h as *mut _), how);
            }
        }
        w.minimized = how == SW_MINIMIZE;
        if w.minimized {
            self.hid.insert(key, list);
        }
        self.looks = 0;
        self.watch();
        self.go();
    }

    /// Nothing holds it open (it has the keyboard): its timer runs only once an app was asked something.
    fn watch(&mut self) {
        if self.hold == 0 && !self.fingers {
            unsafe {
                SetTimer(Some(self.hwnd), T_ALT, 100, None);
            }
        }
    }

    /// What became of the apps while it is open: one that quit goes and the others close up; one that was only asked and
    /// stays is itself again. True when something changed.
    fn refresh(&mut self) -> bool {
        let mut changed = false;
        let on = |h: isize| unsafe { IsWindowVisible(HWND(h as *mut _)) }.as_bool();
        if self.wins.iter().any(|w| !on(w.hwnd)) {
            let now = apps();
            let mut i = 0;
            while i < self.wins.len() {
                if on(self.wins[i].hwnd) {
                    i += 1;
                    continue;
                }
                let key = app_key(&self.wins[i]);
                changed = true;
                if let Some(o) = now.iter().find(|o| app_key(o) == key) {
                    // (another of its windows is still there)
                    self.wins[i] = o.clone();
                    i += 1;
                    continue;
                }
                let w = self.wins.remove(i);
                if i < self.cells.len() {
                    let mut c = self.cells.remove(i);
                    c.a.set_params(LEAVE.0, LEAVE.1);
                    c.a.set_target(0.0);
                    self.going.push((app_key(&w), c.x.value, c.a));
                }
                if self.sel > i {
                    self.sel -= 1;
                }
                self.press = None;
            }
            if changed {
                self.sel = self.sel.min(self.wins.len().saturating_sub(1));
                if self.wins.is_empty() {
                    self.close();
                    return true;
                }
                let step = self.pitch();
                for (i, c) in self.cells.iter_mut().enumerate() {
                    c.x.set_target(i as f32 * step);
                }
                self.wide.set_target(self.panel_w());
                let most = self.most();
                self.scroll.fit(most);
                self.light(self.sel);
                self.reveal();
            }
        }
        for (w, c) in self.wins.iter_mut().zip(self.cells.iter_mut()) {
            // (Windows takes a moment to minimise: what was just asked for is not undone by the first look)
            let small = unsafe { IsIconic(HWND(w.hwnd as *mut _)) }.as_bool();
            if small != w.minimized && self.looks > 12 {
                w.minimized = small;
                changed = true;
            }
            if c.ask.is_some_and(|t| t.elapsed().as_secs_f32() > ASK_S) {
                c.ask = None;
                c.a.set_target(1.0);
                changed = true;
            }
        }
        changed
    }

    /// The chosen app comes to the front, and the switcher fades away.
    fn commit(&mut self) {
        // (one just put away here with H or M stays away)
        let away = |w: &&Win| !(w.minimized && self.hid.contains_key(&app_key(w)));
        let h = self.wins.get(self.sel).filter(away).map(|w| w.hwnd);
        self.close();
        if let Some(h) = h {
            if self.fingers {
                // (Windows lets who had the last key bring a window up, and the touchpad gives none)
                crate::lowkeys::tap();
            }
            crate::sys::switch_to(h);
        }
    }

    /// p620: three fingers went up or down with it open: it goes.
    pub fn put_away(&mut self) {
        if self.is_open() {
            self.cancel();
        }
    }

    /// It goes, and nothing was chosen.
    fn cancel(&mut self) {
        let back = self.above.take();
        self.close();
        if let Some(h) = back {
            crate::sys::switch_to(h);
        }
    }

    fn close(&mut self) {
        if !self.shown || self.closing {
            return;
        }
        self.press = None;
        self.held.set_target(0.0);
        self.take_keys(false);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_ALT);
        }
        if self.waiting.take().is_some() {
            // (it never showed)
            self.shown = false;
            self.wins.clear();
            self.cells.clear();
            return;
        }
        self.closing = true;
        self.level_to(false);
    }

    /// The pictures not looked up yet are looked up on a helper thread (the switcher shows at once without them).
    fn ask_icons(&mut self) {
        let todo: Vec<(String, Win)> = self
            .wins
            .iter()
            .filter(|w| !w.exe.is_empty())
            .map(|w| (app_key(w), w.clone()))
            .filter(|w| !self.asked.contains(&w.0))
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
            for (key, w) in todo {
                let img = std::panic::catch_unwind(|| icon_of(&w)).ok().flatten();
                if let Ok(mut g) = FOUND.lock() {
                    g.push((key, img));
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
            self.room = room;
            let (w, h) = (self.panel_w() + 2.0 * M, self.panel_h() + 2.0 * M);
            self.size = (w, h);
            let (wpx, hpx) = ((w * self.scale).ceil() as i32, (h * self.scale).ceil() as i32);
            let x = (work.left + work.right) / 2 - wpx / 2;
            let y = (work.top + work.bottom) / 2 - hpx / 2;
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, wpx, hpx, SWP_NOACTIVATE);
            let _ = self.host.resize(wpx, hpx);
        }
        true
    }

    /// From one icon to the next (dips).
    fn pitch(&self) -> f32 {
        self.icon + GAP * self.icon / ICON
    }

    /// How wide the glass is for the apps there are: as wide as the screen has room for at the most.
    fn panel_w(&self) -> f32 {
        if self.wins.is_empty() {
            return EMPTY_W;
        }
        (2.0 * PADX + self.wins.len() as f32 * self.pitch() - GAP * self.icon / ICON).min(self.room.max(EMPTY_W))
    }

    fn panel_h(&self) -> f32 {
        if self.wins.is_empty() {
            EMPTY_H
        } else {
            PADY + self.icon + FOOT
        }
    }

    /// How far the row can scroll (0: all of it shows).
    fn most(&self) -> f32 {
        let row = 2.0 * PADX + self.wins.len() as f32 * self.pitch() - GAP * self.icon / ICON;
        (row - self.panel_w()).max(0.0)
    }

    /// The chosen icon scrolls into view, with a part of the next one.
    fn reveal(&mut self) {
        let most = self.most();
        if most <= 0.0 {
            return;
        }
        let (at, more) = (self.sel as f32 * self.pitch(), self.pitch() * 0.6);
        let seen = self.panel_w() - 2.0 * PADX;
        let now = self.scroll.to();
        if at - more < now {
            self.scroll.go(at - more, most);
        } else if at + self.icon + more > now + seen {
            self.scroll.go(at + self.icon + more - seen, most);
        }
        self.go();
    }

    /// The glass (dips, inside the window), in the window's middle.
    fn panel(&self) -> Rect {
        let (w, h) = (self.wide.value.min(self.size.0 - 2.0 * M).max(1.0), (self.size.1 - 2.0 * M).max(1.0));
        Rect::new((self.size.0 - w) * 0.5, M, w, h)
    }

    fn draw(&mut self, gfx: &Gfx) {
        if !self.shown || self.waiting.is_some() {
            return;
        }
        let sc = self.scale;
        // showing: in at once with a breath of growth; going: a quick fade
        let a = self.level.value.clamp(0.0, 1.0);
        let grow = if self.still { 1.0 } else { lerp(0.965, 1.0, a) };
        let pr = self.panel();
        let gr = Rect::new(pr.cx() - pr.w * grow * 0.5, pr.cy() - pr.h * grow * 0.5, pr.w * grow, pr.h * grow);
        // the liquid glass behind the row
        // (p634: with the light tint of Apple's, which is its dock's)
        crate::menubar::switch_here(self.hwnd.0 as isize);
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
        self.paint(gfx, dc, crate::glasscap::ink(self.hwnd.0 as isize));
        if let Err(e) = self.host.end_draw() {
            crate::log!("switcher: present failed: {e}");
        }
    }

    /// What is on the glass (`light`: how light the screen behind it is, see `glasscap::ink`).
    fn paint(&mut self, gfx: &Gfx, dc: ID2D1DeviceContext, light: f32) {
        let (sc, a, pr) = (self.scale, self.level.value.clamp(0.0, 1.0), self.panel());
        let grow = if self.still { 1.0 } else { lerp(0.965, 1.0, a) };
        let n = self.wins.len();
        let gap = GAP * self.icon / ICON;
        let long = self.most() > 0.5;
        let mut slots = Vec::with_capacity(n);
        {
            let Self { res, wins, icons, icon, cells, going, held, held_at, scroll, .. } = &mut *self;
            let mut p = Painter::new(dc, gfx, res, sc, 0.0, 0.0);
            p.smooth = true;
            p.clear();
            p.alpha = a;
            let prev = p.push_scale(grow, pr.cx(), pr.cy());
            // (p631: no shadow round it: right beside Apple's the white is still white)
            // (p609: over something light the glass stays light; its icons and the name's capsule are the same on both)
            crate::gfx::set_ink(light);
            crate::gfx::with_edge(crate::gfx::Edge::Results, || crate::menubar::glass_skin(&p, pr, RAD));
            crate::gfx::set_ink(0.0);
            let ic = *icon;
            // (the tile's own corners, see `launcher::icon_tile`)
            let rr = ic * 0.258;
            let x0 = pr.x + PADX - scroll.at(pr.w);
            // (a row longer than the glass runs out under its round ends)
            let cut = long && p.push_round_clip(pr, RAD);
            // the chosen app: a light rounded plate under its icon, seen all round it, with a bright line of one pixel at its
            // edge (dark on light glass)
            crate::gfx::set_ink(light);
            let (more, px) = (PLATE * ic / ICON, 1.0 / sc.max(0.1));
            for c in cells.iter().filter(|c| c.lit.value > 0.01) {
                let k = c.lit.value.clamp(0.0, 1.0);
                let o = Rect::new(x0 + c.x.value, pr.y + PADY, ic, ic).expand(more);
                p.fill_rounded(o, rr + more, crate::gfx::either(Color::white(0.42 * k), Color::black(0.265 * k)));
                // (p631: on light glass a quarter of black (229 goes to 168) and no line round it, as Apple's)
                let edge = crate::gfx::either(Color::white(0.62 * k), Color::black(0.0));
                p.stroke_rounded(o.inset(px * 0.5), rr + more - px * 0.5, px, edge);
            }
            crate::gfx::set_ink(0.0);
            // (an app that has quit goes where it stood)
            for (key, x, k) in going.iter() {
                let k = k.value.clamp(0.0, 1.0);
                let ir = Rect::new(x0 + *x, pr.y + PADY, ic, ic);
                if let Some(img) = icons.get(key).and_then(|o| o.as_ref()) {
                    crate::launcher::mac27::app_glyph(&mut p, ir.inset(ic * 0.10 * (1.0 - k)), img, k);
                }
            }
            for (i, w) in wins.iter().enumerate() {
                let (x, k, lit) =
                    cells.get(i).map_or((i as f32 * (ic + gap), 1.0, 0.0), |c| (c.x.value, c.a.value, c.lit.value));
                let ir = Rect::new(x0 + x, pr.y + PADY, ic, ic);
                slots.push(ir.expand(gap * 0.5));
                if long && (ir.right() < pr.x || ir.x > pr.right()) {
                    continue;
                }
                // (it sinks a little while the button is down on it)
                let sink = if *held_at == i { crate::motion::press_scale(ic, held.value) } else { 1.0 };
                let at = ir.inset(ic * (1.0 - sink) * 0.5);
                match icons.get(&app_key(w)) {
                    Some(Some(img)) => crate::launcher::mac27::app_glyph(&mut p, at, img, k),
                    // (still looked for: the tile alone; none to be found: a sign for an app)
                    other => {
                        let was = p.alpha;
                        p.alpha = was * k;
                        let inner = crate::launcher::mac27::tile_under(&mut p, at);
                        if other.is_some() || w.exe.is_empty() {
                            p.icon(Icon::Grid, inner.inset(ic * 0.10), Color::white(0.80));
                        }
                        p.alpha = was;
                    }
                }
                // (minimized: a small dot, where the name comes when it is chosen)
                if w.minimized {
                    let (y, k) = (ir.bottom() + more + 6.0, (1.0 - lit).clamp(0.0, 1.0));
                    p.fill_circle(ir.cx(), y, 3.4, Color::black(0.38 * k));
                    p.fill_circle(ir.cx(), y, 2.2, Color::white(0.95 * k));
                }
            }
            if cut {
                p.pop_round_clip();
            }
            // the chosen app's name under its icon, over everything else and never past the glass: white or dark by what is behind.
            // (The glass itself stays clean, as asked: nothing is laid on it for the name's sake. Only a soft shade the shape of
            // the letters lies under them, so they read over a mixed picture too.)
            let shade = Color::black(0.62).lerp(Color::white(0.80), light);
            crate::gfx::set_ink(light);
            for (w, c) in wins.iter().zip(cells.iter()).filter(|(_, c)| c.lit.value > 0.01) {
                let name = app_name(w);
                let k = c.lit.value.clamp(0.0, 1.0);
                let st = TextStyle::new(NAME, Color::white(0.97 * k)).semibold().center();
                let nw = (p.measure(&name, &st).0 + 2.0).min((ic + gap) * 1.7);
                let x = x0 + c.x.value + ic * 0.5 - nw * 0.5;
                let x = x.clamp(pr.x + 14.0, (pr.right() - 14.0 - nw).max(pr.x + 14.0));
                let at = Rect::new(x, pr.bottom() - NAME_UP - NAME_H * 0.5, nw, NAME_H);
                let under = TextStyle { color: Color { a: shade.a * k, ..shade }, ..st.clone() };
                crate::gfx::raw(|| p.text_blurred(&name, at.expand(0.5), &under, 2.6));
                p.text(&name, at, &st);
            }
            if wins.is_empty() && pr.h < EMPTY_H + 1.0 {
                p.text("No Open Windows", pr, &TextStyle::new(NAME, Color::white(0.97)).semibold().center());
            }
            crate::gfx::set_ink(0.0);
            p.pop_local(prev);
        }
        self.slots = slots;
    }

    /// One animation step; false once nothing moves any more.
    fn tick(&mut self, gfx: &Gfx) -> bool {
        if !self.ticking {
            return false;
        }
        let now = crate::pacer::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.05);
        self.last = now;
        let mut moving = self.level.step(dt);
        // (the last hundredth is not seen)
        if self.closing && self.level.value < 0.012 {
            self.finish_hide();
            return false;
        }
        let still = self.still;
        let go = |s: &mut Spring| if still { s.finish() } else { s.step(dt) };
        for c in &mut self.cells {
            moving |= go(&mut c.x);
            moving |= go(&mut c.a);
            moving |= go(&mut c.lit);
        }
        for g in &mut self.going {
            moving |= go(&mut g.2);
        }
        self.going.retain(|g| g.2.value > 0.01);
        moving |= go(&mut self.wide);
        moving |= go(&mut self.held);
        moving |= self.scroll.step(dt);
        self.draw(gfx);
        self.ticking = moving;
        moving
    }

    fn finish_hide(&mut self) {
        self.level.snap(0.0);
        self.shown = false;
        self.closing = false;
        self.ticking = false;
        self.host.set_glass(&[]);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.wins.clear();
        self.cells.clear();
        self.going.clear();
        self.slots.clear();
    }

    /// The keys while it has the keyboard (nothing to hold down).
    fn key(&mut self, vk: VIRTUAL_KEY) {
        let n = self.wins.len();
        match vk {
            VK_ESCAPE => return self.cancel(),
            VK_RETURN | VK_SPACE => return self.commit(),
            VK_TAB => self.move_by(if key_down(VK_SHIFT) { -1 } else { 1 }),
            VK_LEFT => self.move_by(-1),
            VK_RIGHT => self.move_by(1),
            VK_HOME if n > 0 => self.move_by(-(self.sel as i32)),
            VK_END if n > 0 => self.move_by((n - 1 - self.sel.min(n - 1)) as i32),
            VK_Q => self.quit(),
            VK_H | VK_M => self.hide(),
            _ => return,
        }
        self.rest = Rest::here();
    }

    fn slot_at(&self, lp: LPARAM) -> Option<usize> {
        let (x, y) = self.point(lp);
        if !self.panel().contains(x, y) {
            return None;
        }
        self.slots.iter().position(|r| r.contains(x, y))
    }

    fn point(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    pub fn handle(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            crate::window::WM_APP_FRAME => {
                if !self.tick(gfx) {
                    crate::pacer::rest(self.hwnd);
                }
                crate::pacer::drawn(self.hwnd);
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
                if self.waiting.is_some_and(|t| t.elapsed().as_millis() >= TAP_MS) {
                    self.present(gfx);
                }
                // (another window was clicked meanwhile: that one stays in front)
                if self.fingers && unsafe { GetForegroundWindow() }.0 as isize != self.front {
                    self.close();
                    return Some(LRESULT(0));
                }
                // p620: no other swipe came after a quick one (or nothing at all any more from the touchpad)
                if let Some((_, choose)) = self.until.filter(|u| Instant::now() >= u.0) {
                    if choose {
                        self.commit();
                    } else {
                        self.close();
                    }
                    return Some(LRESULT(0));
                }
                // while Alt is held: the keys nobody keeps for it are watched
                if self.hold != 0 {
                    // (with Shift down too, Windows does not take them for its own)
                    let more = self.hold & crate::lowkeys::SHIFT == 0 && key_down(VK_SHIFT);
                    for (i, (vk, what)) in HELD.into_iter().enumerate() {
                        let down = key_down(vk);
                        let new = down && !self.keys[i];
                        self.keys[i] = down;
                        if new && (more || !self.taken[i]) {
                            self.act(what);
                        }
                    }
                }
                // (a look at the apps ten times a second)
                self.looks += 1;
                let slow = self.hold == 0 && !self.fingers;
                if self.is_open() && self.waiting.is_none() && (slow || self.looks % 4 == 0) && self.refresh() {
                    self.go();
                }
                Some(LRESULT(0))
            }
            // p612: one of its own keys
            WM_HOTKEY => {
                if let Some((_, what)) = wp.0.checked_sub(1).and_then(|i| HELD.get(i)) {
                    self.act(*what);
                }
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
                        let keep: std::collections::HashSet<String> = self.wins.iter().map(app_key).collect();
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
                if self.press.is_some() {
                    // (off the icon it was pressed on, it lets go; back on it, it is held again)
                    let on = self.slot_at(lp) == self.press;
                    self.held.set_target(if on { 1.0 } else { 0.0 });
                    self.go();
                } else if !self.rest.resting() {
                    if let Some(i) = self.slot_at(lp) {
                        self.wait_again();
                        if i != self.sel && self.is_open() {
                            self.choose(i);
                        }
                    }
                }
                Some(LRESULT(0))
            }
            0x02A3 => {
                self.tracking = false;
                if self.press.take().is_some() {
                    self.held.set_target(0.0);
                    self.go();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.is_open() => {
                self.press = self.slot_at(lp);
                if let Some(i) = self.press {
                    self.choose(i);
                    self.held_at = i;
                    self.held.set_target(1.0);
                    self.go();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.is_open() => {
                let press = self.press.take();
                self.held.set_target(0.0);
                self.go();
                let over = self.slot_at(lp);
                let (x, y) = self.point(lp);
                if over.is_some() && over == press {
                    self.commit();
                } else if press.is_none() && !self.panel().contains(x, y) {
                    self.close();
                }
                Some(LRESULT(0))
            }
            // p612: a row longer than the glass scrolls under the wheel too
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if self.is_open() => {
                let d = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 * if msg == WM_MOUSEWHEEL { -1.0 } else { 1.0 };
                let most = self.most();
                if most > 0.0 {
                    self.scroll.turn(d / 120.0 * self.pitch() * 1.5, d % 120.0 != 0.0, most);
                    self.go();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => Some(LRESULT(0)),
            WM_KEYDOWN | WM_SYSKEYDOWN if self.is_open() => {
                self.key(VIRTUAL_KEY(wp.0 as u16));
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                // it had the keyboard and another window took it: it goes
                if (wp.0 & 0xFFFF) == 0 && self.hold == 0 && !self.fingers && self.is_open() {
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
            crate::pacer::rest(self.hwnd);
            self.take_keys(false);
            let _ = KillTimer(Some(self.hwnd), T_ALT);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The open apps, each once (the window of it that was used last), the one used last first.
fn apps() -> Vec<Win> {
    open_apps().0
}

/// p620: the same, and whether the first of them is the one in front (it is not when the desktop is, or something that is not in the
/// row; the notch, the dock and the launcher do not count: the app under them still does).
fn open_apps() -> (Vec<Win>, bool) {
    let front = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(front, Some(&mut pid)) };
    let own = pid == std::process::id();
    let front = if own { [0, 0] } else { crate::switcher::came_front(front.0 as isize) };
    let mut v = crate::switcher::list();
    crate::switcher::by_use(&mut v);
    let here = own || v.iter().any(|w| front.contains(&w.hwnd));
    let mut seen = std::collections::HashSet::new();
    v.retain(|w| seen.insert(app_key(w)));
    (v, here)
}

/// Which of `n` apps is chosen as it opens: the one before the one in front (`here`: that is the first one), or going back the last.
fn begin_at(n: usize, here: bool, back: bool) -> usize {
    match n {
        0 | 1 => 0,
        _ if back => n - 1,
        _ => usize::from(here),
    }
}

/// p620: an app's picture: one of its own from the dock-icons folder, else Windows'. (All Store apps run in the windows of one
/// program: each is asked for by its own name, or they would all have that program's icon.)
fn icon_of(w: &Win) -> Option<ImageData> {
    let store = w.exe.to_ascii_lowercase().ends_with("applicationframehost.exe");
    let id = store.then(|| crate::closing::app_id(HWND(w.hwnd as *mut _))).flatten();
    let path = id.map_or_else(|| w.exe.clone(), |id| format!(r"shell:AppsFolder\{id}"));
    crate::dock::icon_for_path(&path, &app_name(w))
}

/// What tells one app from another: its program.
fn app_key(w: &Win) -> String {
    let exe = w.exe.to_ascii_lowercase();
    // (apps from the Store all run in one host program: told apart by their titles)
    if exe.is_empty() || exe.ends_with("applicationframehost.exe") {
        format!("{exe}|{}", w.title)
    } else {
        exe
    }
}

/// The name under the chosen icon: the app's name as the menu bar has it ("Google Chrome"), or the window's title for Store apps.
fn app_name(w: &Win) -> String {
    let name = crate::menubar::app_label(&w.app());
    if name.is_empty() {
        w.title.chars().take(28).collect()
    } else {
        name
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_opens_on_the_app_before() {
        // the app in front is the first: the one before it; going back: the last
        assert_eq!((begin_at(4, true, false), begin_at(4, true, true)), (1, 3));
        // the desktop in front: the app used last, not the one before that
        assert_eq!((begin_at(4, false, false), begin_at(4, false, true)), (0, 3));
        assert_eq!((begin_at(1, true, false), begin_at(1, true, true), begin_at(0, false, true)), (0, 0, 0));
    }

    #[test]
    fn the_name_is_the_apps() {
        let win = |exe: &str, title: &str| Win { hwnd: 1, title: title.into(), exe: exe.into(), minimized: false };
        assert_eq!(app_name(&win(r"C:\Apps\chrome.exe", "Some page")), "Google Chrome");
        assert_eq!(app_name(&win(r"C:\Windows\ApplicationFrameHost.exe", "Calculator")), "Calculator");
        assert_eq!(app_name(&win(r"C:\Apps\ChatGPT.exe", "x")), "ChatGPT");
    }
}
