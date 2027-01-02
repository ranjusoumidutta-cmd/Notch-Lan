//! p576: macOS-style alerts in place of Windows' own message boxes.
//!
//! When any app opens a plain Windows message box (the grey box with a line of text and OK / Cancel / Yes / No
//! buttons), the box is made invisible and click-through, and an alert drawn as macOS draws its alerts takes its
//! place: the app's icon at the top, a bold centred message, the details in grey under it, and rounded buttons (the
//! main one blue). A click on one of them presses the same button in the hidden Windows box, so the app gets
//! exactly the answer it asked for. The keyboard still talks to the Windows box (Enter, Esc, the underlined
//! letters), because it keeps the focus.
//!
//! Only boxes this can read safely are replaced: a box with anything more than text and push buttons (a tick box,
//! a text field, a list), a box from an app running as administrator, and Windows' own secure screens (User Account
//! Control, the sign-in screen) are left exactly as Windows draws them. If anything fails, the Windows box is shown
//! again as it was.
//!
//! Cost: one Windows notification each time a dialog opens or closes anywhere; nothing at all while no box is open.
//!
//! p577: Explorer's own boxes (the Run box's "Windows cannot find", the rename warning) slipped past: Windows does
//! not always say "a dialog opened" for them, or says it before the box is on screen. So a box is also caught as it
//! appears (a quick look at its kind, nothing more, for any other window). Each box left as Windows draws it is
//! noted once in notch.log with the reason, so a box that still slips past can be put right.
//!
//! p578: Windows' newer boxes. On Windows 11 Explorer's boxes (and many others) are "task dialogs": their words are
//! drawn inside one panel that cannot be asked for its text the old way, while their buttons are still ordinary
//! buttons. Their words are read with Windows' accessibility reader (as a screen reader does), on a thread of its
//! own so nothing waits on it, and only when such a box opens. A box with a link, a tick box, a "See details" part
//! or anything else that is more than words and buttons is still left as Windows draws it. A click presses the
//! button through the task dialog's own "press this button" message; if the box has not closed a moment later, the
//! button itself is pressed, and if even that does not close it, the Windows box simply shows again.
//!
//! p579: no flash. A box this can stand in for is made invisible the moment Windows says it appeared, before
//! anything else is done with it, so the Windows box is not seen while its words are read; the reader asks for all
//! the words in one go. If the box is then left as Windows draws it after all, it is shown again at once.
//!
//! p580: a newer-style box's button is pressed through Windows' accessibility reader (as a screen reader presses it),
//! not with the task dialog's own message: Explorer's rename warning is its own kind of box, where that message means
//! something else.
//!
//! p579: Explorer's "Open with" box gets an Apple-style picker in its place (see openwith.rs); it is caught here,
//! with the other boxes, and only while the macOS alerts are on.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::core::{w, Interface, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::anim::{lerp, Spring};
use crate::gfx::{accent, accent_held, accent_lit, Gfx, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::motion::{Scroll, LEAVE, QUICK, SMOOTH};
use crate::util::{Color, Rect};

pub(crate) mod plan;

const CLASS: PCWSTR = w!("DynamicNotch.Alert");
/// A dialog box opened, or closed (Windows' own numbers).
const DLG_START: u32 = 0x0010;
const DLG_END: u32 = 0x0011;
/// p577: a window appeared (Windows' own number)
const SHOWN: u32 = 0x8002;
const T_WATCH: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// p605: something about the box changed (its keyboard focus, a button, its words, the window in front).
const WM_SYNC: u32 = WM_APP + 0x25;
/// Windows' own numbers: another window came to the front; the keyboard moved, or a button's state changed; words
/// changed.
const FRONT: u32 = 0x0003;
const FOCUS: u32 = 0x8005;
const STATE: u32 = 0x800A;
const NAME: u32 = 0x800C;

/// The marks of a box that reads from right to left (its words, or all of it).
const RTL: isize = (WS_EX_RTLREADING.0 | WS_EX_LAYOUTRTL.0) as isize;

/// The room round the card for its shadow (dips).
const MARGIN: f32 = 28.0;
/// The words: the title, the message under it, the caption over them.
const TITLE_PT: f32 = 13.0;
const BODY_PT: f32 = 13.0;
const HEAD_PT: f32 = 11.0;

/// Settings -> `[general] mac_alerts`: on unless turned off.
static ON: AtomicBool = AtomicBool::new(false);
static HOOK: std::sync::Mutex<isize> = std::sync::Mutex::new(0);
/// p577: the second watch (a window appeared)
static HOOK2: std::sync::Mutex<isize> = std::sync::Mutex::new(0);

/// p605: programs whose boxes ask who you are or whether an app may change the PC: never replaced, whatever is in them.
/// (Windows shows most of them where no app can reach; this is the rule all the same.)
const NEVER: [&str; 7] =
    ["consent.exe", "logonui.exe", "winlogon.exe", "lsass.exe", "credentialuibroker.exe", "credwiz.exe", "rdpsign.exe"];

/// p578: what Windows' accessibility reader found in a task dialog: its lines of words and its buttons' names
type TaskRead = Result<(Vec<String>, Vec<String>), String>;

/// p578: task dialogs read (the reader works on its own thread; its answers wait here for the app)
static TASK_READS: std::sync::Mutex<Vec<(isize, TaskRead)>> = std::sync::Mutex::new(Vec::new());

/// p578: what `read_box` found
struct Read {
    /// p605: the box's caption, where it says more than the app's name (a small line over the title)
    head: String,
    title: String,
    body: String,
    btns: Vec<Btn>,
    /// the box is a task dialog: its words are still to be read (its drawn panel), and it is pressed its own way
    task: Option<isize>,
}

struct Btn {
    id: i32,
    hwnd: isize,
    label: String,
    /// the box's own main button as it opened
    primary: bool,
    /// p605: it can be pressed now (a box may hold a button back for a moment)
    on: bool,
    /// p605: its name says that something will be lost
    danger: bool,
    /// p605: where in its name its access letter is (Alt and that letter press it)
    letter: Option<usize>,
}

struct Alert {
    hwnd: HWND,
    host: Host,
    res: Res,
    /// the Windows box this stands for, and its own extended style (given back if it has to show again)
    orig: isize,
    orig_ex: isize,
    /// the words, and where everything is (worked out again only when the words, the buttons or the screen change)
    head: String,
    title: String,
    body: String,
    btns: Vec<Btn>,
    plan: plan::Plan,
    icon: Option<ImageData>,
    scale: f32,
    /// the window's size (dips)
    w: f32,
    h: f32,
    hot: Option<usize>,
    down: Option<usize>,
    /// p605: the card is held: where the pointer was, and the window, when it was picked up
    drag: Option<((i32, i32), (i32, i32))>,
    tracking: bool,
    motion: Motion,
    dark: bool,
    /// p605: how each button looks now, on its way to how it should
    looks: Vec<Look>,
    /// when the looks last moved, and whether frames are being asked for
    last: Instant,
    ticking: bool,
    /// p605: the button Return presses now, the one with the keyboard's focus once the keyboard has moved it, whether the
    /// box is the window in front (else the keys go elsewhere), and whether Alt is held (the letters show)
    main: Option<usize>,
    ring: Option<usize>,
    focus0: isize,
    front: bool,
    letters: bool,
    /// the words scrolled (dips)
    scroll: Scroll,
    bar: crate::motion::BarShow,
    /// the box's words changed: they are read again at the next look
    stale: bool,
    /// Windows' notices about this box while it is open
    hooks: [isize; 2],
    /// p578: a task dialog (pressed with its own message)
    task: bool,
    /// p578: when a button was pressed (the alert waits to see the box close), and whether a task dialog's button
    /// itself was pressed too
    pressed: Option<(Instant, usize, bool)>,
}

/// p605: an alert's coming and going: it fades in as it grows the last bit to its size, and fades out where it is. It can
/// turn round at any moment without a jump. With Windows' animations off it only fades.
/// p612: on springs that go by the screen's own frames, in the app's one pace (`motion`): no frame is uneven, and it keeps
/// its speed when it turns round.
pub(crate) struct Motion {
    /// how solid it is (0 - 1), and its size (1: its own)
    a: Spring,
    s: Spring,
    going: bool,
    still: bool,
}

impl Motion {
    pub(crate) fn new() -> Self {
        let mut m = Self {
            a: Spring::unit(0.0, QUICK.0, QUICK.1),
            s: Spring::unit(1.0, SMOOTH.0, SMOOTH.1),
            going: false,
            still: !crate::winset::animations(),
        };
        m.start();
        m
    }
    /// It comes in from now (what was made ready before it shows takes nothing from it).
    pub(crate) fn start(&mut self) {
        self.going = false;
        self.a.snap(0.0);
        self.s.snap(if self.still { 1.0 } else { 0.94 });
        self.a.set_params(QUICK.0, QUICK.1);
        self.s.set_params(SMOOTH.0, SMOOTH.1);
        self.a.set_target(1.0);
        self.s.set_target(1.0);
    }
    pub(crate) fn leave(&mut self) {
        if !self.going {
            self.going = true;
            self.a.set_params(LEAVE.0, LEAVE.1);
            self.s.set_params(LEAVE.0, LEAVE.1);
            self.a.set_target(0.0);
            // (a hair smaller as it goes, from whatever size it has: one that has barely come does not grow on its way out)
            let to = (self.s.value - 0.025).max(0.94);
            self.s.set_target(if self.still { 1.0 } else { to });
        }
    }
    pub(crate) fn leaving(&self) -> bool {
        self.going
    }
    /// How solid it is (0 - 1), its size (1: its own), and whether it still moves.
    pub(crate) fn now(&self) -> (f32, f32, bool) {
        let gone = self.going && self.a.value <= 0.0;
        let moving = !gone && (self.a.value != self.a.target || self.s.value != self.s.target);
        (self.a.value.clamp(0.0, 1.0), self.s.value, moving)
    }
    /// One frame. True while it still moves.
    pub(crate) fn step(&mut self, dt: f32) -> bool {
        self.a.step(dt);
        self.s.step(dt);
        // (the last hundredth is not seen: what goes is gone then)
        if self.going && self.a.value < 0.01 {
            self.a.snap(0.0);
            self.s.finish();
        }
        self.now().2
    }
}

/// How a button looks: under the pointer, held down, the main one, with the keyboard's focus (each 0 - 1).
#[derive(Clone, Copy, Default)]
pub(crate) struct Look {
    pub lit: f32,
    pub held: f32,
    pub main: f32,
    pub ring: f32,
}

impl Look {
    /// `dt` seconds nearer to `to`; true while it still moves.
    pub(crate) fn step(&mut self, to: Look, dt: f32) -> bool {
        let mut moving = false;
        // (p612: what answers the hand is there at once and goes softly, as everywhere in the app)
        let tau = |v: f32, t: f32, up: f32, down: f32| if t > v { up } else { down };
        let (lit, held) = (tau(self.lit, to.lit, 0.018, 0.06), tau(self.held, to.held, 0.016, 0.055));
        for (v, t, tau) in [
            (&mut self.lit, to.lit, lit),
            (&mut self.held, to.held, held),
            (&mut self.main, to.main, 0.06),
            (&mut self.ring, to.ring, 0.04),
        ] {
            *v = lerp(t, *v, (-dt / tau).exp());
            if (*v - t).abs() < 0.01 {
                *v = t;
            } else {
                moving = true;
            }
        }
        moving
    }
}

/// The card of an alert (and of the "Open with" picker): its shadow, its glass and its edge.
pub(crate) fn draw_card(p: &mut Painter, card: Rect, rad: f32, dark: bool) {
    // (p631: the shadow as faint as Apple's: an eighth of black at the edge)
    p.shadow(card, rad, if dark { 0.30 } else { 0.13 });
    // (p605: more of its own colour than before (it was 56 %), so that small words read over any screen behind it; the
    // live blur still shows through; dark, more again: over a white window red words need it)
    p.fill_rounded(
        card,
        rad,
        // (p606: Apple's two card colours, as measured)
        if dark { Color::rgba(0.10, 0.10, 0.10, 0.90) } else { Color::rgba(0.97, 0.97, 0.97, 0.76) },
    );
    // a breath of light at the top of the glass, and a fine edge
    if let Some(g) = p.path(|b| b.smooth_rounded_rect(card, rad)) {
        p.fill_geometry_vgrad(
            &g,
            card.y,
            card.bottom(),
            &[
                (0.0, Color::white(if dark { 0.025 } else { 0.12 })),
                (0.35, Color::white(0.0)),
                (1.0, Color::white(0.0)),
            ],
        );
    }
    // p595: dark, the Control Center's rim; p606: light, the same rim, softer
    if dark {
        crate::menubar::cc_rim(p, card, rad);
    } else {
        p.pale_rim(card, rad);
    }
}

/// The words' colours on the card: the title's, and the message's.
pub(crate) fn inks(dark: bool) -> (Color, Color) {
    if dark {
        (Color::white(0.85), Color::white(0.85))
    } else {
        // (p631: Apple's title and message have the same ink, 85 of 100; the title is only bolder)
        (Color::black(0.85), Color::black(0.85))
    }
}

/// p605: a push button of an alert or of the picker, in every state: at rest, under the pointer, held, the main one
/// (blue: Return presses it), with the keyboard's focus (a ring round it), not to be pressed now (faint).
pub(crate) fn draw_button(p: &mut Painter, r: Rect, label: &str, k: Look, on: bool, danger: bool, dark: bool) {
    let was = p.alpha;
    if !on {
        p.alpha *= 0.40;
    }
    // (p632: held down it only changes its shade, as Apple's: a button that is not glass keeps its size. It shrank a little)
    let rad = (r.h * 0.5).min(plan::BTN_H * 0.5);
    let plain = |a: f32| if dark { Color::white(a) } else { Color::black(a) };
    let (rest, lit, held) = if dark { (0.09, 0.04, 0.05) } else { (0.08, 0.04, 0.05) };
    // p606: one that loses something is a wash of red, as Apple's
    let red = if dark { Color::rgba(1.0, 0.259, 0.271, 1.0) } else { Color::rgba(1.0, 0.22, 0.235, 1.0) };
    let blue = accent().lerp(accent_lit(), k.lit).lerp(accent_held(), k.held);
    let own = if danger {
        red.with_a(if dark { 0.25 } else { 0.21 } + 0.07 * k.lit + 0.08 * k.held)
    } else {
        plain(rest + lit * k.lit + held * k.held)
    };
    // (p606: flat, with no rim of its own: only the card is glass)
    p.fill_rounded(r, rad, own.lerp(blue, k.main));
    if k.ring > 0.01 {
        // (it closes in on the button as it comes)
        let d = 2.5 + 2.0 * (1.0 - k.ring);
        p.stroke_rounded(r.expand(d), rad + d, 3.0, accent().with_a(0.75 * k.ring));
    }
    let ink = match (danger, dark) {
        // (a touch lighter dark, a touch deeper light than Apple's red, so the small word is easy to read)
        (true, true) => Color::rgba(1.0, 0.45, 0.45, 1.0),
        (true, false) => Color::rgba(0.80, 0.06, 0.09, 1.0),
        (false, true) => Color::white(0.95),
        (false, false) => Color::black(0.86),
    };
    let st = TextStyle::new(13.0, ink.lerp(Color::white(1.0), k.main)).medium().center();
    if r.h > plan::BTN_H + 0.5 {
        p.text(label, r.inset_xy(14.0, 0.0), &st.wrap());
    } else {
        p.text(label, r, &st);
    }
    p.alpha = was;
}

thread_local! {
    static ALERTS: RefCell<Vec<Alert>> = const { RefCell::new(Vec::new()) };
    /// boxes seen while the app was busy (looked at again a moment later)
    static WAITING: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// p577: boxes already noted in the log as left alone (each is noted once)
    static NOTED: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// p578: task dialogs being read, and since when
    static READING: RefCell<Vec<(isize, Instant)>> = const { RefCell::new(Vec::new()) };
    /// p579: boxes made invisible as they appeared, before their alert is ready (and their old style)
    static EARLY: RefCell<Vec<(isize, isize)>> = const { RefCell::new(Vec::new()) };
    /// p605: the watch for the window in front (only while an alert is open)
    static FRONT_HOOK: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// p605: Windows' notices while an alert is open: another window came to the front, or in the box itself the keyboard
/// moved, a button changed, or the words did. Each alert it is about looks at its box again.
unsafe extern "system" fn box_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.is_invalid() || !(event == FRONT || (FOCUS..=NAME).contains(&event)) {
        return;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) }.0 as isize;
    // (while an alert is busy drawing, its own look at the box a moment later finds the change)
    let to: Vec<isize> = ALERTS.with(|a| {
        a.try_borrow().map_or(Vec::new(), |a| {
            a.iter().filter(|al| event == FRONT || al.orig == root).map(|al| al.hwnd.0 as isize).collect()
        })
    });
    for h in to {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_SYNC, WPARAM(event as usize), LPARAM(0));
        }
    }
}

/// p605: the watch for the window in front runs while there is an alert, and stops with the last one.
fn watch_front() {
    let any = ALERTS.with(|a| a.try_borrow().map(|a| !a.is_empty()).unwrap_or(true));
    let now = FRONT_HOOK.with(|c| c.get());
    unsafe {
        if any && now == 0 {
            let hook = SetWinEventHook(FRONT, FRONT, None, Some(box_event), 0, 0, WINEVENT_OUTOFCONTEXT);
            FRONT_HOOK.with(|c| c.set(hook.0 as isize));
        } else if !any && now != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(now as _));
            FRONT_HOOK.with(|c| c.set(0));
        }
    }
}

/// p579: show again every Windows box this app made invisible that is still open (at start, after a crash, and
/// from the crash handler): a box made fully see-through and click-through by `hide_box` is found by those marks.
pub fn show_hidden_boxes() {
    unsafe extern "system" fn each(h: HWND, _lp: LPARAM) -> BOOL {
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let marks = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
            if ex & marks == marks && IsWindowVisible(h).as_bool() && class_of(h) == "#32770" {
                let (mut key, mut alpha, mut flags) = (COLORREF(0), 255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
                if GetLayeredWindowAttributes(h, Some(&mut key), Some(&mut alpha), Some(&mut flags)).is_ok()
                    && alpha == 0
                    && flags.0 & LWA_ALPHA.0 != 0
                {
                    unhide_box(h, ex & !marks);
                }
            }
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(0));
    }
    // (and the "Open with" boxes hidden behind a picker)
    crate::openwith::show_hidden();
}

/// Turn the macOS alerts on or off (at start and when the settings change).
pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
    let mut h = HOOK.lock().unwrap_or_else(|p| p.into_inner());
    unsafe {
        if on && *h == 0 {
            // p579: a box left invisible by an earlier run that ended suddenly shows again (only while none of
            // this run's alerts stands in for a box)
            if ALERTS.with(|a| a.try_borrow().map(|a| a.is_empty()).unwrap_or(false))
                && EARLY.with(|e| e.borrow().is_empty())
            {
                show_hidden_boxes();
            }
            let hook = SetWinEventHook(
                DLG_START,
                DLG_END,
                None,
                Some(dlg_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if !hook.is_invalid() {
                *h = hook.0 as isize;
            }
        } else if !on && *h != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(*h as _));
            *h = 0;
        }
        // p577: and as a box appears (Explorer's boxes do not always say they opened)
        let mut h2 = HOOK2.lock().unwrap_or_else(|p| p.into_inner());
        if on && *h2 == 0 {
            let hook = SetWinEventHook(
                SHOWN,
                SHOWN,
                None,
                Some(dlg_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if !hook.is_invalid() {
                *h2 = hook.0 as isize;
            }
        } else if !on && *h2 != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(*h2 as _));
            *h2 = 0;
        }
    }
}

unsafe extern "system" fn dlg_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != 0 || hwnd.is_invalid() {
        return;
    }
    let h = hwnd.0 as isize;
    if event == DLG_END {
        gone(h);
        release(h);
        // (its number may be another box's next: that one is looked at afresh)
        NOTED.with(|n| n.borrow_mut().retain(|x| *x != h));
        return;
    }
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    // p579: Explorer's "Open with" box: an Apple-style picker stands in for it
    // (p580: whatever kind of window it is: on some Windows it may be a dialog box too)
    if event == SHOWN && crate::openwith::is_open_with(hwnd) {
        crate::openwith::seen(hwnd);
        return;
    }
    // p577: any window appearing comes here: only a dialog box's own top window is looked at further
    if event == SHOWN && (class_of(hwnd) != "#32770" || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd) {
        return;
    }
    // p579: a box an alert can stand in for goes invisible now, before it is on screen long enough to be seen
    hide_early(hwnd);
    if crate::window::with_app(|a| a.alert_open(h)).is_none() {
        // (the app was busy: a moment later)
        WAITING.with(|w| w.borrow_mut().push(h));
        unsafe {
            SetTimer(None, 0, 60, Some(retry));
        }
    }
}

unsafe extern "system" fn retry(_h: HWND, _m: u32, id: usize, _t: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let list: Vec<isize> = WAITING.with(|w| std::mem::take(&mut *w.borrow_mut()));
    for h in list {
        if crate::window::with_app(|a| a.alert_open(h)).is_none() {
            WAITING.with(|w| w.borrow_mut().push(h));
        }
    }
    if WAITING.with(|w| !w.borrow().is_empty()) {
        unsafe {
            SetTimer(None, 0, 120, Some(retry));
        }
    }
}

/// p579: make box `h` invisible straight away if an alert can stand in for it (its words may still need reading).
fn hide_early(h: HWND) {
    let k = h.0 as isize;
    if EARLY.with(|e| e.borrow().iter().any(|(x, _)| *x == k))
        || NOTED.with(|n| n.borrow().contains(&k))
        || ALERTS.with(|a| a.try_borrow().map(|a| a.iter().any(|al| al.orig == k)).unwrap_or(true))
        || read_box(h).is_err()
    {
        return;
    }
    if let Some(ex) = hide_box(h) {
        EARLY.with(|e| {
            let mut e = e.borrow_mut();
            e.retain(|(x, _)| unsafe { IsWindow(Some(HWND(*x as _))) }.as_bool());
            e.push((k, ex));
        });
    }
}

/// p579: box `orig` is not stood in for after all (or closed): if it was made invisible early, it shows again.
fn release(orig: isize) {
    let was = EARLY.with(|e| {
        let mut e = e.borrow_mut();
        e.iter().position(|(x, _)| *x == orig).map(|i| e.remove(i).1)
    });
    if let Some(ex) = was {
        unhide_box(HWND(orig as _), ex);
    }
}

/// The Windows box `orig` closed: its alert goes too.
fn gone(orig: isize) {
    ALERTS.with(|a| {
        if let Ok(mut a) = a.try_borrow_mut() {
            for al in a.iter_mut().filter(|al| al.orig == orig) {
                al.motion.leave();
                al.tick();
            }
        }
    });
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The longest message read (p605: a longer one is left as Windows draws it, never cut short).
const MOST: usize = 16 * 1024;

/// A control's text, asked of its own app (so it works across apps). p605: None if the app does not answer quickly or
/// the text is longer than is read here, so that no part of a message is ever lost.
fn text_of(h: HWND) -> Option<String> {
    let mut buf = vec![0u16; MOST];
    let mut got = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            h,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            250,
            Some(&mut got),
        )
    };
    if ok.0 == 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    (n + 1 < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
}

/// The words in a window's title bar.
fn caption_of(h: HWND) -> String {
    let n = unsafe { GetWindowTextLengthW(h) }.max(0) as usize;
    let mut buf = vec![0u16; n + 1];
    let got = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..got])
}

/// The name of the program that owns window `h`, without its ending.
fn app_name(h: HWND) -> String {
    exe_path(h)
        .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// A button's words without Windows' underline marks ("&Yes" -> "Yes").
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '&' {
            if it.peek() == Some(&'&') {
                out.push('&');
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// Where in a button's plain name its access letter is ("&Yes" -> 0).
fn letter_of(s: &str) -> Option<usize> {
    let s = s.trim_start();
    let mut out = 0;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '&' {
            match it.peek() {
                Some('&') => {
                    out += 1;
                    it.next();
                }
                Some(n) if n.is_alphanumeric() => return Some(out),
                _ => {}
            }
            continue;
        }
        out += c.len_utf8();
    }
    None
}

unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
    v.push(h);
    BOOL(1)
}

/// What a Windows box says, if it is a plain message box: its title, its message, and its buttons.
/// p577: why a box is left alone comes back as the error (empty: not a box, or not on screen yet; nothing to note).
fn read_box(h: HWND) -> Result<Read, String> {
    if class_of(h) != "#32770" || !unsafe { IsWindowVisible(h) }.as_bool() {
        return Err(String::new());
    }
    if NEVER.contains(&exe_name(h).to_ascii_lowercase().as_str()) {
        return Err("it asks who you are or for permission: always Windows' own".into());
    }
    let mut kids: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(collect), LPARAM(&mut kids as *mut _ as isize));
    }
    let mut btns = Vec::new();
    // (each piece of words, and where it is: top, left, height)
    let mut texts: Vec<(String, i32, i32, i32)> = Vec::new();
    let room = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(h) }.max(96) as i32;
    // p578: a task dialog's drawn panel (its words are read another way)
    let mut task: Option<isize> = None;
    for k in kids {
        if !unsafe { IsWindowVisible(k) }.as_bool() {
            continue;
        }
        let class = class_of(k).to_ascii_lowercase();
        let style = unsafe { GetWindowLongW(k, GWL_STYLE) } as u32;
        let id = unsafe { GetDlgCtrlID(k) };
        let mut kr = RECT::default();
        unsafe {
            let _ = GetWindowRect(k, &mut kr);
        }
        let (kw, kh) = (kr.right - kr.left, kr.bottom - kr.top);
        match class.as_str() {
            "button" => {
                // push buttons only (a tick box or a choice means it is more than a message: left alone)
                let kind = style & 0x0F;
                if kind > 1 {
                    return Err(format!("it has a tick box or a choice in it (button kind {kind})"));
                }
                let raw = text_of(k).unwrap_or_default();
                let label = plain(&raw);
                let letter = letter_of(&raw).filter(|i| *i < label.len());
                if label.is_empty() {
                    return Err(format!("a button with no words (id {id}), or its app did not answer"));
                }
                let on = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(k) }.as_bool();
                let danger = plan::danger(&label);
                btns.push(Btn { id, hwnd: k.0 as isize, label, primary: kind == 1, on, danger, letter });
            }
            "static" => {
                let kind = style & 0x1F;
                // (a picture: the box's icon; p605: a bigger one is part of what the box shows)
                if kind == 3 || kind == 0x0E || kind == 0x0F {
                    if kw.max(kh) > room {
                        return Err("it has a picture in it, not only words and buttons".into());
                    }
                    continue;
                }
                // p605: (words its app draws by itself cannot be read)
                if kind == 0x0D && kw > 2 && kh > 2 {
                    return Err("it has a part its app draws itself".into());
                }
                let Some(t) = text_of(k) else {
                    return Err("some of its words could not be read, or are very long".into());
                };
                // (a single & marks a letter, unless the box says it is an &)
                let t = if style & 0x80 == 0 { plain(&t) } else { t };
                if !t.trim().is_empty() {
                    texts.push((t, kr.top, kr.left, kh));
                }
            }
            // p578: a task dialog's drawn panel, and the holders of its buttons
            "directuihwnd" => {
                if task.is_none() {
                    task = Some(k.0 as isize);
                }
            }
            "ctrlnotifysink" => {}
            _ => {
                // p577: a piece with no size on screen is passed over; anything else is more than a message
                if kw <= 2 || kh <= 2 {
                    continue;
                }
                return Err(format!("it has a '{}' in it, not only words and buttons", class_of(k)));
            }
        }
    }
    if btns.is_empty() || btns.len() > 4 || (texts.is_empty() && task.is_none()) {
        return Err(format!("{} buttons and {} lines of words", btns.len(), texts.len()));
    }
    if texts.len() > 12 {
        return Err(format!("{} lines of words, more than a message has", texts.len()));
    }
    if task.is_some() {
        // p605: (its buttons are told apart by their names)
        for (i, b) in btns.iter().enumerate() {
            if btns[..i].iter().any(|o| o.label.eq_ignore_ascii_case(&b.label)) {
                return Err(format!("two of its buttons are called '{}'", b.label));
            }
        }
    }
    // p605: every line of words is kept, as it reads on the box: from the top, and pieces side by side on one line
    // (it was the longest one only)
    texts.sort_by_key(|(_, top, left, _)| (*top, *left));
    let mut msg = String::new();
    let mut line: Option<(i32, i32)> = None;
    for (t, top, _, hh) in &texts {
        match line {
            None => {}
            Some((y, lh)) if (top - y).abs() * 2 < lh.min(*hh) => msg.push(' '),
            Some(_) => msg.push('\n'),
        }
        if line.is_none_or(|(y, lh)| (top - y).abs() * 2 >= lh.min(*hh)) {
            line = Some((*top, *hh));
        }
        msg.push_str(t.trim());
    }
    // the main button: the box's default one (p605: with none, the one Windows answers Return with)
    if !btns.iter().any(|b| b.primary) {
        if let Some(b) = btns.iter_mut().find(|b| b.id == 1) {
            b.primary = true;
        } else if let [b] = btns.as_mut_slice() {
            b.primary = true;
        }
    }
    let ids: Vec<i32> = btns.iter().map(|b| b.id).collect();
    let order = plan::order(&ids, btns.iter().position(|b| b.primary));
    let mut from: Vec<Option<Btn>> = btns.into_iter().map(Some).collect();
    let btns: Vec<Btn> = order.into_iter().filter_map(|i| from[i].take()).collect();
    let (title, body) = plan::split(&msg);
    let (head, title, body) = if task.is_some() {
        (caption_of(h), title, body)
    } else {
        plan::words(&caption_of(h), title, body, &app_name(h))
    };
    Ok(Read { head, title, body, btns, task })
}

/// p578: read a task dialog's drawn panel with Windows' accessibility reader (on a thread of its own: it asks the
/// box's app, which can take a moment). Its lines of words and its buttons' names, or why it is more than a message.
fn read_task(panel: isize) -> TaskRead {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        AutomationElementMode_None, CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ControlTypePropertyId,
        UIA_IsOffscreenPropertyId, UIA_NamePropertyId,
    };
    let e = |what: &str, err: windows::core::Error| format!("Windows' reader could not {what} ({:#x})", err.code().0);
    unsafe {
        let inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let out = (|| {
            let ua: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|x| e("start", x))?;
            let root = ua.ElementFromHandle(HWND(panel as _)).map_err(|x| e("find the box", x))?;
            // p579: every part's kind, words and whether it shows, asked for in one go (not part by part)
            let req = ua.CreateCacheRequest().map_err(|x| e("start", x))?;
            for p in [UIA_ControlTypePropertyId, UIA_NamePropertyId, UIA_IsOffscreenPropertyId] {
                req.AddProperty(p).map_err(|x| e("start", x))?;
            }
            let _ = req.SetAutomationElementMode(AutomationElementMode_None);
            let all = root
                .FindAllBuildCache(TreeScope_Descendants, &ua.CreateTrueCondition().map_err(|x| e("start", x))?, &req)
                .map_err(|x| e("look inside the box", x))?;
            let n = all.Length().unwrap_or(0);
            if n > 120 {
                return Err(format!("it has {n} parts in it, more than a message has"));
            }
            let (mut lines, mut btns) = (Vec::new(), Vec::new());
            for i in 0..n {
                let Ok(el) = all.GetElement(i) else { continue };
                let kind = el.CachedControlType().map(|k| k.0).unwrap_or(50025);
                let name = el.CachedName().map(|b| b.to_string()).unwrap_or_default().trim().to_string();
                // (Windows' numbers for each kind of part: 50020 words, 50000 a button, ...)
                let what = match kind {
                    50020 /* text */ => {
                        let off = el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                        if !off && !name.is_empty() {
                            lines.push(name);
                        }
                        continue;
                    }
                    50000 /* button */ => {
                        // p605: (a button on the screen that says nothing cannot be offered: the box stays)
                        if name.is_empty() && !el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
                            return Err("it has a button with no words in it".into());
                        }
                        btns.push(name);
                        continue;
                    }
                    50033 /* pane */
                    | 50026 /* group */
                    | 50006 /* image */
                    | 50038 /* separator */
                    | 50025 /* custom */ => continue,
                    50005 /* hyperlink */ => "a link",
                    50002 /* checkbox */ => "a tick box",
                    50013 /* radiobutton */ => "a choice",
                    50004 /* edit */ => "a text field",
                    50003 /* combobox */ => "a drop-down list",
                    50008 /* list */ | 50007 /* listitem */ | 50028 /* datagrid */ => "a list",
                    50012 /* progressbar */ => "a progress bar",
                    50031 /* splitbutton */ => "a button with a menu",
                    50014 /* scrollbar */ => "a scroll bar (more words than fit)",
                    _ => "a part that is more than words and buttons",
                };
                return Err(format!("it has {what} in it"));
            }
            Ok((lines, btns))
        })();
        if inited {
            CoUninitialize();
        }
        out
    }
}

/// p580: press the button called `label` in box `dlg` as a screen reader does (Windows' accessibility reader).
/// p605: it must be the very button `bh`: the same window, or in the same place. The X in the box's title bar is called
/// "Close" too, and gives the app another answer than a Close button does.
fn invoke_button(dlg: isize, bh: isize, label: &str) -> Result<(), String> {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, TreeScope_Descendants, UIA_ButtonControlTypeId,
        UIA_ControlTypePropertyId, UIA_InvokePatternId,
    };
    let e = |what: &str, x: windows::core::Error| format!("{what} ({:#x})", x.code().0);
    unsafe {
        let inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let out = (|| {
            let ua: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|x| e("it would not start", x))?;
            let root = ua.ElementFromHandle(HWND(dlg as _)).map_err(|x| e("the box was not found", x))?;
            let cond = ua
                .CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &windows::Win32::System::Variant::VARIANT::from(UIA_ButtonControlTypeId.0),
                )
                .map_err(|x| e("it would not start", x))?;
            let all = root.FindAll(TreeScope_Descendants, &cond).map_err(|x| e("no buttons were found", x))?;
            let n = all.Length().unwrap_or(0);
            let want = plain(label);
            let mut at = RECT::default();
            let _ = GetWindowRect(HWND(bh as _), &mut at);
            for i in 0..n {
                let Ok(el) = all.GetElement(i) else { continue };
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                if !plain(&name).eq_ignore_ascii_case(&want) {
                    continue;
                }
                let own = el.CurrentNativeWindowHandle().map(|h| h.0 as isize).unwrap_or(0) == bh;
                let same = el.CurrentBoundingRectangle().is_ok_and(|r| {
                    let near = |a: i32, b: i32| (a - b).abs() <= 6;
                    near(r.left, at.left) && near(r.top, at.top) && near(r.right, at.right) && near(r.bottom, at.bottom)
                });
                if !own && !same {
                    continue;
                }
                let inv: IUIAutomationInvokePattern = el
                    .GetCurrentPatternAs(UIA_InvokePatternId)
                    .map_err(|x| e("the button cannot be pressed this way", x))?;
                return inv.Invoke().map_err(|x| e("the press was refused", x));
            }
            Err(format!("no button called '{want}' among {n}"))
        })();
        if inited {
            CoUninitialize();
        }
        out
    }
}

/// p578: answers from the reader come in: each box read is looked at again (now with its words).
unsafe extern "system" fn task_poll(_h: HWND, _m: u32, id: usize, _t: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let done: Vec<isize> = {
        let r = TASK_READS.lock().unwrap_or_else(|p| p.into_inner());
        r.iter().map(|(h, _)| *h).collect()
    };
    let list: Vec<(isize, Instant)> = READING.with(|r| std::mem::take(&mut *r.borrow_mut()));
    let mut left = Vec::new();
    for (h, t) in list {
        if done.contains(&h) {
            if crate::window::with_app(|a| a.alert_open(h)).is_none() {
                WAITING.with(|w| w.borrow_mut().push(h));
                unsafe {
                    SetTimer(None, 0, 60, Some(retry));
                }
            } else {
                // (a box that closed before its words came: what was read of it is let go)
                TASK_READS.lock().unwrap_or_else(|p| p.into_inner()).retain(|(x, _)| *x != h);
            }
        } else if t.elapsed().as_millis() > 2000 {
            note_skip(h, "Windows' reader took too long to say what it says");
        } else {
            left.push((h, t));
        }
    }
    if !left.is_empty() {
        READING.with(|r| r.borrow_mut().extend(left));
        unsafe {
            SetTimer(None, 0, 15, Some(task_poll));
        }
    }
}

/// p578: put a task dialog's words (as the reader found them) with its buttons: (title, body), or why not.
fn task_words(lines: Vec<String>, names: Vec<String>, btns: &[Btn]) -> Result<(String, String), String> {
    let same = |a: &str, b: &str| plain(a).eq_ignore_ascii_case(&plain(b));
    // every button the reader sees must be one of the box's own buttons (a "See details" is more than a message)
    for n in names.iter().filter(|n| !n.is_empty()) {
        if !btns.iter().any(|b| same(&b.label, n)) {
            return Err(format!("it has a '{n}' part that is more than a plain button"));
        }
    }
    let mut out: Vec<String> = Vec::new();
    for l in lines {
        if btns.iter().any(|b| same(&b.label, &l)) || out.last() == Some(&l) {
            continue;
        }
        out.push(l);
    }
    if out.is_empty() {
        return Err("no words could be read from it".into());
    }
    let mut it = out.into_iter();
    let title = it.next().unwrap_or_default();
    let body: Vec<String> = it.collect();
    // p605: (all of it: a long one scrolls; one line alone is parted as a message box's is)
    if body.is_empty() {
        return Ok(plan::split(&title));
    }
    Ok((title, body.join("\n")))
}

/// p577: the program that owns window `h` (its full path).
fn exe_path(h: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(p);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// p577: the program's file name, for the log.
pub(crate) fn exe_name(h: HWND) -> String {
    exe_path(h)
        .and_then(|p| std::path::Path::new(&p).file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "an app".into())
}

/// p577: note once in notch.log that a box was left as Windows draws it, and why.
fn note_skip(orig: isize, why: &str) {
    // p579: (a box made invisible early shows again)
    release(orig);
    let first = NOTED.with(|n| {
        let mut n = n.borrow_mut();
        if n.contains(&orig) {
            return false;
        }
        if n.len() >= 32 {
            n.remove(0);
        }
        n.push(orig);
        true
    });
    if first {
        crate::log!("alerts: left a Windows box from {} as it is: {}", exe_name(HWND(orig as _)), why);
    }
}

/// The picture of the app that owns window `h` (its program's icon).
fn app_icon(h: HWND) -> Option<ImageData> {
    let path = exe_path(h)?;
    let name = std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    crate::dock::icon_for_path(&path, &name)
}

/// Windows is in light mode. p635: only when both of its settings say so, the one for apps and the one for Windows itself (the taskbar): with
/// either of them dark people have a dark PC, and the menus and boxes of the app stayed light on it.
pub(crate) fn light_mode() -> bool {
    let read = |name: windows::core::PCWSTR| {
        let (mut d, mut sz) = (1u32, 4u32);
        let ok = unsafe {
            windows::Win32::System::Registry::RegGetValueW(
                windows::Win32::System::Registry::HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                name,
                windows::Win32::System::Registry::RRF_RT_REG_DWORD,
                None,
                Some(&mut d as *mut u32 as *mut _),
                Some(&mut sz),
            )
            .is_ok()
        };
        ok.then_some(d == 1)
    };
    both_light(read(w!("AppsUseLightTheme")), read(w!("SystemUsesLightTheme")))
}

/// (Without either setting Windows counts as dark, as before; an older Windows only has the one for apps.)
fn both_light(apps: Option<bool>, system: Option<bool>) -> bool {
    apps == Some(true) && system != Some(false)
}

/// Hide the Windows box (fully see-through and click-through; it keeps the keyboard). Its old style, or None if
/// Windows would not let it be changed (an app running as administrator).
fn hide_box(h: HWND) -> Option<isize> {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex | (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize);
        let now = GetWindowLongPtrW(h, GWL_EXSTYLE);
        if now & WS_EX_LAYERED.0 as isize == 0 || SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA).is_err() {
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
            return None;
        }
        Some(ex)
    }
}

/// Show the Windows box again as it was.
fn unhide_box(h: HWND, ex: isize) {
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            if ex & WS_EX_LAYERED.0 as isize != 0 {
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            }
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
            {
                use windows::Win32::Graphics::Gdi::{
                    RedrawWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW,
                };
                let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW);
            }
        }
    }
}

/// A Windows box opened: replaced by a macOS alert if it is a plain message box (called by the app).
pub fn open(gfx: &Gfx, comp: Compositor, orig: isize) {
    // p579: an "Open with" box whose file and apps were found: its picker opens
    if crate::openwith::wants(orig) {
        crate::openwith::open(gfx, comp, orig);
        return;
    }
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let oh = HWND(orig as _);
    if ALERTS.with(|a| a.borrow().iter().any(|al| al.orig == orig)) {
        return;
    }
    let Read { mut head, mut title, mut body, btns, task } = match read_box(oh) {
        Ok(b) => b,
        Err(why) => {
            if !why.is_empty() {
                note_skip(orig, &why);
            }
            release(orig);
            return;
        }
    };
    // p578: a task dialog: its words come from Windows' reader (asked once, on its own thread)
    if let Some(panel) = task {
        let got = {
            let mut r = TASK_READS.lock().unwrap_or_else(|p| p.into_inner());
            r.iter().position(|(h, _)| *h == orig).map(|i| r.remove(i).1)
        };
        if got.is_some() {
            // (read: no longer waited for)
            READING.with(|r| r.borrow_mut().retain(|(h, _)| *h != orig));
        }
        match got {
            None => {
                if READING.with(|r| r.borrow().iter().any(|(h, _)| *h == orig)) {
                    return;
                }
                let first = READING.with(|r| {
                    let mut r = r.borrow_mut();
                    r.push((orig, Instant::now()));
                    r.len() == 1
                });
                let started = std::thread::Builder::new().name("alert reader".into()).spawn(move || {
                    let out = read_task(panel);
                    let mut r = TASK_READS.lock().unwrap_or_else(|p| p.into_inner());
                    if r.len() >= 16 {
                        let _ = r.remove(0);
                    }
                    r.push((orig, out));
                });
                if started.is_err() {
                    READING.with(|r| r.borrow_mut().retain(|(h, _)| *h != orig));
                    note_skip(orig, "Windows' reader could not be started");
                    return;
                }
                if first {
                    unsafe {
                        SetTimer(None, 0, 15, Some(task_poll));
                    }
                }
                return;
            }
            Some(Err(why)) => {
                note_skip(orig, &why);
                return;
            }
            Some(Ok((lines, names))) => match task_words(lines, names, &btns) {
                Ok((t, b)) => {
                    // p605: (words the box has outside its panel are kept too)
                    let more = [std::mem::take(&mut title), std::mem::take(&mut body)].join("\n");
                    let more = more.trim();
                    let b = if more.is_empty() || t.contains(more) || b.contains(more) {
                        b
                    } else {
                        [b.as_str(), more].join("\n").trim().to_string()
                    };
                    (head, title, body) = plan::words(&head, t, b, &app_name(oh));
                }
                Err(why) => {
                    note_skip(orig, &why);
                    return;
                }
            },
        }
        // (it may have closed, or been answered by the keyboard, while it was being read)
        if !unsafe { IsWindow(Some(oh)).as_bool() && IsWindowVisible(oh).as_bool() } {
            release(orig);
            return;
        }
    }
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(oh, &mut wr);
    }
    let scale = scale_at(oh);
    // (p579: most boxes were already made invisible as they appeared)
    let early = EARLY.with(|e| {
        let mut e = e.borrow_mut();
        e.iter().position(|(x, _)| *x == orig).map(|i| e.remove(i).1)
    });
    let Some(orig_ex) = early.or_else(|| hide_box(oh)) else {
        note_skip(orig, "Windows would not let it be hidden (an app running as administrator?)");
        return;
    };
    let (w, h) = (plan::WIDTHS[0] + 2.0 * MARGIN, 220.0 + 2.0 * MARGIN);
    let made = create_window().and_then(|hwnd| {
        let host = Host::new_shared(hwnd, gfx, (w * scale).ceil() as i32, (h * scale).ceil() as i32, comp)?;
        let res = Res::new(gfx)?;
        Ok((hwnd, host, res))
    });
    let Ok((hwnd, host, res)) = made else {
        unhide_box(oh, orig_ex);
        note_skip(orig, "the alert's own window could not be made");
        return;
    };
    crate::log!(
        "alerts: a macOS alert stands in for a {} from {}",
        if task.is_some() { "newer-style box" } else { "box" },
        exe_name(oh)
    );
    let name = [head.as_str(), title.as_str(), body.as_str()].join(" ");
    let mut al = Alert {
        hwnd,
        host,
        res,
        orig,
        orig_ex,
        head,
        title,
        body,
        looks: vec![Look::default(); btns.len()],
        main: btns.iter().position(|b| b.primary),
        btns,
        plan: plan::Plan::default(),
        icon: app_icon(oh),
        scale,
        w,
        h,
        hot: None,
        down: None,
        drag: None,
        tracking: false,
        motion: Motion::new(),
        dark: !light_mode(),
        last: Instant::now(),
        ticking: false,
        ring: None,
        focus0: focus_in(oh).map_or(0, |f| f.0 as isize),
        front: true,
        letters: false,
        scroll: Scroll::new(),
        bar: Default::default(),
        stale: false,
        hooks: watch_box(oh),
        task: task.is_some(),
        pressed: None,
    };
    unsafe {
        // (what a reader that looks at this window finds; the box itself, which keeps the keyboard, is read as always)
        let _ = SetWindowTextW(hwnd, &windows::core::HSTRING::from(name.trim()));
    }
    // where the Windows box was (its middle), kept on its screen; not right on top of another alert
    let mut centre = ((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
    let step = (24.0 * scale) as i32;
    ALERTS.with(|a| {
        let a = a.borrow();
        while a.iter().any(|o| o.near(centre, step / 2)) {
            centre = (centre.0 + step, centre.1 + step);
        }
    });
    al.sync();
    for (l, i) in al.looks.iter_mut().zip(0..) {
        l.main = if al.main == Some(i) && al.front { 1.0 } else { 0.0 };
    }
    al.arrange(gfx);
    if al.plan.btns.len() != al.btns.len() {
        // (nothing to press could be drawn: letting the alert go shows the Windows box again)
        drop(al);
        note_skip(orig, "the alert could not be laid out");
        return;
    }
    al.place(centre);
    // (it begins to come in now, whatever making it ready took)
    al.motion.start();
    al.draw(gfx);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), T_WATCH, 250, None);
    }
    al.tick();
    ALERTS.with(|a| a.borrow_mut().push(al));
    watch_front();
}

/// How big things are drawn on the screen window `h` is on (1: 96 dots an inch).
fn scale_at(h: HWND) -> f32 {
    let (mut dx, mut dy) = (96u32, 96u32);
    unsafe {
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    }
    (dx as f32 / 96.0).max(0.5)
}

/// The room on the screen window `h` is on (without the taskbar).
fn work_area(h: HWND) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool().then_some(mi.rcWork)
}

/// The part of box `h` that has the keyboard (as the box itself knows it, in front or not).
fn focus_in(h: HWND) -> Option<HWND> {
    let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe {
        let tid = GetWindowThreadProcessId(h, None);
        GetGUIThreadInfo(tid, &mut gi).ok()?;
        (!gi.hwndFocus.is_invalid() && GetAncestor(gi.hwndFocus, GA_ROOT) == h).then_some(gi.hwndFocus)
    }
}

/// Whether button `b` of box `h` could be pressed in the box now: it is there, not greyed, and nothing the box waits for
/// (another box over it) holds the whole box back.
fn can_press(h: HWND, b: isize) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    let b = HWND(b as _);
    unsafe { IsWindowEnabled(h).as_bool() && IsWindowEnabled(b).as_bool() && IsWindowVisible(b).as_bool() }
}

/// Whether the app of box `h` answers now (asked for 30 ms at most).
fn answers(h: HWND) -> bool {
    let mut got = 0usize;
    let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK;
    unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), flags, 30, Some(&mut got)) }.0 != 0
}

/// Windows' notices about box `h`: the keyboard moving in it and its buttons changing, and its words changing.
fn watch_box(h: HWND) -> [isize; 2] {
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if tid == 0 {
        return [0; 2];
    }
    [(FOCUS, STATE), (NAME, NAME)].map(|(from, to)| {
        unsafe { SetWinEventHook(from, to, None, Some(box_event), pid, tid, WINEVENT_OUTOFCONTEXT) }.0 as isize
    })
}

impl Alert {
    /// Work out where everything is, from the words, the buttons' names and the room on the screen.
    fn arrange(&mut self, gfx: &Gfx) {
        let at = if self.w > 0.0 && self.plan.w > 0.0 { self.hwnd } else { HWND(self.orig as _) };
        let max_h = work_area(at).map_or(700.0, |r| (r.bottom - r.top) as f32 / self.scale) - 16.0;
        // (a drawing of its own to measure with: nothing is shown until everything is placed)
        let made = unsafe {
            gfx.d2d_device
                .CreateDeviceContext(windows::Win32::Graphics::Direct2D::D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .and_then(|dc| dc.cast())
        };
        let Ok(dc) = made else { return };
        {
            let Self { res, head, title, body, btns, icon, orig_ex, scale, .. } = &mut *self;
            let p = RefCell::new(Painter::new(dc, gfx, res, *scale, 0.0, 0.0));
            let st = |pt: f32, bold: bool| {
                let s = TextStyle::new(pt, Color::white(1.0));
                if bold {
                    s.weight(700)
                } else {
                    s
                }
            };
            let high = |s: &str, pt: f32, bold: bool, w: f32| {
                if s.is_empty() {
                    0.0
                } else {
                    p.borrow_mut().measure_wrapped(s, &st(pt, bold), w).ceil()
                }
            };
            let names: Vec<f32> =
                btns.iter().map(|b| p.borrow_mut().measure(&b.label, &st(13.0, false).medium()).0.ceil()).collect();
            let mut name_h =
                |i: usize, w: f32| p.borrow_mut().measure_wrapped(&btns[i].label, &st(13.0, false).medium(), w);
            self.plan = plan::plan(plan::Sizes {
                icon: icon.is_some(),
                text: &mut |w| {
                    [high(head, HEAD_PT, false, w), high(title, TITLE_PT, true, w), high(body, BODY_PT, false, w)]
                },
                names: &names,
                name_h: &mut name_h,
                max_h,
                rtl: *orig_ex & RTL != 0,
            });
        }
        self.w = self.plan.w + 2.0 * MARGIN;
        self.h = self.plan.h + 2.0 * MARGIN;
        self.scroll.fit(self.room());
    }

    /// How far the words can scroll.
    fn room(&self) -> f32 {
        (self.plan.text_h - self.plan.view.h).max(0.0)
    }

    /// The window at its size with the card's middle at `centre`, the whole card on its screen.
    fn place(&mut self, centre: (i32, i32)) {
        let (pw, ph) = ((self.w * self.scale).ceil() as i32, (self.h * self.scale).ceil() as i32);
        let (mut x, mut y) = (centre.0 - pw / 2, centre.1 - ph / 2);
        // (the room round the card, which only its shadow uses, may lie past the screen's edge)
        let m = ((MARGIN - 8.0) * self.scale) as i32;
        let on = if unsafe { IsWindowVisible(self.hwnd) }.as_bool() { self.hwnd } else { HWND(self.orig as _) };
        if let Some(r) = work_area(on) {
            x = x.clamp(r.left - m, (r.right - pw + m).max(r.left - m));
            y = y.clamp(r.top - m, (r.bottom - ph + m).max(r.top - m));
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, pw, ph, SWP_NOACTIVATE | SWP_NOZORDER);
        }
        let _ = self.host.resize(pw, ph);
    }

    /// The window's place on the screen.
    fn rect(&self) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        r
    }

    /// Whether this alert's middle is within `d` px of `c`.
    fn near(&self, c: (i32, i32), d: i32) -> bool {
        let r = self.rect();
        !self.motion.leaving() && ((r.left + r.right) / 2 - c.0).abs() < d && ((r.top + r.bottom) / 2 - c.1).abs() < d
    }

    /// Everything placed again, its middle where it was (its words changed, or it is on another screen).
    fn refit(&mut self, gfx: &Gfx) {
        let r = self.rect();
        self.arrange(gfx);
        self.place(((r.left + r.right) / 2, (r.top + r.bottom) / 2));
        self.draw(gfx);
    }

    /// Ask for frames until everything has settled.
    fn tick(&mut self) {
        if !self.ticking {
            self.ticking = true;
            self.last = Instant::now();
            crate::pacer::beat(self.hwnd);
        }
    }

    /// How button `i` should look now.
    fn look(&self, i: usize) -> Look {
        let on = self.btns.get(i).is_some_and(|b| b.on);
        let is = |b: bool| if b { 1.0 } else { 0.0 };
        let lit = on && self.hot == Some(i);
        Look {
            lit: is(lit),
            held: is(lit && self.down == Some(i)),
            main: is(on && self.main == Some(i) && self.front),
            ring: is(on && self.ring == Some(i) && self.front),
        }
    }

    /// p605: what the hidden box is like now: which button Return presses, where the keyboard is, which buttons can be
    /// pressed, whether it is the window in front. Nothing here waits for the box's app.
    fn sync(&mut self) {
        let oh = HWND(self.orig as _);
        for b in self.btns.iter_mut() {
            b.on = can_press(oh, b.hwnd);
        }
        // (in a Windows box Return presses the button the keyboard is on, else the box's main one)
        let focus = focus_in(oh).map_or(0, |f| f.0 as isize);
        let on = self.btns.iter().position(|b| b.hwnd == focus);
        let main = on.or_else(|| {
            self.btns.iter().position(|b| unsafe { GetWindowLongW(HWND(b.hwnd as _), GWL_STYLE) } & 0x0F == 1)
        });
        if main.is_some() {
            self.main = main;
        }
        if self.focus0 == 0 {
            self.focus0 = focus;
        }
        // (the ring shows once the keyboard has moved it, as a Mac shows it to people who use the keyboard)
        if focus != 0 && focus != self.focus0 {
            self.ring = on;
            self.focus0 = -1;
        } else if self.focus0 == -1 && focus != 0 {
            self.ring = on;
        }
        self.front = unsafe { GetForegroundWindow() } == oh;
        self.letters = self.front
            && unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x12) } < 0
            && !self.motion.leaving();
    }

    /// p605: over everything while its app is the one in use; when another app's window comes to the front, just over its
    /// own box, so it goes behind with it (it used to stay over every app until it was answered).
    fn level(&self) {
        unsafe {
            let oh = HWND(self.orig as _);
            let fg = GetForegroundWindow();
            let (mut a, mut b) = (0u32, 0u32);
            GetWindowThreadProcessId(fg, Some(&mut a));
            GetWindowThreadProcessId(oh, Some(&mut b));
            // (a menu or panel of this app's own changes nothing)
            if fg.is_invalid() || a == std::process::id() {
                return;
            }
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let top = |h: HWND| GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as isize != 0;
            if a == b || top(oh) {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                return;
            }
            let over = GetWindow(oh, GW_HWNDPREV).ok();
            if over == Some(self.hwnd) && !top(self.hwnd) {
                return;
            }
            let after = over.filter(|h| !top(*h) && *h != self.hwnd).unwrap_or(HWND_NOTOPMOST);
            let _ = SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, flags);
        }
    }

    /// p605: the box's words or buttons changed while it is open (a count, a button's name): read again. False when it
    /// has become more than an alert can show: the Windows box takes over again.
    fn reread(&mut self, gfx: &Gfx) -> bool {
        if self.task {
            // (its words are in its panel, which is read once; its buttons can change)
            for b in self.btns.iter_mut() {
                let mut buf = [0u16; 256];
                let n = unsafe { InternalGetWindowText(HWND(b.hwnd as _), &mut buf) }.max(0) as usize;
                let raw = String::from_utf16_lossy(&buf[..n]);
                let t = plain(&raw);
                if !t.is_empty() {
                    b.letter = letter_of(&raw).filter(|i| *i < t.len());
                    b.danger = plan::danger(&t);
                    b.label = t;
                }
            }
            self.refit(gfx);
            return true;
        }
        let r = match read_box(HWND(self.orig as _)) {
            Ok(r) if r.task.is_none() => r,
            // (it is closing)
            Err(why) if why.is_empty() => return true,
            Ok(_) => return false,
            Err(why) => {
                crate::log!("alerts: a box from {} changed: {why}", exe_name(HWND(self.orig as _)));
                return false;
            }
        };
        // (the buttons keep their places while they are the same ones)
        let same = r.btns.len() == self.btns.len()
            && r.btns.iter().all(|b| self.btns.iter().any(|o| o.hwnd == b.hwnd && o.id == b.id));
        if same {
            for b in r.btns {
                if let Some(o) = self.btns.iter_mut().find(|o| o.hwnd == b.hwnd) {
                    *o = b;
                }
            }
        } else {
            self.btns = r.btns;
            self.looks = vec![Look::default(); self.btns.len()];
            (self.hot, self.down, self.main, self.ring) = (None, None, None, None);
            self.sync();
        }
        (self.head, self.title, self.body) = (r.head, r.title, r.body);
        self.refit(gfx);
        self.tick();
        true
    }

    fn draw(&mut self, gfx: &Gfx) {
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(_) => return,
        };
        let (k, s, _) = self.motion.now();
        let dark = self.dark;
        let card = Rect::new(MARGIN, MARGIN, self.plan.w, self.plan.h);
        let room = self.room();
        let (ink, grey) = inks(dark);
        {
            let Self {
                res,
                head,
                title,
                body,
                btns,
                icon,
                looks,
                plan,
                scroll,
                bar: show,
                scale,
                orig_ex,
                letters,
                ..
            } = &mut *self;
            let mut p = Painter::new(dc, gfx, res, *scale, 0.0, 0.0);
            p.clear();
            p.set_local(s, card.cx(), card.cy(), 0.0, 0.0);
            p.alpha = k;
            draw_card(&mut p, card, plan::CARD_R, dark);
            if let Some(img) = icon.as_ref() {
                p.image(img, plan.icon.translate(card.x, card.y), 0.0, 1.0);
            }
            // the words: from the leading edge, the title bold, the rest under it
            let view = plan.view.translate(card.x, card.y);
            let scroll = scroll.at(view.h);
            let clip = room > 0.5;
            if clip {
                p.push_scroll_clip(view.inset_xy(-2.0, 0.0), scroll, room - scroll);
            }
            for (t, r, pt, bold, c) in [
                (&*head, plan.head, HEAD_PT, false, grey),
                (&*title, plan.title, TITLE_PT, true, ink),
                (&*body, plan.body, BODY_PT, false, grey),
            ] {
                let mut st = TextStyle::new(pt, c).wrap().top();
                if bold {
                    st = st.weight(700);
                }
                if *orig_ex & RTL != 0 {
                    st = st.right();
                }
                p.text(t, r.translate(view.x, view.y - scroll), &st);
            }
            if clip {
                p.pop_clip();
                // (words go under a fine line where there are more of them, and a scroll bar says how far)
                let line = if dark { Color::white(0.14) } else { Color::black(0.12) };
                let more = |d: f32| line.alpha((d / 12.0).clamp(0.0, 1.0));
                p.fill_rect(Rect::new(card.x, view.y - 0.5, card.w, 1.0), more(scroll));
                p.fill_rect(Rect::new(card.x, view.bottom() - 0.5, card.w, 1.0), more(room - scroll));
                let bh = (view.h * view.h / plan.text_h).max(28.0);
                let along = (scroll / room).clamp(0.0, 1.0);
                let bar = Rect::new(card.right() - 9.0, view.y + (view.h - bh) * along, 5.0, bh);
                // (p635: only while the pointer is over the words, or they move)
                let a = show.at();
                p.fill_rounded(bar, bar.w * 0.5, if dark { Color::white(0.44 * a) } else { Color::black(0.30 * a) });
            }
            for (i, b) in btns.iter().enumerate() {
                let Some(r) = plan.btns.get(i).map(|r| r.translate(card.x, card.y)) else { continue };
                let k = looks.get(i).copied().unwrap_or_default();
                draw_button(&mut p, r, &b.label, k, b.on, b.danger, dark);
                if *letters && b.on && !plan.wrap {
                    underline(&mut p, r, b, k.main > 0.5 || dark);
                }
            }
            p.set_local(1.0, 0.0, 0.0, 0.0, 0.0);
            p.alpha = 1.0;
        }
        let _ = self.host.end_draw();
        // the live blur behind the card, grown and shrunk with the card as it comes and goes (exactly the card drawn above)
        let sc = self.scale;
        let (cw, ch) = (card.w * s, card.h * s);
        let card_px = Rect::new((card.cx() - cw * 0.5) * sc, (card.cy() - ch * 0.5) * sc, cw * sc, ch * sc);
        self.host.set_backdrop_rounded(card_px, plan::CARD_R * s * sc, k);
    }

    fn at(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    /// The button at a point (one that can be pressed now).
    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let i = self.plan.btns.iter().position(|r| r.contains(x - MARGIN, y - MARGIN))?;
        self.btns.get(i).filter(|b| b.on).map(|_| i)
    }

    /// Press button `i` in the hidden Windows box (the app gets the same answer as a click there).
    fn press(&mut self, i: usize) {
        let Some(b) = self.btns.get(i) else { return };
        // (it may have been held back since it was drawn)
        if !can_press(HWND(self.orig as _), b.hwnd) {
            self.sync();
            return;
        }
        unsafe {
            if self.task {
                // p580: a newer-style box's button is pressed as a screen reader presses it (Windows' accessibility
                // reader, by the button's name), on a thread of its own. Not with the task dialog's own "press this
                // button" message any more: Explorer's rename warning only looks like a task dialog, and in its own
                // box that message means something else (the rename went back after Yes). If the reader cannot, the
                // button itself is clicked. The alert waits to see the box close.
                let (dlg, bh, label, id) = (self.orig, b.hwnd, b.label.clone(), b.id);
                let started = std::thread::Builder::new().name("alert press".into()).spawn(move || {
                    let how = match invoke_button(dlg, bh, &label) {
                        Ok(()) => "Windows' accessibility reader".to_string(),
                        Err(why) => {
                            let _ = PostMessageW(Some(HWND(bh as _)), BM_CLICK, WPARAM(0), LPARAM(0));
                            format!("a click on the button itself (the reader could not: {why})")
                        }
                    };
                    crate::log!("alerts: pressed '{label}' (id {id}) in a newer-style box with {how}");
                });
                if started.is_err() {
                    let _ = PostMessageW(Some(HWND(bh as _)), BM_CLICK, WPARAM(0), LPARAM(0));
                }
            } else {
                let _ =
                    PostMessageW(Some(HWND(self.orig as _)), WM_COMMAND, WPARAM(b.id as u16 as usize), LPARAM(b.hwnd));
                // (Help opens help and the box stays: so does the alert)
                if b.id == 9 && self.btns.len() > 1 {
                    return;
                }
            }
        }
        self.pressed = Some((Instant::now(), i, false));
        self.motion.leave();
        self.tick();
    }

    /// The box after a press: true when the alert is done (it closed, or it stays open and must show again).
    fn after_press(&mut self, at: Instant, i: usize, again: bool) -> bool {
        let oh = HWND(self.orig as _);
        if !unsafe { IsWindow(Some(oh)).as_bool() && IsWindowVisible(oh).as_bool() } {
            // (it goes once it has faded out, at the latest after a second: the screen may be asleep)
            return !self.motion.now().2 || at.elapsed().as_millis() > 1000;
        }
        let ms = at.elapsed().as_millis();
        if self.task {
            // p578: a task dialog: if it has not closed, its button itself is clicked (p580: the same button, never
            // another way); if even that does not close it, the Windows box shows again (nobody is left stuck)
            if ms > 700 && !again {
                if let Some(b) = self.btns.get(i) {
                    unsafe {
                        let _ = PostMessageW(Some(HWND(b.hwnd as _)), BM_CLICK, WPARAM(0), LPARAM(0));
                    }
                }
                self.pressed = Some((at, i, true));
                return false;
            }
            if ms <= 1800 {
                return false;
            }
        } else {
            // p605: a message box closes at once; one whose app is still busy with the answer is waited for (it used to
            // flash up again after 0.14 s). One whose app has taken the answer and keeps it open shows again.
            if ms < 400 {
                return false;
            }
            if !answers(oh) && ms < 10_000 {
                return false;
            }
        }
        crate::log!(
            "alerts: the box from {} stayed open after a press: it shows again as Windows draws it",
            exe_name(oh)
        );
        true
    }

    /// Returns true when the alert is done and its window can go.
    fn message(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, bool) {
        let ok = (Some(LRESULT(0)), false);
        match msg {
            WM_ERASEBKGND => (Some(LRESULT(1)), false),
            WM_PAINT => {
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(self.hwnd), None);
                }
                self.draw(gfx);
                ok
            }
            // never takes the focus from the Windows box (so the keyboard still answers it)
            WM_MOUSEACTIVATE => (Some(LRESULT(MA_NOACTIVATE as isize)), false),
            WM_SYNC => {
                match wp.0 as u32 {
                    NAME => self.stale = true,
                    FRONT => self.level(),
                    _ => {}
                }
                self.sync();
                self.tick();
                ok
            }
            WM_TIMER if wp.0 == T_WATCH => {
                if let Some((at, i, again)) = self.pressed {
                    return (ok.0, self.after_press(at, i, again));
                }
                // the Windows box went away by itself (the app closed it, or the keyboard answered it)
                let oh = HWND(self.orig as _);
                if !unsafe { IsWindow(Some(oh)).as_bool() && IsWindowVisible(oh).as_bool() } {
                    self.motion.leave();
                    self.tick();
                    return ok;
                }
                if self.motion.leaving() {
                    return ok;
                }
                // (a notice missed while the app was busy)
                let before = (self.main, self.ring, self.front, self.letters);
                let on: u32 = self.btns.iter().zip(0..).map(|(b, i)| (b.on as u32) << i).sum();
                self.sync();
                let now: u32 = self.btns.iter().zip(0..).map(|(b, i)| (b.on as u32) << i).sum();
                if before != (self.main, self.ring, self.front, self.letters) || on != now {
                    self.tick();
                }
                if before.2 != self.front {
                    self.level();
                }
                // (a button went away: the box shows something else now)
                let lost = |b: &Btn| !unsafe { IsWindowVisible(HWND(b.hwnd as _)) }.as_bool();
                if self.btns.iter().any(lost) {
                    if self.task {
                        crate::log!(
                            "alerts: the box from {} changed: it shows again as Windows draws it",
                            exe_name(oh)
                        );
                        return (ok.0, true);
                    }
                    self.stale = true;
                }
                // (while its app is busy its words wait)
                if self.stale && answers(oh) {
                    self.stale = false;
                    return (ok.0, !self.reread(gfx));
                }
                ok
            }
            crate::window::WM_APP_FRAME => {
                if !self.ticking {
                    return (ok.0, false);
                }
                let now = crate::pacer::now();
                let dt = now.duration_since(self.last).as_secs_f32().min(0.1);
                self.last = now;
                let mut moving = self.motion.step(dt);
                for i in 0..self.looks.len() {
                    let to = self.look(i);
                    moving |= self.looks[i].step(to, dt);
                }
                moving |= self.scroll.step(dt);
                moving |= self.bar.step(dt);
                self.draw(gfx);
                crate::pacer::drawn(self.hwnd);
                if !moving {
                    self.ticking = false;
                    crate::pacer::rest(self.hwnd);
                    if self.motion.leaving() {
                        let Some((at, i, again)) = self.pressed else { return (ok.0, true) };
                        if self.after_press(at, i, again) {
                            return (ok.0, true);
                        }
                        // (its app is still busy with the answer: nothing of the alert is in the way of the pointer)
                        unsafe {
                            let _ = ShowWindow(self.hwnd, SW_HIDE);
                        }
                    }
                }
                ok
            }
            WM_MOUSEMOVE => {
                if let Some((from, win)) = self.drag {
                    let mut c = windows::Win32::Foundation::POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut c);
                        let (x, y) = (win.0 + c.x - from.0, win.1 + c.y - from.1);
                        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                        let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, flags);
                    }
                    return ok;
                }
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
                let (x, y) = self.at(lp);
                // (while a button is held only that one answers: off it, it lets go; back on it, it is held again)
                let h = self.hit(x, y).filter(|h| self.down.is_none_or(|d| d == *h));
                let words = Rect::new(MARGIN, MARGIN + self.plan.view.y, self.plan.w, self.plan.view.h);
                if (self.room() > 0.5 && self.bar.over(words.contains(x, y))) | (h != self.hot) {
                    self.hot = h;
                    self.tick();
                }
                ok
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                if self.hot.take().is_some() | self.bar.over(false) {
                    self.tick();
                }
                ok
            }
            WM_LBUTTONDOWN if !self.motion.leaving() => {
                let (x, y) = self.at(lp);
                self.down = self.hit(x, y);
                self.hot = self.down;
                let on_btn = self.plan.btns.iter().any(|r| r.contains(x - MARGIN, y - MARGIN));
                if !on_btn && Rect::new(MARGIN, MARGIN, self.plan.w, self.plan.h).contains(x, y) {
                    // (held by the card, it moves: what is behind it can be read before answering)
                    let mut c = windows::Win32::Foundation::POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut c);
                    }
                    let r = self.rect();
                    self.drag = Some(((c.x, c.y), (r.left, r.top)));
                }
                unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(self.hwnd);
                }
                self.tick();
                ok
            }
            WM_LBUTTONUP => {
                let (x, y) = self.at(lp);
                let h = self.hit(x, y);
                let d = self.down.take();
                let moved = self.drag.take().is_some();
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                }
                if h.is_some() && h == d && !self.motion.leaving() {
                    self.press(h.unwrap_or(0));
                }
                if moved {
                    self.rescale(gfx);
                }
                self.hot = h;
                self.tick();
                ok
            }
            // (the pointer was taken away: nothing is pressed)
            WM_CAPTURECHANGED => {
                if self.down.take().is_some() || self.drag.take().is_some() {
                    self.tick();
                }
                ok
            }
            WM_MOUSEWHEEL => {
                let d = (wp.0 >> 16) as u16 as i16 as f32;
                let room = self.room();
                if room > 0.5 {
                    self.scroll.turn(-d / 120.0 * 48.0, d % 120.0 != 0.0, room);
                    self.bar.moved();
                    self.tick();
                }
                ok
            }
            // (the screen's scale changed, or the box is on another screen)
            WM_DPICHANGED => {
                if self.drag.is_none() {
                    self.rescale(gfx);
                }
                ok
            }
            // (Windows went light or dark)
            WM_SETTINGCHANGE => {
                let dark = !light_mode();
                if dark != self.dark {
                    self.dark = dark;
                    self.draw(gfx);
                }
                (None, false)
            }
            _ => (None, false),
        }
    }

    /// Drawn at the scale of the screen it is on now.
    fn rescale(&mut self, gfx: &Gfx) {
        let s = scale_at(self.hwnd);
        if (s - self.scale).abs() > 0.01 {
            self.scale = s;
            self.refit(gfx);
        }
    }
}

/// p605: the line under a button's access letter (shown while Alt is held: Alt and the letter press it).
fn underline(p: &mut Painter, r: Rect, b: &Btn, white: bool) {
    let Some((before, letter)) = b.letter.map(|i| (&b.label[..i], &b.label[i..])) else { return };
    let Some(c) = letter.chars().next() else { return };
    let st = TextStyle::new(13.0, Color::white(1.0)).medium();
    let all = p.measure(&b.label, &st);
    let x = r.cx() - all.0 * 0.5 + p.measure(before, &st).0;
    let w = p.measure(&letter[..c.len_utf8()], &st).0;
    let c = if white { Color::white(0.9) } else { Color::black(0.8) };
    p.fill_rect(Rect::new(x, r.cy() + all.1 * 0.5 - 2.5, w, 1.0), c);
}

impl Drop for Alert {
    fn drop(&mut self) {
        crate::pacer::rest(self.hwnd);
        for h in self.hooks {
            if h != 0 {
                unsafe {
                    let _ = UnhookWinEvent(HWINEVENTHOOK(h as _));
                }
            }
        }
        // (the Windows box, if it is still there, shows again as it was)
        let oh = HWND(self.orig as _);
        if unsafe { IsWindow(Some(oh)).as_bool() } {
            unhide_box(oh, self.orig_ex);
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// A message for an alert's window (None: not one of ours, or nothing to do).
pub fn handle(gfx: &Gfx, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    // p579: (an "Open with" picker's window)
    if let Some(out) = crate::openwith::handle(gfx, hwnd, msg, wp, lp) {
        return out;
    }
    ALERTS.with(|a| {
        let mut list = a.try_borrow_mut().ok()?;
        let i = list.iter().position(|al| al.hwnd == hwnd)?;
        let (out, done) = list[i].message(gfx, msg, wp, lp);
        if done {
            let al = list.remove(i);
            drop(list);
            drop(al);
            watch_front();
        }
        out
    })
}

/// Every alert goes and its Windows box shows again (the app is closing, or the alerts were turned off).
pub fn close_all() {
    let all: Vec<Alert> = ALERTS.with(|a| a.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default());
    drop(all);
    watch_front();
    crate::openwith::close_all();
    // p579: and any box made invisible early shows again
    let early: Vec<isize> = EARLY.with(|e| e.borrow().iter().map(|(x, _)| *x).collect());
    for h in early {
        release(h);
    }
}

/// After Windows lost the graphics device: each alert draws with the new one.
pub fn recover(gfx: &Gfx) {
    crate::openwith::recover(gfx);
    ALERTS.with(|a| {
        if let Ok(mut list) = a.try_borrow_mut() {
            for al in list.iter_mut() {
                let _ = al.host.set_rendering_device(gfx);
                if let Ok(r) = Res::new(gfx) {
                    al.res = r;
                }
                al.draw(gfx);
            }
        }
    });
}

pub(crate) fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(alert_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("Alert"),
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
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, 4);
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        Ok(hwnd)
    }
}

extern "system" fn alert_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::window::with_app(|a| a.alert_message(hwnd, msg, wp, lp)).flatten()
    }));
    if msg == WM_LBUTTONDOWN {
        // p605: a click on an alert gives its box the keyboard, as a click on the box would. (Asked for here, with
        // nothing held: the app's other windows are told at once that the keyboard went elsewhere.)
        let orig = ALERTS.with(|a| {
            a.try_borrow()
                .ok()
                .and_then(|a| a.iter().find(|al| al.hwnd == hwnd).map(|al| (al.orig, al.motion.leaving())))
        });
        if let Some((orig, false)) = orig {
            let oh = HWND(orig as _);
            unsafe {
                if GetForegroundWindow() != oh && IsWindow(Some(oh)).as_bool() {
                    let _ = SetForegroundWindow(oh);
                }
            }
        }
    }
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod light_or_dark {
    use super::both_light;

    /// p635: dark as soon as either of Windows' two settings is dark; an older Windows only has the one for apps.
    #[test]
    fn a_dark_pc_is_dark_everywhere() {
        assert!(both_light(Some(true), Some(true)) && both_light(Some(true), None));
        assert!(
            !both_light(Some(true), Some(false)) && !both_light(Some(false), Some(true)) && !both_light(None, None)
        );
    }
}
