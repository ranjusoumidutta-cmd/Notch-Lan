//! The genie effect, as on a Mac: a window that is minimized pours down into its icon in the dock, its lower edge first, through
//! a funnel; clicking the icon pours it back out (the window is put back when it has arrived, so the real window takes over
//! from the picture without a jump).
//!
//! p617: how. The window just minimized is shown where it was for a moment (Windows' own live picture of it, the one the
//! taskbar's previews use), a sharp picture of that is taken from the pictures of the screen the glass is made from, and that
//! picture is bent by a small program on the graphics card (see `pour`). When it has gone, the picture is kept in memory as a
//! JPEG (a few hundred kilobytes) for the way back, for the last few minimized windows. Where there is no such picture (a
//! second screen, the glass switched off, several windows at once) the window is shown in thin slices of Windows' live picture.
//! Nothing runs between minimizes.
//!
//! While it is on, Windows' own minimize animation is switched off for this session (only for as long as Notch-Land
//! runs: it is put back when Notch-Land quits or the effect is turned off, and Windows forgets the change at sign
//! out anyway).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, GetWindowDisplayAffinity, GetWindowLongW, GetWindowPlacement,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW, RegisterClassExW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, SW_RESTORE, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WM_APP, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    WS_THICKFRAME,
};

use crate::gfx::Gfx;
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
/// p617: the slices are about this many pixels tall, at most so many of them (fewer when several windows pour at once).
const SLICE_PX: i32 = 3;
const SLICES: (usize, usize) = (240, 80);
/// p617: so long a window waits for its picture (seconds) before it goes in slices, and so many pictures are kept.
const WAIT_MOST: f32 = 0.20;
const KEEP_MOST: usize = 8;
/// A picture has come.
const WM_PIC: u32 = WM_APP + 9;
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
    /// Its picture is on its way: the window still shows where it was (one that comes out of the dock does not show yet).
    /// Since when, and whether the picture has been asked for.
    Wait(Option<Live>, Instant, bool),
    /// The picture (and for one frame more what showed before it, so nothing blinks).
    Pic(Pic, Option<Live>),
    Slices(Vec<Live>),
}

/// A window on its way into the dock or out of it.
struct Run {
    id: u32,
    hwnd: HWND,
    look: Look,
    flow: Flow,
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
    /// It has been seen minimized (one put back by something else meanwhile stops pouring).
    iconic: bool,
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
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
/// Kept pictures, unpacked again: for which run, the rows, the width and the height.
type Unpacked = (u32, Vec<u8>, u32, u32);
static BACK: Mutex<Vec<Unpacked>> = Mutex::new(Vec::new());

thread_local! {
    static OVERLAY: Cell<isize> = const { Cell::new(0) };
    static RUNS: RefCell<Vec<Run>> = const { RefCell::new(Vec::new()) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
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
        if HOOK.with(|h| h.get()) == 0 {
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_MINIMIZESTART,
                    EVENT_SYSTEM_MINIMIZESTART,
                    None,
                    Some(on_minimize),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            HOOK.with(|h| h.set(hook.0 as isize));
        }
        set_windows_anim(false);
    } else {
        set_windows_anim(true);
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

unsafe extern "system" fn on_minimize(_h: HWINEVENTHOOK, _e: u32, hwnd: HWND, obj: i32, _c: i32, _t: u32, _ms: u32) {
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
    start(hwnd, pid, false);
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
        start(hwnd, pid, true)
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
/// p612: one that is on its way already is turned round where it is; others on their way go on beside it.
fn start(hwnd: HWND, pid: u32, reverse: bool) -> bool {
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
    let others = RUNS.with(|r| r.borrow().len());
    if others >= RUNS_MOST {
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
    let mut run = Run {
        id,
        hwnd,
        look: Look::Wait(None, Instant::now(), false),
        flow: Flow::new(reverse),
        last: Instant::now(),
        way,
        mon: m,
        src: seen.part,
        whole: Some(seen.whole),
        round: seen.round,
        raw: None,
        iconic: false,
        out: false,
        back: None,
    };
    let can = GEAR.with(|g| g.borrow().is_some());
    let mut waits = false;
    if can && reverse {
        waits = unpack(hwnd, id, ov);
    } else if can && others == 0 && crate::glasscap::cuts_from((m.left, m.top)) {
        // (a window that is kept out of pictures of the screen would only be a hole in this one)
        let mut hidden = 0u32;
        let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut hidden) };
        if hidden == 0 {
            if let Some(mut l) = Live::new(ov, hwnd.0 as isize) {
                run.src = l.part(seen.whole, seen.part);
                run.whole = None;
                l.show(on_overlay(at), run.src, 1.0);
                run.look = Look::Wait(Some(l), Instant::now(), false);
                waits = true;
            }
        }
    }
    if !waits && !run.slice(others > 0) {
        return false;
    }
    // (a second window: the first one's picture would have it in it)
    RUNS.with(|r| {
        let mut r = r.borrow_mut();
        for run in r.iter_mut().filter(|r| matches!(r.look, Look::Wait(Some(_), ..))) {
            crate::glasscap::drop_cut(run.id);
            run.slice(true);
        }
        r.push(run);
    });
    let (vx, vy, vw, vh) = screens();
    unsafe {
        let _ = SetWindowPos(ov, Some(behind()), vx, vy, vw, vh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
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

fn on_overlay(r: RECT) -> Px {
    let (vx, vy, ..) = screens();
    Px { l: r.left - vx, t: r.top - vy, r: r.right - vx, b: r.bottom - vy }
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
    let mut pics: Vec<Unpacked> = std::mem::take(&mut *BACK.lock().unwrap_or_else(|p| p.into_inner()));
    while let Some(c) = crate::glasscap::take_cut() {
        pics.push((c.id, c.px, c.w, c.h));
    }
    let mut new = false;
    for (id, px, w, h) in pics {
        let pic = GEAR.with(|g| Pic::new(&g.borrow().as_ref()?.dev, &px, w, h));
        let Some(pic) = pic else { continue };
        RUNS.with(|r| {
            let mut r = r.borrow_mut();
            let Some(run) = r.iter_mut().find(|r| r.id == id) else { return };
            if let Look::Wait(still, ..) = &mut run.look {
                run.look = Look::Pic(pic, still.take());
                run.last = crate::pacer::now();
                run.raw = Some((px, w, h));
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
            let Look::Pic(pic, _) = &run.look else { continue };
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

/// How long the picture stays over the window after it is put back (so the real window has been drawn by then).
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
            return if there { Next::Done } else { Next::Go };
        }
        let iconic = unsafe { IsIconic(self.hwnd).as_bool() };
        if self.iconic && !iconic {
            // something else brought the window back meanwhile: its picture has nothing to do any more
            return Next::Done;
        }
        self.iconic |= iconic;
        if let Look::Wait(still, since, asked) = &mut self.look {
            let waited = since.elapsed().as_secs_f32();
            if waited < WAIT_MOST {
                // (Windows has drawn it at least once by then: a picture taken sooner could be without it)
                let shown = waited >= 0.018;
                if let (Some(l), true) = (still.as_mut(), shown && !*asked) {
                    // (it shows by now: the next picture of the screen has it. A hair less solid, so there is a next one)
                    *asked = true;
                    let (x, y, w, h) = self.way.from;
                    let at = RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 };
                    if let Some(ov) = overlay() {
                        crate::glasscap::want_cut(self.id, [at.left, at.top, at.right, at.bottom], ov, WM_PIC);
                    }
                    l.show(on_overlay(at), self.src, 254.0 / 255.0);
                }
                return Next::Go;
            }
            crate::glasscap::drop_cut(self.id);
            crate::log!("genie: no picture of the window came: it goes in slices");
            if !self.slice(false) {
                return self.arrive();
            }
            self.last = now;
        }
        // (a frame that came late does not make it jump)
        let dt = now.duration_since(self.last).as_secs_f32().min(0.05);
        self.last = now.max(self.last);
        if let Look::Pic(_, still) = &mut self.look {
            *still = None;
        }
        let there = self.flow.step(dt);
        self.place();
        if there {
            self.arrive()
        } else {
            Next::Go
        }
    }

    /// It is there: in the dock, or back where it was.
    fn arrive(&mut self) -> Next {
        if self.flow.to > 0.5 {
            return Next::Done;
        }
        self.out = true;
        Next::PutBack
    }

    /// It is shown in slices of Windows' live picture (`many`: others are on their way as well).
    fn slice(&mut self, many: bool) -> bool {
        let Some(ov) = overlay() else { return false };
        let tall = self.way.from.3 as i32;
        let most = if many { SLICES.1 } else { SLICES.0 };
        let n = ((tall / SLICE_PX).max(0) as usize).clamp(24, most);
        let lives: Vec<Live> = (0..n).map_while(|_| Live::new(ov, self.hwnd.0 as isize)).collect();
        if lives.len() < n {
            return false;
        }
        if let Some(whole) = self.whole.take() {
            self.src = lives[0].part(whole, self.src);
        }
        if self.src.r <= self.src.l || self.src.b <= self.src.t {
            return false;
        }
        // (what showed before goes once these are in its place)
        let before = std::mem::replace(&mut self.look, Look::Slices(lives));
        self.place();
        drop(before);
        true
    }

    /// The slices for this moment.
    fn place(&mut self) {
        let shape = self.way.at(self.flow.t);
        let Look::Slices(lives) = &mut self.look else { return };
        let (vx, vy, ..) = screens();
        let n = lives.len().max(1) as f32;
        let (src, tall) = (self.src, (self.src.b - self.src.t) as f32);
        for (k, l) in lives.iter_mut().enumerate() {
            let (v0, v1) = (k as f32 / n, (k + 1) as f32 / n);
            let (y0, y1) = (shape.height(v0), shape.height(v1));
            let (a, b) = shape.sides((y0 + y1) * 0.5);
            let dest = Px {
                l: a.round() as i32 - vx,
                t: y0.round() as i32 - vy,
                r: b.round() as i32 - vx,
                b: y1.round() as i32 - vy,
            };
            let (t, b) = (src.t + (v0 * tall).round() as i32, src.t + (v1 * tall).round() as i32);
            l.show(dest, Px { l: src.l, t, r: src.r, b: b.max(t + 1) }, shape.fade);
        }
    }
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
        bring_back(hwnd);
        RUNS.with(|r| {
            if let Some(run) = r.borrow_mut().iter_mut().find(|r| r.hwnd == hwnd && r.out) {
                run.back = Some(Instant::now());
            }
        });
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
