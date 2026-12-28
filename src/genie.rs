//! The genie effect, as on a Mac: a window that is minimized pours down into its icon in the dock, its lower edge first, through
//! a funnel; clicking the icon pours it back out (the window is put back when it has arrived, so the real window takes over
//! from the picture without a jump).
//!
//! p618: how. The glass has the newest picture of the screen anyway. The moment a window starts to be minimized its part of that
//! picture is copied, so it shows the window as it was a moment before it went, and that picture is bent by a small program on
//! the graphics card (see `pour`). (p617 put Windows' live picture of the window in one of the app's own windows and took a new
//! picture of the screen. But the glass keeps all of the app's windows out of those pictures, so what poured was the wallpaper.)
//! When it has gone, the picture is kept in memory as a JPEG (a few hundred kilobytes) for the way back, for the last few
//! minimized windows. Where there is no such picture (a second screen, the glass switched off, a window that lay under another)
//! Windows' live picture of the window glides into the icon in one piece. Nothing runs between minimizes.
//!
//! While it is on, Windows' own minimize animation is switched off for this session (only for as long as Notch-Land
//! runs: it is put back when Notch-Land quits or the effect is turned off, and Windows forgets the change at sign
//! out anyway).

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
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowDisplayAffinity, GetWindowLongW, GetWindowPlacement, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, PeekMessageW, PostMessageW, PostThreadMessageW, RegisterClassExW, SetWindowPos, ShowWindow,
    ShowWindowAsync, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, MSG, PM_NOREMOVE, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED, SW_SHOWMINNOACTIVE,
    WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WM_APP, WM_QUIT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME,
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
/// p617: so long a window waits for its picture (seconds) before it goes without one, and so many pictures are kept.
const WAIT_MOST: f32 = 0.20;
const KEEP_MOST: usize = 8;
/// p618: once it is minimized for so long (seconds) the screen is looked at once more: is the window's picture not only what
/// lay behind it? So many rows of it are compared.
const LOOK_AGAIN: f32 = 0.05;
const ROWS: i32 = 24;
/// A picture has come.
const WM_PIC: u32 = WM_APP + 9;
/// p618: a window is being minimized (its handle); one that was put back has done what that asks of it (which run).
const WM_GOES: u32 = WM_APP + 10;
const WM_IS_BACK: u32 = WM_APP + 11;
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;

static ON: AtomicBool = AtomicBool::new(false);
/// Windows' own minimize animation before Notch-Land changed it (-1: not changed).
static ORIG_ANIM: AtomicI32 = AtomicI32::new(-1);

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
    /// p618: Windows' live picture, in one piece. (It was up to 240 slices: far too much for Windows to move in every frame.)
    Glide(Live),
}

/// A window on its way into the dock or out of it.
struct Run {
    id: u32,
    hwnd: HWND,
    look: Look,
    flow: Flow,
    began: Instant,
    last: Instant,
    /// Where it was and where it goes (screen pixels), its screen, and the part of Windows' live picture that is seen of it.
    way: Way,
    mon: RECT,
    src: Px,
    /// The window's size with its invisible border, until `src` has been fitted to Windows' picture (see `Live::part`).
    whole: Option<(i32, i32)>,
    /// How round its corners are (pixels).
    round: f32,
    /// The picture as it came, to be kept for the way back.
    raw: Option<(Vec<u8>, u32, u32)>,
    /// p618: whether the picture is still to be looked at (is it the window, or only what lay behind it?), and some rows of the
    /// screen where the window was, once it had gone.
    check: Check,
    /// It has been seen minimized (one put back by something else meanwhile stops pouring), and since when.
    iconic: Option<Instant>,
    /// Poured back out: the window is being put back, and when it was.
    out: bool,
    back: Option<Instant>,
}

/// p618: see `Run::check`.
enum Check {
    /// Nothing to look at (any more).
    Done,
    /// To be asked for once the window has gone, asked for, and the rows that came.
    Ask,
    Asked,
    Came(Vec<u8>),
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
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
/// Kept pictures, unpacked again: for which run, the rows, the width and the height.
type Unpacked = (u32, Vec<u8>, u32, u32);
static BACK: Mutex<Vec<Unpacked>> = Mutex::new(Vec::new());

/// p618: the pictures of windows that are being minimized, from the thread that sees them go (`watch`): the window, and its
/// picture on the graphics card; and the same a moment later as rows (window, rows, width, height).
static GOING: Mutex<Vec<(isize, Early)>> = Mutex::new(Vec::new());
static ROWS_OF: Mutex<Vec<(isize, Vec<u8>, u32, u32)>> = Mutex::new(Vec::new());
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
    GEAR.with(|g| {
        if let Some(g) = g.borrow_mut().as_mut() {
            let _ = g.host.set_rendering_device(gfx);
            g.dev = gfx.d3d.clone();
            g.pourer = None;
        }
    });
}

/// Turns the effect on or off (from the settings; called on the app's thread at start and when settings change).
pub fn configure(on: bool) {
    ON.store(on, Relaxed);
    if on {
        if WATCH.load(Relaxed) == 0 && overlay().is_some() {
            watch();
        }
        set_windows_anim(false);
    } else {
        set_windows_anim(true);
        let t = WATCH.swap(0, Relaxed);
        if t != 0 {
            unsafe {
                let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        KEPT.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

/// Puts Windows' own minimize animation back (when Notch-Land quits).
pub fn shutdown() {
    finish();
    set_windows_anim(true);
}

/// Windows' minimize animation off (`false`, the old setting kept) or back as it was (`true`). Only for this
/// session: nothing is written to the user's settings.
fn set_windows_anim(restore: bool) {
    unsafe {
        let mut ai = AnimInfo { size: std::mem::size_of::<AnimInfo>() as u32, min_animate: 0 };
        if restore {
            let orig = ORIG_ANIM.swap(-1, Relaxed);
            if orig >= 0 {
                ai.min_animate = orig;
                spi(SPI_SETANIMATION, ai.size, &mut ai as *mut _ as *mut c_void, 0);
            }
        } else {
            if ORIG_ANIM.load(Relaxed) < 0 && spi(SPI_GETANIMATION, ai.size, &mut ai as *mut _ as *mut c_void, 0) != 0 {
                ORIG_ANIM.store(ai.min_animate, Relaxed);
            }
            ai.min_animate = 0;
            spi(SPI_SETANIMATION, ai.size, &mut ai as *mut _ as *mut c_void, 0);
        }
    }
}

/// p618: a thread of its own is told when a window starts to be minimized: the app's own may be busy drawing just then, and by
/// the time it looks the window is gone from the picture of the screen. (It sleeps between two minimizes.)
fn watch() {
    let (say, hear) = std::sync::mpsc::channel();
    let made = std::thread::Builder::new().name("genie-watch".into()).stack_size(256 * 1024).spawn(move || unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        FRONT.with(|f| f.set(GetForegroundWindow().0 as isize));
        let of = |e: u32| SetWinEventHook(e, e, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let hooks = [of(EVENT_SYSTEM_FOREGROUND), of(EVENT_SYSTEM_MINIMIZESTART)];
        let mut m = MSG::default();
        // (so that it has a queue before anybody tells it to stop)
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        let _ = say.send(GetCurrentThreadId());
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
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
    /// (the watching thread's) the window in front, before what is told now
    static FRONT: Cell<isize> = const { Cell::new(0) };
}

unsafe extern "system" fn on_event(_h: HWINEVENTHOOK, e: u32, hwnd: HWND, obj: i32, _c: i32, _t: u32, _ms: u32) {
    if e == EVENT_SYSTEM_FOREGROUND {
        FRONT.with(|f| f.set(hwnd.0 as isize));
        return;
    }
    // only whole windows (OBJID_WINDOW), never Notch-Land's own, never tool windows
    // (with Windows' "Animation effects" off nothing pours)
    if obj != 0 || hwnd.0.is_null() || !ON.load(Relaxed) || crate::anim::still() {
        return;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == std::process::id() || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) != 0 {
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
    // (one that was not in front may have lain under another: that one would be in its picture)
    let pic = if FRONT.with(|f| f.get()) == win { early(hwnd) } else { None };
    let tell = TELL.load(Relaxed);
    if let Some(pic) = &pic {
        GOING.lock().unwrap_or_else(|p| p.into_inner()).push((win, pic.clone()));
    }
    let _ = PostMessageW(Some(HWND(tell as *mut c_void)), WM_GOES, WPARAM(win as usize), LPARAM(pid as isize));
    // (its picture is under way: now its rows, which take a moment)
    if let Some(pic) = pic {
        rows_for(win, pic, tell);
    }
}

/// The window's part of the newest picture of the screen, if that is a picture of it.
fn early(hwnd: HWND) -> Option<Early> {
    // (a window that is kept out of pictures of the screen would only be a hole in this one)
    let mut hidden = 0u32;
    let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut hidden) };
    if hidden != 0 {
        return None;
    }
    let seen = window_seen(hwnd)?;
    let r = seen.at;
    crate::glasscap::cut_early((seen.mon.left, seen.mon.top), [r.left, r.top, r.right, r.bottom])
}

/// The rows of the picture just taken of `win`, for the way back (`keep`) and for the second look at it (`Check`).
fn rows_for(win: isize, pic: Early, tell: isize) {
    let Some(px) = pic.rows() else { return };
    ROWS_OF.lock().unwrap_or_else(|p| p.into_inner()).push((win, px, pic.w, pic.h));
    unsafe {
        let _ = PostMessageW(Some(HWND(tell as *mut c_void)), WM_PIC, WPARAM(0), LPARAM(0));
    }
}

/// p618: a window is being minimized (`on_event` told so).
fn goes(win: isize, pid: u32) {
    let pic = {
        let mut g = GOING.lock().unwrap_or_else(|p| p.into_inner());
        let pic = g.iter().position(|g| g.0 == win).map(|i| g.remove(i).1);
        if g.len() > 8 {
            g.clear();
        }
        pic
    };
    start(HWND(win as *mut c_void), pid, false, pic);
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
        let mut rows = Vec::new();
        for &h in clear.iter().take(RUNS_MOST) {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(win(h), Some(&mut pid)) };
            let pic = early(win(h));
            rows.extend(pic.clone().map(|p| (h, p)));
            start(win(h), pid, false, pic);
        }
        RUNS.with(|r| {
            // (these were taken in time for sure)
            r.borrow_mut()
                .iter_mut()
                .filter(|r| all.contains(&(r.hwnd.0 as isize)))
                .for_each(|r| r.check = Check::Done);
        });
        let tell = TELL.load(Relaxed);
        if !rows.is_empty() {
            let _ = std::thread::Builder::new().name("genie-rows".into()).spawn(move || {
                rows.into_iter().for_each(|(h, p)| rows_for(h, p, tell));
            });
        }
    }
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
struct Seen {
    /// Where (screen pixels), and its screen.
    at: RECT,
    mon: RECT,
    /// The whole window with its invisible border (its size), and what is seen of it in there.
    whole: (i32, i32),
    part: Px,
    round: f32,
}

/// Where the window was before it was minimized.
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
        // a maximized window filled the work area; a normal one is where its placement says (those numbers are
        // counted from the work area's corner)
        let full = wp.flags.0 & 0x2 != 0 || wp.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        let (frame, whole, part) = if full {
            let r = mi.rcWork;
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            (r, (w + 2 * edge, h + 2 * edge), Px { l: edge, t: edge, r: edge + w, b: edge + h })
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
        let round = if full || at != frame || !round_corners() { 0.0 } else { 8.0 * dpi as f32 / 96.0 };
        (at.right - at.left > 40 && at.bottom - at.top > 40).then_some(Seen { at, mon: m, whole, part, round })
    }
}

/// Windows 11 rounds its windows' corners.
fn round_corners() -> bool {
    static ROUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ROUND.get_or_init(|| crate::winset::windows_build() >= 22000)
}

/// Starts the effect for the window (`reverse`: out of the dock instead of into it). False when it cannot run.
/// `pic`: its picture from just before it went.
/// p612: one that is on its way already is turned round where it is; others on their way go on beside it.
fn start(hwnd: HWND, pid: u32, reverse: bool, pic: Option<Early>) -> bool {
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
    if RUNS.with(|r| r.borrow().len()) >= RUNS_MOST {
        return false;
    }
    let Some(ov) = overlay() else { return false };
    let Some(seen) = window_seen(hwnd) else { return false };
    // where it goes: its icon in the dock, or the bottom middle of its screen
    let m = seen.mon;
    let to = crate::dock::spot_for(&crate::dock::exe_of(pid)).unwrap_or((
        (m.left + m.right) as f32 * 0.5,
        m.bottom as f32 - 30.0,
        48.0,
    ));
    let at = seen.at;
    let way =
        Way { from: (at.left as f32, at.top as f32, (at.right - at.left) as f32, (at.bottom - at.top) as f32), to };
    let id = COUNT.with(|c| {
        c.set(c.get().wrapping_add(1));
        c.get()
    });
    let gone = pic.and_then(|p| {
        let share = p.handle()?;
        GEAR.with(|g| Pic::open(&g.borrow().as_ref()?.dev, share, p.w, p.h))
    });
    let mut run = Run {
        id,
        hwnd,
        check: if gone.is_some() { Check::Ask } else { Check::Done },
        look: gone.map_or(Look::Wait(Instant::now()), Look::Pic),
        flow: Flow::new(reverse),
        began: Instant::now(),
        last: Instant::now(),
        way,
        mon: m,
        src: seen.part,
        whole: Some(seen.whole),
        round: seen.round,
        raw: None,
        iconic: None,
        out: false,
        back: None,
    };
    if reverse && !(GEAR.with(|g| g.borrow().is_some()) && unpack(hwnd, id, ov)) && !run.glide() {
        return false;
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

/// The picture of a window that is minimized now is kept for the way back (packed on a thread).
fn keep(hwnd: HWND, raw: (Vec<u8>, u32, u32)) {
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("genie-keep".into()).spawn(move || {
        com();
        let Some(jpg) = crate::pour::pack(&raw.0, raw.1, raw.2) else { return };
        let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        kept.retain(|k| {
            let h = HWND(k.hwnd as *mut c_void);
            k.hwnd != hwnd && unsafe { IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() }
        });
        kept.push(Kept { hwnd, jpg: Arc::new(jpg) });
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
                run.raw = Some((px, w, h));
                new = true;
            }
        });
    }
    // p618: the rows of a window that pours into the dock, and the screen where it was
    let rows = std::mem::take(&mut *ROWS_OF.lock().unwrap_or_else(|p| p.into_inner()));
    RUNS.with(|r| {
        let mut r = r.borrow_mut();
        for (win, px, w, h) in rows {
            if let Some(run) = r.iter_mut().find(|r| r.hwnd.0 as isize == win && r.flow.to > 0.5) {
                run.raw = Some((px, w, h));
            }
        }
        while let Some(c) = crate::glasscap::take_cut() {
            if let Some(run) = r.iter_mut().find(|r| r.id == c.id) {
                run.check = Check::Came(c.px);
            }
        }
        r.iter_mut().for_each(Run::judge);
    });
    if new {
        paint();
    }
}

/// p618: whether a picture shows nothing but what is there without the window: `rows` of the screen from its middle, taken when
/// the window had gone (both blue, green, red and one unused byte; `w` points wide).
fn only_behind(pic: &[u8], w: u32, h: u32, rows: &[u8]) -> bool {
    let row = w as usize * 4;
    let from = (h as usize / 2) * row;
    let Some(own) = pic.get(from..from + rows.len()) else { return false };
    if rows.is_empty() || rows.len() % row != 0 {
        return false;
    }
    let (mut all, mut other) = (0usize, 0usize);
    for (a, b) in own.chunks_exact(4).zip(rows.chunks_exact(4)).step_by(3) {
        all += 1;
        other += usize::from((0..3).any(|i| a[i].abs_diff(b[i]) > 10));
    }
    other * 50 < all
}

/// Draws the pictures, and shows or hides the window they are on.
fn paint() {
    RUNS.with(|r| {
        let r = r.borrow();
        let mut jobs = Vec::new();
        let mut all: Option<RECT> = None;
        for run in r.iter() {
            let Look::Pic(pic) = &run.look else { continue };
            jobs.push(crate::pour::Job { pic, shape: run.way.at(run.flow.t), round: run.round });
            // (its screen, and the one its icon is on)
            let to = windows::Win32::Foundation::POINT { x: run.way.to.0 as i32, y: run.way.to.1 as i32 };
            let icon = info(unsafe { MonitorFromPoint(to, MONITOR_DEFAULTTONEAREST) }).map_or(run.mon, |m| m.rcMonitor);
            for m in [run.mon, icon] {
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
            if !self.glide() {
                return self.arrive(now);
            }
            self.last = now;
        }
        // (the picture stays where it is until the window under it has gone)
        if self.iconic.is_none() && self.flow.to > 0.5 && self.flow.t <= 0.0 && waited < 0.15 {
            self.last = now;
            return Next::Go;
        }
        self.look_again();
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

    /// p618: once the window has gone, some rows of the screen where it was are asked for (see `judge`).
    fn look_again(&mut self) {
        let gone = self.iconic.is_some_and(|t| t.elapsed().as_secs_f32() >= LOOK_AGAIN);
        if !gone || !matches!(self.check, Check::Ask) {
            return;
        }
        self.check = Check::Done;
        // (the picture itself must not be in there: the glass keeps the app's windows out of what it sees)
        let own = GEAR.with(|g| g.borrow().as_ref().map(|g| g.hwnd));
        let mut out = 0u32;
        let out = own.is_some_and(|h| unsafe { GetWindowDisplayAffinity(h, &mut out) }.is_ok() && out != 0);
        if let (true, Some(ov)) = (out, overlay()) {
            let (x, y, w, h) = self.way.from;
            let (l, t) = (x as i32, y as i32 + h as i32 / 2);
            self.check = Check::Asked;
            crate::glasscap::want_cut(self.id, [l, t, l + w as i32, t + ROWS], ov, WM_PIC);
        }
    }

    /// p618: were the window's picture and the screen without the window the same, the picture came too late: it is let go, and
    /// Windows' live picture of the window takes over.
    fn judge(&mut self) {
        let (Check::Came(rows), Some((px, w, h))) = (&self.check, &self.raw) else { return };
        let late = only_behind(px, *w, *h, rows);
        self.check = Check::Done;
        if late {
            crate::log!("genie: the picture came too late, the window had gone: Windows' live picture is used");
            self.raw = None;
            self.glide();
        }
    }

    /// p618: from now on it is shown with Windows' live picture of it, in one piece.
    fn glide(&mut self) -> bool {
        let Some(live) = overlay().and_then(|ov| Live::new(ov, self.hwnd.0 as isize)) else { return false };
        if let Some(whole) = self.whole.take() {
            self.src = live.part(whole, self.src);
        }
        if self.src.r <= self.src.l || self.src.b <= self.src.t {
            return false;
        }
        self.look = Look::Glide(live);
        self.place();
        true
    }

    /// The live picture for this moment.
    fn place(&mut self) {
        let (vx, vy, ..) = screens();
        let ((x, y, w, h), fade) = gliding(&self.way, self.flow.t);
        let Look::Glide(live) = &mut self.look else { return };
        let mut to = crate::live::px(crate::util::Rect::new(x, y, w, h));
        (to.l, to.r, to.t, to.b) = (to.l - vx, to.r - vx, to.t - vy, to.b - vy);
        live.show(to, self.src, fade);
    }
}

/// p618: where a window in one piece is, `t` of the way into its icon (its left, top, width and height), and how solid.
fn gliding(way: &Way, t: f32) -> ((f32, f32, f32, f32), f32) {
    let ease = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let (x, y, w, h) = way.from;
    let (tx, ty, s) = way.to;
    let e = ease(t);
    let k = crate::anim::lerp(1.0, 0.8 * s / w.max(h).max(1.0), e);
    let (cx, cy) = (crate::anim::lerp(x + w * 0.5, tx, e), crate::anim::lerp(y + h * 0.5, ty, e));
    ((cx - w * k * 0.5, cy - h * k * 0.5, w * k, h * k), 1.0 - ease((t - 0.72) / 0.28))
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
    crate::glasscap::drop_cut(run.id);
    // (it is in the dock now: its picture is kept for the way back; one that is back needs none)
    if run.flow.to > 0.5 && run.flow.t >= 1.0 {
        if let Some(raw) = run.raw {
            keep(hwnd, raw);
        }
    } else {
        KEPT.lock().unwrap_or_else(|p| p.into_inner()).retain(|k| k.hwnd != hwnd.0 as isize);
    }
}

/// Puts a minimized window back and brings it to the front.
fn bring_back(hwnd: HWND) {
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
        crate::glasscap::drop_cut(run.id);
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

    /// p618: a picture that shows only what lay behind the window is told from one of the window.
    #[test]
    fn a_picture_that_came_too_late_is_noticed() {
        let (w, h) = (300u32, 200u32);
        let desk = |x: u32, y: u32| [(x / 2) as u8, y as u8, 90, 0];
        let page = |x: u32, y: u32| if (x / 9 + y / 5) % 7 == 0 { [20, 20, 20, 0] } else { [250, 250, 250, 0] };
        let of = |f: &dyn Fn(u32, u32) -> [u8; 4], from: u32, n: u32| -> Vec<u8> {
            let mut v = Vec::new();
            for y in from..from + n {
                for x in 0..w {
                    v.extend(f(x, y));
                }
            }
            v
        };
        let gone = of(&desk, h / 2, ROWS as u32);
        assert!(only_behind(&of(&desk, 0, h), w, h, &gone));
        assert!(!only_behind(&of(&page, 0, h), w, h, &gone));
        // (nothing to compare: the picture is believed)
        assert!(!only_behind(&of(&desk, 0, h), w, h, &[]));
        assert!(!only_behind(&of(&desk, 0, 100), w, 100, &of(&desk, 50, 80)));
    }

    /// p618: in one piece it goes straight and evenly from its place into the icon, and never grows.
    #[test]
    fn a_window_in_one_piece_glides_into_its_icon() {
        let way = Way { from: (100.0, 80.0, 1200.0, 700.0), to: (960.0, 1050.0, 48.0) };
        assert_eq!(gliding(&way, 0.0), ((100.0, 80.0, 1200.0, 700.0), 1.0));
        let ((x, y, w, h), fade) = gliding(&way, 1.0);
        assert!(((x + w * 0.5) - 960.0).abs() < 0.01 && ((y + h * 0.5) - 1050.0).abs() < 0.01 && fade == 0.0);
        assert!((w - 38.4).abs() < 0.01 && (w / h - 1200.0 / 700.0).abs() < 0.01);
        let mut last = 1200.0;
        for i in 1..=60 {
            let ((_, _, w, _), _) = gliding(&way, i as f32 / 60.0);
            assert!(w <= last && last - w < 40.0);
            last = w;
        }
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
