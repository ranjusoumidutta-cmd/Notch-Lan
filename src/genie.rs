//! The genie effect, as on a Mac: a window that is minimized pours down into its icon in the dock, narrowing
//! toward it like sand in an hourglass; clicking the icon pours it back out (the window is put back when it has
//! arrived, so the real window takes over from the picture without a jump).
//!
//! How, and why it costs next to nothing: Windows' own picture of the window (the one the taskbar previews use)
//! is shown in thin horizontal slices on a see-through window over the screen; each frame only moves and sizes
//! those slices, and Windows' compositor draws them on the graphics card. Nothing is copied or painted here, and
//! nothing runs between minimizes.
//!
//! While it is on, Windows' own minimize animation is switched off for this session (only for as long as Notch-Land
//! runs: it is put back when Notch-Land quits or the effect is turned off, and Windows forgets the change at sign
//! out anyway).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, GetWindowLongW, GetWindowPlacement, GetWindowThreadProcessId,
    IsIconic, RegisterClassExW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE,
    WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// p612: how long the window takes to pour into the dock and out of it (seconds: what goes is quicker than what comes),
/// and how quickly it can be sent the other way on its way (its speed's change, a second).
const DUR_IN: f32 = 0.42;
const DUR_OUT: f32 = 0.46;
const TURN: f32 = 30.0;
/// p612: so many windows pour at the same time; more minimized at once than that just go.
const RUNS_MOST: usize = 4;
/// The window is cut into slices about this many pixels tall (so the curve of its sides is smooth, not steps),
/// at least and at most this many.
const SLICE_PX: i32 = 10;
const SLICES_MIN: usize = 32;
const SLICES_MAX: usize = 96;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;

static ON: AtomicBool = AtomicBool::new(false);
/// Windows' own minimize animation before Notch-Land changed it (-1: not changed).
static ORIG_ANIM: AtomicI32 = AtomicI32::new(-1);

// Windows' compositor (DWM) and the system settings, declared here with exactly the types Windows uses.
#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy, Default, PartialEq)]
struct WinRect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
struct ThumbProps {
    flags: u32,
    dest: WinRect,
    src: WinRect,
    opacity: u8,
    visible: i32,
    client_only: i32,
}

#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
struct Size {
    cx: i32,
    cy: i32,
}

#[repr(C)]
#[allow(dead_code)]
struct AnimInfo {
    size: u32,
    min_animate: i32,
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmRegisterThumbnail(dest: *mut c_void, src: *mut c_void, id: *mut isize) -> i32;
    fn DwmUnregisterThumbnail(id: isize) -> i32;
    fn DwmUpdateThumbnailProperties(id: isize, props: *const ThumbProps) -> i32;
    fn DwmQueryThumbnailSourceSize(id: isize, size: *mut Size) -> i32;
}

#[link(name = "user32")]
extern "system" {
    #[link_name = "SystemParametersInfoW"]
    fn spi(action: u32, param: u32, pv: *mut c_void, ini: u32) -> i32;
}

const TNP_DEST: u32 = 0x1;
const TNP_SRC: u32 = 0x2;
const TNP_OPACITY: u32 = 0x4;
const TNP_VISIBLE: u32 = 0x8;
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

/// How much of the way is done at the moment `t` of it: under way at once (every slice eases in and out by itself, see
/// `place`; eased twice over, nothing moved for the first tenth of a second).
fn flow(t: f32) -> f32 {
    0.4 * t + 0.6 * t * t * (3.0 - 2.0 * t)
}

/// A window on its way into the dock or out of it.
struct Run {
    hwnd: HWND,
    thumbs: Vec<isize>,
    /// What each slice was last told (its place, how solid, whether it is seen): one that stays as it is costs nothing.
    told: Vec<Option<(WinRect, u8, bool)>>,
    flow: Flow,
    last: Instant,
    /// The window where it was (pixels, relative to the overlay), Windows' picture's size, where it goes and the
    /// icon's size there.
    from: (f32, f32, f32, f32),
    src: (i32, i32),
    to: (f32, f32, f32),
    /// It has been seen minimized (one put back by something else meanwhile stops pouring).
    iconic: bool,
    /// Poured back out: the window is being put back, and when it was.
    out: bool,
    back: Option<Instant>,
}

thread_local! {
    static OVERLAY: Cell<isize> = const { Cell::new(0) };
    static RUNS: RefCell<Vec<Run>> = const { RefCell::new(Vec::new()) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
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

/// The see-through window over all the screens that the slices are shown on (made once).
fn overlay() -> Option<HWND> {
    let have = OVERLAY.with(|o| o.get());
    if have != 0 {
        return Some(HWND(have as *mut c_void));
    }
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
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("DynamicNotchGenie"),
            w!("Dynamic Notch Genie"),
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
        .ok()?;
        OVERLAY.with(|o| o.set(hwnd.0 as isize));
        Some(hwnd)
    }
}

extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == crate::window::WM_APP_FRAME {
        tick();
        crate::pacer::drawn(hwnd);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Where the window was before it was minimized (screen pixels).
fn window_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = GetWindowPlacement(hwnd, &mut wp);
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return None;
        }
        // a maximized window filled the work area; a normal one is where its placement says (those numbers are
        // counted from the work area's corner)
        if wp.flags.0 & 0x2 != 0 {
            return Some(mi.rcWork);
        }
        let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
        let r = wp.rcNormalPosition;
        let r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
        (r.right - r.left > 40 && r.bottom - r.top > 40).then_some(r)
    }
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
    if RUNS.with(|r| r.borrow().len()) >= RUNS_MOST {
        return false;
    }
    let Some(ov) = overlay() else { return false };
    let Some(wr) = window_rect(hwnd) else { return false };
    unsafe {
        let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        // where it goes: its icon in the dock, or the bottom middle of its screen
        let exe = crate::dock::exe_of(pid);
        let to = crate::dock::spot_for(&exe).map(|(x, y, s)| (x - vx as f32, y - vy as f32, s)).unwrap_or_else(|| {
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let m = mi.rcMonitor;
            (((m.left + m.right) / 2 - vx) as f32, (m.bottom - vy) as f32 - 30.0, 48.0)
        });
        let n = (((wr.bottom - wr.top) / SLICE_PX).max(0) as usize).clamp(SLICES_MIN, SLICES_MAX);
        let mut thumbs = Vec::with_capacity(n);
        for _ in 0..n {
            let mut id = 0isize;
            if DwmRegisterThumbnail(ov.0, hwnd.0, &mut id) < 0 || id == 0 {
                break;
            }
            thumbs.push(id);
        }
        let mut sz = Size::default();
        if thumbs.len() == n {
            DwmQueryThumbnailSourceSize(thumbs[0], &mut sz);
        }
        if sz.cx <= 0 || sz.cy <= 0 {
            for id in thumbs {
                DwmUnregisterThumbnail(id);
            }
            return false;
        }
        let from =
            ((wr.left - vx) as f32, (wr.top - vy) as f32, (wr.right - wr.left) as f32, (wr.bottom - wr.top) as f32);
        let mut run = Run {
            hwnd,
            told: vec![None; thumbs.len()],
            thumbs,
            flow: Flow::new(reverse),
            last: Instant::now(),
            from,
            src: (sz.cx, sz.cy),
            to,
            iconic: false,
            out: false,
            back: None,
        };
        place(&mut run);
        RUNS.with(|r| r.borrow_mut().push(run));
        let _ = SetWindowPos(ov, Some(HWND_TOPMOST), vx, vy, vw, vh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        crate::pacer::beat(ov);
    }
    true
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
        // (a frame that came late does not make it jump)
        let dt = now.duration_since(self.last).as_secs_f32().min(0.05);
        self.last = now.max(self.last);
        let iconic = unsafe { IsIconic(self.hwnd).as_bool() };
        if self.iconic && !iconic {
            // something else brought the window back meanwhile: its picture has nothing to do any more
            return Next::Done;
        }
        self.iconic |= iconic;
        let there = self.flow.step(dt);
        place(self);
        match there {
            false => Next::Go,
            true if self.flow.to > 0.5 => Next::Done,
            true => {
                self.out = true;
                Next::PutBack
            }
        }
    }

    /// Its slices go.
    fn end(self) {
        for id in self.thumbs {
            unsafe {
                DwmUnregisterThumbnail(id);
            }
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
    if let Some(run) = run {
        run.end();
    }
}

/// Puts a minimized window back and brings it to the front.
fn bring_back(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    }
    crate::sys::activate_window(hwnd.0 as isize);
}

/// The slices for this moment of the effect (`flow.t` 0 - 1: the whole window to all in the icon).
fn place(run: &mut Run) {
    let p = flow(run.flow.t);
    let (sx, sy, sw, sh) = run.from;
    let (tx, ty, ts) = run.to;
    let smooth = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    // each edge between slices: the lower ones leave first; the sides narrow toward the icon a little ahead
    let edge = |v: f32| -> (f32, f32, f32) {
        let s = (p * 1.6 - (1.0 - v) * 0.6).clamp(0.0, 1.0);
        let e = smooth(s);
        let n = smooth(s * 1.4);
        let y0 = sy + v * sh;
        (y0 + (ty - y0) * e, sx + sw * 0.5 + (tx - (sx + sw * 0.5)) * n, sw + (ts - sw) * n)
    };
    let fade = 1.0 - ((p - 0.85) / 0.15).clamp(0.0, 1.0);
    let (srw, srh) = run.src;
    let n = run.thumbs.len().max(1) as f32;
    for (k, (&id, told)) in run.thumbs.iter().zip(run.told.iter_mut()).enumerate() {
        let (v0, v1) = (k as f32 / n, (k + 1) as f32 / n);
        let (ya, ca, wa) = edge(v0);
        let (yb, cb, wb) = edge(v1);
        let (cx, w) = ((ca + cb) * 0.5, (wa + wb) * 0.5);
        let visible = yb - ya >= 0.5 && w >= 1.0 && fade > 0.0;
        let dest = WinRect {
            l: (cx - w * 0.5).round() as i32,
            t: ya.round() as i32,
            r: (cx + w * 0.5).round() as i32,
            b: yb.round().max(ya.round() + 1.0) as i32,
        };
        let now = (dest, (fade * 255.0) as u8, visible);
        // (p612: a slice that has not left yet, or is no longer seen, is not told again)
        if told.is_some_and(|was| was == now || !(was.2 || visible)) {
            continue;
        }
        *told = Some(now);
        let props = ThumbProps {
            flags: TNP_DEST | TNP_SRC | TNP_OPACITY | TNP_VISIBLE,
            dest,
            src: WinRect { l: 0, t: (v0 * srh as f32).round() as i32, r: srw, b: (v1 * srh as f32).round() as i32 },
            opacity: now.1,
            visible: visible as i32,
            client_only: 0,
        };
        unsafe {
            DwmUpdateThumbnailProperties(id, &props);
        }
    }
}

/// Nothing pours any more: the overlay hides, and no more frames.
fn hide() {
    let ov = OVERLAY.with(|o| o.get());
    if ov != 0 {
        crate::pacer::rest(HWND(ov as *mut c_void));
        unsafe {
            let _ = ShowWindow(HWND(ov as *mut c_void), SW_HIDE);
        }
    }
}

/// Ends the effect at once: the slices go away and the overlay hides.
fn finish() {
    let runs = RUNS.with(|r| std::mem::take(&mut *r.borrow_mut()));
    hide();
    for run in runs {
        // stopped before it arrived: the window still comes back
        if run.flow.to < 0.5 && !run.out {
            bring_back(run.hwnd);
        }
        run.end();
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

    #[test]
    fn the_way_only_goes_on() {
        assert_eq!((flow(0.0), flow(1.0)), (0.0, 1.0));
        assert!((1..=100).all(|i| flow(i as f32 / 100.0) > flow((i - 1) as f32 / 100.0)));
    }
}
