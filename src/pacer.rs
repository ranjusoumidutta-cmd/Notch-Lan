//! V-sync frame pacing.
//!
//! p612: one clock for the whole app. One small thread waits for the compositor clock (Windows 11) or DwmFlush
//! (fallback) and posts `WM_APP_FRAME` to every window that is animating. The notch, the launcher and the dock had a
//! thread each and the menu bar started a new one for every movement; the pop-ups, the switcher, Mission Control, the
//! clipboard bar, the desktop widgets and the minimize effect ran on window timers, which come every 15.6 ms at best
//! and unevenly, so their movements could never be even on any screen. When nothing moves the thread sleeps on an
//! event: an idle app costs exactly zero CPU.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::s;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, WaitForSingleObject, INFINITE, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW};

use crate::util::SendHwnd;
use crate::window::WM_APP_FRAME;

type WaitClockFn = unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32;

/// One window that asks for frames.
struct Seat {
    hwnd: isize,
    active: AtomicBool,
    pending: AtomicBool,
    /// Shortest time between two frame messages, microseconds (the frame-rate cap; 0 = every refresh).
    gap_us: AtomicU32,
    /// It moves at the screen's own rate, the power saver or not.
    free: bool,
    /// When its last frame was asked for (microseconds on the clock's own scale).
    posted: AtomicU64,
}

/// Every window that has asked for frames, and the event the clock sleeps on.
static SEATS: Mutex<Vec<Arc<Seat>>> = Mutex::new(Vec::new());
static WAKE: OnceLock<isize> = OnceLock::new();
/// When the screen last took a frame, microseconds since `epoch`; and how far apart its refreshes are.
static BEAT_AT: AtomicU64 = AtomicU64::new(0);
static PERIOD_US: AtomicU32 = AtomicU32::new(16_667);

fn epoch() -> Instant {
    static T0: OnceLock<Instant> = OnceLock::new();
    *T0.get_or_init(Instant::now)
}

fn since_epoch() -> u64 {
    epoch().elapsed().as_micros() as u64
}

/// The time an animation goes by: the moment of the screen's last refresh, not of whenever the app came round to it. Steps
/// are then all exactly as long as the screen shows them for, so a movement is even also when the app is busy. (Without a
/// running clock it is the plain time.)
pub fn now() -> Instant {
    let (at, t) = (BEAT_AT.load(Ordering::Relaxed), since_epoch());
    if at > 0 && t.saturating_sub(at) < PERIOD_US.load(Ordering::Relaxed) as u64 * 3 / 2 {
        epoch() + Duration::from_micros(at)
    } else {
        Instant::now()
    }
}

fn seats<R>(f: impl FnOnce(&mut Vec<Arc<Seat>>) -> R) -> R {
    f(&mut SEATS.lock().unwrap_or_else(|p| p.into_inner()))
}

/// The clock's event; the clock itself is started with the first window that asks.
fn wake() {
    let ev = *WAKE.get_or_init(|| {
        let ev = unsafe { CreateEventW(None, false, false, None).expect("CreateEvent") }.0 as isize;
        let _ = std::thread::Builder::new().name("vsync".into()).stack_size(128 * 1024).spawn(move || run(ev));
        ev
    });
    unsafe {
        let _ = SetEvent(HANDLE(ev as *mut _));
    }
}

fn seat(hwnd: isize, free: bool) -> Arc<Seat> {
    Arc::new(Seat {
        hwnd,
        active: AtomicBool::new(false),
        pending: AtomicBool::new(false),
        gap_us: AtomicU32::new(0),
        free,
        posted: AtomicU64::new(0),
    })
}

/// Frames for window `h` (`WM_APP_FRAME`, one a refresh) until `rest`. Asking again while they come does nothing.
pub fn beat(h: HWND) {
    ask(h, false);
}

/// The same at the screen's full rate, the power saver or not (the menu bar and its panels, as they always were).
pub fn beat_free(h: HWND) {
    ask(h, true);
}

fn ask(h: HWND, free: bool) {
    let key = h.0 as isize;
    let new = seats(|v| match v.iter().find(|s| s.hwnd == key) {
        Some(s) => !s.active.swap(true, Ordering::AcqRel),
        None => {
            let s = seat(key, free);
            s.active.store(true, Ordering::Release);
            v.push(s);
            true
        }
    });
    if new {
        wake();
    }
}

/// Window `h` has drawn the frame it was asked for: it can be asked for the next. (Asked for only once this one is done, so
/// between frames the app is idle for a moment and its clicks, keys and timers are served.)
pub fn drawn(h: HWND) {
    let key = h.0 as isize;
    seats(|v| {
        if let Some(s) = v.iter().find(|s| s.hwnd == key) {
            s.pending.store(false, Ordering::Release);
        }
    });
}

/// Nothing moves in window `h` any more (or it is closed).
pub fn rest(h: HWND) {
    let key = h.0 as isize;
    seats(|v| v.retain(|s| s.hwnd != key));
}

/// A window that keeps its place at the clock (the notch, the launcher, the dock).
pub struct Pacer {
    seat: Arc<Seat>,
}

impl Pacer {
    pub fn new(hwnd: SendHwnd) -> Self {
        let seat = seat(hwnd.hwnd().0 as isize, false);
        seats(|v| v.push(seat.clone()));
        Self { seat }
    }

    /// Cap the frame rate: refresh ticks closer together than this are not turned into frames.
    pub fn set_gap_us(&self, us: u32) {
        self.seat.gap_us.store(us, Ordering::Relaxed);
    }

    /// Keep frames coming until `stop` is called.
    pub fn start(&self) {
        if !self.seat.active.swap(true, Ordering::AcqRel) {
            wake();
        }
    }

    pub fn stop(&self) {
        self.seat.active.store(false, Ordering::Release);
    }

    /// The UI thread consumed a frame message.
    pub fn frame_consumed(&self) {
        self.seat.pending.store(false, Ordering::Release);
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.stop();
        seats(|v| v.retain(|s| !Arc::ptr_eq(s, &self.seat)));
    }
}

/// Settings -> Glass -> "Full power": off (the default), animations are held to 60 frames a second and the live glass is
/// redrawn less often (see `glasscap`); on, everything runs at the screen's full rate as before.
static FULL_POWER: AtomicBool = AtomicBool::new(false);

pub fn set_full_power(on: bool) {
    FULL_POWER.store(on, Ordering::Relaxed);
}

/// Full power is on (the old, heavier way).
pub fn full_power() -> bool {
    FULL_POWER.load(Ordering::Relaxed)
}

/// The power saver's frame cap, as `Pacer::set_gap_us` gives it: 60 frames a second.
const SAVER_GAP_US: u32 = 13_333;

/// Every how many refreshes (`period` microseconds apart) a frame is drawn for the cap `gap` (0.8 of the shortest time
/// wanted between two frames): always a whole number, so the steps are even. Rather a little faster than the cap than
/// slower: a 75, 90 or 100 Hz screen gets every refresh (a 90 Hz one fell to 45 a second, a 75 Hz one to an uneven 37 to
/// 75), a 120 Hz one every other.
fn every(gap: u32, period: u32) -> u32 {
    if gap == 0 {
        return 1;
    }
    ((gap as f32 * 1.27 / period.max(1) as f32) as u32).max(1)
}

fn load_wait_clock() -> Option<WaitClockFn> {
    unsafe {
        let lib = LoadLibraryW(windows::core::w!("dcomp.dll")).ok()?;
        let f = GetProcAddress(lib, s!("DCompositionWaitForCompositorClock"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, WaitClockFn>(f))
    }
}

/// How far apart the screen's refreshes are, as Windows says (microseconds).
fn refresh_us() -> Option<u32> {
    let mut i = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    let mut f = 0i64;
    unsafe {
        DwmGetCompositionTimingInfo(HWND::default(), &mut i).ok()?;
        QueryPerformanceFrequency(&mut f).ok()?;
    }
    let p = i.qpcRefreshPeriod as f64 * 1e6 / f.max(1) as f64;
    (2_000.0..=50_000.0).contains(&p).then_some(p as u32)
}

fn run(ev: isize) {
    let wait_clock = load_wait_clock();
    let ev = HANDLE(ev as *mut _);
    // (it only posts a message now and then: it must come at the refresh also while other programs are busy)
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut last = 0u64;
    let mut period = 16_667f32;
    let mut on: Vec<Arc<Seat>> = Vec::new();
    loop {
        on.clear();
        seats(|v| on.extend(v.iter().filter(|s| s.active.load(Ordering::Acquire)).cloned()));
        if on.is_empty() {
            // (the time that stands is not used while nothing runs)
            BEAT_AT.store(0, Ordering::Relaxed);
            unsafe { WaitForSingleObject(ev, INFINITE) };
            last = 0;
            if let Some(p) = refresh_us() {
                period = p as f32;
            }
            PERIOD_US.store(period as u32, Ordering::Relaxed);
            continue;
        }
        // Wait for the next composition frame.
        match wait_clock {
            Some(f) => unsafe {
                f(0, std::ptr::null(), 50);
            },
            None => unsafe {
                let _ = DwmFlush();
            },
        }
        // Guard against waits that return immediately (no composition
        // happening, remote sessions...): never exceed ~250 fps.
        let el = since_epoch().saturating_sub(last);
        if last > 0 && el < 3_800 {
            std::thread::sleep(Duration::from_micros(4_000 - el));
        }
        let t = since_epoch();
        // (a screen that changes its rate by itself is followed)
        let gone = t.saturating_sub(last) as f32;
        if last > 0 && gone < 40_000.0 && (0.5..1.6).contains(&(gone / period)) {
            period += (gone - period) * 0.06;
            PERIOD_US.store(period as u32, Ordering::Relaxed);
        }
        last = t;
        BEAT_AT.store(t, Ordering::Relaxed);
        for s in &on {
            if !s.active.load(Ordering::Acquire) {
                continue;
            }
            let gap = s.gap_us.load(Ordering::Relaxed);
            let gap = if s.free || full_power() { gap } else { gap.max(SAVER_GAP_US) };
            let n = every(gap, period as u32) as f32;
            let since = t.saturating_sub(s.posted.load(Ordering::Relaxed));
            // (half a refresh of play: a wait that comes a little early or late never skips one)
            if (since as f32) < (n - 0.5) * period {
                continue;
            }
            // A frame message that was never consumed (dropped while the UI
            // thread was busy re-entrantly) must not stall frames forever.
            let stale = since > 150_000;
            if !s.pending.swap(true, Ordering::AcqRel) || stale {
                s.posted.store(t, Ordering::Relaxed);
                let h = HWND(s.hwnd as *mut _);
                unsafe {
                    let sent = PostMessageW(Some(h), WM_APP_FRAME, WPARAM(0), LPARAM(0));
                    // (a window that was closed without a word must not keep the clock going)
                    if sent.is_err() && !IsWindow(Some(h)).as_bool() {
                        s.active.store(false, Ordering::Release);
                        seats(|v| v.retain(|x| !Arc::ptr_eq(x, s)));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_number_of_refreshes() {
        let hz = |f: f32| (1_000_000.0 / f) as u32;
        let saver = |f: f32| every(SAVER_GAP_US, hz(f));
        for (f, n) in
            [(59.94, 1), (60.0, 1), (75.0, 1), (90.0, 1), (100.0, 1), (120.0, 2), (144.0, 2), (165.0, 2), (240.0, 4)]
        {
            assert_eq!(saver(f), n, "{f} Hz");
        }
        // no cap: every refresh; 30 a second on a 60 Hz screen: every other
        assert_eq!(every(0, hz(144.0)), 1);
        assert_eq!(every(26_666, hz(60.0)), 2);
        assert_eq!(every(6_666, hz(144.0)), 1);
    }

    /// A hidden window that asks for frames gets them, one at a time, and none any more once it rests.
    #[test]
    fn frames_come_and_stop() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        let h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                windows::core::w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("a window");
        let frames = |ms: u64, done: bool| {
            let (t0, mut n) = (Instant::now(), 0);
            let mut was = now();
            while t0.elapsed() < Duration::from_millis(ms) {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if m.message == WM_APP_FRAME && m.hwnd == h {
                        n += 1;
                        let t = now();
                        assert!(t >= was, "the time never goes back");
                        was = t;
                        if done {
                            drawn(h);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            n
        };
        beat(h);
        beat(h);
        let n = frames(400, true);
        assert!((8..=60).contains(&n), "{n} frames in 0.4 s");
        // a frame not drawn yet: no pile of them, but the animation is not forgotten either
        let _ = frames(30, true);
        let n = frames(400, false);
        assert!((1..=5).contains(&n), "{n} frames while one was waiting");
        rest(h);
        let _ = frames(30, true);
        assert_eq!(frames(200, true), 0, "nothing at rest");
        // and again
        beat(h);
        assert!(frames(200, true) > 3);
        // closed without a word: the clock lets go of it by itself
        unsafe {
            let _ = DestroyWindow(h);
        }
        let _ = frames(200, true);
        assert!(!seats(|v| v.iter().any(|s| s.hwnd == h.0 as isize)), "a closed window keeps the clock going");
    }
}
