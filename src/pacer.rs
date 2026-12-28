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
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible, PostMessageW};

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
    /// p617: since when its window is out of sight while it still asks for frames (0: it is in sight).
    unseen: AtomicU64,
}

/// p617: what the pointer moves (the dock's magnification, the light on the Control Center) keeps its place at the clock for
/// this long after the pointer last moved. It used to leave and come back between two steps of a moving pointer, and each time
/// waited for the next refresh again. (Frames in which nothing changed are not drawn, and after this it costs nothing.)
pub const TAIL: Duration = Duration::from_millis(240);

/// p617: a window out of sight that still asks for frames gets this few (microseconds between two): whatever it is waiting for
/// goes on, but it cannot slow down what is in sight. It is left alone for the first moments (a window draws before it shows).
const UNSEEN_AFTER_US: u64 = 2_000_000;
const UNSEEN_GAP_US: u64 = 250_000;

/// Whether a frame may be asked for now, by how long the window has been out of sight and when it had its last one.
fn may_post(unseen_for: u64, since: u64) -> bool {
    unseen_for < UNSEEN_AFTER_US || since >= UNSEEN_GAP_US
}

/// p617: this thread draws what is on the screen: Windows is not to run it slowly to save power (it does that by itself with
/// programs that have been in the background for long, until they are started again). It changes nothing while the app rests.
pub fn full_speed() {
    use windows::Win32::System::Threading::{
        SetThreadInformation, ThreadPowerThrottling, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    };
    let want = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            &want as *const _ as *const _,
            std::mem::size_of_val(&want) as u32,
        );
    }
}

/// p617: how long the app draws, window by window. When it is at it most of the time for a while, one line in the log says which
/// windows it was (at most every five minutes), so a slow spell can be traced afterwards.
#[derive(Default)]
pub struct Load {
    from: Option<Instant>,
    busy: Duration,
    by: Vec<(isize, u32, Duration)>,
    told: Option<Instant>,
}

impl Load {
    /// A frame of window `h` took from `at` to `end`. Gives the windows and their shares when the last seconds were too full.
    fn add(&mut self, h: isize, at: Instant, end: Instant) -> Option<(f32, Vec<(isize, u32, f32)>)> {
        let took = end.saturating_duration_since(at);
        // (a new spell: the app rested in between)
        if self.from.is_none_or(|f| end.saturating_duration_since(f) > Duration::from_secs(6)) {
            (self.from, self.busy) = (Some(at), Duration::ZERO);
            self.by.clear();
        }
        self.busy += took;
        match self.by.iter_mut().find(|e| e.0 == h) {
            Some(e) => {
                e.1 += 1;
                e.2 += took;
            }
            None => self.by.push((h, 1, took)),
        }
        let gone = end.saturating_duration_since(self.from?);
        if gone < Duration::from_secs(3) {
            return None;
        }
        self.from = None;
        let share = self.busy.as_secs_f32() / gone.as_secs_f32();
        let quiet = self.told.is_some_and(|t| end.saturating_duration_since(t) < Duration::from_secs(300));
        if share < 0.7 || quiet {
            return None;
        }
        self.told = Some(end);
        Some((share, self.by.iter().map(|e| (e.0, e.1, e.2.as_secs_f32() * 1000.0 / e.1.max(1) as f32)).collect()))
    }

    /// The same, written to the log.
    pub fn frame(&mut self, h: HWND, at: Instant) {
        let Some((share, by)) = self.add(h.0 as isize, at, Instant::now()) else { return };
        let name = |h: isize| {
            let mut b = [0u16; 48];
            let n = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetClassNameW(HWND(h as *mut _), &mut b).max(0) as usize
            };
            String::from_utf16_lossy(&b[..n.min(b.len())]).replace("DynamicNotch.", "")
        };
        let list: Vec<String> =
            by.iter().map(|(h, n, ms)| format!("{} {n} frames, {ms:.1} ms each", name(*h))).collect();
        crate::log!(
            "slow: the app was drawing {:.0}% of the last 3 seconds ({}; the screen takes one every {:.1} ms)",
            share * 100.0,
            list.join("; "),
            PERIOD_US.load(Ordering::Relaxed) as f32 / 1000.0
        );
    }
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
        unseen: AtomicU64::new(0),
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

thread_local! {
    /// p617: the window whose frame this is (`turn`), and when each window last drew (microseconds on the clock's scale).
    static TURN: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static DREW: std::cell::RefCell<Vec<(isize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// p617: window `h` has its frame now: its next drawing is due whatever `later` would say.
pub fn turn(h: HWND) {
    TURN.with(|t| t.set(h.0 as isize));
}

/// p617: window `h` has drawn since the screen's last refresh, or a frame is on its way to it: whatever changed is shown with
/// that one.
pub fn busy(h: HWND) -> bool {
    let key = h.0 as isize;
    // (a window draws before it shows: nothing waits then)
    if !unsafe { IsWindowVisible(h).as_bool() } {
        return false;
    }
    let t = since_epoch();
    let drew = DREW.with(|d| d.borrow().iter().find(|e| e.0 == key).map(|e| t.saturating_sub(e.1)));
    let coming = seats(|v| {
        v.iter()
            .find(|s| s.hwnd == key && s.active.load(Ordering::Acquire))
            .map(|s| t.saturating_sub(s.posted.load(Ordering::Relaxed)))
    });
    waits(drew, coming, PERIOD_US.load(Ordering::Relaxed) as u64)
}

/// How long ago it drew, and how long ago its running clock last gave it a frame: whether it waits for the next one. (A clock
/// that has only just been started has given none yet: the first change is drawn at once. One that has stopped giving them
/// holds nothing back.)
fn waits(drew: Option<u64>, coming: Option<u64>, period: u64) -> bool {
    drew.is_some_and(|d| d < period * 9 / 10) || coming.is_some_and(|c| c < (period * 4).max(60_000))
}

/// p617: window `h` wants to draw because of a key, a click, the wheel or the pointer: true when it is to wait for its next
/// frame (which it then asks for). A touchpad sends its steps 120 times a second and more, a mouse up to a thousand: each one
/// drew the whole window, and the second picture between two refreshes waits for the screen, so the steps piled up and
/// scrolling, clicks and the whole pointer ran behind the hand.
pub fn later(h: HWND) -> bool {
    let key = h.0 as isize;
    let mine = TURN.with(|t| t.get() == key);
    if !mine && busy(h) {
        return true;
    }
    if mine {
        TURN.with(|t| t.set(0));
    }
    let t = since_epoch();
    DREW.with(|d| {
        let mut d = d.borrow_mut();
        d.retain(|e| e.0 != key && t.saturating_sub(e.1) < 1_000_000);
        d.push((key, t));
    });
    false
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
    full_speed();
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
            // (p617: a window out of sight that never came to rest took its share of every frame until the app was restarted)
            let hidden = unsafe { !IsWindowVisible(HWND(s.hwnd as *mut _)).as_bool() };
            let from = if hidden { s.unseen.load(Ordering::Relaxed) } else { 0 };
            if from == 0 {
                s.unseen.store(if hidden { t.max(1) } else { 0 }, Ordering::Relaxed);
            } else if !may_post(t.saturating_sub(from), since) {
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

    #[test]
    fn one_picture_a_refresh_however_many_steps_come() {
        let p = 16_667;
        // (nothing was drawn lately and no frame is coming: at once)
        assert!(!waits(None, None, p) && !waits(Some(40_000), None, p));
        // its clock has just been started and has given nothing yet: the first step shows at once, the next ones wait
        assert!(!waits(Some(900_000), Some(5_000_000), p));
        assert!(waits(Some(2_000), Some(5_000_000), p));
        assert!(waits(Some(15_500), Some(8_000), p) && waits(None, Some(16_000), p));
        // a clock that has stopped giving frames holds nothing back
        assert!(!waits(Some(200_000), Some(200_000), p));
        // a touchpad at 125 steps a second on a 60 Hz screen: no more pictures than refreshes
        let (mut drew, mut n) = (0u64, 0);
        for k in 1..=125u64 {
            let t = 1_000_000 + k * 8_000;
            if !waits(Some(t - drew), None, p) {
                (drew, n) = (t, n + 1);
            }
        }
        assert!((40..=63).contains(&n), "{n}");
    }

    #[test]
    fn a_window_out_of_sight_cannot_slow_the_others_down() {
        // (it draws at full pace while it is about to show, then four times a second)
        assert!(may_post(0, 1));
        assert!(may_post(1_900_000, 16_667));
        assert!(!may_post(2_100_000, 16_667));
        assert!(may_post(2_100_000, 260_000));
    }

    #[test]
    fn a_slow_spell_is_told_once_and_by_window() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut l = Load::default();
        // (4 ms of every 16: nothing to tell)
        assert!((0..400u64).all(|i| l.add(1, ms(i * 16), ms(i * 16 + 4)).is_none()));
        // (two windows, 14 ms of every 16 between them)
        let mut told = Vec::new();
        for i in 1000..1800u64 {
            told.extend(l.add(1, ms(i * 16), ms(i * 16 + 4)));
            told.extend(l.add(2, ms(i * 16 + 4), ms(i * 16 + 14)));
        }
        assert_eq!(told.len(), 1, "once");
        let (share, by) = &told[0];
        assert!((0.8..0.95).contains(share), "{share}");
        assert_eq!(by.iter().map(|e| (e.0, e.2.round() as i32)).collect::<Vec<_>>(), [(1, 4), (2, 10)]);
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
