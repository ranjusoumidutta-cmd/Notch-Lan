//! The genie effect, as on a Mac: a window that is minimized pours down into its icon in the dock, its lower edge first, through
//! a funnel; clicking the icon pours it back out (the window is put back when it has arrived, so the real window takes over
//! from the picture without a jump).
//!
//! How. The glass has the newest picture of the screen anyway: the window's part of it is copied, and that picture is bent by a
//! small program on the graphics card (see `pour`). p619: it is copied before the window goes: when a mouse button goes down
//! near the buttons of its title bar, or when this app is about to minimize it (the swipe, the dock, the menu bar, Siri). Until
//! p618 it was copied when Windows said that the window was being minimized; by then the window had mostly left the screen
//! already, and it only shrank into its icon. When it has gone, the picture is kept in memory as a JPEG (a few hundred
//! kilobytes) for the way back, for the last few minimized windows. Where there is no such picture (a second screen, the glass
//! switched off, a window minimized with the keyboard or from under another) Windows' own live picture of the window pours in
//! the same shape, in a few dozen strips. Nothing runs between minimizes, and what else changes on the screen as a window
//! goes (the dock, the menu bar, the widgets) is drawn when it has arrived (`after`).
//!
//! p621: Windows' own minimize animation would be seen beside it, so it is switched off for the moment in which a window goes or
//! comes back (`hush`): as a mouse button goes down near a window's buttons, as this app is about to minimize or restore one, and
//! while a Windows key is held. All the rest of the time it is on, for with it Windows also moves the windows that open and close.
//! (It was off for as long as Notch-Land ran, and apps came and went without any motion.)

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_LOWEST,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetSystemMetrics, GetWindow, GetWindowDisplayAffinity, GetWindowLongW, GetWindowPlacement, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer, PeekMessageW, PostMessageW,
    PostThreadMessageW, RegisterClassExW, SetTimer, SetWindowPos, ShowWindow, ShowWindowAsync, GA_ROOT, GWL_EXSTYLE,
    GWL_STYLE, GW_HWNDPREV, HWND_TOPMOST, MSG, PM_NOREMOVE, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED, SW_SHOWMINNOACTIVE, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT,
    WM_APP, WM_QUIT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME,
};

use crate::gfx::Gfx;
use crate::glasscap::Early;
use crate::host::Host;
use crate::live::{Live, Px};
use crate::pour::{Pic, Pourer, Way};

/// p612: how long the window takes to pour into the dock and out of it (seconds: what goes is quicker than what comes),
/// and how quickly it can be sent the other way on its way (its speed's change, a second).
const DUR_IN: f32 = 0.46;
const DUR_OUT: f32 = 0.48;
const TURN: f32 = 30.0;
/// p612: so many windows pour at the same time; more minimized at once than that just go.
const RUNS_MOST: usize = 4;
/// p619: as long as this many pour, no other joins them with Windows' live picture (each of those is moved in dozens of strips).
const LIVE_MOST: usize = 2;
/// p617: so long a window waits for its picture (seconds) before it goes without one, and so many pictures are kept.
const WAIT_MOST: f32 = 0.20;
const KEEP_MOST: usize = 8;
/// p619: a picture taken before its window goes is kept for so long (ms). A window that has just come to the front is given a
/// moment to be seen first (ms).
const SHOT_MS: u32 = 2500;
const FRONT_MS: u32 = 70;
/// How far from the upper right corner of a window its buttons may be (dips: to the left and down).
const BUTTONS: (f32, f32) = (230.0, 56.0);
/// p621: how wide one of them is.
const BUTTON_W: f32 = 46.0;
/// p619: a window without such a picture pours in so many strips (one for so many pixels of its height, within these limits).
const STRIP: f32 = 14.0;
const STRIPS: (f32, f32) = (20.0, 72.0);
/// A picture has come.
const WM_PIC: u32 = WM_APP + 9;
/// p618: a window is being minimized (its handle); one that was put back has done what that asks of it (which run).
const WM_GOES: u32 = WM_APP + 10;
const WM_IS_BACK: u32 = WM_APP + 11;
/// p619: pictures were taken of windows that may go (1: those there are, are of no use any more).
const WM_SHOTS: u32 = WM_APP + 12;
/// They are not needed any more.
const T_SHOTS: usize = 1;
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_CAPTURESTART: u32 = 0x0008;
const EVENT_SYSTEM_MOVESIZESTART: u32 = 0x000A;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;

static ON: AtomicBool = AtomicBool::new(false);
/// Windows' own minimize animation before Notch-Land changed it (-1: not changed).
static ORIG_ANIM: AtomicI32 = AtomicI32::new(-1);
/// p621: Windows may move the windows that open and close (the setting), and its animations are off for a moment (`hush`).
static MOTION: AtomicBool = AtomicBool::new(true);
static HUSHED: AtomicBool = AtomicBool::new(false);
/// For how long at least (milliseconds); the message that begins it anew, and the one that begins it (the watching thread's).
const HUSH_MS: u32 = 650;
const WM_HUSH: u32 = WM_APP + 13;
const WM_WIN_KEY: u32 = WM_APP + 14;

// The system settings, declared here with exactly the types Windows uses.
#[repr(C)]
#[allow(dead_code)]
struct AnimInfo {
    size: u32,
    min_animate: i32,
}

#[link(name = "user32")]
extern "system" {
    #[link_name = "SystemParametersInfoW"]
    fn spi(action: u32, param: u32, pv: *mut c_void, ini: u32) -> i32;
}

const SPI_GETANIMATION: u32 = 0x0048;
const SPI_SETANIMATION: u32 = 0x0049;

/// p612: how far a window has poured (0: the whole window, 1: all of it in the icon), how fast (a second) and where to
/// (1 into the dock, 0 out of it). Sent the other way half way it slows down, turns and goes back, with no jump.
#[derive(Clone, Copy, Debug)]
struct Flow {
    t: f32,
    v: f32,
    to: f32,
}

impl Flow {
    fn new(out: bool) -> Self {
        let (t, to) = if out { (1.0, 0.0) } else { (0.0, 1.0) };
        let mut f = Self { t, v: 0.0, to };
        f.v = f.pace();
        f
    }

    /// The speed it goes at toward where it is sent.
    fn pace(&self) -> f32 {
        if self.to > 0.5 {
            1.0 / DUR_IN
        } else {
            -1.0 / DUR_OUT
        }
    }

    /// `dt` seconds on. True once it is there.
    fn step(&mut self, dt: f32) -> bool {
        self.v += (self.pace() - self.v).clamp(-TURN * dt, TURN * dt);
        self.t = (self.t + self.v * dt).clamp(0.0, 1.0);
        self.t == self.to
    }
}

/// What a window on its way is shown with.
enum Look {
    /// Nothing yet, and since when: a kept picture is being unpacked, or the window is not minimized yet (Windows' live picture
    /// of it shows nothing before that).
    Wait(Instant),
    /// The picture.
    Pic(Pic),
    /// p619: Windows' live picture, in strips. (Until p617 it was up to 240: far too much for Windows to move in every frame.)
    Strips(Vec<Live>),
}

/// A window on its way into the dock or out of it.
struct Run {
    id: u32,
    hwnd: HWND,
    look: Look,
    flow: Flow,
    began: Instant,
    last: Instant,
    /// Where it was (screen pixels) and where it goes, and whether `seen.part` has been fitted to Windows' picture of the window.
    way: Way,
    seen: Seen,
    fitted: bool,
    /// The picture taken before it went, for the way back.
    early: Option<Early>,
    /// It has been seen minimized (one put back by something else meanwhile stops pouring), and since when.
    iconic: Option<Instant>,
    /// Poured back out: the window is being put back, and when it was.
    out: bool,
    back: Option<Instant>,
}

/// What the picture is drawn with: a window over the screen it pours on, and the program.
struct Gear {
    dev: ID3D11Device,
    hwnd: HWND,
    host: Host,
    pourer: Option<Pourer>,
    /// Where it lies (screen pixels), and whether it shows.
    at: RECT,
    seen: bool,
}

/// The picture of a minimized window, kept for the way back.
struct Kept {
    hwnd: isize,
    jpg: Arc<Vec<u8>>,
    seen: Seen,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
/// Kept pictures, unpacked again: for which run, the rows, the width and the height.
type Unpacked = (u32, Vec<u8>, u32, u32);
static BACK: Mutex<Vec<Unpacked>> = Mutex::new(Vec::new());

/// p619: a window that may be minimized in a moment, and its picture.
struct Shot {
    win: isize,
    seen: Seen,
    pic: Early,
}

/// Such pictures, on their way to the app's own thread.
static SHOTS: Mutex<Vec<Shot>> = Mutex::new(Vec::new());
/// Windows this app minimizes itself, and since when (what is to pour of them does so already).
static PLAIN: Mutex<Vec<(isize, Instant)>> = Mutex::new(Vec::new());
/// The window that is told about them (`overlay`), and the thread that sees windows go.
static TELL: AtomicIsize = AtomicIsize::new(0);
static WATCH: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static OVERLAY: Cell<isize> = const { Cell::new(0) };
    static RUNS: RefCell<Vec<Run>> = const { RefCell::new(Vec::new()) };
    static GEAR: RefCell<Option<Gear>> = const { RefCell::new(None) };
    static NOTCH: Cell<isize> = const { Cell::new(0) };
    static COUNT: Cell<u32> = const { Cell::new(0) };
    /// p619: the pictures there are of windows that may go, ready to be drawn.
    static READY: RefCell<Vec<(Shot, Pic)>> = const { RefCell::new(Vec::new()) };
    /// What waits until nothing pours any more: the window, its message and the message's number (see `after`).
    static LATER: RefCell<Vec<(isize, u32, usize)>> = const { RefCell::new(Vec::new()) };
}

/// p617: what the pictures are drawn with (made once, when the effect is on), and the notch, which stays in front.
pub fn equip(gfx: &Gfx, compositor: &windows::UI::Composition::Compositor, notch: HWND) {
    NOTCH.with(|n| n.set(notch.0 as isize));
    if GEAR.with(|g| g.borrow().is_some()) {
        return;
    }
    let made = make_window(w!("Dynamic Notch Genie Picture")).and_then(|hwnd| {
        let host = Host::new_shared(hwnd, gfx, 64, 64, compositor.clone()).ok()?;
        Some(Gear { dev: gfx.d3d.clone(), hwnd, host, pourer: None, at: RECT::default(), seen: false })
    });
    if made.is_some() {
        crate::pour::prepare();
    }
    GEAR.with(|g| *g.borrow_mut() = made);
}

/// The graphics card was lost and found again.
pub fn recover(gfx: &Gfx) {
    finish();
    READY.with(|r| r.borrow_mut().clear());
    GEAR.with(|g| {
        if let Some(g) = g.borrow_mut().as_mut() {
            let _ = g.host.set_rendering_device(gfx);
            g.dev = gfx.d3d.clone();
            g.pourer = None;
        }
    });
}

/// Turns the effect on or off (from the settings; called on the app's thread at start and when settings change).
/// `motion`: Windows moves the windows that open and close.
pub fn configure(on: bool, motion: bool) {
    ON.store(on, Relaxed);
    MOTION.store(motion, Relaxed);
    if on {
        if WATCH.load(Relaxed) == 0 && overlay().is_some() {
            watch();
        }
        // (nobody to put it back after a moment: then off for good, as it was before 621)
        set_windows_anim(motion && WATCH.load(Relaxed) != 0);
    } else {
        set_windows_anim(true);
        let t = WATCH.swap(0, Relaxed);
        if t != 0 {
            unsafe {
                let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        KEPT.lock().unwrap_or_else(|p| p.into_inner()).clear();
        READY.with(|r| r.borrow_mut().clear());
    }
}

/// p619: something pours just now.
pub fn pouring() -> bool {
    RUNS.with(|r| r.try_borrow().is_ok_and(|r| !r.is_empty()))
}

/// p619: posts the message to a window of this thread: at once, or when nothing pours any more. (A window that goes brings
/// another to the front: the dock, the menu bar and the widgets all had their work with that while it poured.)
pub fn after(hwnd: HWND, msg: u32, wp: usize) {
    if pouring() {
        LATER.with(|l| {
            let mut l = l.borrow_mut();
            let it = (hwnd.0 as isize, msg, wp);
            if !l.contains(&it) {
                l.push(it);
            }
        });
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(0));
    }
}

/// Puts Windows' own minimize animation back (when Notch-Land quits).
pub fn shutdown() {
    finish();
    set_windows_anim(true);
}

/// Windows' window animations off (`false`, the old setting kept) or as the user has them (`true`). Only for this
/// session: nothing is written to the user's settings.
fn set_windows_anim(on: bool) {
    HUSHED.store(!on, Relaxed);
    unsafe {
        let mut ai = AnimInfo { size: std::mem::size_of::<AnimInfo>() as u32, min_animate: 0 };
        if ORIG_ANIM.load(Relaxed) < 0 {
            // (p621: as it is written in the user's settings: what is set just now may still be off from the last time, when the app
            // did not get to put it back)
            let own = crate::winset::windows_move();
            let now = spi(SPI_GETANIMATION, ai.size, &mut ai as *mut _ as *mut c_void, 0) != 0 && ai.min_animate != 0;
            ORIG_ANIM.store(i32::from(own.unwrap_or(now)), Relaxed);
        }
        ai.min_animate = if on { ORIG_ANIM.load(Relaxed) } else { 0 };
        spi(SPI_SETANIMATION, ai.size, &mut ai as *mut _ as *mut c_void, 0);
    }
}

/// p621: a window is about to be minimized or put back by this app (or may be, in a moment): Windows does not animate that as well.
/// From any thread; it ends by itself.
pub fn hush() {
    let t = WATCH.load(Relaxed);
    if !ON.load(Relaxed) || !MOTION.load(Relaxed) || t == 0 {
        return;
    }
    // (first the one who ends it)
    if unsafe { PostThreadMessageW(t, WM_HUSH, WPARAM(0), LPARAM(0)) }.is_ok() && !HUSHED.load(Relaxed) {
        set_windows_anim(false);
    }
}

/// p621: a Windows key went down (Windows+M, D and the arrows minimize and bring back): the same, without waiting for anything.
pub fn win_key() {
    let t = WATCH.load(Relaxed);
    if t != 0 && ON.load(Relaxed) && MOTION.load(Relaxed) {
        unsafe {
            let _ = PostThreadMessageW(t, WM_WIN_KEY, WPARAM(0), LPARAM(0));
        }
    }
}

/// p621: a key or button is still held that may end in a window being minimized.
fn held_still() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_LWIN, VK_RBUTTON, VK_RWIN};
    // (either mouse button: they may be swapped)
    [VK_LBUTTON, VK_RBUTTON, VK_LWIN, VK_RWIN].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

/// p618: a thread of its own is told when a window starts to be minimized: the app's own may be busy drawing just then. p619: and
/// when a mouse button goes down in a window, to take the picture before that. (It sleeps between two of these.)
fn watch() {
    let (say, hear) = std::sync::mpsc::channel();
    let made = std::thread::Builder::new().name("genie-watch".into()).stack_size(256 * 1024).spawn(move || unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        FRONT.with(|f| f.set((GetForegroundWindow().0 as isize, Instant::now())));
        let of = |e: u32| SetWinEventHook(e, e, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let hooks = [
            of(EVENT_SYSTEM_FOREGROUND),
            of(EVENT_SYSTEM_CAPTURESTART),
            of(EVENT_SYSTEM_MOVESIZESTART),
            of(EVENT_SYSTEM_MINIMIZESTART),
        ];
        let mut m = MSG::default();
        // (so that it has a queue before anybody tells it to stop)
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        let _ = say.send(GetCurrentThreadId());
        // (p621: the timer that ends the hush, while there is one)
        let mut loud = 0usize;
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if m.hwnd.is_invalid() && matches!(m.message, WM_HUSH | WM_WIN_KEY) {
                if m.message == WM_WIN_KEY && !HUSHED.load(Relaxed) {
                    set_windows_anim(false);
                }
                loud = SetTimer(None, loud, HUSH_MS, None);
                continue;
            }
            if m.message == WM_TIMER && m.hwnd.is_invalid() && loud != 0 && m.wParam.0 == loud {
                if held_still() {
                    continue;
                }
                let _ = KillTimer(None, loud);
                loud = 0;
                if ON.load(Relaxed) && MOTION.load(Relaxed) {
                    set_windows_anim(true);
                }
                continue;
            }
            if m.message == WM_TIMER && m.hwnd.is_invalid() {
                // (a window that had just come to the front when the button went down: now it is seen whole)
                let _ = KillTimer(None, m.wParam.0);
                let win = SOON.with(|s| s.replace(0));
                if win != 0 && GetForegroundWindow().0 as isize == win {
                    look(win);
                }
                continue;
            }
            DispatchMessageW(&m);
        }
        for h in hooks {
            let _ = UnhookWinEvent(h);
        }
    });
    if made.is_ok() {
        WATCH.store(hear.recv().unwrap_or(0), Relaxed);
    }
}

thread_local! {
    /// (the watching thread's) the window in front and since when, and the one whose picture is to be taken in a moment
    static FRONT: Cell<(isize, Instant)> = Cell::new((0, Instant::now()));
    static SOON: Cell<isize> = const { Cell::new(0) };
}

unsafe extern "system" fn on_event(_h: HWINEVENTHOOK, e: u32, hwnd: HWND, obj: i32, _c: i32, _t: u32, _ms: u32) {
    if e == EVENT_SYSTEM_FOREGROUND {
        FRONT.with(|f| f.set((hwnd.0 as isize, Instant::now())));
        return;
    }
    if e == EVENT_SYSTEM_CAPTURESTART {
        pressed(hwnd);
        return;
    }
    if e == EVENT_SYSTEM_MOVESIZESTART {
        // (it is somewhere else, or another size, when it goes)
        SOON.with(|s| s.set(0));
        let _ = PostMessageW(Some(HWND(TELL.load(Relaxed) as *mut c_void)), WM_SHOTS, WPARAM(1), LPARAM(0));
        return;
    }
    // only whole windows (OBJID_WINDOW), never Notch-Land's own, never tool windows
    // (with Windows' "Animation effects" off nothing pours)
    if obj != 0 || hwnd.0.is_null() || !ON.load(Relaxed) || crate::anim::still() {
        return;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    // (p621: but for Siri and Settings, which are apps in the dock)
    let mine = pid == std::process::id() && crate::dock::own_app(hwnd).is_none();
    if mine || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) != 0 {
        return;
    }
    let win = hwnd.0 as isize;
    {
        let mut plain = PLAIN.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(i) = plain.iter().position(|p| p.0 == win) {
            if plain.remove(i).1.elapsed().as_secs_f32() < 2.0 {
                return;
            }
        }
    }
    // (p621: nobody knew that this one would go: Windows animates it, and two at a time would be seen)
    if !HUSHED.load(Relaxed) {
        return;
    }
    let tell = HWND(TELL.load(Relaxed) as *mut c_void);
    let _ = PostMessageW(Some(tell), WM_GOES, WPARAM(win as usize), LPARAM(pid as isize));
}

/// p619: a window took hold of the mouse: a button went down in it. Near the buttons of its title bar it may be minimized as soon
/// as that button is let go: its picture is taken now, a tenth of a second before.
fn pressed(hwnd: HWND) {
    if hwnd.0.is_null() || !ON.load(Relaxed) || crate::anim::still() {
        return;
    }
    unsafe {
        let top = GetAncestor(hwnd, GA_ROOT);
        let mut p = windows::Win32::Foundation::POINT::default();
        if top.is_invalid() || GetCursorPos(&mut p).is_err() {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(top, Some(&mut pid));
        let mine = pid == std::process::id() && crate::dock::own_app(top).is_none();
        let Some(seen) = window_seen(top).filter(|s| !mine && by_buttons(s, (p.x, p.y))) else { return };
        // (p621: on the X: it closes, and Windows shows that)
        if on_the_x(&seen, (p.x, p.y)) {
            return;
        }
        hush();
        let (front, since) = FRONT.with(|f| f.get());
        if front == top.0 as isize && since.elapsed().as_millis() >= u128::from(FRONT_MS) {
            look(front);
        } else {
            // (this very click brought it to the front)
            SOON.with(|s| s.set(top.0 as isize));
            SetTimer(None, 0, FRONT_MS, None);
        }
    }
}

/// Whether the point is where a window has its buttons.
fn by_buttons(s: &Seen, p: (i32, i32)) -> bool {
    let (left, down) = ((s.at.right - p.0) as f32 / s.scale, (p.1 - s.at.top) as f32 / s.scale);
    (0.0..=BUTTONS.0).contains(&left) && (0.0..=BUTTONS.1).contains(&down)
}

/// p621: on the last of those buttons, the one that closes the window.
fn on_the_x(s: &Seen, p: (i32, i32)) -> bool {
    ((s.at.right - p.0) as f32 / s.scale) < BUTTON_W
}

/// p619: this window is about to be minimized (or may be, in a moment): its picture is taken. Nothing is waited for; from any
/// thread.
pub fn look(win: isize) {
    if !ON.load(Relaxed) || crate::anim::still() {
        return;
    }
    hush();
    if let Some(shot) = early(win) {
        SHOTS.lock().unwrap_or_else(|p| p.into_inner()).push(shot);
        unsafe {
            let _ = PostMessageW(Some(HWND(TELL.load(Relaxed) as *mut c_void)), WM_SHOTS, WPARAM(0), LPARAM(0));
        }
    }
}

/// The window's part of the newest picture of the screen, if that is a picture of it.
fn early(win: isize) -> Option<Shot> {
    let hwnd = HWND(win as *mut c_void);
    // (a window that is kept out of pictures of the screen would only be a hole in this one)
    let mut hidden = 0u32;
    let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut hidden) };
    if hidden != 0 || unsafe { IsIconic(hwnd).as_bool() } {
        return None;
    }
    let seen = window_seen(hwnd)?;
    if covered(hwnd, &seen.at) {
        return None;
    }
    let r = seen.at;
    let pic = crate::glasscap::cut_early((seen.mon.left, seen.mon.top), [r.left, r.top, r.right, r.bottom])?;
    Some(Shot { win, seen, pic })
}

/// Whether another program's window lies over a part of it. (This app's own are not in the pictures of the screen.)
fn covered(hwnd: HWND, at: &RECT) -> bool {
    let meets =
        |b: &RECT| at.left < b.right - 2 && b.left < at.right - 2 && at.top < b.bottom - 2 && b.top < at.bottom - 2;
    let mut h = hwnd;
    for _ in 0..400 {
        let Ok(over) = (unsafe { GetWindow(h, GW_HWNDPREV) }) else { return false };
        h = over;
        let mut pid = 0u32;
        unsafe {
            // (what only shows something over the others, as tips and overlays do, does not count)
            let light = (WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0;
            if !IsWindowVisible(h).as_bool() || GetWindowLongW(h, GWL_EXSTYLE) as u32 & light != 0 {
                continue;
            }
            GetWindowThreadProcessId(h, Some(&mut pid));
        }
        // (as it is seen: the invisible borders of two windows side by side do lie over each other)
        let lies = || crate::spaces::frame_of(h).is_some_and(|r| meets(&r));
        if pid != std::process::id() && lies() && !crate::openwith::cloaked(h) {
            return true;
        }
    }
    false
}

/// p619: pictures have come of windows that may be minimized in a moment: they are made ready to be drawn. `none`: the ones
/// there are, are of no use any more.
fn shots(none: bool) {
    let new = std::mem::take(&mut *SHOTS.lock().unwrap_or_else(|p| p.into_inner()));
    READY.with(|r| {
        let mut r = r.borrow_mut();
        if none {
            r.clear();
            return;
        }
        for shot in new {
            r.retain(|o| o.0.win != shot.win);
            if let Some(pic) = ready(&shot) {
                r.push((shot, pic));
            }
        }
        let over = r.len().saturating_sub(RUNS_MOST);
        r.drain(..over);
    });
    if let Some(ov) = overlay() {
        unsafe { SetTimer(Some(ov), T_SHOTS, SHOT_MS, None) };
    }
}

/// The picture as it is drawn, and what it is drawn with.
fn ready(shot: &Shot) -> Option<Pic> {
    GEAR.with(|g| {
        let mut g = g.borrow_mut();
        let g = g.as_mut()?;
        if g.pourer.is_none() {
            g.pourer = Pourer::new(&g.dev);
        }
        if !g.seen {
            // (the window it is shown on gave its memory back after the last time)
            let m = shot.seen.mon;
            let _ = g.host.resize(m.right - m.left, m.bottom - m.top);
            let _ = g.host.buffer();
        }
        Pic::open(&g.dev, shot.pic.handle()?, shot.pic.w, shot.pic.h)
    })
}

/// p618: a window is being minimized (`on_event` told so).
fn goes(win: isize, pid: u32) {
    let shot = READY.with(|r| {
        let mut r = r.borrow_mut();
        r.iter().position(|r| r.0.win == win).map(|i| r.remove(i))
    });
    start(HWND(win as *mut c_void), pid, false, shot);
}

/// p618: minimizes these windows (three fingers down the touchpad): the ones in `clear` (nothing lies over them) pour into the
/// dock, a few at most; the others are under those and simply go. Their pictures are taken before anything moves.
pub fn send_down(all: &[isize], clear: &[isize]) {
    let win = |h: isize| HWND(h as *mut c_void);
    if ON.load(Relaxed) && !crate::anim::still() {
        {
            let now = Instant::now();
            let mut plain = PLAIN.lock().unwrap_or_else(|p| p.into_inner());
            plain.retain(|p| p.1.elapsed().as_secs_f32() < 2.0);
            plain.extend(all.iter().map(|h| (*h, now)));
        }
        // (all the pictures first: nothing has moved then)
        let shots: Vec<_> = clear.iter().take(RUNS_MOST).map(|&h| (h, early(h))).collect();
        for (h, shot) in shots {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(win(h), Some(&mut pid)) };
            let shot = shot.and_then(|s| ready(&s).map(|p| (s, p)));
            start(win(h), pid, false, shot);
        }
    }
    hush();
    // (the lowest first, and the one in front last: else each one that goes would bring the next to the front)
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    for &h in all.iter().rev().filter(|h| **h != front) {
        unsafe {
            let _ = ShowWindowAsync(win(h), SW_SHOWMINNOACTIVE);
        }
    }
    if all.contains(&front) {
        unsafe {
            let _ = ShowWindowAsync(win(front), SW_MINIMIZE);
        }
    }
}

/// The dock was clicked for a minimized window: it pours back out of its icon and is put back when it arrives.
/// False when there is nothing to do (the effect is off, or the window is not minimized): the caller brings the
/// window up itself then.
pub fn restore(win: isize) -> bool {
    if win == 0 || !ON.load(Relaxed) || crate::anim::still() {
        return false;
    }
    let hwnd = HWND(win as *mut c_void);
    unsafe {
        if !IsIconic(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        start(hwnd, pid, true, None)
    }
}

/// The see-through window over all the screens that Windows' live pictures are shown on (made once).
fn overlay() -> Option<HWND> {
    let have = OVERLAY.with(|o| o.get());
    if have != 0 {
        return Some(HWND(have as *mut c_void));
    }
    let hwnd = make_window(w!("Dynamic Notch Genie"))?;
    OVERLAY.with(|o| o.set(hwnd.0 as isize));
    TELL.store(hwnd.0 as isize, Relaxed);
    Some(hwnd)
}

fn make_window(title: windows::core::PCWSTR) -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("DynamicNotchGenie"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("DynamicNotchGenie"),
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
        )
        .ok()
    }
}

extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == crate::window::WM_APP_FRAME {
        tick();
        crate::pacer::drawn(hwnd);
        return LRESULT(0);
    }
    if msg == WM_PIC {
        arrived();
        return LRESULT(0);
    }
    if msg == WM_GOES {
        goes(wp.0 as isize, lp.0 as u32);
        return LRESULT(0);
    }
    if msg == WM_SHOTS || (msg == WM_TIMER && wp.0 == T_SHOTS) {
        unsafe {
            let _ = KillTimer(Some(hwnd), T_SHOTS);
        }
        shots(msg == WM_TIMER || wp.0 == 1);
        return LRESULT(0);
    }
    if msg == WM_IS_BACK {
        RUNS.with(|r| {
            if let Some(run) = r.borrow_mut().iter_mut().find(|r| r.hwnd.0 as isize == wp.0 as isize && r.out) {
                run.back = Some(Instant::now());
            }
        });
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn info(mon: HMONITOR) -> Option<MONITORINFO> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool().then_some(mi)
}

/// p617: a window as it is seen on its screen.
#[derive(Clone, Copy)]
struct Seen {
    /// Where (screen pixels), and its screen (and how many pixels a dip is there).
    at: RECT,
    mon: RECT,
    scale: f32,
    /// The whole window with its invisible border (its size), and what is seen of it in there.
    whole: (i32, i32),
    part: Px,
    round: f32,
}

/// Where the window is, or was before it was minimized.
fn window_seen(hwnd: HWND) -> Option<Seen> {
    unsafe {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = GetWindowPlacement(hwnd, &mut wp);
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mi = info(mon)?;
        let (mut dpi, mut _y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _y);
        // (a window that can be sized has an invisible border to take hold of, left, right and below)
        let edge = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        // a maximized window fills the work area; p619: any other that is still there is where Windows sees it (one put at
        // half the screen too: its placement says where it was before); one that has gone was where its placement says (those
        // numbers are counted from the work area's corner)
        let iconic = IsIconic(hwnd).as_bool();
        let full = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 || (iconic && wp.flags.0 & 0x2 != 0);
        let here = if full || iconic { None } else { crate::spaces::frame_of(hwnd) };
        let (frame, whole, part) = if full {
            let r = mi.rcWork;
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            (r, (w + 2 * edge, h + 2 * edge), Px { l: edge, t: edge, r: edge + w, b: edge + h })
        } else if let Some(r) = here {
            let mut o = r;
            let _ = GetWindowRect(hwnd, &mut o);
            let part = Px { l: r.left - o.left, t: r.top - o.top, r: r.right - o.left, b: r.bottom - o.top };
            (r, (o.right - o.left, o.bottom - o.top), part)
        } else {
            let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
            let r = wp.rcNormalPosition;
            let r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
            let e = if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0 { (edge - 1).max(0) } else { 0 };
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let seen = RECT { left: r.left + e, top: r.top, right: r.right - e, bottom: r.bottom - e };
            (seen, (w, h), Px { l: e, t: 0, r: w - e, b: h - e })
        };
        // (what lay past the screen's edge was not seen)
        let m = mi.rcMonitor;
        let at = RECT {
            left: frame.left.max(m.left),
            top: frame.top.max(m.top),
            right: frame.right.min(m.right),
            bottom: frame.bottom.min(m.bottom),
        };
        let part = Px {
            l: part.l + at.left - frame.left,
            t: part.t + at.top - frame.top,
            r: part.r + at.right - frame.right,
            b: part.b + at.bottom - frame.bottom,
        };
        // (Windows does not round one that fills the screen from top to bottom)
        let tall = at.top <= mi.rcWork.top && at.bottom >= mi.rcWork.bottom;
        let scale = dpi as f32 / 96.0;
        let round = if full || tall || at != frame || !round_corners() { 0.0 } else { 8.0 * scale };
        (at.right - at.left > 40 && at.bottom - at.top > 40).then_some(Seen { at, mon: m, scale, whole, part, round })
    }
}

/// Windows 11 rounds its windows' corners.
fn round_corners() -> bool {
    static ROUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ROUND.get_or_init(|| crate::winset::windows_build() >= 22000)
}

/// Starts the effect for the window (`reverse`: out of the dock instead of into it). False when it cannot run.
/// `shot`: its picture from just before it went.
/// p612: one that is on its way already is turned round where it is; others on their way go on beside it.
fn start(hwnd: HWND, pid: u32, reverse: bool, shot: Option<(Shot, Pic)>) -> bool {
    let known = RUNS.with(|r| {
        let mut r = r.borrow_mut();
        let run = r.iter_mut().find(|r| r.hwnd == hwnd && !r.out)?;
        run.flow.to = if reverse { 0.0 } else { 1.0 };
        Some(())
    });
    if known.is_some() {
        return true;
    }
    // (its picture may still lie over the window that was just put back)
    drop_run(hwnd);
    let win = hwnd.0 as isize;
    let was = KEPT.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|k| reverse && k.hwnd == win).map(|k| k.seen);
    let was = was.or_else(|| shot.as_ref().map(|s| s.0.seen));
    if RUNS.with(|r| r.borrow().len()) >= if was.is_some() { RUNS_MOST } else { LIVE_MOST } {
        return false;
    }
    let Some(ov) = overlay() else { return false };
    // (where it was when its picture was taken, now or before it went)
    let Some(now) = window_seen(hwnd) else { return false };
    // (its screen may be another one by now)
    let seen = was.filter(|w| w.mon == now.mon).unwrap_or(now);
    // where it goes: its icon in the dock, or the bottom middle of its screen
    let m = seen.mon;
    let to =
        crate::dock::spot_for(hwnd, pid).unwrap_or(((m.left + m.right) as f32 * 0.5, m.bottom as f32 - 30.0, 48.0));
    let at = seen.at;
    let way =
        Way { from: (at.left as f32, at.top as f32, (at.right - at.left) as f32, (at.bottom - at.top) as f32), to };
    let id = COUNT.with(|c| {
        c.set(c.get().wrapping_add(1));
        c.get()
    });
    let (early, look) = match shot {
        Some((shot, pic)) => (Some(shot.pic), Look::Pic(pic)),
        None => (None, Look::Wait(Instant::now())),
    };
    let mut run = Run {
        id,
        hwnd,
        look,
        flow: Flow::new(reverse),
        began: Instant::now(),
        last: Instant::now(),
        way,
        seen,
        fitted: false,
        early,
        iconic: None,
        out: false,
        back: None,
    };
    if reverse && !(GEAR.with(|g| g.borrow().is_some()) && unpack(hwnd, id, ov)) && !run.strips() {
        return false;
    }
    // (it has gone already: Windows' picture of it takes its place at once)
    if !reverse && run.early.is_none() && unsafe { IsIconic(hwnd).as_bool() } {
        run.strips();
    }
    let shows = matches!(run.look, Look::Pic(_));
    RUNS.with(|r| r.borrow_mut().push(run));
    let (vx, vy, vw, vh) = screens();
    unsafe {
        let _ = SetWindowPos(ov, Some(behind()), vx, vy, vw, vh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
    // (at once: the window itself goes in this very moment)
    if shows {
        paint();
    }
    crate::pacer::beat(ov);
    true
}

/// All the screens together (pixels: left, top, width, height).
fn screens() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// p617: what the pouring window goes behind: the dock (it slips in behind its icon), with the notch in front as well.
fn behind() -> HWND {
    unsafe {
        let seen = |h: HWND| {
            !h.is_invalid()
                && IsWindowVisible(h).as_bool()
                && GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
        };
        let notch = HWND(NOTCH.with(|n| n.get()) as *mut c_void);
        let dock = crate::dock::window();
        let stay = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        if seen(dock) {
            if seen(notch) {
                let _ = SetWindowPos(notch, Some(HWND_TOPMOST), 0, 0, 0, 0, stay);
            }
            return dock;
        }
        if seen(notch) {
            return notch;
        }
    }
    HWND_TOPMOST
}

/// The picture kept of a minimized window is unpacked on a thread (`WM_PIC` when it is there). False: there is none.
fn unpack(hwnd: HWND, id: u32, ov: HWND) -> bool {
    let kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    let Some(jpg) = kept.iter().find(|k| k.hwnd == hwnd.0 as isize).map(|k| k.jpg.clone()) else { return false };
    drop(kept);
    let tell = ov.0 as isize;
    std::thread::Builder::new()
        .name("genie-picture".into())
        .spawn(move || {
            com();
            let Some((px, w, h)) = crate::pour::unpack(&jpg) else { return };
            BACK.lock().unwrap_or_else(|p| p.into_inner()).push((id, px, w, h));
            unsafe {
                let _ = PostMessageW(Some(HWND(tell as *mut c_void)), WM_PIC, WPARAM(0), LPARAM(0));
            }
        })
        .is_ok()
}

fn com() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
}

/// The picture of a window that is minimized now is kept for the way back. (Read back from the graphics card and packed on a
/// thread that lets everything else go first. p619: only now: both were done while it poured.)
fn keep(hwnd: HWND, early: Early, seen: Seen) {
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("genie-keep".into()).spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
        com();
        let (w, h) = (early.w, early.h);
        let Some(jpg) = early.rows().and_then(|px| crate::pour::pack(&px, w, h)) else { return };
        drop(early);
        let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        kept.retain(|k| {
            let h = HWND(k.hwnd as *mut c_void);
            k.hwnd != hwnd && unsafe { IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() }
        });
        kept.push(Kept { hwnd, jpg: Arc::new(jpg), seen });
        let over = kept.len().saturating_sub(KEEP_MOST);
        kept.drain(..over);
    });
}

/// Pictures have come: the windows waiting for them start to pour.
fn arrived() {
    let mut new = false;
    for (id, px, w, h) in std::mem::take(&mut *BACK.lock().unwrap_or_else(|p| p.into_inner())) {
        let pic = GEAR.with(|g| Pic::new(&g.borrow().as_ref()?.dev, &px, w, h));
        let Some(pic) = pic else { continue };
        RUNS.with(|r| {
            let mut r = r.borrow_mut();
            let Some(run) = r.iter_mut().find(|r| r.id == id) else { return };
            if let Look::Wait(_) = run.look {
                run.look = Look::Pic(pic);
                run.last = crate::pacer::now();
                new = true;
            }
        });
    }
    if new {
        paint();
    }
}

/// Draws the pictures, and shows or hides the window they are on.
fn paint() {
    RUNS.with(|r| {
        let r = r.borrow();
        let mut jobs = Vec::new();
        let mut all: Option<RECT> = None;
        for run in r.iter() {
            let Look::Pic(pic) = &run.look else { continue };
            jobs.push(crate::pour::Job { pic, shape: run.way.at(run.flow.t), round: run.seen.round });
            // (its screen, and the one its icon is on)
            let to = windows::Win32::Foundation::POINT { x: run.way.to.0 as i32, y: run.way.to.1 as i32 };
            let icon =
                info(unsafe { MonitorFromPoint(to, MONITOR_DEFAULTTONEAREST) }).map_or(run.seen.mon, |m| m.rcMonitor);
            for m in [run.seen.mon, icon] {
                let a = all.unwrap_or(m);
                all = Some(RECT {
                    left: a.left.min(m.left),
                    top: a.top.min(m.top),
                    right: a.right.max(m.right),
                    bottom: a.bottom.max(m.bottom),
                });
            }
        }
        GEAR.with(|g| {
            let mut g = g.borrow_mut();
            let Some(g) = g.as_mut() else { return };
            let Some(at) = all else {
                g.hide();
                return;
            };
            if let Err(e) = g.draw(at, &jobs) {
                crate::log!("genie: drawing failed: {e}");
            }
        });
    });
}

impl Gear {
    fn draw(&mut self, at: RECT, jobs: &[crate::pour::Job]) -> windows::core::Result<()> {
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        self.host.resize(w, h)?;
        if self.pourer.is_none() {
            self.pourer = Pourer::new(&self.dev);
        }
        let Some(p) = self.pourer.as_ref() else { return Ok(()) };
        let onto = self.host.buffer()?;
        p.draw(&onto, w as u32, h as u32, (at.left as f32, at.top as f32), jobs)?;
        drop(onto);
        self.host.show()?;
        if !self.seen || self.at != at {
            self.seen = true;
            self.at = at;
            unsafe {
                let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
                let _ = SetWindowPos(self.hwnd, Some(behind()), at.left, at.top, w, h, flags);
            }
        }
        Ok(())
    }

    fn hide(&mut self) {
        if self.seen {
            self.seen = false;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

/// How long the picture stays over the window after it is back (so the real window has been drawn by then).
const HANDOVER: f32 = 0.06;

/// What a window on its way needs after a frame.
#[derive(PartialEq)]
enum Next {
    Go,
    PutBack,
    Done,
}

impl Run {
    fn step(&mut self, now: Instant) -> Next {
        if self.out {
            let there = self.back.is_some_and(|t| t.elapsed().as_secs_f32() >= HANDOVER);
            // (a program that does not answer: its picture does not stay for ever)
            return if there || self.last.elapsed().as_secs_f32() > 1.5 { Next::Done } else { Next::Go };
        }
        let iconic = unsafe { IsIconic(self.hwnd).as_bool() };
        if self.iconic.is_some() && !iconic {
            // something else brought the window back meanwhile: its picture has nothing to do any more
            return Next::Done;
        }
        if iconic && self.iconic.is_none() {
            self.iconic = Some(Instant::now());
        }
        let waited = self.began.elapsed().as_secs_f32();
        if let Look::Wait(since) = self.look {
            let into = self.flow.to > 0.5;
            if into && self.iconic.is_none() {
                return if waited < 0.5 { Next::Go } else { Next::Done };
            }
            if !into && since.elapsed().as_secs_f32() < WAIT_MOST {
                return Next::Go;
            }
            if !self.strips() {
                return self.arrive(now);
            }
            self.last = now;
        }
        // (the picture stays where it is until the window under it has gone)
        if self.iconic.is_none() && self.flow.to > 0.5 && self.flow.t <= 0.0 && waited < 0.15 {
            self.last = now;
            return Next::Go;
        }
        // (a frame that came late does not make it jump)
        let dt = now.duration_since(self.last).as_secs_f32().min(0.05);
        self.last = now.max(self.last);
        let there = self.flow.step(dt);
        self.place();
        if there {
            self.arrive(now)
        } else {
            Next::Go
        }
    }

    /// It is there: in the dock, or back where it was.
    fn arrive(&mut self, now: Instant) -> Next {
        if self.flow.to > 0.5 {
            return Next::Done;
        }
        self.out = true;
        self.last = now;
        Next::PutBack
    }

    /// p619: from now on it is shown with Windows' live picture of it, in strips.
    fn strips(&mut self) -> bool {
        let n = (self.way.from.3 / STRIP).clamp(STRIPS.0, STRIPS.1) as usize;
        let win = self.hwnd.0 as isize;
        let Some(ov) = overlay() else { return false };
        let Some(live) = (0..n).map(|_| Live::new(ov, win)).collect::<Option<Vec<_>>>() else { return false };
        if !self.fitted {
            self.fitted = true;
            self.seen.part = live[0].part(self.seen.whole, self.seen.part);
        }
        let src = self.seen.part;
        if src.r <= src.l || src.b <= src.t {
            return false;
        }
        self.look = Look::Strips(live);
        self.place();
        true
    }

    /// The live picture for this moment.
    fn place(&mut self) {
        let Look::Strips(live) = &mut self.look else { return };
        let (vx, vy, ..) = screens();
        let shape = self.way.at(self.flow.t);
        let n = live.len();
        for (i, l) in live.iter_mut().enumerate() {
            let (mut to, part) = strip(&shape, self.seen.part, i, n);
            (to.l, to.r, to.t, to.b) = (to.l - vx, to.r - vx, to.t - vy, to.b - vy);
            l.show(to, part, shape.fade);
        }
    }
}

/// p619: where the `i`th of `n` strips of a window lies (nothing of it is seen where it is squeezed to less than a pixel), and
/// which part of the window's picture `src` it shows. Each begins just where the one above it ends.
fn strip(shape: &crate::pour::Shape, src: Px, i: usize, n: usize) -> (Px, Px) {
    let share = |i: usize| i as f32 / n as f32;
    let (t, b) = (shape.height(share(i)).round(), shape.height(share(i + 1)).round());
    let (l, r) = shape.sides((t + b) * 0.5);
    let row = |i: usize| src.t + ((src.b - src.t) as f32 * share(i)).round() as i32;
    let part = Px { l: src.l, t: row(i), r: src.r, b: row(i + 1).max(row(i) + 1) };
    (Px { l: l.round() as i32, t: t as i32, r: (r.round() as i32).max(l.round() as i32 + 1), b: b as i32 }, part)
}

fn tick() {
    let now = crate::pacer::now();
    // (putting a window back waits for its program: nothing is borrowed then)
    let (mut back, mut done) = (Vec::new(), Vec::new());
    RUNS.with(|r| {
        for run in r.borrow_mut().iter_mut() {
            match run.step(now) {
                Next::Go => {}
                Next::PutBack => back.push(run.hwnd),
                Next::Done => done.push(run.hwnd),
            }
        }
    });
    for hwnd in back {
        // arrived: the real window comes back under the picture, which goes a moment later
        // (p618: on a thread: a window can take a third of a second to come, and everything else stood still until then)
        let (win, tell) = (hwnd.0 as isize, TELL.load(Relaxed));
        let sent = std::thread::Builder::new().name("genie-back".into()).spawn(move || {
            bring_back(HWND(win as *mut c_void));
            unsafe {
                let _ = PostMessageW(Some(HWND(tell as *mut c_void)), WM_IS_BACK, WPARAM(win as usize), LPARAM(0));
            }
        });
        if sent.is_err() {
            bring_back(hwnd);
        }
    }
    for hwnd in done {
        drop_run(hwnd);
    }
    paint();
    if RUNS.with(|r| r.borrow().is_empty()) {
        hide();
    }
}

/// The picture of window `hwnd` goes, if there is one.
fn drop_run(hwnd: HWND) {
    let run = RUNS.with(|r| {
        let mut r = r.borrow_mut();
        r.iter().position(|r| r.hwnd == hwnd).map(|i| r.remove(i))
    });
    let Some(run) = run else { return };
    // (it is in the dock now: its picture is kept for the way back; one that is back needs none)
    if run.flow.to > 0.5 && run.flow.t >= 1.0 {
        if let Some(early) = run.early {
            keep(hwnd, early, run.seen);
        }
    } else {
        KEPT.lock().unwrap_or_else(|p| p.into_inner()).retain(|k| k.hwnd != hwnd.0 as isize);
    }
}

/// Puts a minimized window back and brings it to the front.
fn bring_back(hwnd: HWND) {
    hush();
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    }
    crate::sys::activate_window(hwnd.0 as isize);
}

/// Nothing pours any more: the overlay hides, and no more frames.
fn hide() {
    GEAR.with(|g| {
        if let Some(g) = g.borrow_mut().as_mut() {
            g.hide();
        }
    });
    let ov = OVERLAY.with(|o| o.get());
    if ov != 0 {
        crate::pacer::rest(HWND(ov as *mut c_void));
        unsafe {
            let _ = ShowWindow(HWND(ov as *mut c_void), SW_HIDE);
        }
    }
    // (now there is time for what waited)
    for (h, msg, wp) in LATER.with(|l| std::mem::take(&mut *l.borrow_mut())) {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), msg, WPARAM(wp), LPARAM(0));
        }
    }
}

/// Ends the effect at once: the pictures go away and the overlay hides.
fn finish() {
    let runs = RUNS.with(|r| std::mem::take(&mut *r.borrow_mut()));
    hide();
    for run in runs {
        // stopped before it arrived: the window still comes back
        if run.flow.to < 0.5 && !run.out {
            bring_back(run.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pours_in_and_out_in_time() {
        for (out, dur) in [(false, DUR_IN), (true, DUR_OUT)] {
            let mut f = Flow::new(out);
            let mut n = 0;
            while !f.step(1.0 / 60.0) {
                n += 1;
                assert!(n < 120);
            }
            assert!((n as f32 / 60.0 - dur).abs() < 0.04, "{n}");
        }
    }

    /// p619: the strips lie under each other without a gap or an overlap all the way, show the whole window, and end in the icon.
    #[test]
    fn strips_make_one_window() {
        let way = Way { from: (100.0, 80.0, 1200.0, 700.0), to: (960.0, 1050.0, 48.0) };
        let src = Px { l: 8, t: 0, r: 1208, b: 700 };
        for t in 0..=40 {
            let shape = way.at(t as f32 / 40.0);
            let v: Vec<_> = (0..50).map(|i| strip(&shape, src, i, 50)).collect();
            for (a, b) in v.iter().zip(&v[1..]) {
                assert!(a.0.b == b.0.t && a.1.b == b.1.t && a.0.b >= a.0.t && a.1.b > a.1.t, "{a:?} {b:?}");
            }
            assert_eq!((v[0].1.t, v[49].1.b), (0, 700));
            if t == 0 {
                assert!(v.iter().all(|s| (s.0.l, s.0.r) == (100, 1300)) && (v[0].0.t, v[49].0.b) == (80, 780));
            }
            if t == 40 {
                assert!(v.iter().all(|s| s.0.l >= 930 && s.0.r <= 990 && s.0.t >= 1020 && s.0.b <= 1080));
            }
        }
    }

    /// p619: a press on a window's buttons is one, on a maximized window and on a screen with large dots too; one in the window
    /// or on the left of its title is not.
    #[test]
    fn only_a_press_near_the_buttons_takes_a_picture() {
        // (p621: the last button closes the window: that is Windows' to show)
        let at = RECT { left: 0, top: 0, right: 1500, bottom: 900 };
        let part = Px { l: 0, t: 0, r: 1500, b: 900 };
        let s = Seen { at, mon: at, scale: 1.5, whole: (1500, 900), part, round: 0.0 };
        assert!(on_the_x(&s, (1490, 10)) && on_the_x(&s, (1433, 10)));
        assert!(!on_the_x(&s, (1430, 10)) && !on_the_x(&s, (1300, 10)));
        let mut s = Seen {
            at: RECT { left: 100, top: 50, right: 1100, bottom: 700 },
            mon: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            whole: (1016, 658),
            part: Px::default(),
            round: 8.0,
        };
        assert!(by_buttons(&s, (980, 60)) && by_buttons(&s, (1099, 50)) && by_buttons(&s, (900, 80)));
        assert!(!by_buttons(&s, (980, 200)) && !by_buttons(&s, (300, 60)) && !by_buttons(&s, (1140, 60)));
        s.scale = 2.0;
        assert!(by_buttons(&s, (700, 150)));
    }

    #[test]
    fn turned_round_without_a_jump() {
        let mut f = Flow::new(false);
        for _ in 0..12 {
            f.step(1.0 / 60.0);
        }
        f.to = 0.0;
        let (mut last, mut v, mut n) = (f.t, f.v, 0);
        while !f.step(1.0 / 60.0) {
            assert!((f.t - last).abs() < 0.05, "a jump from {last} to {}", f.t);
            assert!((f.v - v).abs() <= TURN / 60.0 + 1e-3);
            (last, v, n) = (f.t, f.v, n + 1);
            assert!(n < 120);
        }
        assert_eq!(f.t, 0.0);
    }
}
