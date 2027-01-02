//! The top bar: a menu bar across the top of the screen in the style of the macOS one, with the panels that
//! open from it (the logo menu, the app menus, Wi-Fi, battery, the control center with its Focus list, and the
//! clock with the calendar and clock cards).
//!
//! Every size in this file is in "reference pixels", measured from the reference recording (1 reference pixel =
//! 0.75 of a logical pixel, so the bar is 28.5 logical pixels tall). The window is scaled by `K`, so all of it
//! grows and shrinks with the screen's scale like the rest of the app.
//!
//! The bar can slide away until the pointer touches the top edge. The middle of the bar (where the notch is)
//! lets the pointer through to the notch. Frames are drawn only when something changes.
//!
//! The logo is the user's own drawing (p630), white on a dark bar and dark on a light one. To show another, put a `menubar-logo.png` in `%APPDATA%\DynamicNotch`.

use std::collections::HashMap;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI8, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, BOOL, PCWSTR};
use windows::Devices::Radios::RadioKind;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    ReleaseDC, SelectObject, SetWindowRgn, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HGDIOBJ, HMONITOR,
    MONITORINFO, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::anim::Spring;
use crate::config::MenubarCfg;
use crate::gfx::image::decode;
use crate::gfx::{Gfx, Icon, ImageData, Painter, Res, RimPic, TextStyle};
use crate::host::Host;
use crate::menu_fit::Scroll;
use crate::motion::{self, Who};
use crate::procs::Proc;
use crate::util::{app_dir, Color, Rect, SendHwnd};

const CLASS: PCWSTR = w!("DynamicNotch.MenuBar");
const MOUSELEAVE: u32 = 0x02A3;
const T_TICK: usize = 2;
const T_POLL: usize = 4;
const T_SAMPLE: usize = 5;
const T_REVEAL: usize = 6;
/// The next step of the password caret's fade (one shot at a time, only while a password is typed).
const T_CARET: usize = 7;
/// The password caret (see `ui::caret_clock`).
const CARET_ID: u32 = 7;
/// How long the pointer must rest on the top edge before a hidden bar comes back.
const REVEAL_SECS: f32 = 0.6;
/// Posted when another window came to the front.
const WM_FRONT: u32 = WM_APP + 9;
/// Posted by the worker that read Wi-Fi, Bluetooth and the music.
const WM_DATA: u32 = WM_APP + 10;
/// Posted once per screen refresh while something moves.
const WM_FRAME: u32 = crate::window::WM_APP_FRAME;
/// Posted by the worker that copied the screen behind the tiles.
const WM_RIMS: u32 = WM_APP + 12;
/// Seconds the pointer may stay away from the bar (and its panel) before the bar slides away.
const AWAY_SECS: f32 = 0.7;
/// Posted by the sampler that looks at the running programs (while the CPU or RAM panel is open).
const WM_PROCS: u32 = WM_APP + 13;
/// Posted by the worker that blurs the screen behind the cards of an open panel.
const WM_BLUR: u32 = WM_APP + 14;
/// Which live blur is the current one (it ends when this changes).
static BLUR_GEN: AtomicU64 = AtomicU64::new(0);
/// How dark the fill of the cards is (0 = clear glass, 1 = nearly solid), from Settings; set at every draw.
static CARD_A: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3E4C_CCCD);
fn card_a() -> f32 {
    // the glass over the live blur is the same everywhere: 17%
    let _ = CARD_A.load(Ordering::Relaxed);
    GLASS_A
}
/// How dark the glass over the live blur is (menus, the control center, its widgets).
const GLASS_A: f32 = 0.17;
/// Processor and memory use of the whole computer, in percent (read once a second).
static CPU_PCT: AtomicI32 = AtomicI32::new(0);
static RAM_PCT: AtomicI32 = AtomicI32::new(0);
/// A row of the top-programs list: name, what it uses, picture.
type TopRow = (String, String, Option<ImageData>);
/// What the worker returns: tile, its place in window pixels, and the glass edge made for it.
type RimJob = Vec<(Rect, i32, i32, Option<crate::refract::Rim>)>;
/// What the live blur returns: one small picture of the blurred screen behind all the cards (at screen pixels).
type BlurJob = crate::refract::Rim;
static BAR_HWND: AtomicIsize = AtomicIsize::new(0);
/// The notch's window (the app sets it): the bar keeps itself right under it, so the bar's blur can run on
/// under the notch without ever blurring the notch.
pub static NOTCH_HWND: AtomicIsize = AtomicIsize::new(0);
/// The bar and its panels use Windows' live blur only: no copies of the screen, no bending glass edge.
const BAR_LIVE_ONLY: bool = true;
/// Wi-Fi and Bluetooth switches: 1 on, 0 off, -1 not known.
static WIFI_ON: AtomicI8 = AtomicI8::new(-1);
static BT_ON: AtomicI8 = AtomicI8::new(-1);
static SSID: Mutex<String> = Mutex::new(String::new());
/// The Wi-Fi networks in range: (read yet, [(name, saved on this PC)]).
static NETS: Mutex<(bool, Vec<(String, bool)>)> = Mutex::new((false, Vec::new()));
/// The Wi-Fi menu shows the networks that are not known (Other Networks is open).
static WIFI_MORE: AtomicBool = AtomicBool::new(false);
/// p611: on the Control Center's Wi-Fi page they are shown from the start (there is room for them), until closed there.
static WIFI_LESS: AtomicBool = AtomicBool::new(false);
const WIFI_MORE_CMD: &str = "notchland:wifi-more";
/// Joining a network that is not saved yet: its name, the password typed so far and a note under it ("" none).
static WIFI_PW: Mutex<Option<(String, String, String)>> = Mutex::new(None);
/// How the networks in range are secured: (name, authentication, cipher), as `netsh` says.
static NET_SEC: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());
/// The rows of the Wi-Fi list that join a new network, and the password field, its Join and its Cancel.
const WIFI_JOIN_CMD: &str = "notchland:wifi-join:";
const WIFI_PW_CMD: &str = "notchland:wifi-pw";
const WIFI_GO_CMD: &str = "notchland:wifi-go";
const WIFI_STOP_CMD: &str = "notchland:wifi-stop";
/// The switches of the Wi-Fi and Bluetooth menus slide: when each was flipped and to which side ([0] Wi-Fi).
static RADIO_FLIP: Mutex<[Option<(Instant, bool)>; 2]> = Mutex::new([None, None]);
/// How long a flip shows (the glide across, then the glass settling back into a white knob).
/// (p628: a third quicker, as Apple's in its video.)
const FLIP_S: f32 = 0.40;
/// How long the knob takes to get across.
const MOVE_S: f32 = 0.27;
/// The rows of the open list, and their move when some come or go (see `list_move`).
static LIST: Mutex<Option<ListMove>> = Mutex::new(None);
/// "Animation effects" are off in Windows: the menus open, close and change in one step (read when a panel opens).
static STILL: AtomicBool = AtomicBool::new(false);

/// Windows' own setting for animations (Settings, Accessibility, Visual effects).
fn animations_off() -> bool {
    let mut on = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && !on.as_bool()
}
/// How solid the blur behind the bar stays before it fades out (a part of its height).
const BAR_SOLID: f32 = 0.35;

/// A switch was flipped: its knob starts sliding to the other side.
fn radio_flip(wifi: bool) {
    if STILL.load(Ordering::Relaxed) {
        return;
    }
    let on = if wifi { WIFI_ON.load(Ordering::Relaxed) != 0 } else { BT_ON.load(Ordering::Relaxed) != 0 };
    if let Ok(mut g) = RADIO_FLIP.lock() {
        g[usize::from(!wifi)] = Some((Instant::now(), !on));
    }
}

/// Where a switch's knob is (0 off - 1 on). It slides to where it was flipped, and stays there while Windows
/// catches up; if Windows never does, it shows the real state again after a few seconds.
fn radio_pos(wifi: bool, on_now: bool) -> f32 {
    let real = if on_now { 1.0 } else { 0.0 };
    let Some((at, to)) = RADIO_FLIP.lock().ok().and_then(|g| g[usize::from(!wifi)]) else { return real };
    let el = at.elapsed().as_secs_f32();
    if el > 4.0 || (el > FLIP_S && on_now == to) {
        return real;
    }
    let t = (el / MOVE_S).min(1.0);
    // (p612: quick at first and softly to the end, no further)
    let e = 1.0 - (1.0 - t).powi(3);
    let from = if to { 0.0 } else { 1.0 };
    from + ((1.0 - from) - from) * e
}

/// Roughly what an open menu's glass looks like behind a switch, and a Control Center tile behind a slider.
const MENU_BEHIND: Color = Color::rgba(0.15, 0.15, 0.16, 0.92);
const TILE_BEHIND: Color = Color::rgba(0.20, 0.20, 0.21, 0.92);

/// The Control Center's white rims are on (the setting); set as the bar draws.
static CC_RIMS: AtomicBool = AtomicBool::new(false);

/// The left button is down in the bar (for the menus' interactive light).
static PRESS_DOWN: AtomicBool = AtomicBool::new(false);

/// "Always show": the bar's strip at the top of the screen is reserved (as the taskbar's is at the bottom), and how tall it is
/// (device pixels, 0 when nothing is reserved), so the notch can stay at the very top.
static APPBAR_ON: AtomicBool = AtomicBool::new(false);
static RESERVED_PX: AtomicI32 = AtomicI32::new(0);

/// How much of the top of the screen the bar has reserved (device pixels).
pub fn reserved_px() -> i32 {
    RESERVED_PX.load(Ordering::Relaxed)
}

/// The Control Center slider being dragged (1 Sound, 2 Display, 0 none), set as the panel is drawn.
static CC_DRAG: AtomicI8 = AtomicI8::new(0);
/// How far each Control Center slider's knob is lifted into glass ([0] Sound, [1] Display), and when it was eased.
static CC_LIFT: Mutex<[(f32, Option<Instant>); 3]> = Mutex::new([(0.0, None), (0.0, None), (0.0, None)]);

/// A Control Center slider's knob: up into glass while it is dragged, back down after (Liquid Glass).
fn cc_lift(h: Hit) -> f32 {
    let (i, id) = match h {
        Hit::Sound => (0, 1),
        Hit::Seek => (2, 3),
        _ => (1, 2),
    };
    let held = CC_DRAG.load(Ordering::Relaxed) == id;
    let Ok(mut g) = CC_LIFT.lock() else { return 0.0 };
    let (v, at) = &mut g[i];
    let now = crate::pacer::now();
    let dt = at.map_or(0.0, |a| now.saturating_duration_since(a).as_secs_f32()).min(0.05);
    *at = Some(now);
    let to = if held { 1.0 } else { 0.0 };
    *v += (to - *v) * (1.0 - (-dt / 0.045).exp());
    if (to - *v).abs() < 0.01 {
        *v = to;
    }
    *v
}

/// How much each Control Center slider's knob shows ([0] Sound, [1] Display, [2] the song's time), and when it was eased.
static CC_SHOW: Mutex<[(f32, Option<Instant>); 3]> = Mutex::new([(0.0, None), (0.0, None), (0.0, None)]);

/// A Control Center slider's knob shows while the pointer is over it (`on`) or it is dragged, and fades away after.
fn cc_show(h: Hit, on: bool) -> f32 {
    let i = match h {
        Hit::Sound => 0,
        Hit::Seek => 2,
        _ => 1,
    };
    let Ok(mut g) = CC_SHOW.lock() else { return 1.0 };
    let (v, at) = &mut g[i];
    let now = crate::pacer::now();
    let dt = at.map_or(0.0, |a| now.saturating_duration_since(a).as_secs_f32()).min(0.05);
    *at = Some(now);
    let to = if on { 1.0 } else { 0.0 };
    *v += (to - *v) * (1.0 - (-dt / 0.06).exp());
    if (to - *v).abs() < 0.01 {
        *v = to;
    }
    *v
}

fn cc_show_moving() -> bool {
    CC_SHOW.lock().map(|g| g.iter().any(|(v, _)| *v > 0.0 && *v < 1.0)).unwrap_or(false)
}

/// A Control Center slider's knob is still rising or settling.
fn cc_lift_moving() -> bool {
    CC_LIFT.lock().map(|g| g.iter().any(|(v, _)| *v > 0.0 && *v < 1.0)).unwrap_or(false)
}

/// The button held down in the Control Center (Liquid Glass: it swells while held and goes softly back after).
static CC_PRESS: Mutex<Option<Hit>> = Mutex::new(None);
/// The tiles that are swollen or still going back: (tile, size, speed, last step, size it is going to).
static CC_JELLY: Mutex<Vec<(usize, f32, f32, Instant, f32)>> = Mutex::new(Vec::new());
/// The tiles drawn swollen this frame (their lit rims swell with them): rectangle and size.
static CC_BULGE: Mutex<Vec<(Rect, f32)>> = Mutex::new(Vec::new());
/// The same, from the frame before (the blur under the tiles is drawn before the tiles say how swollen they are).
static CC_BULGE_LAST: Mutex<Vec<(Rect, f32)>> = Mutex::new(Vec::new());

/// Where the last press in the bar's window was (dips) and when.
static PRESS_AT: Mutex<Option<(f32, f32, std::time::Instant)>> = Mutex::new(None);
/// p607: a control that grew into its menu (its page is open in front of the Control Center): how many pieces of glass that had (the
/// page's comes after them, so none of them changes places), and whether the page is closing for good (it does not go back to the
/// Control Center then).
/// p624: it grows out of its button again, as asked, and goes back into it (p623 only faded it in, in front of the Control Center).
#[derive(Clone, Copy)]
struct Grown {
    /// The button it grows out of, and how round that is (none: opened with no button under a press, or with "Animation effects"
    /// off; the page then fades in where it is).
    from: Option<(Rect, f32)>,
    idx: usize,
    closing: bool,
    /// p608: how much of the page was there (0 - 1) when it began to close for good: it fades from exactly there.
    held: f32,
}

impl Grown {
    /// p608: it closes for good from now on, `e` of it there.
    fn leave(self, e: f32) -> Self {
        Grown { closing: true, held: if self.closing { self.held } else { e }, ..self }
    }
}

/// p607: this frame of it: the menu's panel now and its corners, and how much of its words shows.
#[derive(Clone, Copy)]
struct Growing {
    from: Rect,
    now: Rect,
    rad: f32,
    words: f32,
    /// p608: how far it has grown (0 - 1).
    e: f32,
}

thread_local! {
    static GROWN: std::cell::Cell<Option<Grown>> = const { std::cell::Cell::new(None) };
    static GROWING: std::cell::Cell<Option<Growing>> = const { std::cell::Cell::new(None) };
    /// The panel changed without a break in between (the glass of both is on the screen already).
    static GROWN_SWAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p607: the place and size of a control's menu: exactly the Control Center's own.
fn cc_full(win_w: f32) -> Rect {
    let h = f32::from_bits(CC_H.load(Ordering::Relaxed)).clamp(460.0, 760.0).min(menu_room(CC_TOP));
    Rect::new(win_w - 380.0, CC_TOP, 362.5, h)
}

/// p607: how much a tile still shows as the growing panel comes near it (it is gone before the panel lies over it).
fn grown_near(r: Rect) -> f32 {
    let Some(g) = GROWING.with(|g| g.get()) else { return 1.0 };
    if r == g.from {
        // p608: the control itself: its symbol and words are back just before the panel is all the way in it
        return 1.0 - ease_in(0.0, 0.40, g.e);
    }
    let dx = (r.x - g.now.right()).max(g.now.x - r.right()).max(0.0);
    let dy = (r.y - g.now.bottom()).max(g.now.y - r.bottom()).max(0.0);
    // (p608: it fades as the panel comes over it and is back as the panel leaves it: all there while the gap between two
    // controls is still open, gone once the panel is a little way over it. It was gone the moment the panel touched it)
    let gap = if dx > 0.0 || dy > 0.0 {
        (dx * dx + dy * dy).sqrt()
    } else {
        let over = |a0: f32, a1: f32, b0: f32, b1: f32| a1.min(b1) - a0.max(b0);
        -over(r.x, r.right(), g.now.x, g.now.right()).min(over(r.y, r.bottom(), g.now.y, g.now.bottom()))
    };
    let t = ((gap + 30.0) / 36.0).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// p607: 0 to 1 between `a` and `b`, eased.
fn ease_in(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The pace of a held tile's swelling (p612), and of its going back (p628: up quicker than back, as in Apple's video of its glass button:
/// largest after 0.13 s, itself again 0.2 s later).
const JELLY_UP: f32 = 34.0;
const JELLY_W: f32 = 25.0;

/// How big a Control Center tile is drawn: it swells to `goal` while held and goes softly back to 1 when let go (a
/// spring, stepped by the time since its last frame; tiles at rest cost nothing). And how fast that changes (of its size a second).
fn cc_jelly(i: usize, goal: f32) -> (f32, f32) {
    // (the jelly setting: how much it swells)
    let goal = 1.0 + (goal - 1.0) * crate::glasscap::jelly();
    let Ok(mut g) = CC_JELLY.lock() else { return (1.0, 0.0) };
    let now = crate::pacer::now();
    let k = match g.iter().position(|e| e.0 == i) {
        Some(k) => k,
        None if goal > 1.0 => {
            g.push((i, 1.0, 0.0, now, goal));
            g.len() - 1
        }
        None => return (1.0, 0.0),
    };
    let (_, v, vel, at, to) = &mut g[k];
    *to = goal;
    let pace = if goal > *v { JELLY_UP } else { JELLY_W };
    let mut left = now.saturating_duration_since(*at).as_secs_f32().min(0.05);
    *at = now;
    while left > 0.0 {
        let h = left.min(0.004);
        left -= h;
        // (p612: softly to its size and no further: it wobbled for half a second)
        let off = *v - goal;
        *vel = crate::anim::arriving(off, *vel, pace);
        *vel += (-pace * pace * off - 2.0 * pace * *vel) * h;
        *v += *vel * h;
        if off * (*v - goal) < 0.0 {
            (*v, *vel) = (goal, 0.0);
        }
    }
    let (out, speed) = (*v, *vel);
    if goal <= 1.0 && (out - 1.0).abs() < 0.0015 && speed.abs() < 0.02 {
        g.remove(k);
        return (1.0, 0.0);
    }
    (out, speed)
}

/// A tile is still swelling or going back (one that is held and has swollen is still).
fn cc_jelly_moving() -> bool {
    CC_JELLY.lock().map(|g| g.iter().any(|e| (e.1 - e.4).abs() > 0.001 || e.2.abs() > 0.02)).unwrap_or(false)
}

/// The clear Liquid Glass of the Control Center's tiles (iOS 27): only a breath of dark, so the words stay readable on
/// any wallpaper, and a bright frost toward the top.
/// How light the screen behind the Control Center is (0 dark - 1 light, eased) and where it is easing to: over a dark
/// screen its frost is less white, so the glass does not look milky there.
static CC_LIGHT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);
static CC_LIGHT_TO: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);
/// When the Control Center began looking at the screen behind it (it keeps drawing a moment, so the first look lands).
static CC_LOOK_AT: Mutex<Option<Instant>> = Mutex::new(None);

fn cc_light() -> f32 {
    f32::from_bits(CC_LIGHT.load(Ordering::Relaxed))
}

const CC_WORDS_LIT: f32 = 0.82;

/// The shade behind the Control Center's small words now. (Middling screens need hardly more than dark ones: it comes in late.)
fn cc_shade() -> f32 {
    // (p609: none behind dark words; p610: never more than that breath: the words turn dark before it is needed; p616: the
    // drawing itself leaves it out behind dark words, as each button has its own)
    // p629: none at all on Apple's grey glass: on light glass it was a dark smudge round every name, and Apple has none
    let grey = GREY_HERE.with(|g| g.get());
    if grey != 0 && !crate::glasscap::grey_painted(grey) {
        0.0
    } else {
        crate::gfx::TEXT_SHADE
    }
}

/// White for the Control Center's fainter words: `a` strong over a dark screen, stronger the lighter it is behind them.
fn cc_soft(a: f32) -> Color {
    Color::white(a + (CC_WORDS_LIT - a).max(0.0) * cc_light())
}

fn cc_light_moving() -> bool {
    let Some(at) = CC_LOOK_AT.lock().ok().and_then(|g| *g) else { return false };
    at.elapsed().as_secs_f32() < 1.2 || (f32::from_bits(CC_LIGHT_TO.load(Ordering::Relaxed)) - cc_light()).abs() > 0.01
}

/// Each frame the menu bar's glass is placed: while the Control Center is open, look at the screen behind it and ease
/// its frost toward that.
fn cc_light_follow(hwnd: isize, open: bool) {
    let mut at = CC_LOOK_AT.lock().unwrap_or_else(|p| p.into_inner());
    if !open {
        *at = None;
        CC_LIGHT.store(CC_LIGHT_TO.load(Ordering::Relaxed), Ordering::Relaxed);
        return;
    }
    if at.is_none() {
        *at = Some(Instant::now());
    }
    drop(at);
    crate::glasscap::set_probe(hwnd);
    if let Some(l) = crate::glasscap::behind_luma() {
        let t = ((l - 0.22) / 0.40).clamp(0.0, 1.0);
        CC_LIGHT_TO.store((t * t * (3.0 - 2.0 * t)).to_bits(), Ordering::Relaxed);
    }
    let to = f32::from_bits(CC_LIGHT_TO.load(Ordering::Relaxed));
    let cur = cc_light();
    let next = if (to - cur).abs() < 0.01 { to } else { cur + (to - cur) * 0.15 };
    CC_LIGHT.store(next.to_bits(), Ordering::Relaxed);
}

/// Settings → "Glass: clear look": the Control Center, the volume pop-up and the Sound mixer as clear glass.
static CLEAR_GLASS: AtomicBool = AtomicBool::new(true);

/// The clear look is on.
pub(crate) fn clear_glass() -> bool {
    CLEAR_GLASS.load(Ordering::Relaxed)
}

/// Settings → "Glass: thick look": bright rims and a soft shadow (off: the thin, dim edge).
static THICK_GLASS: AtomicBool = AtomicBool::new(true);

/// The thick look is on.
pub(crate) fn thick_glass() -> bool {
    THICK_GLASS.load(Ordering::Relaxed)
}

/// How strong the glass's rims are.
const RIM_BRIGHT: f32 = 0.85;
/// p623: where the rims' light comes from: straight above, whatever the pointer does, so it sits in the middle of the top and the foot.
const UP: (f32, f32) = (0.0, -1.0);

/// The light under the pointer on a piece of glass: it comes up softly, grows when the glass is pressed, and fades out where the
/// pointer left it.
struct Touch {
    r: Rect,
    /// How bright it is now, and how bright it is wanted.
    v: f32,
    to: f32,
    /// Where the light is, where the pointer last was on it (the light glides after it), and when it was last drawn.
    spot: (f32, f32),
    goal: (f32, f32),
    at: Instant,
}
static TOUCH: Mutex<Vec<Touch>> = Mutex::new(Vec::new());

/// p625: how far the light under the pointer still is behind it after `dt` seconds, `far` before: it glides after the pointer, a little
/// late, as light in thick glass, and never goes past it.
fn trail(far: f32, dt: f32) -> f32 {
    if STILL.load(Ordering::Relaxed) {
        return 0.0;
    }
    let far = far * (-dt / 0.085).exp();
    if far.abs() < 0.3 {
        0.0
    } else {
        far
    }
}

/// Apple's interactive light, `to` bright now (0: the pointer is not on this glass). It always goes on from what shows, so it can
/// turn round at any moment; glass without the light costs nothing.
/// p625: a glow in the glass's own colour, and the edge catches it where it is nearest (see `Painter::glow_rounded`).
fn touch_light(p: &Painter, r: Rect, rad: f32, spread: f32, to: f32) {
    let Ok(mut g) = TOUCH.lock() else { return };
    let now = crate::pacer::now();
    let i = match g.iter().position(|e| (e.r.x - r.x).abs() + (e.r.y - r.y).abs() < 1.0) {
        Some(i) => i,
        None if to > 0.0 => {
            // (lights of panels that closed are not kept)
            g.retain(|e| e.at.elapsed().as_secs_f32() < 1.0);
            let spot = crate::gfx::pointer().unwrap_or((r.cx(), r.cy()));
            g.push(Touch { r, v: 0.0, to, spot, goal: spot, at: now });
            g.len() - 1
        }
        None => return,
    };
    let e = &mut g[i];
    let dt = now.saturating_duration_since(e.at).as_secs_f32();
    // (not drawn for a while, its panel was closed: whatever light was left is long gone)
    if dt > 0.4 && e.to <= 0.0 {
        e.v = 0.0;
    }
    (e.r, e.to, e.at) = (r, to, now);
    if let Some((x, y)) = crate::gfx::pointer().filter(|_| to > 0.0) {
        e.goal = (x.clamp(r.x, r.right()), y.clamp(r.y, r.bottom()));
        // (it comes up where the pointer is, not where the last light went out)
        if e.v <= 0.0 {
            e.spot = e.goal;
        }
    }
    let step = dt.min(0.05);
    e.spot = (e.goal.0 - trail(e.goal.0 - e.spot.0, step), e.goal.1 - trail(e.goal.1 - e.spot.1, step));
    e.v += (to - e.v) * (1.0 - (-dt.min(0.05) / if to > e.v { 0.07 } else { 0.13 }).exp());
    if (to - e.v).abs() < 0.004 {
        e.v = to;
    }
    let (v, (x, y)) = (e.v, e.spot);
    if v <= 0.0 && to <= 0.0 {
        g.remove(i);
        return;
    }
    drop(g);
    // (it opens out as it comes up)
    let open = if to > 0.0 { (v / to).min(1.0) } else { 1.0 };
    p.glow_rounded(r, rad, x, y, spread * (0.7 + 0.3 * open), v, v * EDGE_CATCH);
}

/// p625: how much stronger the glass's edge catches the light under the pointer than the glass itself.
const EDGE_CATCH: f32 = 2.5;

/// A light under the pointer is still coming up or fading out (on glass that is still drawn).
fn touch_moving() -> bool {
    TOUCH
        .lock()
        .map(|g| g.iter().any(|e| (e.v != e.to || e.spot != e.goal) && e.at.elapsed().as_secs_f32() < 0.2))
        .unwrap_or(false)
}

fn tahoe_rim(p: &Painter, r: Rect, rad: f32) {
    // (the clear look: Apple's rim, as measured: no shadow outside, a fine line of light, stronger over a light screen)
    if clear_glass() {
        // (p623: one strength whatever is behind: it eased along with the screen's light, so the rims kept changing after a panel
        // was open; and from straight above, always: it leaned to the pointer, the top's light one way and the foot's the other)
        p.glass_rim(r, rad, RIM_BRIGHT, UP);
        return;
    }
    // (p606: the rim has its own thin dark line outside the edge now)
    p.glass_rim(r, rad, 0.8, UP);
}

/// The thick look's edge. p627: as asked, the Control Center's new rim, Apple's own, on every piece of glass in the app, whichever look
/// is set: its light along the top and the foot, and always its dark line down the sides.
fn thick_rim(p: &Painter, r: Rect, rad: f32) {
    // (p633: a panel's is its own)
    if let Some(e) = crate::gfx::edge() {
        p.panel_rim(r, rad, e);
        return;
    }
    crate::gfx::dark_sides(|| tahoe_rim(p, r, rad));
}

/// p595: the Control Center's own rim, for every piece of glass in the app. It is the very code the Control Center's
/// tiles draw with (`thick_rim`), drawn full width as the Control Center draws it (its "full rims", p568). With the thick look off,
/// the clear glass's thin dim edge, as the tiles have then.
pub(crate) fn cc_rim(p: &Painter, r: Rect, rad: f32) {
    // (a contrast theme: one plain, even, clearly visible edge)
    if crate::host::contrast() {
        p.stroke_rounded(r.inset(0.75), (rad - 0.75).max(0.0), 1.5, Color::white(0.85));
        return;
    }
    // (the Control Center itself draws with its full rims on: there it stays exactly as it is)
    let was = crate::gfx::full_rims();
    crate::gfx::set_full_rims(true);
    if thick_glass() {
        thick_rim(p, r, rad);
    } else {
        p.stroke_rounded(r.inset(0.5), (rad - 0.5).max(0.0), 1.0, Color::white(0.07));
        crate::gfx::dark_sides(|| p.side_lines(r, rad, RIM_BRIGHT));
    }
    crate::gfx::set_full_rims(was);
}

/// `cc_rim` for glass that is `light` or dark whatever its words are (Siri's windows): on light glass, the light one's thin grey line.
/// (p627: as asked, the Control Center's rim here too; 617 had given Siri and the clipboard one quiet line.)
pub(crate) fn cc_rim_on(p: &Painter, r: Rect, rad: f32, light: bool) {
    if light && !crate::host::contrast() {
        p.pale_rim(r, rad);
    } else {
        cc_rim(p, r, rad);
    }
}

/// A Control Center tile being held swells: its rim is drawn swollen with it (by the rims), not here.
fn swollen(r: Rect) -> bool {
    CC_BULGE.lock().ok().and_then(|g| g.iter().find(|(q, _)| *q == r).map(|(_, k)| (*k - 1.0).abs() > 0.0005))
        == Some(true)
}

/// The hairline edge of clear glass: a little brighter along the top.
const HAIR: [(f32, Color); 3] = [
    (0.0, Color::rgba(1.0, 1.0, 1.0, 0.16)),
    (0.5, Color::rgba(1.0, 1.0, 1.0, 0.0)),
    (1.0, Color::rgba(1.0, 1.0, 1.0, 0.06)),
];

/// A piece of clear glass's own look over its live glass: what is behind lifted a touch brighter (most at the top), a little
/// dark only over a bright screen (so white words still read), and a fine hairline edge.
pub(crate) fn glass_skin(p: &Painter, r: Rect, rad: f32) {
    skin(p, r, rad, true);
}

/// The clear look's glass without its thin edge (the menu bar's lists, the Control Center, the bar's widgets).
pub(crate) fn glass_skin_bare(p: &Painter, r: Rect, rad: f32) {
    // (p614: their dark side lines, always there)
    crate::gfx::dark_sides(|| skin(p, r, rad, false));
}

/// Settings -> "Glass: grey tint": on the Control Center, the menu bar's lists, widgets and pop-ups, and on the dock. p627: Apple's own
/// grey, measured again as asked, and always there, whatever is behind the glass. It is part of the live glass now
/// (`glassfx::GREY`), so what is behind still shows through it bent and in its own colours; painted here only where there is no live glass.
/// (Before: the grey of the user's dark app icons, over the glass; 625: only over something light.)
static GREY_TINT: AtomicBool = AtomicBool::new(true);

thread_local! {
    /// The window that is drawn now, if it has it (else 0).
    static GREY_HERE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn set_grey_tint(on: bool) {
    GREY_TINT.store(on, Ordering::Relaxed);
}

/// p624: what is drawn next belongs to the Control Center, the menu bar or the dock (`hwnd`): its glass has the grey tint, if it is on.
pub(crate) fn grey_here(hwnd: isize) {
    let on = GREY_TINT.load(Ordering::Relaxed);
    GREY_HERE.with(|g| g.set(if on { hwnd } else { 0 }));
    crate::glasscap::set_greyed(hwnd, on);
}

/// p635: Windows is in light mode, looked up at most every two seconds while something is drawn (and at once when Windows says it changed,
/// see `theme_changed`).
pub(crate) fn light_now() -> bool {
    let mut at = LIGHT_NOW.lock().unwrap_or_else(|p| p.into_inner());
    match *at {
        Some((t, v)) if t.elapsed().as_secs_f32() < 2.0 => v,
        _ => {
            let v = crate::alerts::light_mode();
            *at = Some((std::time::Instant::now(), v));
            v
        }
    }
}

static LIGHT_NOW: std::sync::Mutex<Option<(std::time::Instant, bool)>> = std::sync::Mutex::new(None);

/// p635: Windows went to light or dark mode (or something else of its settings changed): the menus, the dock and the app switcher follow at once.
pub(crate) fn theme_changed() {
    *LIGHT_NOW.lock().unwrap_or_else(|p| p.into_inner()) = None;
    crate::glasscap::set_dark(!light_now());
}

/// p634: the sheet every menu is now (see `glasscap::set_sheet`): it goes by Windows' own light or dark, as Apple's by its appearance (looked
/// up while a menu shows, at most every two seconds). Returns how dark its words are (`hwnd`: its window, for a look without a sheet).
pub(crate) fn menu_sheet(hwnd: isize) -> f32 {
    if !GREY_TINT.load(Ordering::Relaxed) {
        crate::glasscap::set_sheet(0);
        return crate::glasscap::ink(hwnd);
    }
    let light = light_now();
    crate::glasscap::set_sheet(if light { 2 } else { 1 });
    // (words are dark on live glass alone: anything else under them is dark, whatever Windows is)
    f32::from(u8::from(light && clear_glass() && crate::glasscap::running()))
}

/// p628: the same for the dock: a light grey of its own, not the Control Center's (see `glasscap::set_dock_grey`).
pub(crate) fn dock_here(hwnd: isize) {
    let on = GREY_TINT.load(Ordering::Relaxed);
    GREY_HERE.with(|g| g.set(if on { hwnd } else { 0 }));
    crate::glasscap::set_dark(!light_now());
    crate::glasscap::set_dock_grey(hwnd, on);
}

/// p634: and for the app switcher, whose glass is the dock's.
pub(crate) fn switch_here(hwnd: isize) {
    crate::glasscap::set_dark(!light_now());
    crate::glasscap::set_switch_grey(hwnd, GREY_TINT.load(Ordering::Relaxed));
}

pub(crate) fn grey_off() {
    GREY_HERE.with(|g| g.set(0));
}

/// The clear glass's own colour, where the live glass does not have it: the grey tint, if it is on (p610: else nothing at all, it takes
/// the colours of what is behind it).
fn glass_fill(p: &Painter, r: Rect, rad: f32) {
    // (a page growing out of its button: its grey lies under the button's symbol, drawn before it)
    if GROWING.with(|g| g.get()).is_some_and(|g| g.now == r) {
        return;
    }
    grey_tile(p, r, rad);
}

/// p624: the grey tint in `r`. p627: nothing over live glass: it is in the glass itself there.
fn grey_tile(p: &Painter, r: Rect, rad: f32) {
    let hwnd = GREY_HERE.with(|g| g.get());
    if hwnd == 0 || !crate::glasscap::grey_painted(hwnd) {
        return;
    }
    // (on whole pixels, as the rim round it and the glass under it are)
    let r = crate::modules::widgets::px_snap(r, p.scale);
    let (a, v) = crate::glassfx::GREY_SAFE;
    crate::gfx::raw(|| p.fill_rounded(r, rad, Color::rgba(v, v, v, a)));
}

/// p627: the colour of a small plate with no glass of its own under it (an app's name over the dock): with the grey tint a grey like the
/// glass beside it, else almost black. White words can be read on both, whatever is behind.
pub(crate) fn plate() -> Color {
    if GREY_HERE.with(|g| g.get()) == 0 {
        Color::rgba(0.06, 0.06, 0.08, 0.80)
    } else {
        Color::rgba(0.22, 0.22, 0.22, 0.84)
    }
}

/// p609: a card on the glass for rows that belong together: a breath of white, more of it on light glass (never grey there).
pub(crate) fn group_fill(p: &Painter, r: Rect, rad: f32, a: f32) {
    p.fill_rounded(r, rad, crate::gfx::either(Color::white(a), Color::white(0.38)));
}

fn skin(p: &Painter, r: Rect, rad: f32, edge: bool) {
    // (the glass's own colour: the same on every piece, grey or not as set)
    glass_fill(p, r, rad);
    // (with the live glass running, the frost is made in the glass, only where the screen behind has detail)
    if !crate::glasscap::running() {
        if let Some(g) = p.path(|b| b.smooth_rounded_rect(r, rad)) {
            p.fill_geometry_vgrad(
                &g,
                r.y,
                r.bottom(),
                &[(0.0, Color::white(0.10)), (0.5, Color::white(0.055)), (1.0, Color::white(0.045))],
            );
        }
    }
    // (the thick look: its own rim instead of the thin edge)
    // (p595: the Control Center's rim, full width wherever it is)
    if thick_glass() {
        if !swollen(r) {
            cc_rim(p, r, rad);
        }
        return;
    }
    let e = r.inset(0.5);
    let er = (rad - 0.5).max(0.0);
    crate::gfx::raw(|| {
        if edge {
            p.stroke_rounded(e, er, 1.0, Color::white(0.13));
            // (p623: from straight above, as every rim)
            lit_edge(p, e, er, 1.0, &HAIR);
        } else {
            // (a thin, sharp, very dim edge)
            p.stroke_rounded(e, er, 1.0, Color::white(0.07));
        }
    });
    p.side_lines(r, rad, RIM_BRIGHT);
}

fn milk_clear(p: &Painter, r: Rect, rad: f32) {
    // (the clear look: clear glass instead of the frost)
    if clear_glass() {
        glass_skin_bare(p, r, rad);
        return;
    } // (as in the screenshot: a lighter, whiter frost, only a breath of dark so the words still read)
      // (over a dark screen: a little more dark and less white, so it reads as clear glass, not milk)
    let k = cc_light();
    let w = 0.40 + 0.60 * k;
    p.fill_rounded(r, rad, Color::rgba(0.0, 0.0, 0.0, card_a() * (0.22 + 0.55 * (1.0 - k))));
    if let Some(g) = p.path(|b| b.smooth_rounded_rect(r, rad)) {
        p.fill_geometry_vgrad(
            &g,
            r.y,
            r.bottom(),
            &[(0.0, Color::white(0.24 * w)), (0.45, Color::white(0.13 * w)), (1.0, Color::white(0.10 * w))],
        );
    }
    // a soft band of light just inside the rim (top left and bottom right), so it reads as thick glass
    if thick_glass() {
        if !swollen(r) {
            cc_rim(p, r, rad);
        }
    } else if CC_RIMS.load(Ordering::Relaxed) {
        lit_edge(p, r.inset(2.5), (rad - 2.5).max(0.0), 3.5, &LIT_SOFT);
    }
}

/// The soft light just inside a tile's rim.
const LIT_SOFT: [(f32, Color); 6] = [
    (0.00, Color::rgba(1.0, 1.0, 1.0, 0.13)),
    (0.16, Color::rgba(1.0, 1.0, 1.0, 0.05)),
    (0.36, Color::rgba(1.0, 1.0, 1.0, 0.0)),
    (0.64, Color::rgba(1.0, 1.0, 1.0, 0.0)),
    (0.84, Color::rgba(1.0, 1.0, 1.0, 0.045)),
    (1.00, Color::rgba(1.0, 1.0, 1.0, 0.11)),
];

/// How far a switch's knob is lifted into glass (0 - 1): up at once when flipped, down once it has arrived.
fn radio_lift(wifi: bool) -> f32 {
    let Some((at, _)) = RADIO_FLIP.lock().ok().and_then(|g| g[usize::from(!wifi)]) else { return 0.0 };
    let el = at.elapsed().as_secs_f32();
    if el >= FLIP_S {
        return 0.0;
    }
    let s = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    s(el / 0.09) * (1.0 - s((el - MOVE_S + 0.04) / (FLIP_S - MOVE_S + 0.04)))
}

/// p628: how far that knob is pulled out of its shape on its way (0 - 1).
fn radio_pull(wifi: bool) -> f32 {
    let at = RADIO_FLIP.lock().ok().and_then(|g| g[usize::from(!wifi)]);
    at.map_or(0.0, |(at, _)| crate::modules::widgets::flip_pull(at.elapsed().as_secs_f32()))
}

/// How long a row that came into an open list takes to fade in.
const ROW_IN_S: f32 = 0.17;

/// A list whose rows come and go while it is open (networks found, "Other Networks" opened, a switch turned off). The
/// rows above the change stay still, the ones below it ride on the panel's lower edge, and the new ones fade in in the
/// room between as it opens.
struct ListMove {
    key: Panel,
    rows: Vec<(u8, String)>,
    /// How many rows at the top and at the end were there before the last change.
    head: usize,
    tail: usize,
    /// The panel's height; it keeps its speed when the rows change again on the way.
    h: Spring,
    changed: Instant,
    stepped: Instant,
}

impl ListMove {
    fn moving(&self) -> bool {
        // (a list that is not drawn any more, as another panel took its place, asks for no more frames)
        self.stepped.elapsed().as_secs_f32() < 0.2
            && (self.h.value != self.h.target || self.changed.elapsed().as_secs_f32() < ROW_IN_S + 0.15)
    }
}

/// How many rows two lists share at their start and (not counting those) at their end.
fn shared_ends(old: &[(u8, String)], new: &[(u8, String)]) -> (usize, usize) {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - head;
    let tail = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    (head, tail)
}

/// The open list now: (the panel's height, rows still at the top, rows riding on the lower edge, seconds since the
/// rows changed). `full` is the height all its rows need.
fn list_move(key: Panel, items: &[It], full: f32) -> (f32, usize, usize, f32) {
    let n = items.len();
    let Ok(mut g) = LIST.lock() else { return (full, n, 0, 9.0) };
    let kind = |m: &It| if m.sep { 255 } else { m.style };
    // (a password being typed is never copied here)
    let name = |m: &It| if m.style == 6 { "" } else { m.label.as_str() }.to_string();
    let same = |a: &(u8, String), m: &It| a.0 == kind(m) && (m.style == 6 || a.1 == m.label);
    let read = || items.iter().map(|m| (kind(m), name(m))).collect::<Vec<_>>();
    let now = crate::pacer::now();
    let still = STILL.load(Ordering::Relaxed);
    match g.as_mut() {
        Some(l) if l.key == key && !still => {
            if l.rows.len() != n {
                let rows = read();
                (l.head, l.tail) = shared_ends(&l.rows, &rows);
                l.rows = rows;
                l.changed = now;
                l.stepped = now;
            } else if l.rows.iter().zip(items).any(|(a, m)| !same(a, m)) {
                l.rows = read();
            }
            if l.h.target != full {
                l.h.set_target(full);
            }
            l.h.step(now.duration_since(l.stepped).as_secs_f32().min(0.05));
            l.stepped = now;
            (l.h.value, l.head, l.tail, l.changed.elapsed().as_secs_f32())
        }
        _ => {
            let long_ago = now.checked_sub(Duration::from_secs(9)).unwrap_or(now);
            let h = Spring::new(full, 0.25, 1.0);
            *g = Some(ListMove { key, rows: read(), head: n, tail: 0, h, changed: long_ago, stepped: now });
            (full, n, 0, 9.0)
        }
    }
}

/// Where the open list is scrolled to, and when that was last drawn.
static MENU_SCROLL: Mutex<(Scroll, Option<Instant>)> = Mutex::new((Scroll { at: 0.0, to: 0.0, max: 0.0 }, None));
/// How far down the panels can reach (the bar's window, or the screen above the taskbar when that is less), as f32 bits.
static MENU_FLOOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The height there is for a list that starts at `top`.
fn menu_room(top: f32) -> f32 {
    let floor = f32::from_bits(MENU_FLOOR.load(Ordering::Relaxed));
    let floor = if floor > 0.0 { floor.min(WIN_H) } else { WIN_H };
    (floor - 12.0 - top).max(4.0 * ROW_H)
}

fn menu_scroll_moving() -> bool {
    let Ok(g) = MENU_SCROLL.lock() else { return false };
    g.0.at != g.0.to && g.1.is_some_and(|t| t.elapsed().as_secs_f32() < 0.2)
}

/// Something in the switch menus is still moving.
/// NAME_SWAP: the app name that was there before, and when it changed (it rises away while the new one comes up).
static NAME_SWAP: Mutex<Option<(String, std::time::Instant)>> = Mutex::new(None);
const NAME_S: f32 = 0.20;

fn name_swap(old: &str) {
    if let Ok(mut g) = NAME_SWAP.lock() {
        *g = Some((old.to_string(), std::time::Instant::now()));
    }
}

/// The name that is leaving and how far the change has got (0 - 1, eased), while it changes.
fn name_swap_now() -> Option<(String, f32)> {
    let g = NAME_SWAP.lock().ok()?;
    let (old, at) = g.as_ref()?;
    let t = at.elapsed().as_secs_f32() / NAME_S;
    if t >= 1.0 {
        return None;
    }
    Some((old.clone(), t * t * (3.0 - 2.0 * t)))
}

fn name_moving() -> bool {
    NAME_SWAP
        .lock()
        .map(|g| g.as_ref().is_some_and(|(_, at)| at.elapsed().as_secs_f32() < NAME_S + 0.05))
        .unwrap_or(false)
}

/// Adds the region `add` to `dst` (and frees `add`).
unsafe fn region_or(dst: windows::Win32::Graphics::Gdi::HRGN, add: windows::Win32::Graphics::Gdi::HRGN) {
    #[link(name = "gdi32")]
    extern "system" {
        #[link_name = "CombineRgn"]
        fn combine_rgn(
            dst: *mut core::ffi::c_void,
            a: *mut core::ffi::c_void,
            b: *mut core::ffi::c_void,
            mode: i32,
        ) -> i32;
        #[link_name = "DeleteObject"]
        fn delete_object(h: *mut core::ffi::c_void) -> i32;
    }
    // RGN_OR
    combine_rgn(dst.0 as _, dst.0 as _, add.0 as _, 2);
    delete_object(add.0 as _);
}

fn menus_moving() -> bool {
    let flip = RADIO_FLIP
        .lock()
        .map(|g| g.iter().flatten().any(|(at, _)| at.elapsed().as_secs_f32() < FLIP_S + 0.05))
        .unwrap_or(false);
    let rows = LIST.lock().map(|g| g.as_ref().is_some_and(ListMove::moving)).unwrap_or(false);
    flip || rows
        || menu_scroll_moving()
        || name_moving()
        || crate::toasts::moving()
        || cc_lift_moving()
        || crate::modules::widgets::jelly_moving()
        || cc_show_moving()
        || cc_jelly_moving()
        || touch_moving()
        || PLAYER_ON.load(Ordering::Relaxed)
        || cc_light_moving()
        || edit_moving()
        || motion::turning(Who::Bar)
}

thread_local! {
    // p629: what changes in place turns softly into what comes next, and light glass over a light colour stays light, as asked.
    /// p629: the row that was picked in a menu of the bar, and when: it blinks once, then the menu fades away, as on a Mac (and as the
    /// app's other menus have done since they came).
    static PICKED: std::cell::Cell<Option<(usize, Instant)>> = const { std::cell::Cell::new(None) };
}

/// The picked row blinks right now: its menu waits with going.
fn picked_blinks() -> bool {
    PICKED.with(|c| c.get()).is_some_and(|(_, t)| t.elapsed().as_secs_f32() < 2.0 * crate::popmenu::BLINK)
}

/// Row `k` is dark for a moment, in its blink.
fn picked_dark(k: usize) -> bool {
    PICKED.with(|c| c.get()).is_some_and(|(p, t)| p == k && t.elapsed().as_secs_f32() < crate::popmenu::BLINK)
}

/// p629: a number for a row by its name (for what changes in place on it).
pub(crate) fn name_key(name: &str) -> usize {
    name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)) as usize
}

/// p629: how loud or how bright it is, for the sliders: with the hand while it is dragged, else gliding there (a key, a click on the
/// line, another app).
fn level_now(v: f32, sound: bool) -> f32 {
    let (of, v) = (("level", usize::from(sound)), v.clamp(0.0, 1.0));
    if CC_DRAG.load(Ordering::Relaxed) == if sound { 1 } else { 2 } {
        motion::put(Who::Bar, of, v)
    } else {
        motion::soft(Who::Bar, of, v, motion::SNAPPY)
    }
}
/// The song's place and length for the big player: (seconds played, length in seconds, when that was read).
static MEDIA_TL: Mutex<(f32, f32, Option<Instant>)> = Mutex::new((0.0, 0.0, None));
/// The big player shows a song that plays (the panel draws every frame then, for the time line), and when what is
/// playing was last read for it.
static PLAYER_ON: AtomicBool = AtomicBool::new(false);
static PLAYER_PROBE: Mutex<Option<Instant>> = Mutex::new(None);
/// How tall the Control Center was last drawn (the big player is as tall).
static CC_H: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Only what is playing (for the big player), nothing else.
const P_MEDIA: u8 = 64;

/// The big player (a click on the media control): the cover large, the song, how far it has played, and back, play or
/// pause and next, the size of the Control Center.
fn draw_player(p: &mut Painter, win_w: f32, hot: Option<Hit>, lay: &mut Lay, seek: Option<f32>) {
    let (x0, w) = (win_w - 380.0, 362.5);
    let h = cc_full(win_w).h;
    // p607: (still growing out of its control: the panel as it is now, what is on it uncovered as it grows)
    let grow = GROWING.with(|g| g.get());
    let whole = crate::modules::widgets::px_snap(Rect::new(x0, CC_TOP, w, h), p.scale);
    let (panel, rad) = grow.map_or((whole, MENU_R), |g| (g.now, g.rad));
    tile(p, lay, panel, rad);
    let (ox, oy) = page_origin(panel, whole);
    let r = Rect::new(ox, oy, w, h);
    let whole_a = p.alpha;
    let cut = grow.is_some() && p.push_round_clip(panel, rad);
    p.alpha *= grow.map_or(1.0, |g| g.words);
    let (mt, ma, playing) = MEDIA.lock().map(|m| m.clone()).unwrap_or_default();
    let (pos0, dur, at) = MEDIA_TL.lock().map(|g| *g).unwrap_or((0.0, 0.0, None));
    let pos = if playing { pos0 + at.map_or(0.0, |a| a.elapsed().as_secs_f32()) } else { pos0 };
    let pos = if dur > 0.0 { pos.min(dur) } else { pos };
    PLAYER_ON.store(playing, Ordering::Relaxed);
    let white = Color::white(0.97);
    // the cover, as big as the panel allows
    let a = (w - 56.0).min(h - 236.0).max(120.0);
    let art = Rect::new(r.cx() - a * 0.5, r.y + 28.0, a, a);
    art_box(p, art, 22.0);
    // back to the Control Center: a small glass circle on the cover's corner
    let back = Rect::centered(art.x + 24.0, art.y + 24.0, 32.0, 32.0);
    // (it lies on the cover: white on dark, whatever the glass is)
    crate::gfx::raw(|| {
        p.fill_circle(
            back.cx(),
            back.cy(),
            16.0,
            Color::rgba(0.0, 0.0, 0.0, if hot == Some(Hit::CcBack) { 0.55 } else { 0.40 }),
        );
        p.stroke_circle(back.cx(), back.cy(), 15.5, 1.0, Color::white(0.25));
        p.line(back.cx() + 2.5, back.cy() - 6.0, back.cx() - 3.0, back.cy(), 2.2, white);
        p.line(back.cx() - 3.0, back.cy(), back.cx() + 2.5, back.cy() + 6.0, 2.2, white);
    });
    lay.hits.push((back.expand(4.0), Hit::CcBack));
    let name = if mt.is_empty() { "Not Playing".to_string() } else { mt };
    let ty = art.bottom() + 18.0;
    song_words(
        p,
        (&name, Rect::new(r.x + 28.0, ty, r.w - 56.0, 26.0), &TextStyle::new(19.0, white).semibold()),
        (&ma, Rect::new(r.x + 28.0, ty + 26.0, r.w - 56.0, 22.0), &TextStyle::new(15.0, cc_soft(0.6)).medium()),
    );
    // how far it has played: a Liquid Glass slider (drag it to go to another part of the song)
    let tr = Rect::new(r.x + 28.0, ty + 64.0, r.w - 56.0, 6.0);
    let f = if dur > 0.5 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 };
    let f = seek.unwrap_or(f);
    let pos = if seek.is_some() { f * dur } else { pos };
    crate::modules::widgets::knob_show(cc_show(
        Hit::Seek,
        hot == Some(Hit::Seek) || CC_DRAG.load(Ordering::Relaxed) == 3,
    ));
    crate::modules::widgets::glass_slider(
        p,
        tr,
        f,
        cc_lift(Hit::Seek),
        slider_ink(crate::modules::widgets::GLASS_GREY).0,
        slider_ink(Color::white(0.22)).1,
        (28.0, 20.0),
        TILE_BEHIND,
    );
    if dur > 0.5 {
        lay.tracks.push((tr.inset_xy(0.0, -10.0), Hit::Seek));
        lay.hits.push((tr.inset_xy(0.0, -14.0), Hit::Seek));
    }
    let mmss = |s: f32| {
        let s = s.max(0.0) as u32;
        format!("{}:{:02}", s / 60, s % 60)
    };
    p.text(&mmss(pos), Rect::new(tr.x, tr.bottom() + 6.0, 80.0, 16.0), &TextStyle::new(12.0, cc_soft(0.55)).medium());
    if dur > 0.5 {
        p.text(
            &format!("-{}", mmss(dur - pos)),
            Rect::new(tr.right() - 80.0, tr.bottom() + 6.0, 80.0, 16.0),
            &TextStyle::new(12.0, cc_soft(0.55)).medium().right(),
        );
    }
    // back a song, play or pause, next song
    let by = (tr.bottom() + 58.0).min(r.bottom() - 40.0);
    let play_icon = if playing { Icon::Pause } else { Icon::Play };
    for (bx, icon, size, hh) in [
        (r.cx() - 92.0, Icon::Prev, 34.0, Hit::Prev),
        (r.cx(), play_icon, 46.0, Hit::Play),
        (r.cx() + 92.0, Icon::Next, 34.0, Hit::Next),
    ] {
        let b = Rect::centered(bx, by, size + 22.0, size + 16.0);
        let to = f32::from(u8::from(hot == Some(hh)));
        let light = motion::soft(Who::Bar, ("key", bx as usize), to, motion::QUICK);
        if light > 0.004 {
            p.fill_rounded(b, b.h * 0.5, Color::white(0.10 * light));
        }
        play_key(p, hh, icon, Rect::centered(bx, by, size, size), white);
        lay.hits.push((b, hh));
    }
    if cut {
        p.pop_round_clip();
    }
    p.alpha = whole_a;
    lay.panel = r;
}

/// Go to `secs` in the song that is playing (the big player's time line), on a thread of its own.
fn seek_to(secs: f32) {
    let _ = std::thread::Builder::new().name("player-seek".into()).spawn(move || {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        if let Ok(mgr) = Manager::RequestAsync().and_then(|op| op.join()) {
            if let Ok(s) = mgr.GetCurrentSession() {
                let _ = s.TryChangePlaybackPositionAsync((secs.max(0.0) as f64 * 1e7) as i64).and_then(|op| op.join());
            }
        }
    });
}

/// The control whose size menu is open (a right click on it), and where that control is drawn (the menu is drawn over
/// everything, after the glass edges).
static SIZE_MENU: Mutex<Option<usize>> = Mutex::new(None);
static SIZE_MENU_AT: Mutex<Option<(Rect, Ctl, Sz)>> = Mutex::new(None);
/// Settings -> Control Center -> "macOS 26 Control Center": the edit mode, the gallery, the sliders and the colours as in
/// macOS 26's video (off: the look before).
static CC26: AtomicBool = AtomicBool::new(true);

pub(crate) fn cc26() -> bool {
    CC26.load(Ordering::Relaxed)
}

/// The symbol on a switched-on control. p634: macOS 27's blue, as on every picture and film of it (the yellow was macOS 26's video).

/// The size a control has in the macOS 26 gallery (as it would come into the Control Center).
/// (p621: the ones with words on them are wide, one is a large square, as in Apple's.)
fn gal_size(c: Ctl) -> Sz {
    match c {
        Ctl::Media | Ctl::Record => Sz::L,
        Ctl::Tile | Ctl::Apps | Ctl::Battery | Ctl::Wifi | Ctl::Bluetooth | Ctl::Focus => Sz::M,
        _ => ctl_sizes(c)[0],
    }
}

/// What is on it: the symbol, and the name on the bigger ones.
fn gal_face(p: &mut Painter, c: Ctl, r: Rect, battery: Option<(u8, bool)>) {
    let white = Color::white(0.96);
    let (icon, name, sub, _) = ctl_info(c, battery);
    // (p621: these three have no symbol of their own there)
    let (icon, name) = match c {
        Ctl::Media => (Some(Icon::Music), "Now Playing"),
        Ctl::Display => (Some(Icon::Brightness), ""),
        Ctl::Sound => (Some(Icon::Volume), ""),
        Ctl::Record => (icon, "Screen Recording"),
        Ctl::Tile => (icon, "Tile Windows"),
        Ctl::Apps => (icon, "Quick Apps"),
        Ctl::Battery if battery.is_some() => (icon, sub.as_str()),
        _ => (icon, name),
    };
    let round = (r.w - r.h).abs() < 1.0;
    let draw_icon = |p: &mut Painter, at: Rect| match icon {
        Some(ic) => p.icon(ic, at, white),
        None => dark_glyph(p, at.cx(), at.cy(), at.w / 26.0, white),
    };
    if round && r.h <= 110.0 {
        draw_icon(p, r.center_square(r.h * 0.40));
    } else if r.h <= 110.0 && name.is_empty() {
        // (p621: a slider: its symbol and its line)
        draw_icon(p, Rect::centered(r.x + r.h * 0.46, r.cy(), r.h * 0.34, r.h * 0.34));
        thin_slider(p, Rect::new(r.x + r.h * 0.80, r.cy() - 2.0, r.w - r.h * 1.15, 4.0), 0.6, 0.0);
    } else if r.h <= 110.0 {
        // a capsule: the symbol in a soft circle, the name beside it
        let d = r.h * 0.70;
        let cc = (r.x + r.h * 0.5, r.cy());
        p.fill_circle(cc.0, cc.1, d * 0.5, soft_circle(0.18));
        draw_icon(p, Rect::centered(cc.0, cc.1, d * 0.5, d * 0.5));
        p.text(
            name,
            Rect::new(r.x + r.h * 0.95, r.y, r.w - r.h * 1.05, r.h),
            &TextStyle::new((r.h * 0.2).clamp(12.0, 14.0), white).semibold().wrap(),
        );
    } else {
        // a square: the symbol at the top left, the name at the bottom
        draw_icon(p, Rect::new(r.x + 18.0, r.y + 18.0, 26.0, 26.0));
        p.text(
            name,
            Rect::new(r.x + 18.0, r.bottom() - 44.0, r.w - 30.0, 30.0),
            &TextStyle::new(14.0, white).semibold(),
        );
    }
}

/// The green add badge in a gallery control's corner (it shows while the pointer is on it).
fn add_badge(p: &mut Painter, x: f32, y: f32) {
    p.fill_circle(x, y + 1.0, 11.0, Color::black(0.18));
    p.fill_circle(x, y, 10.5, Color::rgba(0.20, 0.78, 0.35, 1.0));
    let white = crate::gfx::keep(Color::white(1.0));
    p.line(x - 5.0, y, x + 5.0, y, 2.2, white);
    p.line(x, y - 5.0, x, y + 5.0, 2.2, white);
}

/// p621: a kind of thing in a gallery's side bar: its name, its symbol, the colour of its little tile and of the symbol on it.
struct GalRow(&'static str, Icon, u32, u32);

/// p621: the kinds of control, as in Apple's gallery, with the controls of each (every control is in one of them).
const CTL_KINDS: [(GalRow, &[Ctl]); 13] = [
    (GalRow("Accessibility", Icon::Mouse, 0x0A84FF, 0xFFFFFF), &[Ctl::Access]),
    (GalRow("Battery", Icon::Bolt, 0x34C759, 0xFFFFFF), &[Ctl::Battery]),
    (GalRow("Clock", Icon::Timer, 0xF2F2F7, 0x1C1C1E), &[Ctl::Timer, Ctl::Stopwatch]),
    (GalRow("Connectivity", Icon::Wifi, 0x0A84FF, 0xFFFFFF), &[Ctl::Wifi, Ctl::Bluetooth, Ctl::AirDrop, Ctl::Cast]),
    (GalRow("Desktop & Windows", Icon::Copy, 0x1C1C1E, 0xFFFFFF), &[Ctl::Tile, Ctl::Tasks]),
    (GalRow("Display & Brightness", Icon::Brightness, 0x0A84FF, 0xFFFFFF), &[Ctl::Display, Ctl::Dark, Ctl::Project]),
    (GalRow("Focus", Icon::Moon, 0x5E5CE6, 0xFFFFFF), &[Ctl::Focus]),
    (GalRow("Lock Screen", Icon::Lock, 0x1C1C1E, 0xFFFFFF), &[Ctl::Lock]),
    (GalRow("Notes", Icon::Edit, 0xFFCC00, 0x3A2F00), &[Ctl::Note, Ctl::Clipboard]),
    (GalRow("Now Playing", Icon::Music, 0xF2F2F7, 0xFF375F), &[Ctl::Media]),
    (GalRow("Screenshot", Icon::Camera, 0xF2F2F7, 0x1C1C1E), &[Ctl::Shot, Ctl::Record]),
    (GalRow("Shortcuts", Icon::Package, 0xBF5AF2, 0xFFFFFF), &[Ctl::Apps]),
    (GalRow("Sounds", Icon::Volume, 0xFF375F, 0xFFFFFF), &[Ctl::Sound, Ctl::Audio]),
];
/// p621: what "Suggestions" offers first (only what is not in the Control Center yet).
const CTL_SUGGEST: [Ctl; 11] = [
    Ctl::Record,
    Ctl::Timer,
    Ctl::Stopwatch,
    Ctl::Tile,
    Ctl::Apps,
    Ctl::Note,
    Ctl::Clipboard,
    Ctl::Shot,
    Ctl::Access,
    Ctl::Project,
    Ctl::Cast,
];
/// p621: the colours of the widgets' kinds .
const WID_KINDS: [GalRow; 3] = [
    GalRow("Clock & Calendar", Icon::Timer, 0xF2F2F7, 0x1C1C1E),
    GalRow("System", Icon::Cpu, 0x0A84FF, 0xFFFFFF),
    GalRow("Media & Timers", Icon::Music, 0xFF375F, 0xFFFFFF),
];

/// p621: what is typed in a gallery's search field, and whether the keys go there.
static GAL_FIND: Mutex<(bool, String)> = Mutex::new((false, String::new()));
/// p621: the control just picked had no room left in the Control Center.
static GAL_FULL: AtomicBool = AtomicBool::new(false);
/// The search field's blinking line (see `ui::caret_clock`).
const FIND_ID: u32 = 9;

fn gal_typing() -> bool {
    GAL_FIND.lock().is_ok_and(|g| g.0)
}

/// The search is over and its words are gone; true when the keys went there.
fn gal_end() -> bool {
    GAL_FIND.lock().is_ok_and(|mut g| std::mem::take(&mut *g).0)
}

/// A gallery shows its top.
fn gal_top() {
    if let Ok(mut g) = MENU_SCROLL.lock() {
        *g = (Scroll::default(), None);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum GalFace {
    Ctl(Ctl),
    Wid(Wid),
}

/// p621: one thing in a gallery: what it looks like, its name, the places of the grid it covers, and what a click on it does (none:
/// it is there already).
struct GalItem {
    face: GalFace,
    name: &'static str,
    dims: (usize, usize),
    hit: Option<Hit>,
}

/// A heading with the things under it.
struct GalPart {
    name: &'static str,
    items: Vec<GalItem>,
}

/// p621: what the gallery of controls shows: of the kind `kind` (0: all of them, the suggestions first), or what `q` finds.
fn ctl_parts(missing: &[Ctl], kind: usize, q: &str) -> Vec<GalPart> {
    let item = |c: Ctl| GalItem {
        face: GalFace::Ctl(c),
        name: ctl_label(c),
        dims: ctl_dims(c, gal_size(c)),
        hit: missing.iter().position(|m| *m == c).map(|i| Hit::Row(2 + i)),
    };
    let mut v = Vec::new();
    if kind == 0 && q.is_empty() {
        let new: Vec<GalItem> = CTL_SUGGEST.iter().filter(|c| missing.contains(c)).take(8).map(|c| item(*c)).collect();
        if !new.is_empty() {
            v.push(GalPart { name: "Suggestions", items: new });
        }
    }
    for (i, (row, has)) in CTL_KINDS.iter().enumerate() {
        if q.is_empty() && kind != 0 && kind != i + 1 {
            continue;
        }
        let found = |c: &&Ctl| q.is_empty() || gal_finds(q, &[row.0, ctl_label(**c)]);
        let items: Vec<GalItem> = has.iter().filter(found).map(|c| item(*c)).collect();
        if !items.is_empty() {
            v.push(GalPart { name: row.0, items });
        }
    }
    v
}

/// The same for the gallery of widgets.
fn wid_parts(missing: &[Wid], kind: usize, q: &str) -> Vec<GalPart> {
    let mut v = Vec::new();
    for (i, row) in WID_KINDS.iter().enumerate() {
        if q.is_empty() && kind != 0 && kind != i + 1 {
            continue;
        }
        let of = |w: &&Wid| wid_kind(**w) == i + 1 && (q.is_empty() || gal_finds(q, &[row.0, wid_label(**w)]));
        let items: Vec<GalItem> = ALL_WID
            .iter()
            .filter(of)
            .map(|w| GalItem {
                face: GalFace::Wid(*w),
                name: wid_label(*w),
                dims: (1, 1),
                hit: missing.iter().position(|m| m == w).map(|i| Hit::Row(2 + i)),
            })
            .collect();
        if !items.is_empty() {
            v.push(GalPart { name: row.0, items });
        }
    }
    v
}

/// One of `names` has a word that begins with what is typed (`q`, in small letters).
fn gal_finds(q: &str, names: &[&str]) -> bool {
    names.iter().any(|n| {
        let n = n.to_lowercase();
        n.starts_with(q) || n.split([' ', '-']).any(|w| w.starts_with(q))
    })
}

/// The grid under a heading, `w` wide: how many columns, how wide each, how large a round control is.
fn gal_grid(w: f32) -> (usize, f32, f32) {
    let cols = ((w / 77.0).floor() as usize).clamp(4, 7);
    let cw = w / cols as f32;
    (cols, cw, (cw - 13.0).min(64.0))
}

/// The room a control's name has under it, and a heading's height with the line over it.
const GAL_NAME: f32 = 36.0;
const GAL_HEAD: f32 = 40.0;
/// The card at the top of the gallery of controls.
const GAL_NEWS: f32 = 138.0;

/// Where the things under a heading go, and how tall all of it is.
fn gal_place(part: &GalPart, w: f32) -> (Vec<Option<(usize, usize)>>, f32) {
    let (cols, _, u) = gal_grid(w);
    let dims: Vec<(usize, usize)> = part.items.iter().map(|i| i.dims).collect();
    let spots = pack(&dims, cols, 60);
    let rows = spots.iter().zip(&dims).filter_map(|(s, d)| s.map(|(_, r)| r + d.1)).max().unwrap_or(0);
    (spots, GAL_HEAD + rows as f32 * (u + GAL_NAME) + 4.0)
}

/// p621: a field, a chosen row or a button on the gallery's glass: `a` of white over something dark, over something light only a
/// breath of dark (turned round by itself it would be a grey patch there).
fn gal_soft(a: f32) -> Color {
    crate::gfx::either(Color::white(a), Color::black(a * 0.5))
}

/// p621: a round, wide or square piece in the gallery with its control on it. It lies on the gallery's glass, so it is drawn, with the
/// Control Center's own rim, and has no glass of its own (glass on glass, and it could not scroll under an edge).
fn gal_piece(p: &mut Painter, face: GalFace, r: Rect, battery: Option<(u8, bool)>, lit: bool) {
    let rad = if r.h > 90.0 { 24.0 } else { r.h * 0.5 };
    group_fill(p, r, rad, if lit { 0.13 } else { 0.06 });
    thick_rim(p, r, rad);
    match face {
        GalFace::Ctl(c) => gal_face(p, c, r, battery),
        GalFace::Wid(w) => p.icon(wid_icon(w), r.center_square(r.h * 0.40), Color::white(0.96)),
    }
}

/// A heading and what is under it, from `y` down; only what lies in `view` is drawn and can be clicked.
#[allow(clippy::too_many_arguments)]
fn gal_part(
    p: &mut Painter,
    lay: &mut Lay,
    area: Rect,
    view: Rect,
    y: f32,
    part: &GalPart,
    first: bool,
    hot: Option<Hit>,
    battery: Option<(u8, bool)>,
) -> f32 {
    let (spots, tall) = gal_place(part, area.w);
    if y > view.bottom() || y + tall < view.y {
        return y + tall;
    }
    if !first {
        p.fill_rounded(Rect::new(area.x, y + 2.0, area.w, 1.0), 0.5, Color::white(0.10));
    }
    let head = Rect::new(area.x + 2.0, y + 11.0, area.w, 18.0);
    p.text(part.name, head, &TextStyle::new(12.5, Color::white(0.66)).semibold());
    let (_, cw, u) = gal_grid(area.w);
    let rh = u + GAL_NAME;
    let at = crate::gfx::pointer();
    for (it, spot) in part.items.iter().zip(&spots) {
        let Some((col, row)) = *spot else { continue };
        let (dw, dh) = it.dims;
        let w = dw as f32 * cw - (cw - u);
        let h = if dh > 1 { w.min(dh as f32 * rh - GAL_NAME) } else { u };
        let cell_x = area.x + col as f32 * cw;
        let r = Rect::new(cell_x + (cw - u) * 0.5, y + GAL_HEAD + row as f32 * rh, w, h);
        let cell = Rect::new(cell_x, r.y - 4.0, dw as f32 * cw, h + GAL_NAME);
        let (top, foot) = (cell.y.max(view.y), cell.bottom().min(view.bottom()));
        if foot - top < 1.0 {
            continue;
        }
        let a0 = p.alpha;
        // (the same control may show twice, under "Suggestions" too: only the one under the pointer lights up)
        let lit = it.hit.is_some() && hot == it.hit && at.is_some_and(|(x, y)| cell.contains(x, y));
        if it.hit.is_none() {
            p.alpha = a0 * 0.45;
        }
        gal_piece(p, it.face, r, battery, lit);
        p.text(
            it.name,
            Rect::new(cell.x + 1.0, r.bottom() + 5.0, cell.w - 2.0, GAL_NAME - 6.0),
            &TextStyle::new(11.5, Color::white(0.90)).center().top().wrap(),
        );
        p.alpha = a0;
        let off = r.w.min(r.h).min(64.0) * 0.146 + 1.0;
        if lit {
            add_badge(p, r.x + off, r.y + off);
        } else if it.hit.is_none() {
            // (it is in the Control Center already)
            p.fill_circle(r.x + off, r.y + off, 8.5, crate::gfx::keep(Color::rgba(0.62, 0.62, 0.65, 0.95)));
            let tick = Rect::centered(r.x + off, r.y + off, 10.5, 10.5);
            p.icon_keep(Icon::Check, tick, crate::gfx::keep(Color::white(1.0)));
        }
        if let Some(h) = it.hit {
            lay.hits.push((Rect::new(cell.x, top, cell.w, foot - top), h));
        }
    }
    y + tall
}

/// "What's New" at the top of the gallery of controls: a few words, Reset, and a small picture of it all.
fn gal_news(p: &mut Painter, lay: &mut Lay, wn: Rect, view: Rect, hot: Option<Hit>) {
    let white = Color::white(0.96);
    group_fill(p, wn, 16.0, 0.10);
    let pic =
        Rect::new(wn.right() - 14.0 - (wn.w * 0.40).min(184.0), wn.y + 14.0, (wn.w * 0.40).min(184.0), wn.h - 28.0);
    let left = Rect::new(wn.x + 16.0, wn.y + 13.0, pic.x - wn.x - 30.0, 20.0);
    p.text("What\u{2019}s New", left, &TextStyle::new(14.5, white).semibold());
    p.text(
        "Resize and rearrange controls to keep what matters most to you close at hand. Click a control to add it, or \
         drag it to its place.",
        Rect::new(left.x, left.bottom() + 2.0, left.w, 64.0),
        &TextStyle::new(12.0, Color::white(0.82)).top().wrap(),
    );
    // p566: Reset Control Center, under the words (the first click asks)
    let rr = Rect::new(left.x - 2.0, wn.bottom() - 35.0, 158.0, 23.0);
    let armed = RESET_ARMED.load(Ordering::Relaxed);
    let a = match (armed, hot == Some(Hit::ResetC)) {
        (true, _) => 0.24,
        (_, true) => 0.18,
        _ => 0.11,
    };
    p.fill_rounded(rr, 11.5, gal_soft(a));
    let ask = if armed { "Click Again to Reset" } else { "Reset Control Center" };
    p.text(ask, rr, &TextStyle::new(11.5, white).medium().center());
    if rr.y > view.y {
        lay.hits.push((rr, Hit::ResetC));
    }
    if let Some(g) = p.path(|b| b.smooth_rounded_rect(pic, 9.0)) {
        let st = [
            (0.0, Color::rgba(0.25, 0.62, 0.93, 1.0)),
            (0.5, Color::rgba(0.45, 0.42, 0.86, 1.0)),
            (1.0, Color::rgba(0.62, 0.28, 0.78, 1.0)),
        ];
        p.fill_geometry_vgrad(&g, pic.y, pic.bottom(), &st.map(|(t, c)| (t, crate::gfx::keep(c))));
    }
    let pale = |a: f32| crate::gfx::keep(Color::white(a));
    // (the gallery in it, with its side bar and its controls, and the Control Center beside it)
    let g = Rect::new(pic.x + pic.w * 0.17, pic.y + 12.0, pic.w * 0.46, pic.h - 22.0);
    p.fill_rounded(g, 5.0, pale(0.30));
    for i in 0..6 {
        p.fill_rounded(Rect::new(g.x + 5.0, g.y + 7.0 + i as f32 * 11.0, g.w * 0.24, 3.0), 1.5, pale(0.55));
    }
    for (i, (x, y, w, h)) in [(0, 0, 2, 2), (2, 0, 1, 1), (2, 1, 1, 1), (0, 2, 1, 1), (1, 2, 2, 1)].iter().enumerate() {
        let s = 11.5;
        let q = Rect::new(
            g.x + g.w * 0.40 + *x as f32 * (s + 3.0),
            g.y + 9.0 + *y as f32 * (s + 6.0),
            *w as f32 * (s + 3.0) - 3.0,
            *h as f32 * (s + 6.0) - 6.0,
        );
        p.fill_rounded(q, if i == 0 { 5.0 } else { s * 0.5 }, pale(0.62));
    }
    for row in 0..5 {
        for col in 0..2 {
            let q = Rect::new(pic.right() - 41.0 + col as f32 * 18.0, pic.y + 12.0 + row as f32 * 17.0, 14.0, 12.0);
            p.fill_rounded(q, 5.0, pale(0.60));
        }
    }
}

/// p621: a gallery (of the Control Center's controls or of the widgets), after macOS 26's: one tall window of glass with a search
/// field and the kinds down its left, each with its small coloured tile, and at the right everything under headings that scroll,
/// each thing as it would look, with its name under it; what to do and a blue Done at the foot. Returns where it is.
#[allow(clippy::too_many_arguments)]
fn gal_window(
    p: &mut Painter,
    lay: &mut Lay,
    win_w: f32,
    tall: f32,
    hot: Option<Hit>,
    all: (&str, &str),
    rows: &[&GalRow],
    kind: usize,
    base: usize,
    parts: &[GalPart],
    battery: Option<(u8, bool)>,
    news: bool,
    foot: &str,
    done: Hit,
) -> Rect {
    let white = Color::white(0.96);
    let w = (win_w - 380.0 - 26.0 - 16.0).clamp(520.0, 716.0);
    let h = menu_room(54.0).min(tall);
    let r = Rect::new((win_w - 380.0 - 26.0 - w).max(16.0), 54.0, w, h);
    tile(p, lay, r, 24.0);
    let side = if w > 640.0 { 208.0 } else { 172.0 };
    // the search field, with Apple's blue ring while the keys go there
    let f = Rect::new(r.x + 13.0, r.y + 13.0, side - 22.0, 28.0);
    let (typing, q) = GAL_FIND.lock().map(|g| g.clone()).unwrap_or_default();
    p.fill_rounded(f, 9.0, gal_soft(if hot == Some(Hit::GalFind) && !typing { 0.15 } else { 0.11 }));
    if typing {
        p.stroke_rounded(f.expand(0.75), 9.75, 2.5, crate::gfx::keep(blue().alpha(0.90)));
    }
    let dim = Color::white(0.62);
    p.stroke_circle(f.x + 14.0, f.cy() - 1.0, 4.4, 1.5, dim);
    p.line(f.x + 17.3, f.cy() + 2.3, f.x + 20.4, f.cy() + 5.4, 1.6, dim);
    let words = Rect::new(f.x + 27.0, f.y, f.w - 34.0, f.h);
    let st = TextStyle::new(13.0, white);
    if q.is_empty() {
        p.text(all.1, words, &TextStyle::new(13.0, Color::white(0.52)));
    } else {
        p.text(&q, words, &st);
    }
    if typing {
        let x = words.x + if q.is_empty() { 0.0 } else { p.measure(&q, &st).0.min(words.w) + 0.5 };
        let lit = crate::ui::caret_level(crate::ui::caret_clock(FIND_ID, &q));
        let line = Rect::new(x - 0.75, f.cy() - 8.0, 1.5, 16.0);
        p.fill_rounded(line, 0.75, crate::gfx::keep(blue().alpha(lit)));
    }
    lay.hits.push((f, Hit::GalFind));
    // the kinds
    let n = rows.len() + 1;
    let top = f.bottom() + 9.0;
    let row_h = ((r.bottom() - 10.0 - top) / n as f32).min(33.0);
    for i in 0..n {
        let row = Rect::new(r.x + 9.0, top + i as f32 * row_h, side - 14.0, row_h - 1.0);
        let hk = Hit::GalKind(base + i);
        if q.is_empty() && i == kind {
            p.fill_rounded(row, 8.0, gal_soft(0.16));
        } else if hot == Some(hk) {
            p.fill_rounded(row, 8.0, gal_soft(0.07));
        }
        let ic = Rect::centered(row.x + 18.0, row.cy(), 20.0, 20.0);
        let name = match i.checked_sub(1).map(|k| rows[k]) {
            Some(GalRow(name, icon, back, ink)) => {
                p.fill_rounded(ic, 5.4, crate::gfx::keep(Color::hex(*back)));
                p.icon_keep(*icon, Rect::centered(ic.cx(), ic.cy(), 12.5, 12.5), crate::gfx::keep(Color::hex(*ink)));
                *name
            }
            None => {
                p.icon(Icon::Grid, Rect::centered(ic.cx(), ic.cy(), 15.0, 15.0), white);
                all.0
            }
        };
        p.text(name, Rect::new(row.x + 36.0, row.y, row.w - 42.0, row.h), &TextStyle::new(13.0, white).medium());
        lay.hits.push((row, hk));
    }
    p.fill_rounded(Rect::new(r.x + side, r.y + 1.0, 1.0, r.h - 2.0), 0.0, Color::white(0.10));
    // what there is, under its headings
    let view = Rect::new(r.x + side + 1.0, r.y + 1.0, r.w - side - 2.0, r.h - 53.0);
    let area = Rect::new(view.x + 15.0, view.y, view.w - 30.0, view.h);
    let card = if news { GAL_NEWS + 13.0 } else { 0.0 };
    let full = card + parts.iter().map(|g| gal_place(g, area.w).1).sum::<f32>() + 8.0;
    let scroll = MENU_SCROLL.lock().map_or(Scroll::default(), |mut g| {
        let now = crate::pacer::now();
        let dt = g.1.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32().min(0.05));
        g.0.fit(full, view.h);
        g.0.step(dt, STILL.load(Ordering::Relaxed));
        g.1 = Some(now);
        g.0
    });
    p.push_scroll_clip(view, scroll.at, scroll.max - scroll.at);
    let mut y = view.y - scroll.at;
    if news {
        let wn = Rect::new(area.x, y + 13.0, area.w, GAL_NEWS);
        if wn.bottom() > view.y {
            gal_news(p, lay, wn, view, hot);
        }
        y += card;
    }
    for (i, g) in parts.iter().enumerate() {
        y = gal_part(p, lay, area, view, y, g, i == 0, hot, battery);
    }
    p.pop_clip();
    if parts.is_empty() {
        let mid = Rect::new(area.x, view.cy() - 24.0, area.w, 24.0);
        p.text("No Results", mid, &TextStyle::new(17.0, Color::white(0.80)).semibold().center());
        let under = Rect::new(area.x, mid.bottom() + 2.0, area.w, 20.0);
        p.text(&format!("for \u{201c}{q}\u{201d}"), under, &TextStyle::new(12.5, Color::white(0.55)).center());
    }
    // the foot: what to do, and Done
    let fy = r.bottom() - 51.0;
    p.fill_rounded(Rect::new(view.x, fy, view.w, 1.0), 0.0, Color::white(0.10));
    let btn = Rect::new(r.right() - 16.0 - 66.0, fy + 12.0, 66.0, 27.0);
    p.text(foot, Rect::new(area.x, fy, btn.x - area.x - 10.0, 51.0), &TextStyle::new(12.0, Color::white(0.80)));
    let back = if hot == Some(done) { blue().lerp(Color::white(1.0), 0.22) } else { blue() };
    p.fill_rounded(btn, 13.5, crate::gfx::keep(back));
    p.text("Done", btn, &TextStyle::new(13.0, crate::gfx::keep(Color::white(1.0))).semibold().center());
    lay.hits.push((btn, done));
    r
}

/// The gallery of controls in macOS 26's look (Edit Controls), beside the Control Center: a click adds a control, or it is dragged
/// into the Control Center (see `gal_window`).
fn draw_gallery26(
    p: &mut Painter,
    win_w: f32,
    hot: Option<Hit>,
    missing: &[Ctl],
    battery: Option<(u8, bool)>,
    lay: &mut Lay,
) -> Rect {
    let kind = GAL_KIND.load(Ordering::Relaxed).min(CTL_KINDS.len());
    let q = GAL_FIND.lock().map(|g| g.1.trim().to_lowercase()).unwrap_or_default();
    let parts = ctl_parts(missing, kind, &q);
    let rows: Vec<&GalRow> = CTL_KINDS.iter().map(|k| &k.0).collect();
    let foot = if GAL_FULL.load(Ordering::Relaxed) {
        "Control Center is full. Remove a control to make room."
    } else {
        "Click a control, or drag it to place it in Control Center"
    };
    let all = ("All Controls", "Search Controls");
    let news = kind == 0 && q.is_empty();
    gal_window(p, lay, win_w, 736.0, hot, all, &rows, kind, 0, &parts, battery, news, foot, Hit::DoneC)
}

/// p622: the gallery's glass, the piece that was drawn last, `a` of it: beside the Control Center it goes into the place that is kept
/// for it (`draw_control`), so what is added there or taken out never moves it to another piece.
fn gal_glass(lay: &mut Lay, kept: bool, a: f32) {
    let Some(mut g) = lay.glass.pop() else { return };
    g.2 *= a;
    match lay.glass.first_mut().filter(|_| kept) {
        Some(at) => *at = g,
        None => lay.glass.push(g),
    }
}

/// The thin slider of macOS 26's Control Center: a slim track, filled with white up to the value, no knob (a little
/// thicker while it is dragged).
/// (p629: `held` 0 - 1: it swells under the hand and goes softly back; it was thick at once)
fn thin_slider(p: &mut Painter, track: Rect, v: f32, held: f32) {
    let h = 4.0 + 5.0 * held * held * (3.0 - 2.0 * held);
    let t = Rect::new(track.x, track.cy() - h * 0.5, track.w, h);
    p.fill_rounded(t, h * 0.5, slider_ink(Color::white(0.17)).1);
    let fw = (t.w * v.clamp(0.0, 1.0)).max(h);
    p.fill_rounded(Rect::new(t.x, t.y, fw, h), h * 0.5, slider_ink(Color::white(1.0)).0);
}

/// p609: a slider's fill and its track: `c` over something dark, Apple's blue on a light grey over something light.
fn slider_ink(c: Color) -> (Color, Color) {
    use crate::gfx::either;
    (either(c, blue()), either(c, Color::black(0.13)))
}

/// p629: the empty part of the Control Center's sliders: the dark groove they had. On light glass there is less of it: over yellow or white
/// it was a black bar.
fn groove() -> Color {
    let t = ((crate::gfx::glass_light().unwrap_or(0.0) - 0.35) / 0.30).clamp(0.0, 1.0);
    Color::rgba(0.05, 0.05, 0.06, 0.65 - 0.40 * t * t * (3.0 - 2.0 * t))
}

/// The kind of control the gallery shows (its side bar).
static GAL_KIND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The kinds of control in the gallery's side bar.
const GAL_KINDS: [(&str, Icon); 5] = [
    ("All Controls", Icon::Grid),
    ("Connections", Icon::Wifi),
    ("Display & Sound", Icon::Volume),
    ("Media & Capture", Icon::Music),
    ("Tools", Icon::Settings),
];

/// Which kind (in `GAL_KINDS`) a control is.
fn ctl_kind(c: Ctl) -> usize {
    match c {
        Ctl::Wifi | Ctl::Bluetooth | Ctl::AirDrop | Ctl::Cast | Ctl::Project => 1,
        Ctl::Display | Ctl::Sound | Ctl::Dark | Ctl::Audio => 2,
        Ctl::Media | Ctl::Shot | Ctl::Record => 3,
        _ => 4,
    }
}

/// A control's size menu (a right click on it): "Size", then Small, Medium and Large (the ones it has), the one it is
/// now ticked.
fn draw_size_menu(p: &mut Painter, lay: &mut Lay, tr: Rect, c: Ctl, cur: Sz, hot: Option<Hit>) {
    let opts = ctl_sizes(c);
    let all = [(Sz::S, "Small"), (Sz::M, "Medium"), (Sz::L, "Large")];
    let row_h = 26.0;
    let n = all.iter().filter(|(s, _)| opts.contains(s)).count() as f32;
    let (w, h) = (132.0, 32.0 + row_h * n + 6.0);
    let r = Rect::new(tr.cx() - w * 0.5, tr.cy() - 6.0, w, h);
    p.fill_rounded(r, 12.0, Color::rgba(0.16, 0.16, 0.18, 0.97));
    cc_rim(p, r, 12.0);
    p.text(
        "Size",
        Rect::new(r.x + 14.0, r.y + 7.0, r.w - 20.0, 20.0),
        &TextStyle::new(12.0, Color::white(0.45)).semibold(),
    );
    let mut y = r.y + 30.0;
    for (k, (sz, name)) in all.iter().enumerate() {
        if !opts.contains(sz) {
            continue;
        }
        let row = Rect::new(r.x + 6.0, y, r.w - 12.0, row_h);
        let hk = Hit::SizePick(k);
        if hot == Some(hk) {
            p.fill_rounded(row, 7.0, blue());
        }
        if *sz == cur {
            p.icon(Icon::Check, Rect::centered(row.x + 13.0, row.cy(), 12.0, 12.0), Color::white(0.95));
        }
        p.text(name, Rect::new(row.x + 28.0, row.y, row.w - 32.0, row.h), &TextStyle::new(13.5, Color::white(0.95)));
        lay.hits.push((row, hk));
        y += row_h;
    }
}

/// The gallery of controls (Edit Controls -> Add Control), laid out like macOS 27's: a glass window beside the Control
/// Center with the kinds of controls down the left and the controls of the chosen kind as round buttons with their
/// names; a click adds one. "Done" goes back to the Control Center. Returns where the window is.
fn draw_gallery(
    p: &mut Painter,
    win_w: f32,
    hot: Option<Hit>,
    missing: &[Ctl],
    battery: Option<(u8, bool)>,
    lay: &mut Lay,
) -> Rect {
    let white = Color::white(0.96);
    let kind = GAL_KIND.load(Ordering::Relaxed).min(GAL_KINDS.len() - 1);
    let (w, h) = (640.0, 440.0);
    let x = (win_w - 380.0 - w - 36.0).max(16.0);
    let r = Rect::new(x, 110.0, w, h);
    tile(p, lay, r, 28.0);
    // the side bar
    let side = Rect::new(r.x + 10.0, r.y + 10.0, 178.0, r.h - 20.0);
    p.fill_rounded(side, 19.0, Color::white(0.05));
    for (i, (name, icon)) in GAL_KINDS.iter().enumerate() {
        let row = Rect::new(side.x + 6.0, side.y + 10.0 + i as f32 * 36.0, side.w - 12.0, 32.0);
        let hk = Hit::GalKind(i);
        if i == kind {
            p.fill_rounded(row, 10.0, Color::white(0.16));
        } else if hot == Some(hk) {
            p.fill_rounded(row, 10.0, Color::white(0.07));
        }
        p.icon(*icon, Rect::centered(row.x + 17.0, row.cy(), 15.0, 15.0), Color::white(0.85));
        p.text(name, Rect::new(row.x + 34.0, row.y, row.w - 38.0, row.h), &TextStyle::new(13.0, white).medium());
        lay.hits.push((row, hk));
    }
    // p566: Reset Control Center, at the foot of the side bar (the first click asks)
    {
        let rr = Rect::new(side.x + 6.0, side.bottom() - 42.0, side.w - 12.0, 32.0);
        let armed = RESET_ARMED.load(Ordering::Relaxed);
        if armed || hot == Some(Hit::ResetC) {
            p.fill_rounded(rr, 10.0, Color::white(if armed { 0.16 } else { 0.07 }));
        }
        p.icon(Icon::Refresh, Rect::centered(rr.x + 17.0, rr.cy(), 15.0, 15.0), Color::white(0.85));
        p.text(
            if armed { "Click Again to Reset" } else { "Reset Control Center" },
            Rect::new(rr.x + 34.0, rr.y, rr.w - 38.0, rr.h),
            &TextStyle::new(12.5, white).medium(),
        );
        lay.hits.push((rr, Hit::ResetC));
    }
    // the controls of that kind (only the ones not yet in the Control Center)
    let area = Rect::new(side.right() + 18.0, r.y + 18.0, r.right() - side.right() - 36.0, r.h - 18.0 - 64.0);
    p.text(GAL_KINDS[kind].0, Rect::new(area.x, area.y, area.w, 22.0), &TextStyle::new(15.0, white).semibold());
    let shown: Vec<(usize, Ctl)> =
        missing.iter().copied().enumerate().filter(|(_, c)| kind == 0 || ctl_kind(*c) == kind).collect();
    if shown.is_empty() {
        p.text(
            "Everything here is already in Control Center",
            Rect::new(area.x, area.y + 40.0, area.w, 20.0),
            &TextStyle::new(13.0, cc_soft(0.5)),
        );
    }
    let cols = 4usize;
    let cw = area.w / cols as f32;
    for (n, (i, c)) in shown.iter().enumerate() {
        let (col, row) = (n % cols, n / cols);
        let top = area.y + 36.0 + row as f32 * 92.0;
        if top + 84.0 > area.bottom() {
            break;
        }
        let (cx, cy) = (area.x + cw * (col as f32 + 0.5), top + 28.0);
        let (icon, name, _, _) = ctl_info(*c, battery);
        let hk = Hit::Row(2 + *i);
        p.fill_circle(cx, cy, 26.0, Color::white(if hot == Some(hk) { 0.24 } else { 0.14 }));
        p.stroke_circle(cx, cy, 25.5, 1.0, Color::white(0.18));
        match icon {
            Some(ic) => p.icon(ic, Rect::centered(cx, cy, 24.0, 24.0), white),
            None => dark_glyph(p, cx, cy, 0.7, white),
        }
        p.text(name, Rect::new(cx - cw * 0.5, cy + 32.0, cw, 18.0), &TextStyle::new(11.5, Color::white(0.85)).center());
        lay.hits.push((Rect::centered(cx, cy + 12.0, cw - 6.0, 84.0), hk));
    }
    // the bottom: what to do, and Done
    let foot = r.bottom() - 48.0;
    p.fill_rounded(Rect::new(area.x, foot - 8.0, area.w, 1.0), 0.5, Color::white(0.10));
    p.text(
        "Click a control to add it to Control Center",
        Rect::new(area.x, foot, area.w - 100.0, 32.0),
        &TextStyle::new(12.0, cc_soft(0.55)),
    );
    let done = Rect::new(r.right() - 18.0 - 86.0, foot + 1.0, 86.0, 30.0);
    p.fill_rounded(done, 15.0, if hot == Some(Hit::DoneC) { blue().lerp(Color::white(1.0), 0.22) } else { blue() });
    p.text("Done", done, &TextStyle::new(13.5, white).semibold().center());
    lay.hits.push((done, Hit::DoneC));
    r
}

/// Which kind of widget the widget gallery shows (0: all, then `WID_KINDS`).
static WGAL_KIND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Which kind of widget it is (in `WID_KINDS`, from 1).
fn wid_kind(w: Wid) -> usize {
    match w {
        Wid::Calendar | Wid::Clock | Wid::World | Wid::Month | Wid::Year => 1,
        Wid::Battery | Wid::Processor | Wid::Memory | Wid::Uptime | Wid::Network => 2,
        Wid::Playing | Wid::Timer => 3,
    }
}

/// A widget's symbol in the gallery.
fn wid_icon(w: Wid) -> Icon {
    match w {
        Wid::Calendar | Wid::Month => Icon::Grid,
        Wid::Clock | Wid::Timer => Icon::Timer,
        Wid::Battery => Icon::Bolt,
        Wid::Processor => Icon::Cpu,
        Wid::Memory => Icon::Ram,
        Wid::Playing => Icon::Music,
        Wid::World => Icon::Globe,
        Wid::Year => Icon::Pulse,
        Wid::Uptime => Icon::Refresh,
        Wid::Network => Icon::Wifi,
    }
}

/// The gallery of widgets (Edit Widgets → Add Widget), the same window as the Control Center's gallery of controls (p621, see
/// `gal_window`): a click adds a widget, "Done" goes back to them. Returns where the window is.
fn draw_wid_gallery(p: &mut Painter, win_w: f32, hot: Option<Hit>, missing: &[Wid], lay: &mut Lay) -> Rect {
    let kind = WGAL_KIND.load(Ordering::Relaxed).min(WID_KINDS.len());
    let q = GAL_FIND.lock().map(|g| g.1.trim().to_lowercase()).unwrap_or_default();
    let parts = wid_parts(missing, kind, &q);
    let rows: Vec<&GalRow> = WID_KINDS.iter().collect();
    // (Done is the gallery's "Close" row: back to the widgets, still editing)
    let done = Hit::Row(2 + missing.len().max(1) + 1);
    let all = ("All Widgets", "Search Widgets");
    // (the widgets' kinds are told apart from the controls' by 100 and up)
    gal_window(p, lay, win_w, 560.0, hot, all, &rows, kind, 100, &parts, None, false, "Click a widget to add it", done)
}

/// The widgets' one accent (monochrome, as macOS 27's widgets in that look).
const MONO: Color = Color::rgba(1.0, 1.0, 1.0, 0.86);

/// The facts shown by About This PC: (label, value).
static ABOUT: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Dark mode: 1 on, 0 off, -1 not known.
static DARK_ON: AtomicI8 = AtomicI8::new(-1);
/// The icons that live in the tray: (name, program).
static TRAY: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Battery health: (read yet, percent of the original capacity (0 = unknown), charge cycles (0 = unknown)).
static BATT: Mutex<(bool, u8, u32)> = Mutex::new((false, 0, 0));
/// Minutes left as the battery itself says (0 = it does not know).
static RUN_MINS: AtomicI32 = AtomicI32::new(0);
/// Where the charge was when this stretch on battery began (since when, percent), to work out the time left.
static DROP: Mutex<Option<(Instant, u8)>> = Mutex::new(None);

/// Remember where a stretch on battery began (a charger, or a higher charge, starts it again).
fn track_batt(pct: u8, ac: bool) {
    if let Ok(mut g) = DROP.lock() {
        if ac {
            *g = None;
        } else if g.map_or(true, |(_, p)| pct > p) {
            *g = Some((Instant::now(), pct));
        }
    }
}

/// Seconds left on battery, from how fast the charge has fallen (needs a few minutes and a lost percent).
fn est_secs(pct: u8) -> Option<u32> {
    let g = DROP.lock().ok()?;
    let (since, start) = (*g)?;
    let lost = start.checked_sub(pct).filter(|l| *l > 0)?;
    let spent = since.elapsed().as_secs_f32();
    if spent < 120.0 {
        return None;
    }
    Some((spent / lost as f32 * pct as f32) as u32)
}
/// What a read of the system is for (see `MenuBar::probe`).
const P_RADIO: u8 = 1;
const P_NET: u8 = 2;
const P_TRAY: u8 = 4;
const P_BATT: u8 = 8;
const P_ABOUT: u8 = 16;
const P_WLAN: u8 = 32;
/// The cover of the music playing: the song it was read for (title and artist) and the picture.
static ART: Mutex<(String, Option<ImageData>)> = Mutex::new((String::new(), None));
/// Title, artist, playing.
static MEDIA: Mutex<(String, String, bool)> = Mutex::new((String::new(), String::new(), false));

unsafe extern "system" fn on_foreground(_h: HWINEVENTHOOK, _e: u32, _w: HWND, _o: i32, _c: i32, _t: u32, _ms: u32) {
    let h = BAR_HWND.load(Ordering::Relaxed);
    if h != 0 {
        crate::genie::after(HWND(h as *mut _), WM_FRONT, 0);
    }
}

// ---- measurements (reference pixels) ---------------------------------------------------------------------------

/// Logical pixels per reference pixel.
const K: f32 = 0.75;
const BAR_H: f32 = 38.0;
/// The capsule behind an open title.
const CAP_H: f32 = 33.0;
const CAP_Y: f32 = 2.5;
const FONT: f32 = 17.9;

/// p630: the logo at the left of the bar: the user's own drawing, as asked, as smooth curves (traced from their 512 x 512 picture, to within a
/// tenth of a percent of it), so that it is sharp at every size: each part's start, then its curves.
#[rustfmt::skip]
const LOGO: [((f32, f32), &[[f32; 6]]); 2] = [
    ((260.5, 124.7), &[
        [247.5, 125.1, 250.5, 114.5, 251.0, 103.6],
        [253.1, 57.3, 297.1, 9.4, 342.5, 1.9],
        [358.3, -0.7, 360.8, -3.9, 360.9, 14.0],
        [361.5, 67.6, 315.9, 123.1, 260.5, 124.7],
    ]),
    ((182.3, 512.0), &[
        [141.6, 512.3, 105.8, 457.4, 87.7, 425.7],
        [44.4, 349.9, 21.6, 226.1, 91.7, 158.6],
        [111.2, 139.9, 133.4, 129.0, 160.0, 124.3],
        [188.6, 119.2, 211.8, 129.3, 237.7, 139.1],
        [243.9, 141.5, 252.5, 144.9, 259.3, 144.9],
        [269.7, 144.9, 290.6, 134.8, 301.0, 131.2],
        [311.9, 127.5, 324.0, 123.8, 335.5, 122.2],
        [364.6, 118.1, 399.7, 128.1, 423.2, 144.8],
        [429.4, 149.2, 449.9, 167.9, 451.7, 174.4],
        [451.9, 175.0, 452.2, 176.9, 451.7, 177.5],
        [447.8, 181.2, 438.4, 188.1, 433.0, 192.8],
        [428.6, 196.6, 423.3, 202.6, 419.5, 207.3],
        [399.4, 232.1, 394.8, 261.9, 399.8, 292.5],
        [404.0, 317.6, 419.9, 342.1, 440.6, 356.9],
        [446.5, 361.1, 462.1, 369.3, 464.8, 372.0],
        [466.8, 373.9, 455.4, 400.7, 453.7, 404.7],
        [440.5, 435.3, 401.5, 497.0, 368.8, 507.7],
        [354.6, 512.4, 342.0, 512.0, 327.6, 508.7],
        [321.5, 507.4, 313.7, 503.7, 307.9, 501.3],
        [293.5, 495.2, 281.3, 491.4, 265.4, 491.3],
        [233.2, 491.0, 211.7, 511.8, 182.3, 512.0],
    ]),
];

/// p630: draws it `h` tall, centred on (`cx`, `cy`), in one colour: white on a dark bar, dark on a light one, as the words beside it.
fn draw_logo(p: &Painter, cx: f32, cy: f32, h: f32, c: Color) {
    let k = h / 512.0;
    p.fill_cached((90, (h * 64.0) as i32, 0, 0, 0), cx - 256.0 * k, cy - 256.0 * k, c, |b| {
        for ((x, y), curves) in LOGO {
            b.move_to(x * k, y * k);
            for q in curves {
                b.cubic_to(q[0] * k, q[1] * k, q[2] * k, q[3] * k, q[4] * k, q[5] * k);
            }
            b.close();
        }
    });
}

/// How tall it is: 1.19 times the size of the words, as in Apple's bar.
const LOGO_H: f32 = FONT * 1.19;
/// Space between the capsule edge and a title.
const CAP_PAD: f32 = 12.5;
/// Space between two titles (text edge to text edge).
const TITLE_GAP: f32 = 28.0;
/// The least the space shrinks to when the titles would run under the notch.
const TITLE_GAP_MIN: f32 = 14.0;
/// p631: the lists as macOS 27's own menus, measured on them: a row of 24 points, 11 for a line between two groups, 5 round the rows,
/// corners of 13 (the highlight's 8), words 16 from the edge (one of its points is 1.377 here, as our 17.9 is its 13).
const ROW_H: f32 = 24.0 * APPLE_PT;
const SEP_H: f32 = 11.0 * APPLE_PT;
/// Space around the rows of a menu, the same on all four sides (so the highlight's corners follow the panel's).
const PANEL_PAD: f32 = 7.0;
/// The corners of a list, and the line between two groups of rows: how thick it is.
/// (p633: Apple's 12.5 points, fitted to the outline of four of its menus; 13 before)
const LIST_R: f32 = 17.2;
/// One of Apple's points in the lists' units.
const APPLE_PT: f32 = 1.377;
/// p634: and in the Control Center's and the widgets'.
const CC_PT: f32 = 1.2417;
const SEP_LINE: f32 = 4.0 / 3.0;
const PANEL_TOP: f32 = 41.0;
const PANEL_R: f32 = 18.0;
/// The menus: one panel of dark frosted glass (the macOS 27 look, in dark).
const MAC_MENUS: bool = true;
/// The corners of a sheet: a page of the Control Center, a big widget (p574: large, as asked for; the lists have `LIST_R`).
const MENU_R: f32 = 34.0;
/// The corners of a row's highlight: one centre with the panel's (`LIST_R` less `PANEL_PAD`).
const ROW_R: f32 = LIST_R - PANEL_PAD;
/// A menu is as wide as its words need, between these two.
const MENU_W: f32 = 230.0;
const MENU_W_MAX: f32 = 560.0;
/// Where the words of a row start, and how far from the panel's right edge its shortcut ends.
const ROW_IN: f32 = 22.0;
/// How far from the panel's right edge a shortcut ends (as Apple's: a little inside the lines between the groups).
const HINT_IN: f32 = 24.5;
/// Where they start in a menu with check marks (in every row of it, ticked or not).
const ROW_IN_CHECK: f32 = 45.0;
/// Where they start behind a program's picture, and behind the round icon of a network or a device.
const ROW_IN_PIC: f32 = 57.0;
const ROW_IN_ROUND: f32 = 67.0;
/// The least room between a row's words and its shortcut.
const HINT_GAP: f32 = 30.0;
/// The window is this tall, so a panel has room to open.
const WIN_H: f32 = 840.0;
/// The strip of the screen edge (device pixels) that wakes a hidden bar.
const STRIP_PX: f32 = 4.0;

#[derive(Clone, Debug, PartialEq)]
enum Act {
    None,
    /// A program, link or settings page.
    Run(String),
    /// A key combination sent to the app in front.
    Keys {
        ctrl: bool,
        shift: bool,
        alt: bool,
        vk: u16,
    },
    /// The Windows key with another key.
    WinKey(u16),
    Minimize,
    Zoom,
    Close,
    /// Every window of the app in front closes.
    QuitApp,
    Exit,
    /// Switch Wi-Fi (true) or Bluetooth (false); the panel stays open.
    Radio(bool),
    /// Bring a program forward, or start it.
    App(String),
    /// A key combination with any of the modifier keys (the Windows key too).
    Chord {
        ctrl: bool,
        shift: bool,
        alt: bool,
        win: bool,
        vk: u16,
    },
    /// Back to the control center from the menu of one of its controls.
    Back,
    /// Light (false) or dark (true) mode; the panel stays open.
    Dark(bool),
    /// Volume (true) or brightness (false) to a level in percent; the panel stays open.
    Level(bool, u8),
    /// Start a timer for this many seconds (0 stops it); the panel stays open.
    Timer(u32),
    /// p566: start or stop the stopwatch (0), or reset it (1); the panel stays open.
    Stopwatch(u8),
    /// A power mode: 0 balanced, 1 best performance, 2 battery saver; the panel stays open.
    Power(u8),
    /// Turn the screens off.
    DisplayOff,
    /// Open the About This PC panel.
    About,
    /// Join a saved Wi-Fi network; the panel stays open.
    Join(String),
    /// Leave the Wi-Fi network; the panel stays open.
    Leave,
    /// Close a tray program (by its program file).
    Quit(String),
    /// Close a tray program and start it again.
    Restart(String),
}

#[derive(Clone)]
struct It {
    label: String,
    hint: String,
    act: Act,
    sep: bool,
    /// Needs a second click (restart, shut down, log out).
    confirm: bool,
    /// Greyed out and not clickable.
    dim: bool,
    /// A check mark in front (Some) and whether it is ticked.
    check: Option<bool>,
    /// A picture in front.
    img: Option<ImageData>,
    /// 0 a plain row; the macOS 27 rows: 1 a bold title with a switch, 2 a small heading, 3 a network, 4 a bold
    /// row with a chevron, 6 a password being typed (the letters are in `label`), 7 the menu's title with its value at
    /// the right, 8 a line of information, 10 the same with a picture in front.
    style: u8,
    /// p634: a small symbol in front, as in Apple's menus, and how wide the menu's symbols are (in points: its words begin after the widest).
    sym: Option<(Sym, f32)>,
}

/// p634: the symbols of the menus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sym {
    Laptop,
    Gear,
    Bag,
}

fn it(label: &str, hint: &str, act: Act) -> It {
    It {
        label: label.to_string(),
        hint: hint.to_string(),
        act,
        sep: false,
        confirm: false,
        dim: false,
        check: None,
        img: None,
        style: 0,
        sym: None,
    }
}
/// A row with a symbol in front, in a menu whose widest is `w` points.
fn with_sym(sym: Sym, w: f32, m: It) -> It {
    It { sym: Some((sym, w)), ..m }
}
fn dim(label: &str) -> It {
    It { dim: true, ..it(label, "", Act::None) }
}
fn sure(label: &str, act: Act) -> It {
    It { confirm: true, ..it(label, "", act) }
}
/// The title of a menu, with its value at the right.
fn title(label: &str, value: &str) -> It {
    It { style: 7, hint: value.to_string(), ..dim(label) }
}
/// A small heading over the rows that belong together.
fn heading(label: &str) -> It {
    It { style: 2, ..dim(label) }
}
/// A line to read: it has no highlight, because a click on it does nothing.
fn info(label: &str) -> It {
    It { style: 8, ..dim(label) }
}
/// Something that went wrong, with a warning sign in front.
fn warn(label: &str) -> It {
    It { style: 11, ..dim(label) }
}
/// The note under a password while the network answers.
const JOINING: &str = "Joining\u{2026}";
fn sep() -> It {
    It { sep: true, ..it("", "", Act::None) }
}
fn run(cmd: &str) -> Act {
    Act::Run(cmd.to_string())
}
fn keys(ctrl: bool, shift: bool, alt: bool, vk: u16) -> Act {
    Act::Keys { ctrl, shift, alt, vk }
}
fn ctrl(vk: u8) -> Act {
    keys(true, false, false, vk as u16)
}

const VK_COMMA: u16 = 0xBC;
const VK_PLUS: u16 = 0xBB;
const VK_MINUS: u16 = 0xBD;

/// The menus an app shows after its name: `kind` 1 is a browser.
fn menu_names(kind: u8, exe: &str) -> Vec<&'static str> {
    if kind == 1 {
        let marks = if exe.contains("krypton") || exe.contains("msedge") { "Favorites" } else { "Bookmarks" };
        vec!["File", "Edit", "View", "History", marks, "Tab", "Window", "Help"]
    } else {
        vec!["File", "Edit", "Window", "Help"]
    }
}

/// What a menu holds. 0 = the logo menu, 1 = the app menu, then the named menus.
fn menu_items(i: usize, name: &str, app: &str, user: &str) -> Vec<It> {
    match (i, name) {
        (0, _) => vec![
            // (p634: with symbols in front, as Apple's, and the keys Windows itself has for them at the right)
            with_sym(Sym::Laptop, 17.0, it("About This PC", "", Act::About)),
            sep(),
            with_sym(Sym::Gear, 17.0, it("System Settings\u{2026}", "", run("ms-settings:"))),
            with_sym(Sym::Bag, 17.0, it("Microsoft Store", "", run("ms-windows-store:"))),
            sep(),
            it("Recent Items", "", run("shell:recent")),
            sep(),
            it("Force Quit\u{2026}", "Ctrl+Shift+Esc", run("taskmgr.exe")),
            sep(),
            it("Sleep", "", run("rundll32.exe powrprof.dll,SetSuspendState 0,1,0")),
            sure("Restart\u{2026}", run("shutdown /r /t 0")),
            sure("Shut Down\u{2026}", run("shutdown /s /t 0")),
            sep(),
            it("Lock Screen", "Win+L", run("rundll32.exe user32.dll,LockWorkStation")),
            sure(&format!("Log Out {user}\u{2026}"), run("shutdown /l")),
            sep(),
            it("Quit Notch and Show Taskbar", "", Act::Exit),
        ],
        (1, _) => vec![
            dim(&format!("About {app}")),
            sep(),
            with_sym(Sym::Gear, 12.0, it("Settings\u{2026}", "Ctrl+,", keys(true, false, false, VK_COMMA))),
            sep(),
            it(&format!("Hide {app}"), "", Act::Minimize),
            it("Hide Others", "", Act::WinKey(0x24)),
            // (Windows' own key for it: Windows+Shift+M brings back what was minimized)
            it("Show All", "", Act::Chord { ctrl: false, shift: true, alt: false, win: true, vk: b'M' as u16 }),
            sep(),
            it(&format!("Quit {app}"), "", Act::QuitApp),
        ],
        (_, "File") => vec![
            it("New Window", "Ctrl+N", ctrl(b'N')),
            it("New Tab", "Ctrl+T", ctrl(b'T')),
            it("Open\u{2026}", "Ctrl+O", ctrl(b'O')),
            sep(),
            it("Close Window", "Alt+F4", Act::Close),
            it("Save", "Ctrl+S", ctrl(b'S')),
            sep(),
            it("Print\u{2026}", "Ctrl+P", ctrl(b'P')),
        ],
        (_, "Edit") => vec![
            it("Undo", "Ctrl+Z", ctrl(b'Z')),
            it("Redo", "Ctrl+Y", ctrl(b'Y')),
            sep(),
            it("Cut", "Ctrl+X", ctrl(b'X')),
            it("Copy", "Ctrl+C", ctrl(b'C')),
            it("Paste", "Ctrl+V", ctrl(b'V')),
            it("Select All", "Ctrl+A", ctrl(b'A')),
            sep(),
            it("Find\u{2026}", "Ctrl+F", ctrl(b'F')),
        ],
        (_, "View") => vec![
            it("Reload", "Ctrl+R", ctrl(b'R')),
            sep(),
            it("Zoom In", "Ctrl++", keys(true, false, false, VK_PLUS)),
            it("Zoom Out", "Ctrl+-", keys(true, false, false, VK_MINUS)),
            it("Actual Size", "Ctrl+0", ctrl(b'0')),
            sep(),
            it("Enter Full Screen", "F11", keys(false, false, false, 0x7A)),
        ],
        (_, "History") => vec![
            it("Back", "Alt+Left", keys(false, false, true, 0x25)),
            it("Forward", "Alt+Right", keys(false, false, true, 0x27)),
            sep(),
            it("Show All History", "Ctrl+H", ctrl(b'H')),
        ],
        (_, "Bookmarks") | (_, "Favorites") => vec![
            it("Bookmark This Tab", "Ctrl+D", ctrl(b'D')),
            sep(),
            it("Show All Bookmarks", "Ctrl+Shift+O", keys(true, true, false, b'O' as u16)),
        ],
        (_, "Tab") => vec![
            it("New Tab", "Ctrl+T", ctrl(b'T')),
            it("Close Tab", "Ctrl+W", ctrl(b'W')),
            it("Reopen Closed Tab", "Ctrl+Shift+T", keys(true, true, false, b'T' as u16)),
            sep(),
            it("Next Tab", "Ctrl+Tab", keys(true, false, false, 0x09)),
            it("Previous Tab", "Ctrl+Shift+Tab", keys(true, true, false, 0x09)),
        ],
        (_, "Window") => vec![it("Minimize", "", Act::Minimize), it("Zoom", "", Act::Zoom)],
        _ => vec![it("Help", "F1", keys(false, false, false, 0x70))],
    }
}

const FOCUS: [&str; 4] = ["Do Not Disturb", "Work", "Sleep", "Reduce Interruptions"];

// -- the control center and the widgets: what is in them, how big, and where ------------------------------------

/// How big a control or a widget is: a small button, a wide one, a big square.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sz {
    S,
    M,
    L,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ctl {
    Wifi,
    Bluetooth,
    AirDrop,
    Media,
    Tasks,
    Cast,
    Dark,
    Shot,
    Focus,
    Display,
    Sound,
    Battery,
    Timer,
    Lock,
    Project,
    Record,
    Apps,
    Access,
    Clipboard,
    Tile,
    Audio,
    /// p566: a stopwatch, and a new quick note (as macOS 27's controls).
    Stopwatch,
    Note,
}

const ALL_CTL: [Ctl; 23] = [
    Ctl::Wifi,
    Ctl::Bluetooth,
    Ctl::AirDrop,
    Ctl::Media,
    Ctl::Tasks,
    Ctl::Cast,
    Ctl::Dark,
    Ctl::Shot,
    Ctl::Focus,
    Ctl::Display,
    Ctl::Sound,
    Ctl::Battery,
    Ctl::Timer,
    Ctl::Lock,
    Ctl::Project,
    Ctl::Record,
    Ctl::Apps,
    Ctl::Access,
    Ctl::Clipboard,
    Ctl::Tile,
    Ctl::Audio,
    Ctl::Stopwatch,
    Ctl::Note,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wid {
    Calendar,
    Clock,
    Battery,
    Processor,
    Memory,
    Playing,
    Timer,
    World,
    Month,
    Year,
    Uptime,
    Network,
}

const ALL_WID: [Wid; 12] = [
    Wid::Calendar,
    Wid::Clock,
    Wid::Battery,
    Wid::Processor,
    Wid::Memory,
    Wid::Playing,
    Wid::Timer,
    Wid::World,
    Wid::Month,
    Wid::Year,
    Wid::Uptime,
    Wid::Network,
];

fn ctl_label(c: Ctl) -> &'static str {
    match c {
        Ctl::Wifi => "Wi-Fi",
        Ctl::Bluetooth => "Bluetooth",
        Ctl::AirDrop => "AirDrop",
        Ctl::Media => "Now Playing",
        Ctl::Tasks => "Task View",
        Ctl::Cast => "Screen Mirroring",
        Ctl::Dark => "Dark Mode",
        Ctl::Shot => "Screenshot",
        Ctl::Focus => "Focus",
        Ctl::Display => "Display",
        Ctl::Sound => "Sound",
        Ctl::Battery => "Battery",
        Ctl::Timer => "Timer",
        Ctl::Lock => "Lock Screen",
        Ctl::Project => "Project to Screen",
        Ctl::Record => "Screen Recording",
        Ctl::Apps => "Quick Apps",
        Ctl::Access => "Accessibility",
        Ctl::Clipboard => "Clipboard",
        Ctl::Tile => "Tile Windows",
        Ctl::Audio => "Mute",
        Ctl::Stopwatch => "Stopwatch",
        Ctl::Note => "Quick Note",
    }
}

fn wid_label(w: Wid) -> &'static str {
    match w {
        Wid::Calendar => "Calendar",
        Wid::Clock => "Clock",
        Wid::Battery => "Battery",
        Wid::Processor => "Processor",
        Wid::Memory => "Memory",
        Wid::Playing => "Now Playing",
        Wid::Timer => "Timer",
        Wid::World => "World Clock",
        Wid::Month => "Month",
        Wid::Year => "Year Progress",
        Wid::Uptime => "Uptime",
        Wid::Network => "Network",
    }
}

/// The sizes a control can have.
fn ctl_sizes(c: Ctl) -> &'static [Sz] {
    match c {
        Ctl::Display | Ctl::Sound => &[Sz::S, Sz::M, Sz::L],
        // (p622: a small one too, as Apple's: a round play button)
        Ctl::Media => &[Sz::S, Sz::M, Sz::L],
        _ => &[Sz::S, Sz::M, Sz::L],
    }
}

/// Columns and rows of the grid a control covers (the control center has four columns).
fn ctl_dims(c: Ctl, s: Sz) -> (usize, usize) {
    match (c, s) {
        (Ctl::Display | Ctl::Sound, Sz::S) => (2, 1),
        (Ctl::Display | Ctl::Sound, Sz::L) => (1, 2),
        (Ctl::Display | Ctl::Sound, _) => (4, 1),
        (Ctl::Media, Sz::S) => (1, 1),
        (Ctl::Media, Sz::L) => (2, 2),
        (Ctl::Media, _) => (4, 1),
        (_, Sz::S) => (1, 1),
        (_, Sz::M) => (2, 1),
        (_, Sz::L) => (2, 2),
    }
}

/// Columns and rows of a widget (the widget column has two columns).
fn wid_dims(s: Sz) -> (usize, usize) {
    match s {
        Sz::S => (1, 1),
        Sz::M => (2, 1),
        Sz::L => (2, 2),
    }
}

const CC_ROWS: usize = 8;
const WD_ROWS: usize = 3;
/// p607: how big a widget is beside its first drawings (it is as big as the Control Center's tiles), and its corners.
const WD_K: f32 = 172.5 / 202.7;
const WD_R: f32 = 31.0;
const CC_TOP: f32 = 53.5;
/// p617: how far the blur behind the Control Center reaches past it, fading out on the way (as asked).
/// p633: as Apple's: the blur ends 48 of its points out and the soft shade 120 (one of its points is 1.242 of these), both from just inside
/// the outermost buttons on (`BACK_IN`). See `glasscap::back_fade`. (230 before: a third more to draw.)
const BACK_REACH: f32 = 159.0;
const BACK_IN: f32 = 10.0;
// (p622: Apple's own proportions: a round button is a true circle, and what lies between two is 0.19 of one: it was 0.22)
const CC_COLW: f32 = 79.5;
const CC_COLG: f32 = 44.5 / 3.0;
const CC_ROWH: f32 = 79.5;
const CC_ROWG: f32 = 15.0;
/// (p635: the accent of the settings)
fn blue() -> Color {
    crate::gfx::accent()
}

/// Where each thing goes: the first free spot, reading left to right and top to bottom (None: no room).
fn pack(sizes: &[(usize, usize)], cols: usize, rows: usize) -> Vec<Option<(usize, usize)>> {
    let mut used = vec![false; cols * rows];
    let mut out = Vec::with_capacity(sizes.len());
    for &(w, h) in sizes {
        let mut at = None;
        if w >= 1 && h >= 1 && w <= cols && h <= rows {
            'scan: for r in 0..=(rows - h) {
                for c in 0..=(cols - w) {
                    let free = (0..h).all(|dy| (0..w).all(|dx| !used[(r + dy) * cols + c + dx]));
                    if free {
                        at = Some((c, r));
                        break 'scan;
                    }
                }
            }
        }
        if let Some((c, r)) = at {
            for dy in 0..h {
                for dx in 0..w {
                    used[(r + dy) * cols + c + dx] = true;
                }
            }
        }
        out.push(at);
    }
    out
}

fn fits_ctl(v: &[(Ctl, Sz)]) -> bool {
    let sizes: Vec<(usize, usize)> = v.iter().map(|&(c, s)| ctl_dims(c, s)).collect();
    pack(&sizes, 4, cc_rows()).iter().all(|s| s.is_some())
}

/// A place in the grid: its column and its row (or how many of each a control covers).
type Cell = (usize, usize);

/// p622: where the person put each control (its top left place in the grid). Places left free stay free, as in Apple's.
static CELLS: Mutex<Vec<(Ctl, Cell)>> = Mutex::new(Vec::new());

/// p622: where everything goes: each to the place it is `want`ed in, the one at `first` before all others. What stood there, and what
/// has no place yet, goes to the nearest free place (the big ones first: there are fewer places for them), all the rest stays
/// where it is. None: there is no room for that one.
fn settle(sizes: &[Cell], want: &[Option<Cell>], first: Option<usize>, cols: usize, rows: usize) -> Vec<Option<Cell>> {
    let mut used = vec![false; cols * rows];
    let mut out = vec![None; sizes.len()];
    let free = |used: &[bool], (w, h): Cell, (c, r): Cell| {
        w >= 1
            && h >= 1
            && c + w <= cols
            && r + h <= rows
            && (r..r + h).all(|y| (c..c + w).all(|x| !used[y * cols + x]))
    };
    let take = |used: &mut [bool], (w, h): Cell, (c, r): Cell| {
        (r..r + h).for_each(|y| (c..c + w).for_each(|x| used[y * cols + x] = true));
    };
    // (never over the grid's edge)
    let inside = |i: usize| {
        let (w, h) = sizes[i];
        want.get(i).copied().flatten().map(|(c, r)| (c.min(cols.saturating_sub(w)), r.min(rows.saturating_sub(h))))
    };
    let mut left: Vec<usize> = Vec::new();
    for i in first.into_iter().chain((0..sizes.len()).filter(|i| Some(*i) != first)) {
        match inside(i).filter(|at| free(&used, sizes[i], *at)) {
            Some(at) => {
                take(&mut used, sizes[i], at);
                out[i] = Some(at);
            }
            None => left.push(i),
        }
    }
    let area = |i: usize| if inside(i).is_some() { sizes[i].0 * sizes[i].1 } else { 0 };
    left.sort_by_key(|&i| std::cmp::Reverse(area(i)));
    for i in left {
        let to = inside(i).unwrap_or((0, 0));
        let far =
            |(c, r): Cell| if inside(i).is_some() { c.abs_diff(to.0).pow(2) + r.abs_diff(to.1).pow(2) } else { 0 };
        let spots = (0..rows).flat_map(|r| (0..cols).map(move |c| (c, r)));
        let at = spots.filter(|at| free(&used, sizes[i], *at)).min_by_key(|at| (far(*at), at.1, at.0));
        if let Some(at) = at {
            take(&mut used, sizes[i], at);
        }
        out[i] = at;
    }
    out
}

/// p622: how many rows of the grid there are on this screen: eight, or as many as fit above its lower edge.
fn cc_rows() -> usize {
    let fit = (menu_room(CC_TOP) + CC_ROWG - 12.0) / (CC_ROWH + CC_ROWG);
    (fit.floor().max(0.0) as usize).clamp(4, CC_ROWS)
}

/// p622: where the Control Center's controls stand.
fn ctl_spots(ctls: &[(Ctl, Sz)]) -> Vec<Option<Cell>> {
    let sizes: Vec<Cell> = ctls.iter().map(|&(c, s)| ctl_dims(c, s)).collect();
    let want: Vec<Option<Cell>> = match CELLS.lock() {
        Ok(g) => ctls.iter().map(|(c, _)| g.iter().find(|k| k.0 == *c).map(|k| k.1)).collect(),
        Err(_) => vec![None; ctls.len()],
    };
    let v = settle(&sizes, &want, None, 4, cc_rows());
    // (a screen too low for all of them: they stand as they did, the last ones past its edge)
    if v.iter().all(|s| s.is_some()) {
        v
    } else {
        settle(&sizes, &want, None, 4, CC_ROWS)
    }
}

/// p622: of the sizes a control can have, the one its lower right corner says while it is dragged there (`x`, `y`: where that corner is
/// asked to be, from the Control Center's left edge and the window's top; `home`: its place in the grid). The next one is taken
/// halfway there, and the one it has holds on a little, so it does not flicker between two.
fn size_at(c: Ctl, now: Sz, home: Cell, x: f32, y: f32) -> Sz {
    let off = |s: Sz| {
        let (w, h) = ctl_dims(c, s);
        let r = cc_rect(0.0, home.0.min(4 - w), home.1.min(cc_rows().saturating_sub(h)), w, h);
        (r.right() - x).hypot(r.bottom() - y) - if s == now { 10.0 } else { 0.0 }
    };
    ctl_sizes(c).iter().copied().min_by(|a, b| off(*a).total_cmp(&off(*b))).unwrap_or(now)
}

/// p622: the place in the grid a control `w` x `h` big has when its top left corner is at (`x`, `y`) (as in `size_at`).
fn cell_at(x: f32, y: f32, (w, h): Cell) -> Cell {
    let n = |v: f32, step: f32, most: usize| (v / step).round().clamp(0.0, most as f32) as usize;
    (n(x, CC_COLW + CC_COLG, 4 - w), n(y - CC_TOP, CC_ROWH + CC_ROWG, cc_rows().saturating_sub(h)))
}

/// p622: a control on its way to another place or another size: its shape glides there in about 0.4 seconds, quickly at first and
/// with a soft stop, never past it, as in Apple's (from the speed it has, when it is sent somewhere else on the way).
struct Glide {
    c: Ctl,
    /// Its left, top, width and height.
    s: [crate::anim::Spring; 4],
    sz: Sz,
    /// The size it had before, and how far what is on it has changed to this one (1: all of it).
    was: Sz,
    k: crate::anim::Spring,
    at: Instant,
    /// Put here while the panel was open: it fades in.
    born: Option<Instant>,
}
/// How long a control that was just put in takes to fade in.
const BORN_S: f32 = 0.10;
static GLIDES: Mutex<Vec<Glide>> = Mutex::new(Vec::new());
const GLIDE_S: f32 = 0.27;

/// How many pixels there are to a dip (for what glides: see `whole`).
static PX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// p622: on whole pixels, its size as it is: a thing that only moves keeps one size, so its glass is not made anew on the way.
fn whole(r: Rect) -> Rect {
    let s = f32::from_bits(PX.load(Ordering::Relaxed)).max(0.5);
    let w = |v: f32| (v * s).round() / s;
    Rect::new(w(r.x), w(r.y), r.w, r.h)
}

/// Where the control is now on its way to `to`, what its content is changing from and how far (0 - 1), and how much of it shows.
/// `new`: one that was not there before was just put in.
fn glide(c: Ctl, sz: Sz, to: Rect, new: bool) -> (Rect, Option<(Sz, f32)>, f32) {
    let now = crate::pacer::now();
    let Ok(mut g) = GLIDES.lock() else { return (to, None, 1.0) };
    let goal = [to.x, to.y, to.w, to.h];
    let Some(e) = g.iter_mut().find(|e| e.c == c) else {
        let s = goal.map(|v| crate::anim::Spring::new(v, GLIDE_S, 1.0));
        let born = new.then_some(now);
        g.push(Glide { c, s, sz, was: sz, k: crate::anim::Spring::unit(1.0, GLIDE_S, 1.0), at: now, born });
        return (to, None, if new { 0.0 } else { 1.0 });
    };
    let shows = e.born.map_or(1.0, |t| (now.saturating_duration_since(t).as_secs_f32() / BORN_S).min(1.0));
    if shows >= 1.0 {
        e.born = None;
    }
    let resting = e.s.iter().all(|s| s.value == s.target) && e.k.value >= 1.0;
    let dt = if resting { 0.0 } else { now.saturating_duration_since(e.at).as_secs_f32().min(0.05) };
    e.at = now;
    if e.sz != sz {
        // (back to the size it came from, on the way: from where it is)
        e.k.value = if e.was == sz && e.k.value < 1.0 { 1.0 - e.k.value } else { 0.0 };
        e.k.velocity = 0.0;
        (e.was, e.sz) = (e.sz, sz);
        e.k.set_target(1.0);
    }
    for (s, v) in e.s.iter_mut().zip(goal) {
        if s.target != v {
            s.set_target(v);
        }
        s.step(dt);
    }
    e.k.step(dt);
    if STILL.load(Ordering::Relaxed) {
        e.s.iter_mut().for_each(|s| {
            s.finish();
        });
        e.k.finish();
    }
    let r = Rect::new(e.s[0].value, e.s[1].value, e.s[2].value, e.s[3].value);
    let r = if resting { r } else { whole(r) };
    (r, (e.k.value < 1.0).then_some((e.was, e.k.value)), shows)
}

/// The control has gone: it keeps nothing of where it was.
fn glide_drop(c: Ctl) {
    if let Ok(mut g) = GLIDES.lock() {
        g.retain(|e| e.c != c);
    }
}

/// The control is held at `r` (under the pointer): from there it glides when it is let go.
fn glide_from(c: Ctl, sz: Sz, r: Rect) {
    glide(c, sz, r, false);
    if let Ok(mut g) = GLIDES.lock() {
        if let Some(e) = g.iter_mut().find(|e| e.c == c) {
            e.s.iter_mut().zip([r.x, r.y, r.w, r.h]).for_each(|(s, v)| s.snap(v));
        }
    }
}

/// p622: a control lifted out of its place in edit mode, under the pointer.
#[derive(Clone, Copy, Debug)]
struct Lift {
    c: Ctl,
    sz: Sz,
    /// Where in it the pointer holds it, and where the pointer is.
    hold: (f32, f32),
    at: (f32, f32),
    /// The place it would go to: a faint shape there says so.
    cell: Cell,
    /// It comes out of the gallery (it has no place yet, and none until it is over free ones).
    new: bool,
    /// The pointer has been over free places.
    placed: bool,
}

impl Lift {
    /// Where it is drawn.
    fn rect(&self) -> Rect {
        let (w, h) = ctl_dims(self.c, self.sz);
        let r = cc_rect(0.0, 0, 0, w, h);
        whole(Rect::new(self.at.0 - self.hold.0, self.at.1 - self.hold.1, r.w, r.h))
    }

    /// The place it is over, in a Control Center that begins at `x0`; None: it is nowhere near it.
    fn over(&self, x0: f32) -> Option<Cell> {
        let r = self.rect();
        let near = Rect::new(x0, CC_TOP, 4.0 * CC_COLW + 3.0 * CC_COLG, cc_rows() as f32 * (CC_ROWH + CC_ROWG));
        near.expand(36.0).contains(r.cx(), r.cy()).then(|| cell_at(r.x - x0, r.y, ctl_dims(self.c, self.sz)))
    }
}
static LIFT: Mutex<Option<Lift>> = Mutex::new(None);

fn lifted() -> Option<Lift> {
    LIFT.lock().ok().and_then(|g| *g)
}

/// p622: a control whose corner is dragged: which, its place in the grid when that began, and how far the pointer is from the corner.
static SIZING: Mutex<Option<(Ctl, Cell, (f32, f32))>> = Mutex::new(None);

/// p622: the gallery and the edit mode's marks (the badges, the free places) coming and going, as in Apple's: the gallery comes at
/// once, in its place (p623: as the Control Center itself does); a tenth of a second later the marks fade in and the Edit Controls
/// button fades out. Done: the gallery goes the way the Control Center goes. (On or off, since when, and how much of each showed then.)
static EDIT_SHOW: Mutex<Option<(bool, Instant, f32, f32)>> = Mutex::new(None);

fn edit_mix((on, _, g0, b0): (bool, Instant, f32, f32), t: f32) -> (f32, f32) {
    use crate::anim::{lerp, smoothstep};
    if on {
        (lerp(g0, 1.0, pan_part(t, PAN_IN)), lerp(b0, 1.0, smoothstep(0.10, 0.38, t)))
    } else {
        (g0 * (1.0 - pan_part(t, PAN_OUT)), b0 * (1.0 - smoothstep(0.0, 0.28, t)))
    }
}

/// p623: how far the Control Center has come (0 - 1), `t` seconds after it began, when it takes `pace` (`PAN_IN`, `PAN_OUT`): the
/// very curve of the spring that opens it, for what fades along with it.
fn pan_part(t: f32, pace: f32) -> f32 {
    let w = std::f32::consts::TAU / pace * t.max(0.0);
    let v = 1.0 - (1.0 + w) * (-w).exp();
    if v > 0.996 {
        1.0
    } else {
        v
    }
}

/// How much of the gallery and of the marks shows now, with the edit mode `on` or off. `wait`: the gallery's glass is not drawn yet
/// (a tenth of a second at most).
fn edit_show(on: bool, wait: bool) -> (f32, f32) {
    let now = crate::pacer::now();
    let Ok(mut g) = EDIT_SHOW.lock() else { return (f32::from(u8::from(on)), f32::from(u8::from(on))) };
    let e = g.get_or_insert((false, now.checked_sub(Duration::from_secs(1)).unwrap_or(now), 0.0, 0.0));
    let t = now.saturating_duration_since(e.1).as_secs_f32();
    if e.0 != on {
        let (a, b) = edit_mix(*e, t);
        *e = (on, now, a, b);
    } else if on && wait && t < 0.1 && e.2 == 0.0 {
        e.1 = now;
    }
    edit_mix(*e, now.saturating_duration_since(e.1).as_secs_f32())
}

/// p622: the small things of the edit mode, each easing to where it should be: the badges (away while a control is moved), the grip in
/// a control's corner (only on the one under the pointer), and the free places.
struct Marks {
    at: Instant,
    badge: f32,
    grips: Vec<(Ctl, f32)>,
    slots: [f32; 4 * CC_ROWS],
    /// Something of it is still on its way.
    moving: bool,
}
static MARKS: Mutex<Option<Marks>> = Mutex::new(None);

/// One frame of them: `held`: a control is being moved; `on`: the one with the grip; `free`: the free places that show.
fn marks(held: bool, on: Option<Ctl>, free: &[bool; 4 * CC_ROWS]) -> (f32, Option<(Ctl, f32)>, [f32; 4 * CC_ROWS]) {
    let now = crate::pacer::now();
    let target = |b: bool| f32::from(u8::from(b));
    let Ok(mut g) = MARKS.lock() else { return (1.0, None, free.map(target)) };
    let m = g.get_or_insert_with(|| Marks {
        at: now,
        badge: 1.0,
        grips: Vec::new(),
        slots: free.map(target),
        moving: false,
    });
    let dt = if m.moving { now.saturating_duration_since(m.at).as_secs_f32().min(0.05) } else { 0.008 };
    m.at = now;
    let mut moving = false;
    let mut ease = |v: &mut f32, to: f32, tau: f32| {
        *v += (to - *v) * (1.0 - (-dt / tau).exp());
        if (to - *v).abs() < 0.01 {
            *v = to;
        }
        moving |= *v != to;
    };
    ease(&mut m.badge, target(!held), 0.05);
    if let Some(c) = on.filter(|c| !m.grips.iter().any(|k| k.0 == *c)) {
        m.grips.push((c, 0.0));
    }
    m.grips.iter_mut().for_each(|k| ease(&mut k.1, target(Some(k.0) == on), 0.045));
    m.grips.retain(|k| k.1 > 0.0 || Some(k.0) == on);
    m.slots.iter_mut().zip(free).for_each(|(v, f)| ease(v, target(*f), 0.09));
    m.moving = moving;
    (m.badge, m.grips.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1)), m.slots)
}

/// p622: something of the edit mode is moving, so the next frame is drawn too.
fn edit_moving() -> bool {
    let glides = GLIDES.lock().map(|g| {
        g.iter().any(|e| e.born.is_some() || e.k.value != e.k.target || e.s.iter().any(|s| s.value != s.target))
    });
    let show = EDIT_SHOW.lock().map(|g| g.is_some_and(|e| e.1.elapsed().as_secs_f32() < if e.0 { 0.42 } else { 0.32 }));
    let small = MARKS.lock().map(|g| g.as_ref().is_some_and(|m| m.moving));
    lifted().is_some() || glides.unwrap_or(false) || show.unwrap_or(false) || small.unwrap_or(false)
}

/// p622: the panel is gone: nothing of all that is kept.
fn edit_end() {
    if let Ok(mut g) = GLIDES.lock() {
        g.clear();
    }
    if let (Ok(mut a), Ok(mut b)) = (EDIT_SHOW.lock(), MARKS.lock()) {
        (*a, *b) = (None, None);
    }
    if let (Ok(mut a), Ok(mut b)) = (LIFT.lock(), SIZING.lock()) {
        (*a, *b) = (None, None);
    }
    if let Ok(mut g) = SEATS.lock() {
        g.clear();
    }
}

/// p622: which piece of glass each control has, for as long as the panel is open: one taken out leaves its piece free for the next
/// one, and nobody else's glass has to be made again (it was, for every control after it).
static SEATS: Mutex<Vec<Option<Ctl>>> = Mutex::new(Vec::new());

fn seat(c: Ctl, all: &[(Ctl, Sz)]) -> usize {
    let Ok(mut g) = SEATS.lock() else { return all.iter().position(|k| k.0 == c).unwrap_or(all.len()) };
    if let Some(i) = g.iter().position(|k| *k == Some(c)) {
        return i;
    }
    let held = lifted().map(|l| l.c);
    let gone = |k: &Option<Ctl>| k.map_or(true, |k| Some(k) != held && !all.iter().any(|a| a.0 == k));
    match g.iter().position(gone) {
        Some(i) => {
            g[i] = Some(c);
            i
        }
        None => {
            g.push(Some(c));
            g.len() - 1
        }
    }
}

fn fits_wid(v: &[(Wid, Sz)]) -> bool {
    let sizes: Vec<(usize, usize)> = v.iter().map(|&(_, s)| wid_dims(s)).collect();
    pack(&sizes, 2, WD_ROWS).iter().all(|s| s.is_some())
}

fn default_ctls() -> Vec<(Ctl, Sz)> {
    // iOS 27's layout: the switches and Now Playing at the top, the tall Display and Sound sliders beside two
    // small buttons, Focus under them, then two rows of round buttons
    vec![
        (Ctl::Wifi, Sz::M),
        (Ctl::Media, Sz::L),
        (Ctl::Bluetooth, Sz::M),
        (Ctl::Lock, Sz::S),
        (Ctl::Audio, Sz::S),
        (Ctl::Display, Sz::L),
        (Ctl::Sound, Sz::L),
        (Ctl::Focus, Sz::M),
        (Ctl::Timer, Sz::S),
        (Ctl::Shot, Sz::S),
        (Ctl::Tasks, Sz::S),
        (Ctl::Record, Sz::S),
        (Ctl::Dark, Sz::S),
        (Ctl::Cast, Sz::S),
        (Ctl::AirDrop, Sz::S),
        (Ctl::Clipboard, Sz::S),
    ]
}

fn default_wids() -> Vec<(Wid, Sz)> {
    vec![(Wid::Calendar, Sz::S), (Wid::Clock, Sz::S)]
}

fn layout_file() -> std::path::PathBuf {
    app_dir().join("controlcenter.txt")
}

fn write_layout(ctls: &[(Ctl, Sz)], wids: &[(Wid, Sz)]) {
    let mut s = String::from("v layout 2\n");
    // (p622: with the place each one has, in reading order: an older version of the app reads the rest and places them itself)
    let mut all: Vec<(Option<Cell>, &(Ctl, Sz))> = ctl_spots(ctls).into_iter().zip(ctls).collect();
    all.sort_by_key(|(at, _)| at.map_or((99, 99), |(c, r)| (r, c)));
    for (at, (c, z)) in all {
        match at {
            Some((col, row)) => s.push_str(&format!("c {c:?} {z:?} {col} {row}\n")),
            None => s.push_str(&format!("c {c:?} {z:?}\n")),
        }
    }
    for (w, z) in wids {
        s.push_str(&format!("w {w:?} {z:?}\n"));
    }
    let _ = std::fs::write(layout_file(), s);
}

/// What the person chose last time (the standard layout when there is nothing saved or the file makes no sense).
fn read_layout() -> (Vec<(Ctl, Sz)>, Vec<(Wid, Sz)>) {
    let Ok(text) = std::fs::read_to_string(layout_file()) else {
        return (default_ctls(), default_wids());
    };
    let (cv, wv, cells) = parse_layout(&text);
    if let Ok(mut g) = CELLS.lock() {
        *g = cells;
    }
    if !ctl_spots(&cv).iter().all(|s| s.is_some()) || !fits_wid(&wv) {
        if let Ok(mut g) = CELLS.lock() {
            g.clear();
        }
        return (default_ctls(), default_wids());
    }
    (cv, wv)
}

/// What such a file says: the controls, the widgets, and where the controls stand (p622).
#[allow(clippy::type_complexity)]
fn parse_layout(text: &str) -> (Vec<(Ctl, Sz)>, Vec<(Wid, Sz)>, Vec<(Ctl, Cell)>) {
    let (mut cv, mut wv): (Vec<(Ctl, Sz)>, Vec<(Wid, Sz)>) = (Vec::new(), Vec::new());
    let mut cells: Vec<(Ctl, Cell)> = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(kind), Some(name), Some(size)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let sz = match size {
            "S" => Sz::S,
            "M" => Sz::M,
            "L" => Sz::L,
            _ => continue,
        };
        if kind == "c" {
            if let Some(c) = ALL_CTL.iter().copied().find(|c| format!("{c:?}") == name) {
                if ctl_sizes(c).contains(&sz) && !cv.iter().any(|(k, _)| *k == c) {
                    cv.push((c, sz));
                    let mut n = || parts.next().and_then(|v| v.parse::<usize>().ok());
                    if let (Some(col), Some(row)) = (n(), n()) {
                        cells.push((c, (col.min(3), row.min(CC_ROWS - 1))));
                    }
                }
            }
        } else if kind == "w" {
            if let Some(w) = ALL_WID.iter().copied().find(|w| format!("{w:?}") == name) {
                if !wv.iter().any(|(k, _)| *k == w) {
                    wv.push((w, sz));
                }
            }
        }
    }
    // once: the Display and Sound sliders become iOS 27's tall ones (Edit Controls can make them wide again)
    if !text.lines().any(|l| l.trim() == "v layout 2") {
        for (c, z) in cv.iter_mut() {
            if matches!(*c, Ctl::Display | Ctl::Sound) {
                *z = Sz::L;
            }
        }
        if !fits_ctl(&cv) {
            cv = default_ctls();
        }
        if fits_wid(&wv) {
            write_layout(&cv, &wv);
        }
    }
    (cv, wv, cells)
}

/// The timer: when it ends and how long it was set for.
static TIMER: Mutex<Option<(Instant, u32)>> = Mutex::new(None);

/// p566: the stopwatch control: since when it runs (None: stopped) and the seconds it had run before that.
static STOPWATCH: Mutex<(Option<Instant>, f32)> = Mutex::new((None, 0.0));

/// p566: Reset Control Center was clicked once (the next click does it).
static RESET_ARMED: AtomicBool = AtomicBool::new(false);

/// p566: Sticky Notes, started as Windows' Start menu starts it (a new note opens).
const STICKY: &str = "shell:AppsFolder\\Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App";

/// p566: the stopwatch: seconds on it, and whether it runs.
fn stopwatch() -> (f32, bool) {
    let Ok(g) = STOPWATCH.lock() else { return (0.0, false) };
    let (since, acc) = *g;
    (acc + since.map_or(0.0, |t| t.elapsed().as_secs_f32()), since.is_some())
}

/// p566: start or stop the stopwatch (0), or put it back to nought (1).
fn stopwatch_act(k: u8) {
    if let Ok(mut g) = STOPWATCH.lock() {
        let (since, acc) = *g;
        *g = match (k, since) {
            (0, Some(t)) => (None, acc + t.elapsed().as_secs_f32()),
            (0, None) => (Some(Instant::now()), acc),
            _ => (None, 0.0),
        };
    }
}

/// Seconds left and the length it was set for (None: no timer is running).
fn timer_state() -> Option<(f32, u32)> {
    let g = TIMER.lock().ok()?;
    let (end, total) = (*g)?;
    Some((end.saturating_duration_since(Instant::now()).as_secs_f32(), total))
}

/// Once a second: ring when the timer is up. True while a timer is running (or has just ended).
fn timer_tick() -> bool {
    match timer_state() {
        Some((left, _)) if left <= 0.0 => {
            if let Ok(mut g) = TIMER.lock() {
                *g = None;
            }
            let _ = std::thread::Builder::new().name("bar-timer".into()).spawn(|| {
                // the system's own "ding", three times (PowerShell plays it without a window)
                let _ = hidden_out(
                    "powershell",
                    &[
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "1..3 | ForEach-Object { [System.Media.SystemSounds]::Asterisk.Play(); Start-Sleep -Milliseconds 700 }",
                    ],
                );
            });
            true
        }
        Some(_) => true,
        None => false,
    }
}

fn mmss(secs: f32) -> String {
    let s = secs.max(0.0).ceil() as u32;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// The picture (None: the half-filled circle of dark mode), a short title, the second line and whether it is on.
fn ctl_info(c: Ctl, battery: Option<(u8, bool)>) -> (Option<Icon>, &'static str, String, bool) {
    let onoff = |on: bool| String::from(if on { "On" } else { "Off" });
    match c {
        Ctl::Wifi => {
            let on = WIFI_ON.load(Ordering::Relaxed) == 1;
            let ssid = SSID.lock().map(|s| s.clone()).unwrap_or_default();
            let sub = if !on {
                String::from("Off")
            } else if ssid.is_empty() {
                String::from("On")
            } else {
                ssid
            };
            (Some(Icon::Wifi), "Wi-Fi", sub, on)
        }
        Ctl::Bluetooth => {
            let on = BT_ON.load(Ordering::Relaxed) == 1;
            (Some(Icon::Bluetooth), "Bluetooth", onoff(on), on)
        }
        Ctl::AirDrop => (Some(Icon::Phone), "AirDrop", String::from("Off"), false),
        Ctl::Tasks => (Some(Icon::Grid), "Tasks", String::new(), false),
        Ctl::Cast => (Some(Icon::Control), "Mirror", String::new(), false),
        Ctl::Dark => {
            let on = DARK_ON.load(Ordering::Relaxed) == 1;
            (None, "Dark Mode", onoff(on), on)
        }
        Ctl::Shot => (Some(Icon::Camera), "Capture", String::new(), false),
        Ctl::Focus => (Some(Icon::Moon), "Focus", String::new(), false),
        Ctl::Battery => {
            let sub = battery.map(|(p, _)| format!("{p}%")).unwrap_or_else(|| String::from("None"));
            (Some(Icon::Bolt), "Battery", sub, false)
        }
        Ctl::Timer => {
            let left = timer_state();
            (Some(Icon::Timer), "Timer", left.map(|(l, _)| mmss(l)).unwrap_or_default(), left.is_some())
        }
        Ctl::Lock => (Some(Icon::Lock), "Lock", String::new(), false),
        Ctl::Project => (Some(Icon::Image), "Project", String::new(), false),
        Ctl::Record => (Some(Icon::Pulse), "Record", String::new(), false),
        Ctl::Apps => (Some(Icon::Package), "Apps", String::new(), false),
        Ctl::Access => (Some(Icon::Mouse), "Access", String::new(), false),
        Ctl::Clipboard => (Some(Icon::Clipboard), "Clipboard", String::new(), false),
        Ctl::Tile => (Some(Icon::Copy), "Tile", String::new(), false),
        Ctl::Audio => (Some(Icon::Mute), "Mute", String::new(), false),
        Ctl::Stopwatch => {
            let (t, run) = stopwatch();
            let sub = if run || t > 0.0 { mmss(t.floor()) } else { String::new() };
            (Some(if run { Icon::Pause } else { Icon::Play }), "Stopwatch", sub, run)
        }
        Ctl::Note => (Some(Icon::Edit), "Quick Note", String::new(), false),
        Ctl::Media | Ctl::Display | Ctl::Sound => (None, "", String::new(), false),
    }
}

/// The part of a control that has its own action (the round picture of a switch, which turns it on or off).
fn own_hit(c: Ctl) -> Option<Hit> {
    match c {
        Ctl::Wifi => Some(Hit::Wifi),
        Ctl::Bluetooth => Some(Hit::Bluetooth),
        Ctl::Dark => Some(Hit::Dark),
        Ctl::Audio => Some(Hit::Mute),
        _ => None,
    }
}

// -- dates for the widgets ----------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Now {
    y: i32,
    mo: i32,
    dow: i32,
    d: i32,
    h: i32,
    mi: i32,
    s: i32,
}

fn now_local() -> Now {
    let t = unsafe { GetLocalTime() };
    Now {
        y: t.wYear as i32,
        mo: (t.wMonth as i32).clamp(1, 12),
        dow: (t.wDayOfWeek as i32).clamp(0, 6),
        d: t.wDay as i32,
        h: t.wHour as i32,
        mi: t.wMinute as i32,
        s: t.wSecond as i32,
    }
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn month_days(y: i32, m: i32) -> i32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

fn year_day(n: &Now) -> i32 {
    (1..n.mo).map(|m| month_days(n.y, m)).sum::<i32>() + n.d
}

const DAYS: [&str; 7] = ["SUNDAY", "MONDAY", "TUESDAY", "WEDNESDAY", "THURSDAY", "FRIDAY", "SATURDAY"];
const MONTHS: [&str; 12] = [
    "JANUARY",
    "FEBRUARY",
    "MARCH",
    "APRIL",
    "MAY",
    "JUNE",
    "JULY",
    "AUGUST",
    "SEPTEMBER",
    "OCTOBER",
    "NOVEMBER",
    "DECEMBER",
];

fn time12(n: &Now) -> String {
    format!("{}:{:02}", if n.h % 12 == 0 { 12 } else { n.h % 12 }, n.mi)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Side {
    More,
    Cpu,
    Ram,
    Battery,
    Bluetooth,
    Wifi,
    Input,
    Siri,
    Control,
    Clock,
}

/// A title or status item on the bar.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Bar {
    /// 0 = the logo, 1 = the app name, then the app's menus.
    Menu(usize),
    Side(Side),
}

/// p623: how long a panel of the menu bar takes to fade in and out (the Control Center's own numbers), and one that makes room for
/// another, or a menu opened while moving along the bar.
/// (p628: about a quarter quicker, as asked: 0.19, 0.22 and 0.12 before; so are the pages, the lists and the controls that glide)
const PAN_IN: f32 = 0.14;
const PAN_OUT: f32 = 0.16;
const PAN_QUICK: f32 = 0.09;
/// p635: a list of the menu bar (a menu, Wi-Fi, Bluetooth ...) is Apple's: it does not open, it is there, whole, in one picture (nine openings and
/// hops along the bar in two films of macOS 27: never a second picture on the way), and it goes in this long, only fading, quickly at first
/// (five closings, a thirtieth of a second apart: 100, 68, 40, 20, 8, 3, 0 %). It faded in and out as the Control Center does before.
const LIST_OUT: f32 = 0.20;

/// p635: how much of a list that is closing shows `dt` seconds after `was` of it did.
fn list_fade(was: f32, dt: f32) -> f32 {
    let gone = 1.0 - was.clamp(0.0, 1.0).sqrt() + dt / LIST_OUT;
    (1.0 - gone).max(0.0).powi(2)
}

/// p612: a control's page growing out of its button, and going back into it (quicker).
const GROW_IN: f32 = 0.26;
const GROW_OUT: f32 = 0.21;

/// p624: how long a panel waits for its glass at most (thousandths of a second). It hardly ever takes a third of the old 150 now, but
/// where it does a panel opens a moment later, whole: it opened without its blur, and that jumped in on the open panel.
const OPEN_WAIT: u128 = 450;

// p559: a panel that opens shows once its glass is drawn: (the panel, since when, its glass showed last frame)
thread_local! {
    static OPEN_HOLD: std::cell::Cell<(Option<Panel>, Option<Instant>, bool)> =
        const { std::cell::Cell::new((None, None, false)) };
}

thread_local! {
    /// p561: panels open and close in one piece: a panel that opens is waiting for its glass (its opening waits too).
    static OPEN_GATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p559: how much of a panel that is opening shows (0 while its glass is still being drawn for the first time, at most
/// `OPEN_WAIT`; then 1, the frame after its glass shows, once Windows has put the glass on the screen).
fn open_hold(pan: Option<Panel>, waiting: bool) -> f32 {
    OPEN_HOLD.with(|h| {
        let (was, since, _) = h.get();
        if pan != was {
            h.set((pan, pan.map(|_| Instant::now()), false));
            return if pan.is_some() { 0.0 } else { 1.0 };
        }
        if open_ready(pan, waiting) {
            h.set((pan, None, false));
            return 1.0;
        }
        h.set((pan, since, !waiting));
        0.0
    })
}

/// p626: whether `open_hold` lets this panel show from the next drawing on.
fn open_ready(pan: Option<Panel>, waiting: bool) -> bool {
    OPEN_HOLD.with(|h| {
        let (was, since, seen) = h.get();
        pan == was && since.map_or(true, |t| t.elapsed().as_millis() > OPEN_WAIT || (!waiting && seen))
    })
}

/// p626: a panel's glass, its words and the blur behind it come and go as one.
/// How much of its glass shows when `all` of the panel does. A panel that is `coming` keeps at least a trace of it, too
/// little to be seen: at nothing at all its glass counts as gone. That is what happened in the one picture between the waiting for the
/// glass and the first step of the opening: all the glass that had just been made was thrown away and made again while the words came in
/// without it, and then it was there all at once. The panel opened in two parts.
fn glass_part(all: f32, coming: bool) -> f32 {
    if coming {
        all.max(0.003)
    } else {
        all
    }
}

/// p626: the next step of a panel coming or going (0 - 1), `dt` seconds after the last one. `wait`: it waits for its glass (`true`), or
/// has just got it (`false`): then it begins at once, with one step, and not with all the time it has waited.
fn pan_step(s: &mut Spring, dt: f32, wait: Option<bool>) -> f32 {
    if wait.is_some() {
        s.value = 0.0;
        s.velocity = 0.0;
    }
    if wait != Some(true) {
        // (a picture that comes late does not make it jump half of the way: it goes on from where it was)
        s.step(dt.min(if wait.is_some() { 1.0 / 60.0 } else { PAN_STEP }));
    }
    s.value = s.value.max(0.0);
    s.value.min(1.0)
}

/// The most of its way that a panel goes from one picture to the next (seconds).
const PAN_STEP: f32 = 0.025;

/// p559: the panel going is the Control Center or the widgets (or the one coming is): it fades out quickly.
static QUICK_SWAP: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Panel {
    Menu(usize),
    Wifi,
    Bluetooth,
    Battery,
    Tray,
    /// The menu of one tray program (the one in `tray_sel`).
    TrayMenu,
    /// About This PC, under the logo.
    About,
    Cpu,
    Ram,
    Control,
    Focus,
    Clock,
    ClockEdit,
    /// The menu of one control of the control center.
    Ctl(Ctl),
    /// The gallery that adds a control.
    AddCtl,
}

impl Panel {
    /// Panels that are a plain list of rows.
    fn is_dropdown(self) -> bool {
        matches!(
            self,
            Panel::Menu(_)
                | Panel::Wifi
                | Panel::Bluetooth
                | Panel::Battery
                | Panel::Tray
                | Panel::TrayMenu
                | Panel::About
                | Panel::Cpu
                | Panel::Ram
                | Panel::ClockEdit
                | Panel::Ctl(_)
                | Panel::AddCtl
        )
    }

    /// A menu that hangs from its title on the bar (not the Control Center's own menus and galleries).
    fn is_menu(self) -> bool {
        self.is_dropdown() && !matches!(self, Panel::Ctl(_) | Panel::AddCtl | Panel::ClockEdit)
    }

    /// A list of rows to pick from: the bar's menus and the menus of the Control Center's controls.
    fn is_list(self) -> bool {
        self.is_menu() || matches!(self, Panel::Ctl(c) if c != Ctl::Media)
    }

    fn bar(self) -> Bar {
        match self {
            Panel::Menu(i) => Bar::Menu(i),
            Panel::About => Bar::Menu(0),
            Panel::Wifi => Bar::Side(Side::Wifi),
            Panel::Bluetooth => Bar::Side(Side::Bluetooth),
            Panel::Battery => Bar::Side(Side::Battery),
            Panel::Tray | Panel::TrayMenu => Bar::Side(Side::More),
            Panel::Cpu => Bar::Side(Side::Cpu),
            Panel::Ram => Bar::Side(Side::Ram),
            Panel::Control | Panel::Focus | Panel::Ctl(_) | Panel::AddCtl => Bar::Side(Side::Control),
            Panel::Clock | Panel::ClockEdit => Bar::Side(Side::Clock),
        }
    }
}

/// Something in an open panel that answers the pointer.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Row(usize),
    Wifi,
    Bluetooth,
    Prev,
    Play,
    Next,
    Dark,
    Mute,
    Display,
    Sound,
    /// A control of the control center (its place in the list).
    Tile(usize),
    /// The badge that removes a control while editing.
    Remove(usize),
    /// p622: the grip in its corner that changes its size.
    Grip(usize),
    EditControls,
    DoneC,
    AddCtl,
    Focus(usize),
    FocusSettings,
    /// A widget, and the badge that removes it.
    WTile(usize),
    WRemove(usize),
    EditWidgets,
    DoneW,
    AddWid,
    /// Back to the Control Center (from the big player).
    CcBack,
    /// The big player's time line.
    Seek,
    /// A size in a control's size menu (Small, Medium, Large).
    SizePick(usize),
    /// A kind of control in the gallery's side bar.
    GalKind(usize),
    /// p621: a gallery's search field.
    GalFind,
    /// p566: Reset Control Center (in the gallery).
    ResetC,
    Gear,
}

#[derive(Default, Clone)]
struct Lay {
    items: Vec<(Rect, Bar)>,
    panel: Rect,
    hits: Vec<(Rect, Hit)>,
    /// The track of a slider (the thing dragged).
    tracks: Vec<(Rect, Hit)>,
    /// Pieces of blur behind the panel: rectangle, corner radius, opacity.
    glass: Vec<(Rect, f32, f32)>,
    /// Tiles and cards that get the bending glass edge: rectangle and corner radius.
    rims: Vec<(Rect, f32)>,
    /// Menus of clear liquid glass (the clear look): rectangle and corner radius.
    menus: Vec<(Rect, f32)>,
    /// The "Add" button while editing (the gallery opens under it).
    add: Rect,
    /// p622: the panel without what the edit mode adds to it: this is where everything behind it is blurred.
    back: Rect,
}

/// Which keys an open panel holds.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Keys {
    None,
    /// Esc closes it.
    Esc,
    /// A list: the arrows, Home and End move the highlight, Return and Space pick.
    List,
}

/// The first of the bar's hot key numbers, and the keys (Esc first).
const KEY_ID: i32 = 0x4D40;
const KEYS: [VIRTUAL_KEY; 9] = [VK_ESCAPE, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_HOME, VK_END, VK_RETURN, VK_SPACE];

/// What the app should do for the bar.
pub enum BarCmd {
    Quit,
    /// The Siri icon was clicked: the screen pixel it sits at (centre x) and the bar's bottom edge.
    Siri(i32, i32),
    Volume(f32),
    /// The volume pop-up's speaker icon was clicked: the next output.
    NextOutput,
    Brightness(u8),
}

pub struct MenuBar {
    hwnd: HWND,
    host: Host,
    res: Res,
    cfg: MenubarCfg,
    keep_top: bool,
    /// Half the width of the strip in the middle where the pointer goes through to the notch.
    notch_half: f32,
    mon: HMONITOR,
    ui_scale: f32,
    scale: f32,
    win_w: f32,
    win_px: (i32, i32, i32, i32),
    /// p621: how tall the window is (pixels): as the screen, so the blur behind a panel has room to fade out below it. What is
    /// drawn stays as tall as it was (`win_px`), so this costs no picture memory.
    tall: i32,
    region: Option<u8>,
    shown: bool,
    hook: Option<HWINEVENTHOOK>,
    // what the bar shows
    app_name: String,
    exe: String,
    kind: u8,
    target: isize,
    user: String,
    clock: String,
    battery: Option<(u8, bool)>,
    lang: String,
    logo: Option<ImageData>,
    // the panels
    lay: Lay,
    open: Option<Panel>,
    /// The panel being drawn: `open`, or the one that is closing.
    pan: Option<Panel>,
    pan_t: f32,
    /// The panel that comes next, once the one on show has gone (moving between the Control Center and a control's
    /// menu: no jump).
    pan_next: Option<Panel>,
    pan_to: f32,
    /// The open menu came in place of another one (the pointer moved along the bar): it only fades in, quickly.
    hop: bool,
    /// Dark words (the bar is over something light) on the left and the right.
    dark_l: bool,
    dark_r: bool,
    ticks: u32,
    tray: Vec<(String, String, Option<ImageData>)>,
    hot: Option<Hit>,
    armed: Option<usize>,
    pressed: Option<Hit>,
    /// The button went down on a title or in a menu and is still down: letting go over a row picks it.
    slide: bool,
    /// The keys the open panel holds (see `hold_keys`).
    keys: Keys,
    /// The list is being used with the keys: where the pointer was then (it has no say until it moves).
    by_key: Option<(i32, i32)>,
    drag: Option<(Hit, Rect)>,
    drag_value: f32,
    volume: f32,
    brightness: f32,
    cmds: Vec<BarCmd>,
    // the slide
    hide_t: f32,
    hide_to: f32,
    /// The springs that move `pan_t` and `hide_t` (the same kind of spring the notch uses).
    pan_s: Spring,
    hide_s: Spring,
    /// Since when the pointer has been away from the bar.
    away: Option<Instant>,
    /// Since when the pointer has rested on the top edge of a hidden bar.
    reveal: Option<Instant>,
    /// The tray program whose menu is open.
    tray_sel: usize,
    /// How many rows the open dropdown was drawn with.
    menu_rows: usize,
    poll_on: bool,
    anim_on: bool,
    last_tick: Instant,
    /// p617: where the pointer was at the last frame (screen pixels).
    ptr: (i32, i32),
    tracking: bool,
    // the glass edge of the tiles
    rims: Vec<(Rect, RimPic)>,
    /// The screen behind each tile, blurred by us (the system's own blur smears and cannot be tuned).
    blurs: Vec<(Rect, RimPic)>,
    rims_for: Option<Panel>,
    rim_busy: bool,
    excl: bool,
    tune: crate::refract::Tune,
    rim_tx: mpsc::Sender<RimJob>,
    rim_rx: mpsc::Receiver<RimJob>,
    blur_tx: mpsc::Sender<BlurJob>,
    blur_rx: mpsc::Receiver<BlurJob>,
    /// The blur behind the cards is being made again and again (while a panel with cards is open).
    live: bool,
    /// How far the blur has faded in (0 - 1), and the system blur out.
    blur_a: f32,
    // the load readouts and the list of top programs
    cpu_prev: (u64, u64),
    /// Something changed while none of the bar was in sight (it is drawn as it comes back), and whether a pop-up was on
    /// the last picture (its going is always drawn).
    stale: bool,
    drew_toast: bool,
    procs_slot: crate::procs::Slot,
    procs_keep: Option<Arc<AtomicBool>>,
    snaps: u32,
    top_cpu: Vec<TopRow>,
    top_ram: Vec<TopRow>,
    ram_sum: (u64, u64),
    icons: HashMap<String, Option<ImageData>>,
    // what the control center and the widget column hold, and whether they are being edited
    ctls: Vec<(Ctl, Sz)>,
    wids: Vec<(Wid, Sz)>,
    cedit: bool,
    wedit: bool,
    /// The power mode last picked here (the system has no quick way to ask).
    power: u8,
    /// p612: the look at the screen behind the bar runs (only while the bar can be seen), and whether the clock, the app in
    /// front and the load were left alone while the bar was out of sight; when Wi-Fi and Bluetooth were last asked.
    sampling: bool,
    asleep: bool,
    radio_at: Instant,
}

impl MenuBar {
    pub fn new(gfx: &Gfx, compositor: Compositor) -> windows::core::Result<Self> {
        let hwnd = create_window()?;
        let mut host = Host::new_shared(hwnd, gfx, 64, 64, compositor)?;
        host.prewarm_glass(16);
        let res = Res::new(gfx)?;
        BAR_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        let logo = std::fs::read(app_dir().join("menubar-logo.png")).ok().and_then(|b| decode(&b, 96));
        let (rim_tx, rim_rx) = mpsc::channel();
        let (blur_tx, blur_rx) = mpsc::channel();
        let (ctls, wids) = read_layout();
        Ok(Self {
            hwnd,
            host,
            res,
            cfg: MenubarCfg::default(),
            keep_top: true,
            notch_half: 140.0,
            mon: HMONITOR::default(),
            ui_scale: 1.0,
            scale: 1.0,
            win_w: 0.0,
            win_px: (0, 0, 0, 0),
            tall: 0,
            region: None,
            shown: false,
            hook: Some(hook),
            app_name: "Finder".to_string(),
            exe: String::new(),
            kind: 0,
            target: 0,
            user: std::env::var("USERNAME").unwrap_or_default(),
            clock: String::new(),
            battery: None,
            lang: "A".to_string(),
            logo,
            lay: Lay::default(),
            open: None,
            pan: None,
            pan_t: 0.0,
            pan_next: None,
            pan_to: 0.0,
            hop: false,
            dark_l: false,
            dark_r: false,
            ticks: 0,
            tray: Vec::new(),
            hot: None,
            armed: None,
            pressed: None,
            slide: false,
            keys: Keys::None,
            by_key: None,
            drag: None,
            drag_value: 0.0,
            volume: 0.5,
            brightness: 0.5,
            cmds: Vec::new(),
            hide_t: 0.0,
            hide_to: 0.0,
            pan_s: Spring::unit(0.0, 0.2, 1.0),
            hide_s: Spring::unit(0.0, 0.3, 1.0),
            away: None,
            reveal: None,
            tray_sel: 0,
            menu_rows: 0,
            poll_on: false,
            anim_on: false,
            last_tick: Instant::now(),
            ptr: (i32::MIN, 0),
            tracking: false,
            rims: Vec::new(),
            blurs: Vec::new(),
            rims_for: None,
            rim_busy: false,
            excl: false,
            tune: {
                // the lit edges are drawn by `rim()` (top left and bottom right, fading out), not by the glass
                let mut t = crate::refract::Tune::from(&crate::config::GlassCfg::default());
                t.edge_light = 0.0;
                t.width = 10.0;
                t.pull = 7.0;
                t
            },
            rim_tx,
            rim_rx,
            blur_tx,
            blur_rx,
            live: false,
            blur_a: 0.0,
            cpu_prev: (0, 0),
            stale: false,
            drew_toast: false,
            procs_slot: Arc::new(Mutex::new(None)),
            procs_keep: None,
            snaps: 0,
            top_cpu: Vec::new(),
            top_ram: Vec::new(),
            ram_sum: (0, 0),
            icons: HashMap::new(),
            ctls,
            wids,
            cedit: false,
            wedit: false,
            power: 0,
            sampling: false,
            asleep: false,
            radio_at: Instant::now(),
        })
    }

    /// New settings (or a first start).
    pub fn configure(
        &mut self,
        gfx: &Gfx,
        cfg: &MenubarCfg,
        keep_top: bool,
        notch_w: f32,
        mon: HMONITOR,
        ui_scale: f32,
    ) {
        let old_hide = self.cfg.auto_hide;
        // (p628: Wi-Fi and Bluetooth are asked again only with the bar's own settings, not with every step of any slider)
        let other = !self.shown || format!("{:?}", self.cfg) != format!("{cfg:?}");
        self.cfg = cfg.clone();
        self.keep_top = keep_top;
        self.notch_half = (notch_w * 0.5 + 10.0) / K;
        self.mon = mon;
        self.ui_scale = ui_scale;
        if old_hide != cfg.auto_hide || !self.shown {
            self.region = None;
            self.hide_t = 1.0;
            self.hide_to = self.hide_t;
            self.stop_poll();
        }
        self.place();
        self.refresh();
        if other {
            self.probe(P_RADIO);
        }
        unsafe {
            SetTimer(Some(self.hwnd), T_TICK, 1000, None);
        }
        self.watch(true);
        self.draw(gfx);
    }

    pub fn relocate(&mut self, gfx: &Gfx, mon: HMONITOR, ui_scale: f32) {
        self.mon = mon;
        self.ui_scale = ui_scale;
        self.place();
        self.draw(gfx);
    }

    pub fn recover(&mut self, gfx: &Gfx) {
        let _ = self.host.set_rendering_device(gfx);
        if let Ok(r) = Res::new(gfx) {
            self.res = r;
        }
        self.draw(gfx);
    }

    /// Things for the app to do (quit, volume, brightness), to be run once the message is handled.
    pub fn take_cmds(&mut self) -> Vec<BarCmd> {
        std::mem::take(&mut self.cmds)
    }

    // -- geometry ------------------------------------------------------------------------------

    /// What the pop-ups asked for (a volume, a brightness, the next output) goes to the app.
    fn take_toast_cmds(&mut self) {
        if let Some(v) = crate::toasts::take_volume() {
            self.cmds.push(BarCmd::Volume(v));
        }
        if let Some(b) = crate::toasts::take_brightness() {
            self.cmds.push(BarCmd::Brightness(b));
        }
        if crate::toasts::take_next_output() {
            self.cmds.push(BarCmd::NextOutput);
        }
        if crate::toasts::take_quit() {
            self.cmds.push(BarCmd::Quit);
        }
    }

    /// "Always show" reserves the bar's strip at the top of the screen (as the taskbar does at the bottom), so windows that
    /// fill the screen start below it; otherwise the reservation is given back.
    fn appbar(&self, on: bool) {
        use windows::Win32::UI::Shell::{SHAppBarMessage, APPBARDATA};
        let was = APPBAR_ON.swap(on, Ordering::Relaxed);
        unsafe {
            let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
            if !on {
                if was {
                    SHAppBarMessage(1, &mut abd); // ABM_REMOVE
                }
                RESERVED_PX.store(0, Ordering::Relaxed);
                return;
            }
            if !was {
                SHAppBarMessage(0, &mut abd); // ABM_NEW
            }
            let (x, y, w, _) = self.win_px;
            let h = (BAR_H * self.scale).ceil() as i32;
            // p628: this very strip is ours already, and Windows still keeps it free: not asked for again. (Each time it is, Windows may
            // tell every program that the free part of the screen changed, this one too, which places the bar anew and asks again.)
            thread_local! {
                static MINE: std::cell::Cell<Option<(isize, i32, i32, i32, i32)>> = const { std::cell::Cell::new(None) };
            }
            let strip = (self.hwnd.0 as isize, x, y, w, h);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let free = GetMonitorInfoW(self.mon, &mut mi).as_bool() && mi.rcWork.top >= y + h;
            if was && free && MINE.with(|m| m.get()) == Some(strip) {
                RESERVED_PX.store(h, Ordering::Relaxed);
                return;
            }
            MINE.with(|m| m.set(Some(strip)));
            abd.uEdge = 1; // ABE_TOP
            abd.rc = windows::Win32::Foundation::RECT { left: x, top: y, right: x + w, bottom: y + h };
            SHAppBarMessage(2, &mut abd); // ABM_QUERYPOS
            abd.rc.bottom = abd.rc.top + h;
            SHAppBarMessage(3, &mut abd); // ABM_SETPOS
            RESERVED_PX.store(h, Ordering::Relaxed);
        }
    }

    fn place(&mut self) {
        if self.mon.is_invalid() {
            return;
        }
        unsafe {
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(self.mon, &mut mi).as_bool() {
                return;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(self.mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let scale = dx as f32 / 96.0 * self.ui_scale * K;
            let m = mi.rcMonitor;
            let wpx = m.right - m.left;
            let hpx = (WIN_H * scale).ceil() as i32;
            let geom = (m.left, m.top, wpx, hpx);
            MENU_FLOOR.store(((mi.rcWork.bottom - m.top) as f32 / scale).to_bits(), Ordering::Relaxed);
            if geom != self.win_px || (scale - self.scale).abs() > 0.0001 {
                self.scale = scale;
                self.win_w = wpx as f32 / scale;
                self.win_px = geom;
                // (p621: two pixels short of the screen: a window as big as the screen is taken for a full-screen app)
                self.tall = hpx.max(m.bottom - m.top - 2);
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), geom.0, geom.1, wpx, self.tall, SWP_NOACTIVATE);
                let _ = self.host.resize(wpx, hpx);
                self.region = None;
            }
            if !self.shown {
                self.shown = true;
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            // p633: the shade behind it on the wallpaper, where the bar is always there
            let screen = [m.left, m.top, wpx, m.bottom - m.top];
            crate::barshade::sync(Some(screen).filter(|_| !self.cfg.auto_hide));
        }
        // (always show: the bar's strip is reserved; auto-hide: it is given back)
        self.appbar(!self.cfg.auto_hide);
        self.set_region();
        self.raise();
    }

    fn raise(&self) {
        // p617: (Mission Control lies over the bar while it is open, as on a Mac)
        if crate::mission::covers() {
            return;
        }
        unsafe {
            // right under the notch when the notch is a topmost window (then the bar's blur goes under it),
            // otherwise on top as before
            let n = NOTCH_HWND.load(Ordering::Relaxed);
            let notch = HWND(n as *mut _);
            let under = BAR_LIVE_ONLY
                && n != 0
                && notch != self.hwnd
                && IsWindowVisible(notch).as_bool()
                && (GetWindowLongPtrW(notch, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
            let after = if under { notch } else { HWND_TOPMOST };
            // p612: (looked at every second: it is there already, almost always)
            let top = |h: HWND| GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            if under && top(self.hwnd) && crate::roundscreen::over(self.hwnd) == Some(notch) {
                return;
            }
            let _ = SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        // (p623: the screen's round corners stay in front of it)
        crate::roundscreen::raise();
    }

    /// Whether the notch's window is in front of the bar (then the bar's blur runs on under it).
    fn notch_over(&self) -> bool {
        let n = NOTCH_HWND.load(Ordering::Relaxed);
        if n == 0 {
            return false;
        }
        let notch = HWND(n as *mut _);
        unsafe {
            if !IsWindowVisible(notch).as_bool() {
                return false;
            }
            let mut h = self.hwnd;
            for _ in 0..64 {
                match GetWindow(h, GW_HWNDPREV) {
                    Ok(p) if !p.is_invalid() => {
                        if p == notch {
                            return true;
                        }
                        h = p;
                    }
                    _ => return false,
                }
            }
        }
        false
    }

    fn hidden(&self) -> bool {
        self.hide_t > 0.99 && self.hide_to > 0.5 && self.open.is_none() && self.pan.is_none()
    }

    /// Clicks land on the bar (and on an open panel); a hidden bar only keeps a thin strip at the top edge.
    fn set_region(&mut self) {
        let mode = if self.open.is_some() || self.pan.is_some() {
            1u8
        } else if crate::toasts::active() {
            3
        } else if self.hidden() {
            2
        } else {
            0
        };
        if self.region == Some(mode) || self.win_px.2 == 0 {
            return;
        }
        self.region = Some(mode);
        let (wpx, hpx) = (self.win_px.2, self.win_px.3.max(self.tall));
        let bottom = match mode {
            1 => hpx,
            // (auto-hide: a thin strip at the edge wakes it; always show: its whole black strip)
            2 if self.cfg.auto_hide => STRIP_PX.ceil() as i32,
            2 => (BAR_H * self.scale).ceil() as i32,
            _ => ((BAR_H + 2.0) * self.scale).ceil() as i32,
        };
        unsafe {
            let rgn = CreateRectRgn(0, 0, wpx, bottom.min(hpx));
            if mode == 3 {
                // the bar and the corner where the pop-ups show (the rest of the window lets clicks through)
                let z = crate::toasts::zone(self.win_w);
                let s = self.scale;
                let zr = CreateRectRgn((z.x * s).floor() as i32, 0, wpx, (z.bottom() * s).ceil() as i32);
                region_or(rgn, zr);
            }
            SetWindowRgn(self.hwnd, Some(rgn), false);
        }
    }

    // -- what the bar shows ----------------------------------------------------------------------

    /// p612: no part of the bar can be seen (slid away, or put away for a full-screen app): nothing is read for it.
    fn unseen(&self) -> bool {
        !self.shown || self.hidden()
    }

    /// p612: the look at the screen behind the bar, twice a second: only while the bar is in sight.
    fn watch(&mut self, on: bool) {
        if self.sampling != on {
            self.sampling = on;
            unsafe {
                if on {
                    SetTimer(Some(self.hwnd), T_SAMPLE, 500, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), T_SAMPLE);
                }
            }
        }
    }

    /// p612: the bar comes back into sight: what was left alone meanwhile is read now, so its first frame is right.
    fn catch_up(&mut self) {
        self.watch(true);
        if !std::mem::take(&mut self.asleep) {
            return;
        }
        self.refresh();
        // (the app changed out of sight: its name is simply there)
        if let Ok(mut g) = NAME_SWAP.lock() {
            *g = None;
        }
        self.read_loads();
        self.sample_ink();
        if self.radio_at.elapsed().as_secs() >= 60 {
            self.radio_at = Instant::now();
            self.probe(P_RADIO);
        }
    }

    /// The processor's load and the memory in use. True when a number changed.
    fn read_loads(&mut self) -> bool {
        let (c, r) = read_load(&mut self.cpu_prev);
        let (old_c, old_r) = (CPU_PCT.swap(c, Ordering::Relaxed), RAM_PCT.swap(r, Ordering::Relaxed));
        c != old_c || r != old_r
    }

    /// Read the clock, the battery, the app in front and the input language. True when something changed.
    fn refresh(&mut self) -> bool {
        let mut changed = false;
        let clock = clock_text(self.cfg.clock_24h);
        if clock != self.clock {
            self.clock = clock;
            changed = true;
        }
        let bat = battery();
        if let Some((p, ac)) = bat {
            track_batt(p, ac);
        }
        if bat != self.battery {
            self.battery = bat;
            changed = true;
        }
        if let Some((name, exe, kind, target, lang)) = front_app() {
            if name != self.app_name || target != self.target || lang != self.lang || exe != self.exe {
                if name != self.app_name || exe != self.exe {
                    // the menus belong to the app: an open one would show another app's items
                    if matches!(self.open, Some(Panel::Menu(i)) if i > 0) {
                        self.open_panel(None);
                    }
                }
                if name != self.app_name {
                    name_swap(&self.app_name);
                }
                self.app_name = name;
                self.exe = exe;
                self.kind = kind;
                self.target = target;
                self.lang = lang;
                changed = true;
            }
        }
        changed
    }

    /// Read things from the system on a worker thread (`what` is P_RADIO for the switches and the theme, P_NET for
    /// the network name and the music, P_TRAY for the tray icons, P_BATT for the battery health). It posts WM_DATA
    /// when done.
    fn probe(&self, what: u8) {
        let h = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("bar-probe".into()).spawn(move || {
            unsafe {
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
            }
            if what & P_RADIO != 0 {
                let f = |on: Option<bool>| match on {
                    Some(true) => 1,
                    Some(false) => 0,
                    None => -1,
                };
                WIFI_ON.store(f(crate::sys::radio::is_on(RadioKind::WiFi)), Ordering::Relaxed);
                BT_ON.store(f(crate::sys::radio::is_on(RadioKind::Bluetooth)), Ordering::Relaxed);
                if let Some(light) = apps_light_theme() {
                    crate::gfx::set_accent_light(light);
                    DARK_ON.store(!light as i8, Ordering::Relaxed);
                }
            }
            if what & (P_NET | P_MEDIA) != 0 {
                if what & P_NET != 0 {
                    let ssid = read_ssid();
                    if let Ok(mut g) = SSID.lock() {
                        *g = ssid;
                    }
                }
                let mut media = (String::new(), String::new(), false);
                let mut cover = false;
                if let Ok(mgr) = Manager::RequestAsync().and_then(|op| op.join()) {
                    if let Ok(s) = mgr.GetCurrentSession() {
                        if let Ok(props) = s.TryGetMediaPropertiesAsync().and_then(|o| o.join()) {
                            media.0 = props.Title().map(|t| t.to_string()).unwrap_or_default();
                            media.1 = props.Artist().map(|t| t.to_string()).unwrap_or_default();
                            // the picture is read once per song (the notch reads it the same way)
                            let key = format!("{}\u{1}{}", media.0, media.1);
                            if !media.0.is_empty() && ART.lock().map(|g| g.0 != key).unwrap_or(false) {
                                let img = props.Thumbnail().ok().and_then(|t| crate::modules::media::load_thumbnail(&t));
                                // (a cover that is not there yet is looked for again next time)
                                if img.is_some() {
                                    if let Ok(mut g) = ART.lock() {
                                        *g = (key, img);
                                    }
                                }
                            }
                            cover = !media.0.is_empty();
                        }
                        if let Ok(info) = s.GetPlaybackInfo() {
                            media.2 = info.PlaybackStatus().map(|st| st == Status::Playing).unwrap_or(false);
                        }
                        // the song's length and where it is (for the big player), worked out to now
                        let mut tl_now = (0.0f32, 0.0f32);
                        if let Ok(tl) = s.GetTimelineProperties() {
                            let st = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
                            let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
                            let pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
                            let mut at = (pos - st) as f64 / 1e7;
                            if media.2 {
                                if let Ok(updated) = tl.LastUpdatedTime() {
                                    let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
                                    let now = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
                                    let dt = (now - updated.UniversalTime) as f64 / 1e7;
                                    if (0.0..3600.0).contains(&dt) {
                                        at += dt;
                                    }
                                }
                            }
                            tl_now = (at.max(0.0) as f32, (((end - st) as f64) / 1e7).max(0.0) as f32);
                        }
                        if let Ok(mut g) = MEDIA_TL.lock() {
                            *g = (tl_now.0, tl_now.1, Some(Instant::now()));
                        }
                    }
                }
                if !cover {
                    // nothing is playing: no picture
                    if let Ok(mut g) = ART.lock() {
                        *g = (String::new(), None);
                    }
                }
                if let Ok(mut g) = MEDIA.lock() {
                    *g = media;
                }
            }
            if what & P_WLAN != 0 {
                read_nets();
            }
            if what & P_ABOUT != 0 {
                let script = "$o=Get-CimInstance Win32_OperatingSystem;$c=Get-CimInstance Win32_Processor|Select-Object -First 1;\
                              $s=Get-CimInstance Win32_ComputerSystem;$g=Get-CimInstance Win32_VideoController|Select-Object -First 1;\
                              'Name='+$s.Name;'Model='+$s.Manufacturer+' '+$s.Model;'Windows='+$o.Caption+' ('+$o.OSArchitecture+')';\
                              'Build='+$o.Version;'Processor='+$c.Name.Trim();'Graphics='+$g.Name;\
                              'Memory='+[math]::Round($s.TotalPhysicalMemory/1GB)+' GB'";
                let t = hidden_out("powershell", &["-NoProfile", "-NonInteractive", "-Command", script]).unwrap_or_default();
                let list: Vec<(String, String)> = t
                    .lines()
                    .filter_map(|l| l.split_once('='))
                    .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                    .filter(|(k, v)| !k.is_empty() && !v.is_empty())
                    .collect();
                if let Ok(mut g) = ABOUT.lock() {
                    *g = list;
                }
            }
            if what & P_TRAY != 0 {
                let t = hidden_out("reg", &["query", r"HKCU\Control Panel\NotifyIconSettings", "/s"]).unwrap_or_default();
                if let Ok(mut g) = TRAY.lock() {
                    *g = parse_tray(&t);
                }
            }
            if what & P_BATT != 0 {
                // the minutes left, as the battery says (71582788 means it does not know)
                let run = hidden_out(
                    "powershell",
                    &["-NoProfile", "-NonInteractive", "-Command", "(Get-CimInstance Win32_Battery | Select-Object -First 1).EstimatedRunTime"],
                )
                .and_then(|t| t.trim().parse::<i32>().ok())
                .filter(|m| *m > 0 && *m < 100_000)
                .unwrap_or(0);
                RUN_MINS.store(run, Ordering::Relaxed);
                // health and cycles do not change from one look to the next: they are read until they are known
                if !BATT.lock().map(|b| b.0 && b.1 > 0).unwrap_or(false) {
                    let script = "$f=(Get-CimInstance -Namespace root\\wmi -ClassName BatteryFullChargedCapacity -EA 0 | Select -First 1).FullChargedCapacity; \
                                  $d=(Get-CimInstance -Namespace root\\wmi -ClassName BatteryStaticData -EA 0 | Select -First 1).DesignedCapacity; \
                                  $c=(Get-CimInstance -Namespace root\\wmi -ClassName BatteryCycleCount -EA 0 | Select -First 1).CycleCount; \
                                  \"$f,$d,$c\"";
                    let out = hidden_out("powershell", &["-NoProfile", "-NonInteractive", "-Command", script]).unwrap_or_default();
                    let n: Vec<u32> = out.trim().split(',').map(|v| v.trim().parse().unwrap_or(0)).collect();
                    let (mut full, mut design, mut cycles) =
                        (n.first().copied().unwrap_or(0), n.get(1).copied().unwrap_or(0), n.get(2).copied().unwrap_or(0));
                    if full == 0 || design == 0 {
                        // (those need more rights on many PCs; the battery report of Windows does not)
                        let (f2, d2, c2) = battery_report();
                        (full, design) = (f2, d2);
                        if cycles == 0 {
                            cycles = c2;
                        }
                    }
                    let health = if full > 0 && design > 0 { (full as u64 * 100 / design as u64).min(100) as u8 } else { 0 };
                    if let Ok(mut g) = BATT.lock() {
                        *g = (true, health, cycles);
                    }
                } else if let Ok(mut g) = BATT.lock() {
                    g.0 = true;
                }
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_DATA, WPARAM(0), LPARAM(0));
            }
        });
    }

    // -- drawing -------------------------------------------------------------------------------

    fn draw(&mut self, gfx: &Gfx) {
        if !self.shown || self.win_px.2 == 0 {
            return;
        }
        self.stale = false;
        self.drew_toast = crate::toasts::active();
        let under = BAR_LIVE_ONLY && self.notch_over();
        // copies, so the painter (which borrows the resources) does not hold up reading the rest
        let (sc, win_w) = (self.scale, self.win_w);
        // (always show: it never slides; it fades in and out over its black strip)
        let reserve = !self.cfg.auto_hide;
        let ht = self.hide_t.clamp(0.0, 1.0);
        let dy = if reserve { 0.0 } else { -self.hide_t * (BAR_H + 2.0) };
        let (pan, hot, armed) = (self.pan, self.hot, self.armed);
        // p623: every panel of the menu bar opens and closes as the Control Center does: it fades, in its place, all of it by this much
        let e = self.pan_t.clamp(0.0, 1.0);
        // p607: a control's page coming in front of the Control Center (or going away again)
        if !matches!(self.pan, Some(Panel::Ctl(_) | Panel::Focus)) {
            GROWN.with(|g| g.set(None));
        }
        let grown = GROWN.with(|g| g.get());
        // (closed for good, the page and what is left of the Control Center go together)
        let leaving = grown.filter(|g| g.closing).map(|g| (e / g.held.max(0.02)).min(1.0));
        let page = grown.map(|g| if g.closing { g.held } else { e });
        let full = cc_full(win_w);
        // p624: how far the page has grown out of its button
        let grow_e = ((page.unwrap_or(1.0) - 0.004) / 0.996).clamp(0.0, 1.0);
        let from = grown.and_then(|g| g.from);
        GROWING.with(|g| {
            g.set(from.filter(|_| grow_e < 0.999).map(|(from, rad)| {
                let mix = |a: f32, b: f32| a + (b - a) * grow_e;
                Growing {
                    from,
                    now: Rect::new(mix(from.x, full.x), mix(from.y, full.y), mix(from.w, full.w), mix(from.h, full.h)),
                    rad: mix(rad, MENU_R),
                    words: ease_in(0.35, 0.92, grow_e),
                    e: grow_e,
                }
            }))
        });
        PX.store(sc.to_bits(), Ordering::Relaxed);
        // p559: a panel that opens shows once its glass is drawn
        let swapped = GROWN_SWAP.with(|g| g.replace(false));
        if swapped {
            // (p623: a page waits for its glass too, with the Control Center still there)
            OPEN_HOLD.with(|h| h.set((self.pan, grown.map(|_| Instant::now()), false)));
        }
        let hold = open_hold(self.pan, self.host.glass_waiting());
        // how much of the panel shows; of a control's page, and of the Control Center it comes in front of
        let all = if grown.is_some() { leaving.unwrap_or(1.0) } else { e * hold };
        // (p624: a page that grows out of its button is all there from the start: it lies exactly where the button is, and is drawn in its
        // stead; the Control Center makes way as it grows over it, each control back as soon as the page has left it)
        let page_a = page.map(|v| if from.is_some() { 1.0 } else { v * hold });
        let under_a = match from {
            Some(_) => 1.0 - ease_in(0.40, 0.96, grow_e),
            None => page_a.map_or(0.0, |v| 1.0 - v),
        };
        let fa = all * page_a.unwrap_or(1.0);
        // p561: panels open and close in one piece: while it waits its glass is drawn unseen, and its opening waits too
        let gate = hold < 0.5 && self.pan.is_some();
        OPEN_GATE.with(|g| g.set(gate));
        // p622: how much of the gallery, and of the edit mode's marks, shows
        let editing = match self.pan {
            Some(Panel::AddCtl | Panel::ClockEdit) => true,
            Some(Panel::Control) => self.cedit,
            _ => false,
        };
        let (gal_a, mark_a) = match self.pan {
            Some(Panel::Control | Panel::AddCtl | Panel::Clock | Panel::ClockEdit) => {
                edit_show(editing, self.host.glass_waiting())
            }
            _ => (0.0, 0.0),
        };
        // (the older look has its own gallery, over the panel, and its Control Center stays in edit mode without it)
        let with_gal = cc26() || self.pan != Some(Panel::Control) || !self.cedit;
        let blur_a = self.blur_a;
        let cards = self.lay.rims.clone();
        CARD_A.store(self.cfg.glass_blur.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        CC_RIMS.store(self.cfg.cc_rims, Ordering::Relaxed);
        CLEAR_GLASS.store(self.cfg.clear_glass, Ordering::Relaxed);
        THICK_GLASS.store(self.cfg.thick_glass, Ordering::Relaxed);
        crate::glasscap::set_glass_all(self.cfg.liquid_glass);
        crate::glasscap::set_thick_glass(self.cfg.thick_glass);
        set_grey_tint(self.cfg.grey_tint);
        crate::glasscap::set_tahoe(self.cfg.tahoe_glass);
        crate::glasscap::set_one_pass(self.cfg.glass_shader);
        crate::glasscap::set_see_through(self.cfg.see_through);
        CC26.store(self.cfg.cc26, Ordering::Relaxed);
        crate::glasscap::set_lite(self.cfg.glass_lite);
        crate::glasscap::panel_open(self.pan.is_some() || crate::toasts::active());
        // (clear glass blurs more gently: 5 px instead of 8)
        // (Apple's measured blur on the clear glass, as in macOS 26's Control Center)
        crate::glasscap::set_cc_blur(if self.cfg.clear_glass { 5.5 } else { 8.0 });
        crate::glasscap::set_clear_bend(self.cfg.clear_glass);
        // (a fifth of a Control Center button, 78 dips)
        crate::glasscap::set_clear_band(30.0 * self.scale);
        crate::glasscap::set_corner_extra(if self.cfg.cc_rims { 0.0 } else { 0.8 });
        let (app, exe, kind) = (self.app_name.clone(), self.exe.clone(), self.kind);
        let (clock, battery, lang) = (self.clock.clone(), self.battery, self.lang.clone());
        let (notch_half, opacity) = (self.notch_half, self.cfg.opacity);
        let gmenus = self.cfg.glass_menus;
        let (cpu_pct, ram_pct) = (CPU_PCT.load(Ordering::Relaxed), RAM_PCT.load(Ordering::Relaxed));
        let (dark_l, dark_r) = (self.dark_l, self.dark_r);
        CC_DRAG.store(
            match self.drag {
                Some((Hit::Sound, _)) => 1,
                Some((Hit::Display, _)) => 2,
                Some((Hit::Seek, _)) => 3,
                _ => 0,
            },
            Ordering::Relaxed,
        );
        // what the Control Center's jelly needs this frame: the held button, how far the panel is in
        if let Ok(mut g) = CC_PRESS.lock() {
            *g = self.pressed;
        }
        if let Ok(mut g) = CC_BULGE.lock() {
            if let Ok(mut l) = CC_BULGE_LAST.lock() {
                *l = g.clone();
            }
            g.clear();
        }
        PLAYER_ON.store(false, Ordering::Relaxed);
        // (the size menu belongs to the open Control Center)
        if self.pan != Some(Panel::Control) {
            if let Ok(mut g) = SIZE_MENU.lock() {
                *g = None;
            }
        }
        let seek_now = match self.drag {
            Some((Hit::Seek, _)) => Some(self.drag_value),
            _ => None,
        };
        let (volume, brightness) = match self.drag {
            Some((Hit::Sound, _)) => (self.drag_value, self.brightness),
            Some((Hit::Display, _)) => (self.volume, self.drag_value),
            _ => (self.volume, self.brightness),
        };
        let (ctls, wids) = (self.ctls.clone(), self.wids.clone());
        let (cedit, wedit, ram_sum) = (self.cedit, self.wedit, self.ram_sum);
        // what a dropdown holds, read before the painter takes the resources
        let list = pan.filter(|k| k.is_dropdown()).map(|k| self.items(k));
        // (p622: a gallery that is closing is still drawn while it fades)
        let gal_left = with_gal && gal_a > 0.002;
        let has_gal = pan == Some(Panel::AddCtl) || pan == Some(Panel::Control) && gal_left && cc26();
        let gal: Vec<Ctl> = if has_gal { self.missing_ctls() } else { Vec::new() };
        let has_wgal = pan == Some(Panel::ClockEdit) || pan == Some(Panel::Clock) && gal_left;
        let wgal: Vec<Wid> = if has_wgal { self.missing_wids() } else { Vec::new() };
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(err) => {
                crate::log!("menubar: begin_draw failed: {err}");
                return;
            }
        };
        // (where the pointer is, for the highlights and the press glow)
        {
            let mut pt = POINT::default();
            let ok = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
                    && windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut pt).as_bool()
            };
            let s = self.scale.max(0.1);
            crate::gfx::set_pointer(ok.then(|| (pt.x as f32 / s, pt.y as f32 / s)));
        }
        let mut lay = Lay::default();
        // the pieces of live blur of the pop-ups under the bar (volume, banners, the screenshot thumbnail)
        let toast_glass: Vec<(Rect, f32, f32)>;
        // p607: the Control Center still showing under the page of one of its controls (p623: one fades into the other, in place)
        let mut under_cc: Option<Lay> = None;
        {
            // p607: the sliders' knobs are drawn as glass, but take no piece of the live picture: it is one picture for all the
            // glass, so while a knob moved, the tile round it showed the knob's bent screen for a moment (a flash)
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            // the menus, their lists and Control Center get Apple's smooth corners
            p.smooth = true;
            // (p634: how large one of Apple's points is here, for the letters' spacing)
            p.unit = APPLE_PT;
            p.clear();
            p.set_local(1.0, 0.0, 0.0, 0.0, dy);
            // (always show: the strip is black like the bezel while the pointer is away, and the bar fades in over it)
            if reserve && ht > 0.001 {
                p.fill_rect(Rect::new(0.0, 0.0, win_w, BAR_H + 1.0), Color::black(ht));
            }
            if reserve {
                p.alpha *= 1.0 - ht;
            }
            // dark words over something light, white words over something dark (each half on its own)
            let (ink_l, ink_r) = (ink(dark_l), ink(dark_r));
            let inv_r = ink(!dark_r);
            let text_l = TextStyle::new(FONT, ink_l).medium();
            let bold_l = TextStyle::new(FONT, if dark_l { ink_l } else { Color::white(1.0) }).semibold();
            let text_r = TextStyle::new(FONT, ink_r).medium();
            // a faint wash so the words read on any wallpaper (the slider in Settings; 0 = clear like the reference)
            if opacity > 0.004 {
                let wash = Color::rgba(0.0, 0.0, 0.0, opacity);
                let gap = if under { 0.0 } else { (notch_half - 10.0 / K).max(0.0) };
                let (l, r) = (win_w * 0.5 - gap, win_w * 0.5 + gap);
                p.fill_rounded(Rect::new(0.0, 0.0, l.max(0.0), BAR_H), 0.0, wash);
                p.fill_rounded(Rect::new(r, 0.0, (win_w - r).max(0.0), BAR_H), 0.0, wash);
            }
            let cy = BAR_H * 0.5;
            let capsule = |p: &Painter, r: Rect, dark: bool| {
                // (p616: no line round it over something light, and less of it: it was a grey box there)
                let (fill, edge) = if dark {
                    (Color::black(0.08), Color::black(0.0))
                } else {
                    (Color::white(0.23), Color::white(0.14))
                };
                p.fill_rounded(r, r.h * 0.5, fill);
                p.stroke_rounded(r.inset(0.5), r.h * 0.5 - 0.5, 1.0, edge);
            };

            // -- the titles on the left: logo, app name, the app's menus
            let names = menu_names(kind, &exe);
            let logo_cap = Rect::new(12.0, CAP_Y, 40.0, CAP_H);
            lay.items.push((logo_cap, Bar::Menu(0)));
            let mut x = 66.0;
            let mut titles: Vec<String> = vec![app.clone()];
            titles.extend(names.iter().map(|n| n.to_string()));
            let mut title_x: Vec<(f32, f32)> = Vec::new();
            // on a narrow screen they move closer together, and then a long app name is cut, so that they stay clear of the
            // notch
            let room = win_w * 0.5 - notch_half - x;
            let rest: f32 = titles.iter().skip(1).map(|t| p.measure(t, &text_l).0.ceil()).sum();
            let mut name_w = p.measure(&titles[0], &bold_l).0.ceil();
            let mut keep = app.chars().count();
            while keep > 6 && rest + name_w + titles.len() as f32 * TITLE_GAP_MIN > room {
                keep -= 1;
                titles[0] = clip(&app, keep);
                name_w = p.measure(&titles[0], &bold_l).0.ceil();
            }
            let gap = title_gap(rest + name_w, titles.len(), room);
            let pad = CAP_PAD.min(gap * 0.5 - 0.5);
            for (k, label) in titles.iter().enumerate() {
                let st = if k == 0 { &bold_l } else { &text_l };
                let tw = p.measure(label, st).0.ceil();
                lay.items.push((Rect::new(x - pad, CAP_Y, tw + 2.0 * pad, CAP_H), Bar::Menu(k + 1)));
                title_x.push((x, tw));
                x += tw + gap;
            }
            // the right side, from the clock inward
            let clock_w = p.measure(&clock, &text_r).0.ceil();
            let clock_cap = Rect::new(win_w - 13.0 - (clock_w + 18.0), CAP_Y, clock_w + 18.0, CAP_H);
            lay.items.push((clock_cap, Bar::Side(Side::Clock)));
            let load_st = TextStyle::new(13.5, ink_r).medium();
            let load_w = p.measure("100%", &load_st).0.ceil() + 42.0;
            let mut right = clock_cap.x - 4.0;
            let mut put = |side: Side, w: f32, gap: f32, lay: &mut Lay| {
                let r = Rect::new(right - w, CAP_Y, w, CAP_H);
                lay.items.push((r, Bar::Side(side)));
                right = r.x - gap;
                r
            };
            let has_bt = BT_ON.load(Ordering::Relaxed) >= 0;
            let cc = put(Side::Control, 39.0, 1.5, &mut lay);
            let input = put(Side::Input, 39.0, 1.5, &mut lay);
            let wifi = put(Side::Wifi, 39.0, if has_bt { 1.5 } else { 3.9 }, &mut lay);
            let bt = if has_bt { Some(put(Side::Bluetooth, 39.0, 3.9, &mut lay)) } else { None };
            let bat = battery.map(|_| put(Side::Battery, 52.0, 1.5, &mut lay));
            let ramr = put(Side::Ram, load_w, 1.5, &mut lay);
            let cpur = put(Side::Cpu, load_w, 1.5, &mut lay);
            let more = put(Side::More, 39.0, 0.0, &mut lay);

            // the capsule of the open item: there at once when it is pressed, and it fades away with its menu
            let bar_a = p.alpha;
            if self.open.is_none() {
                p.alpha = bar_a * e;
            }
            if let Some(pn) = pan {
                if let Some((r, _)) = lay.items.iter().find(|(_, b)| *b == pn.bar()) {
                    capsule(&p, *r, if r.cx() < win_w * 0.5 { dark_l } else { dark_r });
                }
            }
            p.alpha = bar_a;
            // logo: a picture of your own from the app's folder, or the user's drawing (p630)
            match &self.logo {
                Some(img) => p.image(img, Rect::centered(31.0, cy, 15.0, 17.0), 0.0, 1.0),
                None => draw_logo(&p, logo_cap.cx(), cy, LOGO_H, bold_l.color),
            }
            for (k, label) in titles.iter().enumerate() {
                let (tx, tw) = title_x[k];
                let st = if k == 0 { &bold_l } else { &text_l };
                if k == 0 {
                    if let Some((old, e)) = name_swap_now() {
                        let base = p.alpha;
                        p.alpha = base * (1.0 - e);
                        p.text(&old, Rect::new(tx, -5.0 * e, 260.0, BAR_H), st);
                        p.alpha = base * e;
                        p.text(label, Rect::new(tx, 5.0 * (1.0 - e), tw + 6.0, BAR_H), st);
                        p.alpha = base;
                        continue;
                    }
                }
                p.text(label, Rect::new(tx, 0.0, tw + 6.0, BAR_H), st);
            }
            p.text(&clock, Rect::new(clock_cap.x + 9.0, 0.0, clock_w + 8.0, BAR_H), &text_r);

            // » (the hidden icons)
            for k in 0..2 {
                let x0 = more.cx() - 6.3 + k as f32 * 5.6;
                p.line(x0, cy - 6.0, x0 + 5.0, cy, 2.0, ink_r);
                p.line(x0 + 5.0, cy, x0, cy + 6.0, 2.0, ink_r);
            }
            // the battery: a pill with the percentage in it
            if let (Some(r), Some((pct, charging))) = (bat, battery) {
                let pill = Rect::new(r.cx() - 2.6 - 15.65, cy - 7.8, 31.3, 15.6);
                let low = !charging && pct < 20;
                let (fill, num) = if low {
                    (Color::rgba(1.0, 0.31, 0.27, 1.0), Color::white(1.0))
                } else if dark_r {
                    (Color::rgba(0.10, 0.10, 0.12, 0.92), Color::white(0.98))
                } else {
                    (Color::white(0.97), Color::rgba(0.2, 0.2, 0.22, 1.0))
                };
                p.fill_rounded(pill, 5.2, fill);
                p.fill_rounded(Rect::new(pill.right() + 1.1, cy - 3.0, 2.5, 6.0), 1.2, ink_r.alpha(0.55));
                p.text(&pct.to_string(), pill, &TextStyle::new(11.0, num).semibold().center());
            }
            // processor and memory: icon and percentage
            for (r, icon, pct) in [(cpur, Icon::Cpu, cpu_pct), (ramr, Icon::Ram, ram_pct)] {
                p.icon(icon, Rect::centered(r.x + 19.0, cy, 21.0, 21.0), ink_r);
                p.text(&format!("{pct}%"), Rect::new(r.x + 32.0, 0.0, r.w - 32.0, BAR_H), &load_st);
            }
            // Bluetooth
            if let Some(r) = bt {
                let c = if BT_ON.load(Ordering::Relaxed) == 0 { ink_r.alpha(0.45) } else { ink_r };
                p.icon(Icon::Bluetooth, Rect::centered(r.cx(), cy, 19.0, 19.0), c);
            }
            // Wi-Fi
            {
                let c = if WIFI_ON.load(Ordering::Relaxed) == 0 { ink_r.alpha(0.45) } else { ink_r };
                let (wx, ay) = (wifi.cx(), cy + 9.0);
                fan(&mut p, wx, ay, 0.0, 5.2, 0.80, c);
                fan(&mut p, wx, ay, 8.0, 11.2, 0.80, c);
                fan(&mut p, wx, ay, 14.6, 17.8, 0.80, c);
            }
            // the input language
            let box_r = Rect::centered(input.cx(), cy, 18.5, 18.0);
            p.fill_rounded(box_r, 4.7, ink_r.alpha(0.93));
            p.text(&lang, box_r, &TextStyle::new(13.5, inv_r).semibold().center());
            // the control center: two switches
            {
                let x = cc.cx();
                let top = Rect::new(x - 8.5, cy - 8.4, 17.0, 7.4);
                p.stroke_rounded(top.inset(0.8), 2.9, 1.6, ink_r);
                p.fill_circle(top.x + 3.9, top.cy(), 1.9, ink_r);
                let bot = Rect::new(x - 8.5, cy + 1.0, 17.0, 7.4);
                p.fill_rounded(bot, 3.7, ink_r);
                p.fill_circle(bot.right() - 3.9, bot.cy(), 1.9, inv_r);
            }

            // p609: from here on the words are dark where the glass is over something light (the bar has its own ink)
            grey_here(self.hwnd.0 as isize);
            crate::gfx::set_ink(crate::glasscap::ink(self.hwnd.0 as isize));
            // -- the open panel
            if let Some(pn) = pan {
                // p568: the Control Center's rims as they were before 564 (everything else keeps its thin rims)
                let family = matches!(pn, Panel::Control | Panel::Focus | Panel::AddCtl | Panel::Ctl(_));
                crate::gfx::set_full_rims(family);
                let capr = lay.items.iter().find(|(_, b)| *b == pn.bar()).map(|(r, _)| *r).unwrap_or_default();
                // (small words on the tiles get a soft shade behind them; a menu has its own dark)
                let menu = pn.is_dropdown() && !matches!(pn, Panel::AddCtl | Panel::ClockEdit);
                p.shade = match pn {
                    // (p608: a menu's words have that shade too, now that the menu has no dark of its own)
                    _ if menu => cc_shade(),
                    Panel::Control | Panel::Focus | Panel::AddCtl | Panel::Ctl(_) => cc_shade(),
                    _ => cc_shade(),
                };
                // p624: (it covered the symbol of the button it grows out of from its first frame on)
                if let Some(g) = GROWING.with(|g| g.get()).filter(|_| clear_glass()) {
                    p.set_local(1.0, 0.0, 0.0, 0.0, dy);
                    p.alpha = fa;
                    grey_tile(&p, g.now, g.rad);
                }
                if under_a > 0.002 {
                    p.set_local(1.0, 0.0, 0.0, 0.0, dy);
                    p.alpha = under_a * all;
                    let mut u = Lay::default();
                    draw_control(&mut p, win_w, None, volume, brightness, &ctls, false, 0.0, battery, &mut u);
                    under_cc = Some(u);
                }
                p.set_local(1.0, 0.0, 0.0, 0.0, dy);
                // (p634: a menu's points are larger here than the Control Center's)
                if !matches!(pn, Panel::Menu(_)) {
                    p.unit = CC_PT;
                }
                if pn == Panel::Ctl(Ctl::Media) {
                    // the big player: the size of the Control Center, in its place
                    p.alpha = fa;
                    draw_blurs(&mut p, &self.blurs, &cards, blur_a);
                    draw_player(&mut p, win_w, hot, &mut lay, seek_now);
                } else if let Some(items) = &list {
                    if matches!(pn, Panel::AddCtl | Panel::ClockEdit) {
                        // the panel stays as it is, and the gallery opens beside it (p622: both only fade as they close)
                        p.alpha = fa;
                        draw_blurs(&mut p, &self.blurs, &cards, blur_a);
                        if pn == Panel::ClockEdit {
                            draw_clock_panel(&mut p, win_w, None, &wids, true, battery, ram_sum, &mut lay);
                        } else {
                            let hot = if cc26() { hot } else { None };
                            draw_control(
                                &mut p, win_w, hot, volume, brightness, &ctls, true, mark_a, battery, &mut lay,
                            );
                        }
                        let behind = lay.panel;
                        // (macOS 26: its controls can still be removed and moved while the gallery is open)
                        if !(cc26() && pn == Panel::AddCtl) {
                            lay.hits.clear();
                            lay.tracks.clear();
                        }
                        let n = lay.hits.len();
                        // (p622: it is there at once, in its place, as soon as its glass is; until then that is drawn unseen)
                        p.alpha = fa * gal_a;
                        let gr = match (pn, cc26()) {
                            (Panel::ClockEdit, _) => draw_wid_gallery(&mut p, win_w, hot, &wgal, &mut lay),
                            (_, true) => draw_gallery26(&mut p, win_w, hot, &gal, battery, &mut lay),
                            _ => draw_gallery(&mut p, win_w, hot, &gal, battery, &mut lay),
                        };
                        gal_glass(&mut lay, pn == Panel::AddCtl && cc26(), gal_a.max(0.004));
                        // (nothing of the gallery is clicked while a control is held over it)
                        if lifted().is_some() {
                            lay.hits.truncate(n);
                        }
                        lay.panel = behind.union(&gr);
                        p.alpha = fa;
                    } else if let Panel::Ctl(c) = pn {
                        // (p607: a control's menu lies exactly where the Control Center does, as big as it; p608: laid
                        // out as a page that fills it)
                        p.alpha = fa;
                        draw_blurs(&mut p, &self.blurs, &cards, blur_a);
                        let v = (volume, brightness);
                        draw_page(&mut p, full, c, items, hot, armed, v, battery, &mut lay);
                    } else {
                        let need = list_width(&mut p, items);
                        let (x, w, top) = drop_geom(pn, capr, win_w, need);
                        p.alpha = fa;
                        draw_blurs(&mut p, &self.blurs, &cards, blur_a);
                        let (panel, rows) = menu_list(&mut p, pn, &mut lay, gmenus, x, top, w, items, hot, armed);
                        for (r, k) in rows {
                            lay.hits.push((r, Hit::Row(k)));
                        }
                        lay.panel = panel;
                    }
                } else {
                    p.alpha = fa;
                    draw_blurs(&mut p, &self.blurs, &cards, blur_a);
                    match pn {
                        Panel::Control => draw_control(
                            &mut p, win_w, hot, volume, brightness, &ctls, cedit, mark_a, battery, &mut lay,
                        ),
                        Panel::Focus => draw_focus(&mut p, win_w, hot, &mut lay),
                        _ => draw_clock_panel(&mut p, win_w, hot, &wids, wedit, battery, ram_sum, &mut lay),
                    }
                    // p622: the gallery on its way out
                    if has_gal || has_wgal {
                        let n = lay.hits.len();
                        p.alpha = fa * gal_a;
                        if has_gal {
                            draw_gallery26(&mut p, win_w, None, &gal, battery, &mut lay);
                        } else {
                            draw_wid_gallery(&mut p, win_w, None, &wgal, &mut lay);
                        }
                        gal_glass(&mut lay, has_gal, gal_a);
                        lay.hits.truncate(n);
                        p.alpha = fa;
                    }
                }
                // (p623: the rims come and go with the rest of the panel: they had a fade of their own, a fifth of a second long)
                draw_rims(&mut p, &lay, &self.rims, 1.0);
                panel_ink();
                if pn == Panel::Control {
                    if let Some((tr, c, cur)) = SIZE_MENU_AT.lock().ok().and_then(|g| *g) {
                        // (a dark panel of its own, on any screen)
                        crate::gfx::raw(|| draw_size_menu(&mut p, &mut lay, tr, c, cur, hot));
                    }
                }
                crate::gfx::set_full_rims(false);
                p.shade = 0.0;
            }
            // the pop-ups under the bar: over everything, and still while the bar slides away
            p.set_local(1.0, 0.0, 0.0, 0.0, 0.0);
            p.alpha = 1.0;
            toast_glass = crate::toasts::draw(&mut p, win_w, BAR_H);
            crate::gfx::set_ink(0.0);
        }
        // p552: a very light blur in the gaps between the Control Center's buttons and between the clock's widgets: one
        // piece the size of the panel, under the buttons' own glass (drawn first, and lying under them)
        // (p622: and it stays while the gallery is open: it went, and all the glass was made anew)
        let gap_first = matches!(self.pan, Some(Panel::Control | Panel::Clock | Panel::AddCtl | Panel::ClockEdit))
            && !lay.glass.is_empty()
            && lay.panel.w > 40.0
            && lay.panel.h > 40.0;
        // p617: behind the Control Center everything is blurred, under the panel and past it, less and less until it is gone
        // (p618: behind the menu bar's widgets too)
        crate::glasscap::set_back_reach(BACK_REACH * sc);
        crate::glasscap::set_bar_blur(sc);
        let back_piece = |r: Rect| (r.expand(BACK_REACH - BACK_IN), MENU_R + BACK_REACH - BACK_IN);
        if gap_first {
            thread_local! {
                static BACK: std::cell::Cell<Rect> = const { std::cell::Cell::new(Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }) };
            }
            // (p622: as large as it is while nothing is being changed: it is the largest piece, and dear to make)
            let now = if lay.back.w > 0.0 { lay.back } else { lay.panel };
            let kept = BACK.with(|b| b.get());
            let same = kept.w > 0.0 && (kept.x, kept.w) == (now.x, now.w);
            let at = if same && (editing || edit_moving()) { kept } else { now };
            BACK.with(|b| b.set(at));
            let (pr, rad) = back_piece(at);
            lay.glass.insert(0, (pr, rad, 1.0));
        }
        // p607: a control's menu: the Control Center's pieces keep their places in the list while they fade, and the menu's
        // own comes after them, so no piece of glass has to start again on the way
        if let Some(g) = grown {
            let own = lay.glass.pop();
            lay.glass.clear();
            // (p617: the blur behind it stays while one of its menus is open)
            let (pr, rad) = back_piece(full);
            lay.glass.push((pr, rad, 1.0));
            if let Some(u) = under_cc.take() {
                lay.glass.extend(u.glass.iter().map(|(r, rad, op)| (*r, *rad, op * under_a * grown_near(*r))));
                lay.rims.extend(u.rims);
            }
            lay.glass.resize(g.idx, (Rect::default(), 0.0, 0.0));
            // (at least a trace of it, so its glass is drawn before it shows)
            // (p624: and until it is, the button's own glass is still under it)
            let own_a = if from.is_some() { hold } else { page_a.unwrap_or(1.0) };
            lay.glass.extend(own.map(|(r, rad, op)| (r, rad, op * own_a.max(0.004))));
            lay.panel = full;
        }
        if let Err(err) = self.host.end_draw() {
            crate::log!("menubar: end_draw failed: {err}");
        }
        self.res.end_frame();
        // p623: the glass keeps its shape and only fades, all of it together with the words on it: with the blur behind the panel as
        // the first piece, that one's opacity is the panel's, and each other's its own share of it (see `Host::set_fade`)
        let back = gap_first || grown.is_some();
        let has_blur = !self.blurs.is_empty();
        let coming = self.pan.is_some() && self.pan_to > 0.5 && self.pan_next.is_none();
        let shapes: Vec<(Rect, f32, f32)> = lay
            .glass
            .iter()
            .enumerate()
            .map(|(i, (r, rad, op))| {
                // a card with a blur of ours loses the system blur as ours fades in
                let own = has_blur;
                let keep = if own { 1.0 - blur_a } else { 1.0 };
                // (a held tile's glass swells with it)
                let k =
                    CC_BULGE.lock().ok().and_then(|g| g.iter().find(|(q, _)| q == r).map(|(_, k)| *k)).unwrap_or(1.0);
                let r = if (k - 1.0).abs() > 0.0005 { Rect::centered(r.cx(), r.cy(), r.w * k, r.h * k) } else { *r };
                let rad = *rad * k;
                // (p609: at rest on whole pixels, under its one-pixel rim)
                let still = (k - 1.0).abs() < 1e-3;
                let r = if still { crate::modules::widgets::px_snap(r, sc) } else { r };
                // (p561: while the panel waits, its glass is drawn but not seen)
                (
                    Rect::new(r.x * sc, (r.y + dy) * sc, r.w * sc, r.h * sc),
                    rad * sc,
                    match (back, i) {
                        (true, 1..) => op * keep,
                        _ if op * keep <= 0.002 => 0.0,
                        _ => glass_part(op * all * keep, coming),
                    },
                )
            })
            .collect();
        let mut shapes = shapes;
        shapes.extend(
            toast_glass.iter().map(|(r, rad, op)| (Rect::new(r.x * sc, r.y * sc, r.w * sc, r.h * sc), rad * sc, *op)),
        );
        // the bar itself: Windows' live blur behind the whole strip. It runs on under the notch when the notch is
        // in front of the bar, and otherwise stops right at the notch's edges, so the notch is never blurred.
        // the blur behind the bar is solid at the top and fades out toward its lower edge, so there is no line where it
        // stops; it runs on under the notch when the notch is in front, otherwise it stops right at the notch's edges
        if BAR_LIVE_ONLY {
            let (by, bh) = (dy * sc, BAR_H * sc);
            let bar_op = if reserve {
                1.0 - ht
            } else if self.hide_t >= 0.99 {
                0.0
            } else {
                1.0
            };
            let strips: Vec<Rect> = if under {
                vec![Rect::new(0.0, by, win_w * sc, bh)]
            } else {
                let gap = (notch_half - 10.0 / K).max(0.0);
                let (l, r) = (win_w * 0.5 - gap, win_w * 0.5 + gap);
                vec![Rect::new(0.0, by, l * sc, bh), Rect::new(r * sc, by, (win_w - r) * sc, bh)]
            };
            // p633: macOS 27's bar does not blur the desktop at all, it only has a soft shade behind it (`barshade`). Ours blurs only
            // where it slides in over an app's window.
            self.host.set_blur_fade(&strips, BAR_SOLID, if reserve { 0.0 } else { bar_op });
        }
        // the Control Center's buttons and cards bend like Apple's (the top to the right, the bottom to the left, the
        // sides inward); every other piece bends the usual way
        let styles: Vec<u8> = lay
            .glass
            .iter()
            .enumerate()
            .map(|(i, (r, rad, _))| {
                if (gap_first || grown.is_some()) && i == 0 {
                    // p617: the blur behind the whole panel (p552: a light one in the gaps between its buttons)
                    10 | 0x20
                } else if lay.rims.iter().any(|(q, qr)| q == r && qr == rad) {
                    // (clearer than Windows' blur: the app's own light blur, with rich colour)
                    8
                } else if lay.menus.iter().any(|(q, qr)| q == r && qr == rad) {
                    // (a menu: the same glass, with Apple's thin edge)
                    9
                } else {
                    0
                }
            })
            .collect();
        self.host.set_fade(if self.pan.is_some() { styles.len() } else { 0 });
        cc_light_follow(self.hwnd.0 as isize, styles.iter().any(|s| matches!(s & 15, 8 | 9)));
        // (p614: its buttons, pages and widgets blur more where there is text behind them; the pop-ups' glass does not)
        crate::glasscap::blur_over_words(self.hwnd.0 as isize, styles.len());
        // (the pop-ups' glass: the volume and brightness pop-up has the Control Center's frosted glass)
        let styles: Vec<u8> = styles.into_iter().chain(crate::toasts::glass_styles()).collect();
        self.host.set_glass_styles(&styles);
        // (p629: a control's page is a list of small words)
        let page = grown.map(|g| g.idx).or(matches!(self.pan, Some(Panel::Focus | Panel::Ctl(_))).then_some(0));
        crate::glasscap::set_list_piece(page);
        // p558: another panel: its glass is all new (never the last panel's picture for a moment)
        thread_local! {
            static GLASS_PAN: std::cell::Cell<Option<Panel>> = const { std::cell::Cell::new(None) };
        }
        let was_pan = GLASS_PAN.with(|c| c.replace(self.pan));
        // (p629: another panel: what it shows is simply there, nothing on it turns into something else)
        if was_pan != self.pan {
            motion::forget(Who::Bar);
        }
        // p559: (Windows' plain blur waits with it)
        self.host.hold_base(hold < 0.5 && grown.is_none());
        if was_pan.is_some() && self.pan.is_some() && was_pan != self.pan && !swapped {
            self.host.glass_new();
        }
        // (p607: a growing page's glass is made once, for where it is going)
        self.host.set_grown(grown.filter(|g| g.from.is_some()).map(|g| {
            let f = crate::modules::widgets::px_snap(full, sc);
            (g.idx, Rect::new(f.x * sc, (f.y + dy) * sc, f.w * sc, f.h * sc), MENU_R * sc)
        }));
        self.host.set_glass(&shapes);
        crate::toasts::set_bar(self.hwnd);
        self.set_region();
        if menus_moving() {
            self.start_anim();
        }
        if matches!(pan, Some(Panel::Wifi | Panel::Ctl(Ctl::Wifi))) {
            if let Some(t) =
                WIFI_PW.lock().ok().and_then(|g| g.as_ref().map(|w| crate::ui::caret_clock(CARET_ID, &w.1)))
            {
                unsafe {
                    SetTimer(Some(self.hwnd), T_CARET, crate::ui::caret_wait_ms(t), None);
                }
            }
        }
        if gal_typing() {
            let t = GAL_FIND.lock().map_or(0.0, |g| crate::ui::caret_clock(FIND_ID, &g.1));
            unsafe {
                SetTimer(Some(self.hwnd), T_CARET, crate::ui::caret_wait_ms(t), None);
            }
        }
        self.menu_rows = list.as_ref().map_or(0, |l| l.len());
        self.lay = lay;
    }

    /// Draw now, unless an animation is running: it draws every frame itself, and a second draw in between
    /// would make the frames uneven.
    fn redraw(&mut self, gfx: &Gfx) {
        // (slid away, or put away for a full-screen app: the clock, the load and the app in front are not drawn unseen;
        // whatever brings it back draws it)
        if !self.anim_on && (self.hidden() || !self.shown) && !self.drew_toast && !crate::toasts::active() {
            self.stale = true;
            return;
        }
        // (an animation that has stopped delivering frames does not hold back drawing)
        if !self.anim_on || self.last_tick.elapsed() > Duration::from_millis(100) {
            self.draw(gfx);
        }
    }

    // -- input -----------------------------------------------------------------------------------

    fn point(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as f32 / self.scale;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / self.scale;
        (x, y)
    }

    /// The bar item at a place. The hair of room between two items belongs to the nearer one, and the first and the
    /// last item reach the edges of the screen, so the corners can be hit without aiming.
    fn bar_at(&self, x: f32, y: f32) -> Option<Bar> {
        if !(0.0..=BAR_H + 1.0).contains(&y) {
            return None;
        }
        let off = |r: &Rect| (r.x - x).max(x - r.right()).max(0.0);
        let (r, b) = self.lay.items.iter().min_by(|a, b| off(&a.0).total_cmp(&off(&b.0)))?;
        let edge = (*b == Bar::Menu(0) && x < r.x) || (*b == Bar::Side(Side::Clock) && x > r.x);
        (edge || off(r) <= 2.0).then_some(*b)
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.lay.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn in_panel(&self, x: f32, y: f32) -> bool {
        self.lay.panel.w > 0.0 && self.lay.panel.contains(x, y) || self.hit_at(x, y).is_some()
    }

    /// The panel a bar item opens (None for items that only do something when clicked).
    fn panel_of(b: Bar) -> Option<Panel> {
        match b {
            Bar::Menu(i) => Some(Panel::Menu(i)),
            Bar::Side(Side::Wifi) => Some(Panel::Wifi),
            Bar::Side(Side::Bluetooth) => Some(Panel::Bluetooth),
            Bar::Side(Side::Battery) => Some(Panel::Battery),
            Bar::Side(Side::More) => Some(Panel::Tray),
            Bar::Side(Side::Cpu) => Some(Panel::Cpu),
            Bar::Side(Side::Ram) => Some(Panel::Ram),
            Bar::Side(Side::Control) => Some(Panel::Control),
            Bar::Side(Side::Clock) => Some(Panel::Clock),
            _ => None,
        }
    }

    /// p607: whether going from the panel `prev` to `k` is a control's page coming in front of the Control Center, or going away again.
    fn grow_to(&self, prev: Option<Panel>, k: Panel) -> bool {
        if k == Panel::Control {
            return GROWN.with(|g| g.get()).is_some_and(|g| !g.closing);
        }
        if prev != Some(Panel::Control) || self.lay.glass.is_empty() {
            return false;
        }
        // p624: out of the button under the press (the first piece is the blur behind them all)
        let press = PRESS_AT.lock().ok().and_then(|g| *g).filter(|p| p.2.elapsed().as_secs_f32() < 3.0);
        let from = press
            .filter(|_| !STILL.load(Ordering::Relaxed))
            .and_then(|(x, y, _)| self.lay.glass.iter().skip(1).find(|(r, _, _)| r.contains(x, y)))
            .map(|&(r, rad, _)| (r, rad));
        GROWN.with(|g| g.set(Some(Grown { from, idx: self.lay.glass.len(), closing: false, held: 1.0 })));
        true
    }

    fn open_panel(&mut self, pn: Option<Panel>) {
        if self.open == pn {
            return;
        }
        let was = self.open.is_some();
        let prev = self.pan;
        self.open = pn;
        self.hot = None;
        self.armed = None;
        PICKED.with(|c| c.set(None));
        if pn.is_some() {
            STILL.store(animations_off(), Ordering::Relaxed);
            // (p608: a page going back into its control stays scrolled where it is)
            let stays = pn == Some(Panel::Control) && GROWN.with(|g| g.get()).is_some_and(|g| !g.closing);
            if let Some(mut g) = MENU_SCROLL.lock().ok().filter(|_| !stays) {
                *g = Default::default();
            }
        }
        if pn != Some(Panel::Wifi) && WIFI_PW.lock().map(|g| g.is_some()).unwrap_or(false) {
            if let Ok(mut g) = WIFI_PW.lock() {
                *g = None;
            }
            self.pw_focus(false);
        }
        // another panel ends the editing (a closing panel keeps its look until it is gone)
        if pn.is_some() && !matches!(pn, Some(Panel::Control | Panel::AddCtl)) {
            self.cedit = false;
        }
        if pn.is_some() && !matches!(pn, Some(Panel::Clock | Panel::ClockEdit)) {
            self.wedit = false;
        }
        unsafe {
            if pn.is_some() && !was {
                let _ = SetCapture(self.hwnd);
            } else if pn.is_none() {
                let _ = ReleaseCapture();
            }
        }
        match pn {
            Some(k) => {
                if prev != Some(k) {
                    crate::haptic::tick();
                }
                // moving between the Control Center and a control's menu (or the big player): the old panel goes first,
                // then the new one comes in, so nothing jumps
                let fam = |q: Panel| matches!(q, Panel::Control | Panel::Ctl(_) | Panel::Focus);
                let swap = was && prev.is_some_and(|q| q != k && fam(q) && fam(k));
                // p559: the old panel fades out quickly first (its glass and its contents together) between the Control
                // Center or the clock's widgets and another panel, so the new panel never shows over the old one's glass
                let big = |q: Panel| matches!(q, Panel::Control | Panel::Clock);
                let edit = |q: Panel| matches!(q, Panel::AddCtl | Panel::ClockEdit);
                let quick = was && !swap && prev.is_some_and(|q| q != k && (big(q) || big(k)) && !edit(q) && !edit(k));
                QUICK_SWAP.store(quick, Ordering::Relaxed);
                let swap = swap || quick;
                // p607: a control's page comes in front of the Control Center, and goes away from it again
                let grow = swap && !quick && self.grow_to(prev, k);
                if !grow {
                    GROWN.with(|g| g.set(g.get().map(|v| v.leave(self.pan_t))));
                }
                if grow && k != Panel::Control {
                    self.pan = Some(k);
                    self.pan_next = None;
                    self.pan_t = 0.0;
                    self.pan_s.value = 0.0;
                    self.pan_s.velocity = 0.0;
                    self.pan_to = 1.0;
                    GROWN_SWAP.with(|g| g.set(true));
                } else if swap {
                    self.pan_next = Some(k);
                    self.pan_to = 0.0;
                } else {
                    self.pan = Some(k);
                    self.pan_next = None;
                    self.pan_to = 1.0;
                }
                if prev != Some(k) {
                    self.rims.clear();
                    self.blurs.clear();
                    self.stop_live();
                    self.rims_for = None;
                }
                if prev != Some(k) {
                    self.hop = was && !swap && k.is_menu() && prev.is_some_and(Panel::is_menu);
                }
                if prev.is_none() || self.hop && prev != Some(k) {
                    self.pan_t = 0.0;
                } else if was && prev != Some(k) && !swap {
                    // (p623: the next panel fades in from nothing too)
                    self.pan_t = 0.0;
                }
                let what = match k {
                    Panel::Control | Panel::Focus => P_RADIO | P_NET,
                    Panel::Wifi | Panel::Ctl(Ctl::Wifi) => P_RADIO | P_NET | P_WLAN,
                    Panel::Menu(0) | Panel::About if ABOUT.lock().map(|g| g.is_empty()).unwrap_or(true) => P_ABOUT,
                    Panel::Bluetooth | Panel::Ctl(Ctl::Bluetooth) => P_RADIO,
                    Panel::Tray => P_TRAY,
                    Panel::Battery | Panel::Ctl(Ctl::Battery) => P_BATT,
                    Panel::Ctl(Ctl::Media) => P_MEDIA,
                    _ => 0,
                };
                if what != 0 {
                    self.probe(what);
                }
                if matches!(k, Panel::Control | Panel::Focus) {
                    self.volume = crate::modules::osd::volume_now().unwrap_or(self.volume);
                    self.brightness = crate::modules::osd::brightness_now().unwrap_or(self.brightness);
                }
                // an open panel keeps the bar in view
                self.hide_to = 0.0;
                self.start_poll();
            }
            None => {
                self.pan_to = 0.0;
                self.pan_next = None;
                GROWN.with(|g| g.set(g.get().map(|v| v.leave(self.pan_t))));
            }
        }
        if matches!(pn, Some(Panel::Cpu | Panel::Ram)) {
            self.procs_on();
        } else {
            self.procs_off();
        }
        if self.hide_t != self.hide_to || self.pan_t != self.pan_to {
            self.start_anim();
        }
        self.region = None;
        self.set_region();
        if pn.is_none() {
            self.slide = false;
            self.by_key = None;
            self.start_poll();
        }
        self.hold_keys();
    }

    /// Frames come with the screen's refresh, from the app's one clock (p612: a thread was started for every movement). A
    /// timer would only fire every 15 ms or so and is the last message to be served.
    /// p617: where the pointer is over the open panel at this very frame (its messages come later, and later still while the
    /// app is busy), and what it is on.
    fn follow_pointer(&mut self) {
        if !self.tracking || self.open.is_none() || self.drag.is_some() || self.by_key.is_some() {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() || (pt.x, pt.y) == self.ptr {
            return;
        }
        let (x, y) = ((pt.x - self.win_px.0) as f32 / self.scale, (pt.y - self.win_px.1) as f32 / self.scale);
        if !self.in_panel(x, y) {
            return;
        }
        self.ptr = (pt.x, pt.y);
        let hot = self.hit_at(x, y).filter(|h| !matches!(h, Hit::Row(k) if !self.row_enabled(*k)));
        if hot != self.hot {
            self.hot = hot;
            self.armed = None;
        }
    }

    fn start_anim(&mut self) {
        if self.anim_on {
            return;
        }
        if self.asleep && self.hide_to < 0.5 {
            self.catch_up();
        }
        self.anim_on = true;
        self.last_tick = Instant::now();
        crate::pacer::beat_free(self.hwnd);
        // draw the first frame at once, instead of waiting for the next refresh
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_FRAME, WPARAM(0), LPARAM(0));
        }
    }

    fn stop_anim(&mut self) {
        if self.anim_on {
            self.anim_on = false;
            crate::pacer::rest(self.hwnd);
        }
    }

    /// Watch the pointer (every 50 ms) to slide the bar away once it has been gone for `AWAY_SECS`.
    fn start_poll(&mut self) {
        self.away = None;
        if !self.poll_on {
            self.poll_on = true;
            unsafe {
                SetTimer(Some(self.hwnd), T_POLL, 50, None);
            }
        }
    }

    fn stop_poll(&mut self) {
        self.away = None;
        if self.poll_on {
            self.poll_on = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_POLL);
            }
        }
    }

    fn step(&mut self, gfx: &Gfx) {
        let now = crate::pacer::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.0, 0.05);
        self.last_tick = now;
        self.follow_pointer();
        // springs, like the notch: the speed is the same at any refresh rate and there is no sudden stop
        if self.hide_s.value != self.hide_t {
            self.hide_s.value = self.hide_t;
            self.hide_s.velocity = 0.0;
        }
        if self.hide_s.target != self.hide_to {
            // (p612: it comes down calmly and goes a little faster)
            self.hide_s.set_params(if self.hide_to > self.hide_t { 0.19 } else { 0.21 }, 1.0);
            self.hide_s.set_target(self.hide_to);
        }
        self.hide_s.step(dt);
        self.hide_t = self.hide_s.value.clamp(0.0, 1.0);
        self.hide_s.value = self.hide_t;
        if self.pan_s.value.min(1.0) != self.pan_t {
            self.pan_s.value = self.pan_t;
            self.pan_s.velocity = 0.0;
        }
        let menu = self.pan.is_some_and(Panel::is_menu);
        // p623: every panel, menu and page of the menu bar fades at the Control Center's pace (p622: Apple's, as measured frame by frame:
        // 6, 37, 69, 84, 95 % a thirtieth of a second apart). Only a panel making room for another goes quicker
        let quick = self.pan_next.is_some() && QUICK_SWAP.load(Ordering::Relaxed);
        // (p624: a page grows out of its button and goes back into it at its old pace, one calm glide; closed for good, it fades as
        // every panel does)
        let grows = GROWN.with(|g| g.get()).is_some_and(|g| g.from.is_some() && !g.closing);
        let pace = match self.pan_to > 0.5 {
            true if grows => GROW_IN,
            false if grows => GROW_OUT,
            _ if quick => PAN_QUICK,
            true if self.hop => PAN_QUICK,
            true => PAN_IN,
            false => PAN_OUT,
        };
        self.pan_s.set_params(pace, 1.0);
        if self.pan_s.target != self.pan_to {
            self.pan_s.set_target(self.pan_to);
        }
        // p561: a panel whose glass is still being drawn waits to open (at most `OPEN_WAIT`); then its glass and its contents
        // fade in together, from nothing (p626: from this very picture on: there was an empty one first)
        let held = OPEN_GATE.with(|g| g.get()) && self.pan_to > 0.5 && self.pan_next.is_none();
        let wait = held.then(|| !open_ready(self.pan, self.host.glass_waiting()));
        let shown = self.pan_t;
        // (p629: a row that was picked blinks first)
        if self.pan_to > 0.5 || !picked_blinks() {
            self.pan_t = pan_step(&mut self.pan_s, dt, wait);
        }
        if menu && self.pan_next.is_none() && !quick {
            // p635: a list is there at once, whole, with its glass; it only fades as it goes (`shown`: how much of it did before this step)
            let still = STILL.load(Ordering::Relaxed);
            if self.pan_to > 0.5 {
                if wait != Some(true) {
                    self.pan_t = 1.0;
                }
            } else if !picked_blinks() {
                self.pan_t = if still { 0.0 } else { list_fade(shown, dt.min(1.0 / 30.0)) };
                if self.pan_t < 0.002 {
                    self.pan_t = 0.0;
                }
            }
            self.pan_s.value = self.pan_t;
            self.pan_s.velocity = 0.0;
        }
        // the old panel has gone: the next one comes in
        if let Some(k) = self.pan_next {
            let back = k == Panel::Control && GROWN.with(|g| g.get()).is_some_and(|g| !g.closing);
            if back {
                // p607: the menu is back in its control: the Control Center is all there already
                if self.pan_t <= 0.004 {
                    self.pan_next = None;
                    self.pan = Some(k);
                    self.pan_t = 1.0;
                    self.pan_s.value = 1.0;
                    self.pan_s.velocity = 0.0;
                    self.pan_to = 1.0;
                    GROWN.with(|g| g.set(None));
                    GROWN_SWAP.with(|g| g.set(true));
                }
            } else if self.pan_t <= 0.02 {
                self.pan_next = None;
                self.pan = Some(k);
                self.pan_t = 0.0;
                self.pan_s.value = 0.0;
                self.pan_s.velocity = 0.0;
                self.pan_to = 1.0;
            }
        }
        // the big player reads what is playing again every two seconds
        if self.pan == Some(Panel::Ctl(Ctl::Media)) && self.pan_to > 0.5 {
            let due = PLAYER_PROBE.lock().map(|g| g.map_or(true, |t| t.elapsed().as_secs_f32() > 2.0)).unwrap_or(false);
            if due {
                if let Ok(mut g) = PLAYER_PROBE.lock() {
                    *g = Some(Instant::now());
                }
                self.probe(P_MEDIA);
            }
        }
        if self.pan_t <= 0.0 && self.pan_to <= 0.0 && self.pan_next.is_none() {
            self.pan = None;
            edit_end();
            if let Ok(mut g) = LIST.lock() {
                *g = None;
            }
            self.cedit = false;
            self.wedit = false;
            self.region = None;
            self.rims.clear();
            self.blurs.clear();
            self.stop_live();
            if !self.rim_busy {
                self.set_excl(false);
            }
            self.rims_for = None;
        }
        if !self.blurs.is_empty() && self.blur_a < 1.0 {
            self.blur_a = (self.blur_a + dt / 0.2).min(1.0);
        }
        self.draw(gfx);
        self.rim_start();
        // (the highlight stays with the pointer while the rows scroll under it)
        if self.by_key.is_none() && menu_scroll_moving() {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                let (x, y) = ((pt.x - self.win_px.0) as f32 / self.scale, (pt.y - self.win_px.1) as f32 / self.scale);
                let hot = self.hit_at(x, y).filter(|h| !matches!(h, Hit::Row(k) if !self.row_enabled(*k)));
                if hot != self.hot {
                    self.hot = hot;
                    self.armed = None;
                }
            }
        }
        if self.hide_t == self.hide_to
            && self.pan_t == self.pan_to
            && self.pan_s.value == self.pan_to
            && (self.blurs.is_empty() || self.blur_a >= 1.0)
            && !menus_moving()
            && self.drag.is_none()
        {
            self.stop_anim();
            self.set_region();
            if self.hide_to < 0.5 && !self.poll_on {
                self.start_poll();
            }
        }
    }

    /// Hide the bar from screen copies (or show it again): the glass edge copies the screen behind a tile, and the
    /// copy must not show the bar itself. Needs Windows 10 version 2004 or newer; when that fails there is no edge.
    fn set_excl(&mut self, on: bool) {
        if self.excl == on {
            return;
        }
        let how = if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        crate::glasscap::diag(format_args!(
            "the menu bar put itself {} screen copies",
            if on { "out of" } else { "back into" }
        ));
        if unsafe { SetWindowDisplayAffinity(self.hwnd, how) }.is_ok() {
            self.excl = on;
        } else if on {
            crate::log!("menubar: cannot hide the bar from screen copies here; the tiles get no bending edge");
        }
    }

    /// Once a panel with tiles has settled, copy the screen behind each tile (on a thread of its own) and make the
    /// bending glass edge for it. Done once per panel; the bar is out of screen copies only while this runs.
    fn rim_start(&mut self) {
        let Some(pn) = self.pan else { return };
        if BAR_LIVE_ONLY {
            // live blur only: no screen copy, no bending edge (and the bar stays in screen copies)
            if self.rims_for != Some(pn) {
                self.rims_for = Some(pn);
                self.set_excl(false);
            }
            return;
        }
        if self.rim_busy
            || self.rims_for == Some(pn)
            || self.pan_to < 1.0
            || self.pan_t < 0.6
            || self.hide_t > 0.02
            || self.win_px.2 == 0
        {
            return;
        }
        self.rims_for = Some(pn);
        if self.lay.rims.is_empty() {
            self.set_excl(false);
            return;
        }
        let sc = self.scale;
        let (ox, oy) = (self.win_px.0, self.win_px.1);
        let jobs: Vec<(Rect, i32, i32, i32, i32, f32)> = self
            .lay
            .rims
            .iter()
            .map(|(r, rad)| {
                (
                    *r,
                    (r.x * sc).round() as i32,
                    (r.y * sc).round() as i32,
                    (r.w * sc).round() as i32,
                    (r.h * sc).round() as i32,
                    rad * sc,
                )
            })
            .collect();
        let (tune, tx, hwnd) = (self.tune, self.rim_tx.clone(), self.hwnd.0 as isize);
        self.set_excl(true);
        self.rim_busy = true;
        std::thread::spawn(move || {
            // the bar needs a moment to leave screen copies
            std::thread::sleep(Duration::from_millis(80));
            let out: RimJob = jobs
                .into_iter()
                .map(|(r, wx, wy, bw, bh, rad)| {
                    let rim = crate::refract::bar_rim(ox + wx, oy + wy, bw, bh, rad, sc, tune, 0).and_then(|b| b.rim);
                    (r, wx, wy, rim)
                })
                .collect();
            let _ = tx.send(out);
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_RIMS, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Whether there are glass edges or blurred backgrounds to show.
    fn has_pics(&self) -> bool {
        !self.rims.is_empty() || !self.blurs.is_empty()
    }

    /// The glass edges are made: upload them and fade them in.
    fn rim_take(&mut self) {
        self.rim_busy = false;
        let mut got = false;
        while let Ok(job) = self.rim_rx.try_recv() {
            if self.pan.is_none() || self.rims_for != self.pan {
                continue;
            }
            self.rims.clear();
            self.blurs.clear();
            self.stop_live();
            for (r, wx, wy, rim) in job {
                let Some(rim) = rim else { continue };
                if let Some(pic) =
                    self.res.rim_pic(wx + rim.x0, wy + rim.y0, rim.w, rim.h, rim.step, &rim.px, self.scale)
                {
                    self.rims.push((r, pic));
                }
            }
            got = self.has_pics();
        }
        if got {}
        if got || (self.pan.is_some() && self.rims_for != self.pan) {
            self.start_anim();
        }
        if self.pan.is_some() && self.rims_for == self.pan && !self.lay.rims.is_empty() {
            self.start_live();
        } else {
            self.set_excl(false);
        }
    }

    /// Make the blur behind the cards of the open panel: one picture of the screen under them, taken once (a worker
    /// does it; the bar is out of screen copies only for that moment).
    fn start_live(&mut self) {
        self.stop_live();
        if self.pan_to < 1.0 || self.lay.rims.is_empty() || self.win_px.2 == 0 {
            self.set_excl(false);
            return;
        }
        self.set_excl(true);
        self.live = true;
        let gen = BLUR_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        let sc = self.scale;
        let (ox, oy) = (self.win_px.0, self.win_px.1);
        let boxes: Vec<(i32, i32, i32, i32, f32)> = self
            .lay
            .rims
            .iter()
            .map(|(r, rad)| {
                (
                    ox + (r.x * sc).round() as i32,
                    oy + (r.y * sc).round() as i32,
                    (r.w * sc).round() as i32,
                    (r.h * sc).round() as i32,
                    rad * sc,
                )
            })
            .collect();
        let (tx, hwnd) = (self.blur_tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            // the bar needs a moment to leave screen copies
            std::thread::sleep(Duration::from_millis(100));
            let mut prev = 0u64;
            if BLUR_GEN.load(Ordering::Relaxed) != gen {
                return;
            }
            if let Some(pic) = crate::refract::live_blur(&boxes, sc, &mut prev) {
                if tx.send(pic).is_ok() {
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_BLUR, WPARAM(0), LPARAM(0));
                    }
                }
            }
        });
    }

    /// End the live blur (the bar goes back into screen copies once the panel is gone or has new glass edges).
    fn stop_live(&mut self) {
        BLUR_GEN.fetch_add(1, Ordering::Relaxed);
        self.live = false;
        self.blur_a = 0.0;
    }

    /// A new blur is there: upload it (the newest one) and show it.
    fn blur_take(&mut self, gfx: &Gfx) {
        let mut latest = None;
        while let Ok(job) = self.blur_rx.try_recv() {
            latest = Some(job);
        }
        let Some(job) = latest else { return };
        if !self.live || self.pan.is_none() || self.rims_for != self.pan {
            return;
        }
        let first = self.blurs.is_empty();
        // the one picture is made: the bar may be in screen copies again
        self.set_excl(false);
        let (ox, oy) = (self.win_px.0, self.win_px.1);
        let pic = self.res.rim_pic(job.x0 - ox, job.y0 - oy, job.w, job.h, job.step, &job.px, self.scale);
        self.blurs = pic.map(|p| (p.rect, p)).into_iter().collect();
        if first && !self.blurs.is_empty() {
            self.blur_a = 0.0;
            self.start_anim();
        } else {
            self.redraw(gfx);
        }
    }

    /// Start looking at the running programs (a worker takes the first look, so opening the panel does not wait).
    fn procs_on(&mut self) {
        if self.procs_keep.is_some() {
            return;
        }
        let keep = Arc::new(AtomicBool::new(true));
        self.procs_keep = Some(keep.clone());
        let (slot, h) = (self.procs_slot.clone(), SendHwnd::new(self.hwnd));
        std::thread::spawn(move || {
            let (sampler, first) = crate::procs::start(slot.clone(), h, WM_PROCS);
            if let Ok(mut g) = slot.lock() {
                if g.is_none() {
                    *g = Some(first);
                }
            }
            unsafe {
                let _ = PostMessageW(Some(h.hwnd()), WM_PROCS, WPARAM(0), LPARAM(0));
            }
            // the sampler looks again every second for as long as it is kept
            while keep.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
            drop(sampler);
        });
    }

    fn procs_off(&mut self) {
        if let Some(k) = self.procs_keep.take() {
            k.store(false, Ordering::Relaxed);
            self.snaps = 0;
            self.top_cpu.clear();
            self.top_ram.clear();
            if let Ok(mut g) = self.procs_slot.lock() {
                *g = None;
            }
        }
    }

    /// A new look at the programs: the five that use the most memory and the five that use the most processor.
    fn take_procs(&mut self) {
        let Some(snap) = self.procs_slot.lock().ok().and_then(|g| g.clone()) else { return };
        self.snaps += 1;
        self.ram_sum = (snap.ram_used, snap.ram_total);
        let mut all: Vec<&Proc> = snap.procs.iter().filter(|p| !p.name.to_ascii_lowercase().contains("idle")).collect();
        all.sort_by(|a, b| b.mem.cmp(&a.mem));
        self.top_ram = self.proc_rows(&all, false);
        // the processor use of a program needs two looks
        if self.snaps >= 2 {
            all.sort_by(|a, b| b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal));
            self.top_cpu = self.proc_rows(&all, true);
        }
    }

    fn proc_rows(&mut self, list: &[&Proc], by_cpu: bool) -> Vec<TopRow> {
        if self.icons.len() > 40 {
            self.icons.clear();
        }
        list.iter()
            .take(5)
            .map(|p| {
                let name = crate::procs::title(&p.name);
                let key = if p.path.is_empty() { p.name.clone() } else { p.path.clone() };
                let img = self.icons.entry(key).or_insert_with(|| crate::dock::icon_for_path(&p.path, &name)).clone();
                let hint = if by_cpu { crate::procs::cpu_text(p.cpu) } else { crate::procs::mem_text(p.mem) };
                (name, hint, img)
            })
            .collect()
    }

    /// Look at what is under the bar and pick dark or white words for each half. True when one changed.
    fn sample_ink(&mut self) -> bool {
        if self.win_px.2 == 0 {
            return false;
        }
        let (l, r) = unsafe { sample_luma(self.win_px, self.scale, self.win_w, self.notch_half) };
        let wash = 1.0 - self.cfg.opacity;
        // a little hysteresis, so a middling background does not flicker
        let pick = |cur: bool, lum: Option<f32>| match lum {
            Some(v) => {
                let v = v * wash;
                // (p616: dark from the same lightness up as on the glass below it: 0.58 before, so over a middling light
                // screen the bar's words were still white and hard to read)
                if cur {
                    v > 0.43
                } else {
                    v > 0.50
                }
            }
            None => cur,
        };
        let (nl, nr) = (pick(self.dark_l, l), pick(self.dark_r, r));
        let changed = nl != self.dark_l || nr != self.dark_r;
        self.dark_l = nl;
        self.dark_r = nr;
        changed
    }

    /// The pointer is over the bar's own strip of the screen, or over the panel that hangs from it.
    fn pointer_near(&self) -> bool {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return true;
        }
        let (x, y) = ((pt.x - self.win_px.0) as f32 / self.scale, (pt.y - self.win_px.1) as f32 / self.scale);
        if (self.open.is_some() || self.pan.is_some())
            && self.lay.panel.w > 0.0
            && self.lay.panel.expand(8.0).contains(x, y)
        {
            return true;
        }
        if !(0.0..=BAR_H + 4.0).contains(&y) || x < 0.0 || x > self.win_w {
            return false;
        }
        // over the notch counts as away: the notch is where the pointer goes
        (x - self.win_w * 0.5).abs() >= self.notch_half
    }

    /// While a panel is open it holds the keys it uses, and gives them back when it closes (or while a password is
    /// typed). The bar never takes the keyboard from the app in front, so they are hot keys for as long as that.
    fn hold_keys(&mut self) {
        // (p621: a gallery that is gone takes its search with it, and gives the keys back)
        if !matches!(self.open, Some(Panel::AddCtl | Panel::ClockEdit)) && gal_end() {
            self.pw_focus(false);
        }
        let typing = WIFI_PW.lock().map(|g| g.is_some()).unwrap_or(false) || gal_typing();
        let want = match self.open {
            Some(_) if typing => Keys::None,
            Some(p) if p.is_list() => Keys::List,
            Some(_) => Keys::Esc,
            None => Keys::None,
        };
        if want == self.keys {
            return;
        }
        let count = |k: Keys| match k {
            Keys::None => 0,
            Keys::Esc => 1,
            Keys::List => KEYS.len(),
        };
        let (had, has) = (count(self.keys), count(want));
        for (i, vk) in KEYS.iter().enumerate() {
            let id = KEY_ID + i as i32;
            unsafe {
                if i < had && i >= has {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                } else if i >= had && i < has {
                    // (a key another program holds is simply left to it)
                    let _ = RegisterHotKey(Some(self.hwnd), id, HOT_KEY_MODIFIERS(0), vk.0 as u32);
                }
            }
        }
        self.keys = want;
    }

    /// A key while a panel is open.
    fn key(&mut self, vk: VIRTUAL_KEY) {
        let Some(pn) = self.open else { return };
        if vk == VK_ESCAPE {
            // (a control's size menu goes first)
            if SIZE_MENU.lock().ok().and_then(|mut g| g.take()).is_none() {
                self.open_panel(None);
            }
            return;
        }
        if !pn.is_list() {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            self.by_key = Some((pt.x, pt.y));
        }
        match vk {
            VK_LEFT | VK_RIGHT if pn.is_menu() => {
                // the next menu along the bar, round the ends (the Control Center and the clock are no lists)
                let mut bars: Vec<(f32, Panel)> = self
                    .lay
                    .items
                    .iter()
                    .filter_map(|(r, b)| Self::panel_of(*b).filter(|p| p.is_menu()).map(|p| (r.x, p)))
                    .collect();
                bars.sort_by(|a, b| a.0.total_cmp(&b.0));
                if let Some(i) = bars.iter().position(|(_, p)| p.bar() == pn.bar()) {
                    let n = bars.len();
                    let j = if vk == VK_RIGHT { (i + 1) % n } else { (i + n - 1) % n };
                    self.open_panel(Some(bars[j].1));
                }
            }
            VK_LEFT if !matches!((pn, self.hot), (Panel::Ctl(_), Some(Hit::Row(k))) if page_beside(k)) => {
                self.open_panel(Some(Panel::Control))
            }
            VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END => {
                let rows: Vec<usize> =
                    self.items(pn).iter().enumerate().filter(|(_, m)| !m.dim && !m.sep).map(|(k, _)| k).collect();
                let now = match self.hot {
                    Some(Hit::Row(k)) => Some(k),
                    _ => None,
                };
                // (p611: on a control's page the keys go where they point: buttons lie beside each other there)
                let to = match (pn, now, vk) {
                    (Panel::Ctl(_), Some(k), VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT) => {
                        PAGE.with(|g| g.borrow().toward(&rows, k, vk)).or(now)
                    }
                    (_, _, VK_LEFT | VK_RIGHT) => now,
                    _ => next_row(&rows, now, vk),
                };
                if let Some(k) = to {
                    self.hot = Some(Hit::Row(k));
                    if now != Some(k) {
                        self.armed = None;
                    }
                    self.reveal_row(k);
                }
            }
            VK_RETURN | VK_SPACE => {
                if let Some(Hit::Row(k)) = self.hot {
                    self.activate_row(k);
                }
            }
            _ => {}
        }
    }

    /// A row of a list too long for the screen comes into view.
    fn reveal_row(&mut self, k: usize) {
        let Some(pn) = self.open.filter(|k| k.is_dropdown()) else { return };
        let items = self.items(pn);
        let Some(row) = items.get(k) else { return };
        if matches!(pn, Panel::Ctl(_)) {
            let Some((a, b, full, room)) = PAGE.with(|g| g.borrow().row(k)) else { return };
            if let Ok(mut g) = MENU_SCROLL.lock() {
                g.0.fit(full, room);
                g.0.reveal(a, b, room);
                g.1 = Some(Instant::now());
            }
            self.start_anim();
            return;
        }
        let above: f32 = items[..k].iter().map(item_h).sum();
        let full = 2.0 * PANEL_PAD + items.iter().map(item_h).sum::<f32>();
        let room = menu_room(PANEL_TOP);
        if let Ok(mut g) = MENU_SCROLL.lock() {
            g.0.fit(full, room);
            g.0.reveal(PANEL_PAD + above, PANEL_PAD + above + item_h(row), full.min(room));
            g.1 = Some(Instant::now());
        }
        self.start_anim();
    }

    /// The highlight goes when the pointer leaves the list (never the one the keys put there).
    fn unhover(&mut self) -> bool {
        self.open.is_some() && self.by_key.is_none() && self.drag.is_none() && self.hot.take().is_some() && {
            self.armed = None;
            true
        }
    }

    /// Do what a row or a status item asks for.
    fn perform(&mut self, act: &Act) {
        let target = HWND(self.target as *mut _);
        match act {
            Act::None => {}
            Act::Run(c) => {
                if c == "dn:mixer" {
                    // (the app's own floating mixer, not Windows')
                    crate::toasts::open_mixer();
                } else if c.contains(' ') {
                    crate::sys::shell_run(c);
                } else {
                    crate::sys::shell_open(c);
                }
            }
            Act::Keys { ctrl, shift, alt, vk } => send_keys(*ctrl, *shift, *alt, false, *vk),
            Act::WinKey(vk) => send_keys(false, false, false, true, *vk),
            Act::Minimize => unsafe {
                crate::genie::look(target.0 as isize);
                let _ = PostMessageW(Some(target), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
            },
            Act::Zoom => unsafe {
                let cmd = if IsZoomed(target).as_bool() { SC_RESTORE } else { SC_MAXIMIZE };
                let _ = PostMessageW(Some(target), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
            },
            Act::Close => crate::closing::close_front(self.target),
            Act::QuitApp => crate::closing::quit_front(self.target),
            Act::Exit => self.cmds.push(BarCmd::Quit),
            Act::Radio(wifi) => self.toggle_radio(*wifi),
            Act::App(path) => focus_or_launch(path),
            Act::Chord { ctrl, shift, alt, win, vk } => send_keys(*ctrl, *shift, *alt, *win, *vk),
            Act::Back => self.open_panel(Some(Panel::Control)),
            Act::Dark(d) => self.set_dark(*d),
            Act::Level(vol, pct) => {
                let f = *pct as f32 / 100.0;
                if *vol {
                    self.volume = f;
                    self.cmds.push(BarCmd::Volume(f));
                } else {
                    self.brightness = f;
                    self.cmds.push(BarCmd::Brightness(*pct));
                }
            }
            Act::Timer(secs) => {
                if let Ok(mut g) = TIMER.lock() {
                    *g = if *secs == 0 {
                        None
                    } else {
                        Some((Instant::now() + Duration::from_secs(*secs as u64), *secs))
                    };
                }
            }
            Act::Power(k) => {
                self.power = *k;
                let guid = match *k {
                    1 => "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c",
                    2 => "a1841308-3541-4fab-bc81-f71556f20b4a",
                    _ => "381b4222-f694-41f0-9685-ff5bb260df2e",
                };
                let _ = std::thread::Builder::new().name("bar-power".into()).spawn(move || {
                    let _ = hidden_out("powercfg", &["/setactive", guid]);
                });
            }
            Act::Stopwatch(k) => stopwatch_act(*k),
            Act::DisplayOff => unsafe {
                // everything on the desktop gets the "monitor off" request (2 = off)
                let _ = PostMessageW(Some(HWND(0xFFFF as *mut _)), WM_SYSCOMMAND, WPARAM(0xF170), LPARAM(2));
            },
            Act::About => self.open_panel(Some(Panel::About)),
            Act::Join(name) => self.wifi_to(Some(name.clone())),
            Act::Leave => self.wifi_to(None),
            Act::Quit(path) => crate::closing::stop_program(path, false),
            Act::Restart(path) => crate::closing::stop_program(path, true),
        }
    }

    /// After the rows of the open list changed: its glass is made again to fit.
    fn rows_changed(&mut self) {
        if let Some(pn) = self.open.filter(|k| k.is_dropdown()) {
            if self.cfg.glass_menus && self.items(pn).len() != self.menu_rows {
                self.relayout();
            }
        }
    }

    /// A network that is not saved yet: an open one is joined at once; a work or school one (it needs a user name
    /// too) opens Windows' Wi-Fi page; any other asks for its password right in the list.
    fn wifi_new(&mut self, name: String) {
        match net_auth(&name).0 {
            "open" => self.wifi_join_new(name, String::new()),
            "enterprise" => {
                self.open_panel(None);
                self.perform(&run("ms-settings:network-wifi"));
            }
            _ => {
                if let Ok(mut g) = WIFI_PW.lock() {
                    *g = Some((name, String::new(), String::new()));
                }
                self.rows_changed();
                self.pw_focus(true);
                // (the field may open below the edge of a long list)
                let pn = self.open.unwrap_or(Panel::Wifi);
                if let Some(k) = self.items(pn).iter().position(|m| m.style == 6) {
                    self.reveal_row(k + 1);
                }
            }
        }
    }

    /// While a password is typed the bar takes the keyboard (it never does otherwise); after, it gives it back.
    fn pw_focus(&mut self, on: bool) {
        self.hold_keys();
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let na = WS_EX_NOACTIVATE.0 as isize;
            if !on {
                if ex & na == 0 {
                    let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex | na);
                }
                return;
            }
            let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex & !na);
            if !SetForegroundWindow(self.hwnd).as_bool() || GetForegroundWindow() != self.hwnd {
                // Windows lets only the app used last come to the front: a tap of Alt counts as that
                let tap = [key_input(VK_MENU.0, false), key_input(VK_MENU.0, true)];
                SendInput(&tap, size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(self.hwnd);
            }
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// Stop typing a password (Cancel, Esc, or the list closing).
    fn pw_cancel(&mut self) {
        if let Ok(mut g) = WIFI_PW.lock() {
            *g = None;
        }
        self.pw_focus(false);
        self.rows_changed();
    }

    /// Join with the password typed (Join or Enter).
    fn pw_join(&mut self) {
        let Some((name, pw, _)) = WIFI_PW.lock().ok().and_then(|g| g.clone()) else { return };
        let short = if net_auth(&name).0 == "wep" { pw.chars().count() < 5 } else { pw.chars().count() < 8 };
        if let Ok(mut g) = WIFI_PW.lock() {
            if let Some(p) = g.as_mut() {
                p.2 = if short { "The password is too short".into() } else { JOINING.into() };
            }
        }
        self.rows_changed();
        if !short {
            self.wifi_join_new(name, pw);
        }
    }

    /// Save a profile for a new network and join it, on a worker thread; a wrong password asks again.
    fn wifi_join_new(&mut self, name: String, pw: String) {
        let h = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("bar-wifi-join".into()).spawn(move || {
            let ok = join_new_network(&name, &pw);
            if let Ok(mut g) = WIFI_PW.lock() {
                if ok {
                    *g = None;
                } else if let Some(p) = g.as_mut().filter(|p| p.0 == name) {
                    p.1.clear();
                    p.2 = "Couldn't join. Check the password".into();
                }
            }
            read_nets();
            let now = read_ssid();
            if let Ok(mut g) = SSID.lock() {
                *g = now;
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_DATA, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Join a saved Wi-Fi network (Some) or leave the current one (None), on a worker thread.
    fn wifi_to(&mut self, name: Option<String>) {
        if let Ok(mut g) = SSID.lock() {
            *g = name.clone().unwrap_or_default();
        }
        let h = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("bar-wifi".into()).spawn(move || {
            match &name {
                Some(n) => {
                    let _ = hidden_out("netsh", &["wlan", "connect", &format!("name={n}")]);
                    std::thread::sleep(Duration::from_millis(2200));
                }
                None => {
                    let _ = hidden_out("netsh", &["wlan", "disconnect"]);
                    std::thread::sleep(Duration::from_millis(900));
                }
            }
            let now = read_ssid();
            if let Ok(mut g) = SSID.lock() {
                *g = now;
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_DATA, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Switch Wi-Fi or Bluetooth on or off (on a worker thread: Windows takes a moment).
    fn toggle_radio(&mut self, wifi: bool) {
        let (kind, cell) = if wifi { (RadioKind::WiFi, &WIFI_ON) } else { (RadioKind::Bluetooth, &BT_ON) };
        let on = cell.load(Ordering::Relaxed) != 1;
        cell.store(on as i8, Ordering::Relaxed);
        let h = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("bar-radio".into()).spawn(move || {
            let _ = crate::sys::radio::set_on(kind, on);
            if wifi && on {
                // the networks take a moment to show up
                std::thread::sleep(Duration::from_millis(2500));
                read_nets();
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_DATA, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// A click on something inside a panel.
    fn activate(&mut self, h: Hit) {
        // any click puts the size menu away (a pick in it first sets the size)
        let size_menu = SIZE_MENU.lock().ok().and_then(|mut g| g.take());
        // p566: any other click takes back the first click on Reset Control Center
        if h != Hit::ResetC {
            RESET_ARMED.store(false, Ordering::Relaxed);
        }
        match h {
            Hit::SizePick(n) => {
                let sz = [Sz::S, Sz::M, Sz::L][n.min(2)];
                if let Some(i) = size_menu {
                    self.size_ctl(i, sz);
                }
            }
            Hit::GalKind(k) => {
                if k >= 100 {
                    WGAL_KIND.store(k - 100, Ordering::Relaxed);
                } else {
                    GAL_KIND.store(k, Ordering::Relaxed);
                }
                gal_top();
                if gal_end() {
                    self.pw_focus(false);
                }
            }
            Hit::GalFind => {
                if let Ok(mut g) = GAL_FIND.lock() {
                    g.0 = true;
                }
                crate::ui::caret_restart(FIND_ID);
                self.pw_focus(true);
            }
            Hit::Seek => {}
            Hit::Wifi => self.toggle_radio(true),
            Hit::Bluetooth => self.toggle_radio(false),
            Hit::Mute => send_keys(false, false, false, false, 0xAD),
            Hit::Prev => send_keys(false, false, false, false, 0xB1),
            Hit::Play => {
                send_keys(false, false, false, false, 0xB3);
                // (the big player shows the change at once; where the song is stays right)
                if let (Ok(mut m), Ok(mut t)) = (MEDIA.lock(), MEDIA_TL.lock()) {
                    if m.2 {
                        if let Some(at) = t.2 {
                            t.0 = (t.0 + at.elapsed().as_secs_f32()).min(t.1.max(t.0));
                        }
                    }
                    t.2 = Some(Instant::now());
                    m.2 = !m.2;
                }
            }
            Hit::CcBack => self.open_panel(Some(Panel::Control)),
            Hit::Next => send_keys(false, false, false, false, 0xB0),
            Hit::Dark => {
                let dark = DARK_ON.load(Ordering::Relaxed) != 1;
                self.set_dark(dark);
            }
            Hit::Tile(i) => {
                if self.cedit {
                    self.cycle_ctl(i);
                } else {
                    self.primary(i);
                }
            }
            Hit::Remove(i) => {
                GAL_FULL.store(false, Ordering::Relaxed);
                if i < self.ctls.len() {
                    // (p622: the others stay where they are, and its place is free)
                    let at = ctl_spots(&self.ctls);
                    let (c, _) = self.ctls.remove(i);
                    let stay = at.into_iter().enumerate().filter(|(k, _)| *k != i).map(|(_, s)| s).collect();
                    let v = self.ctls.clone();
                    self.place_ctls(v, stay, None);
                    glide_drop(c);
                }
            }
            Hit::EditControls => {
                self.cedit = true;
                // (macOS 26: the gallery opens beside it at once)
                if cc26() {
                    self.go_to(Panel::AddCtl, false);
                }
                self.relayout();
            }
            Hit::DoneC => {
                if self.open == Some(Panel::AddCtl) && cc26() {
                    // (macOS 26: Done in the gallery ends editing)
                    self.cedit = false;
                    self.go_to(Panel::Control, false);
                } else if self.open == Some(Panel::AddCtl) {
                    // (the gallery's Done: back to the Control Center, still editing)
                    self.go_to(Panel::Control, false);
                } else {
                    self.cedit = false;
                    self.relayout();
                }
            }
            Hit::AddCtl => self.go_to(Panel::AddCtl, false),
            // p566: Reset Control Center (the second click does it): the standard controls in their standard sizes
            Hit::ResetC => {
                if RESET_ARMED.swap(false, Ordering::Relaxed) {
                    if let Ok(mut g) = CELLS.lock() {
                        g.clear();
                    }
                    self.place_ctls(default_ctls(), Vec::new(), None);
                } else {
                    RESET_ARMED.store(true, Ordering::Relaxed);
                }
            }
            Hit::WTile(i) => self.cycle_wid(i),
            Hit::WRemove(i) => {
                if i < self.wids.len() {
                    self.wids.remove(i);
                    self.save_layout();
                    self.relayout();
                }
            }
            Hit::EditWidgets => {
                self.wedit = true;
                self.relayout();
            }
            Hit::DoneW => {
                self.wedit = false;
                self.relayout();
            }
            Hit::AddWid => self.go_to(Panel::ClockEdit, false),
            Hit::Focus(_) | Hit::FocusSettings => {
                self.open_panel(None);
                crate::sys::shell_open("ms-settings:quietmomentshome");
            }
            Hit::Gear => {
                self.open_panel(None);
                crate::sys::shell_open("ms-settings:notifications");
            }
            Hit::Display | Hit::Sound | Hit::Row(_) | Hit::Grip(_) => {}
        }
    }

    fn slider_value(&self, track: Rect, x: f32, y: f32) -> f32 {
        if track.h > track.w * 1.5 {
            // the tall iOS slider: from the bottom up
            ((track.bottom() - y) / track.h.max(1.0)).clamp(0.0, 1.0)
        } else {
            ((x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0)
        }
    }

    pub fn handle(&mut self, gfx: &Gfx, fs_hidden: bool, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCHITTEST => {
                // the middle of the bar belongs to the notch
                let sx = (lp.0 & 0xFFFF) as u16 as i16 as i32;
                let x = (sx - self.win_px.0) as f32 / self.scale;
                if self.open.is_none() && (x - self.win_w * 0.5).abs() < self.notch_half {
                    return Some(LRESULT(-1));
                }
                None
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_CHAR if WIFI_PW.lock().map(|g| g.is_some()).unwrap_or(false) => {
                let ch = wp.0 as u32;
                let paste = if ch == 0x16 { crate::sys::clip::get_text(self.hwnd) } else { None };
                // Backspace takes a letter off; Ctrl+V pastes; anything else that prints is added (63 at most)
                let back = ch == 0x08;
                let add: String = match ch {
                    0x16 => paste.unwrap_or_default(),
                    c if c >= 0x20 => char::from_u32(c).map(String::from).unwrap_or_default(),
                    _ => String::new(),
                };
                let mut changed = false;
                if let Ok(mut g) = WIFI_PW.lock() {
                    if let Some(p) = g.as_mut() {
                        if back {
                            changed = p.1.pop().is_some();
                        }
                        for c in add.chars().filter(|c| !c.is_control()) {
                            if p.1.chars().count() < 63 {
                                p.1.push(c);
                                changed = true;
                            }
                        }
                        if changed {
                            p.2.clear();
                        }
                    }
                }
                if changed {
                    self.rows_changed();
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            // p621: a gallery's search field
            WM_CHAR if gal_typing() => {
                let ch = wp.0 as u32;
                if let Ok(mut g) = GAL_FIND.lock() {
                    match char::from_u32(ch) {
                        Some('\u{8}') => {
                            g.1.pop();
                        }
                        Some(c) if !c.is_control() && g.1.chars().count() < 32 => g.1.push(c),
                        _ => {}
                    }
                }
                gal_top();
                crate::ui::caret_restart(FIND_ID);
                self.redraw(gfx);
                Some(LRESULT(0))
            }
            WM_KEYDOWN if gal_typing() => {
                if wp.0 as u16 != VK_ESCAPE.0 {
                    return None;
                }
                // (Esc takes the words away first, then the keys go back)
                let words = GAL_FIND.lock().is_ok_and(|mut g| !std::mem::take(&mut g.1).is_empty());
                if !words && gal_end() {
                    self.pw_focus(false);
                }
                gal_top();
                self.redraw(gfx);
                Some(LRESULT(0))
            }
            WM_KEYDOWN if WIFI_PW.lock().map(|g| g.is_some()).unwrap_or(false) => {
                let vk = wp.0 as u16;
                if vk == VK_RETURN.0 {
                    self.pw_join();
                } else if vk == VK_ESCAPE.0 {
                    self.pw_cancel();
                } else {
                    return None;
                }
                self.redraw(gfx);
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                let i = wp.0 as i32 - KEY_ID;
                if let Some(vk) = KEYS.get(i.max(0) as usize).filter(|_| i >= 0) {
                    self.key(*vk);
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_FRONT => {
                if self.shown && self.keep_top {
                    self.raise();
                }
                // (p612: out of sight the app in front does not matter; it is read as the bar comes back)
                if self.unseen() {
                    self.asleep = true;
                } else if self.refresh() {
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_DATA => {
                if WIFI_PW.lock().map(|g| g.is_none()).unwrap_or(true) && !gal_typing() {
                    self.pw_focus(false);
                }
                // pictures for the tray list (loaded here: the icon helper belongs to this thread)
                let list = TRAY.lock().map(|g| g.clone()).unwrap_or_default();
                if list.len() != self.tray.len() || list.iter().zip(&self.tray).any(|(a, b)| a.1 != b.1) {
                    self.tray = list
                        .into_iter()
                        .map(|(n, p)| {
                            let img = crate::dock::icon_for_path(&tray_path(&p), &n);
                            (n, p, img)
                        })
                        .collect();
                }
                // a list that grew or shrank (networks found, facts read) needs its glass edges made again
                if self.cfg.glass_menus {
                    if let Some(pn) = self.open.filter(|k| k.is_dropdown()) {
                        if self.items(pn).len() != self.menu_rows {
                            self.relayout();
                        }
                    }
                }
                self.redraw(gfx);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                // (the wheel or the trackpad over the volume or brightness pop-up steps its level)
                let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                let sx = (lp.0 & 0xFFFF) as u16 as i16 as i32;
                let sy = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let (x, y) = ((sx - self.win_px.0) as f32 / self.scale, (sy - self.win_px.1) as f32 / self.scale);
                if crate::toasts::wheel(x, y, delta) {
                    self.take_toast_cmds();
                    self.start_anim();
                    return Some(LRESULT(0));
                }
                // a list longer than the screen scrolls
                if self.open.is_some_and(Panel::is_dropdown)
                    && self.lay.panel.contains(x, y)
                    && MENU_SCROLL.lock().is_ok_and(|mut g| {
                        g.1 = Some(Instant::now());
                        g.0.wheel(delta / 120.0, 2.0 * ROW_H)
                    })
                {
                    self.by_key = None;
                    self.start_anim();
                    return Some(LRESULT(0));
                }
                None
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.point(lp);
                // p552: the pointer on the menu bar's icons: the live glass gets ready, so a panel opens with its glass
                if matches!(self.bar_at(x, y), Some(Bar::Side(_))) {
                    crate::glasscap::warm(&self.host.compositor);
                }
                // (a slider of the pop-ups being dragged follows; over the pop-ups their knobs show)
                if crate::toasts::drag_to(x, y) {
                    self.take_toast_cmds();
                    self.start_anim();
                    return Some(LRESULT(0));
                }
                if crate::toasts::active() && crate::toasts::zone(self.win_w).contains(x, y) {
                    self.start_anim();
                }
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
                // a hidden bar comes back when the pointer rests on the top edge for a moment (so that
                // passing over it to a window's close button does nothing)
                if self.hide_to > 0.5 && self.reveal.is_none() {
                    self.reveal = Some(Instant::now());
                    // (p612: the load is measured from here to when the bar is there)
                    if self.asleep {
                        let _ = read_load(&mut self.cpu_prev);
                    }
                    unsafe {
                        SetTimer(Some(self.hwnd), T_REVEAL, 50, None);
                    }
                }
                if self.pointer_near() {
                    self.away = None;
                }
                // (p622: the edit mode: a control under the pointer, or its corner)
                if self.edit_drag(x, y) {
                    self.edit_cursor();
                    return Some(LRESULT(0));
                }
                if let Some((h, track)) = self.drag {
                    let v = self.slider_value(track, x, y);
                    self.drag_value = v;
                    if h == Hit::Sound && (v - self.volume).abs() > 0.002 {
                        self.volume = v;
                        self.cmds.push(BarCmd::Volume(v));
                    }
                    // (drawn at the screen's pace while it is dragged, never once per mouse move, so it never falls behind)
                    self.start_anim();
                    return Some(LRESULT(0));
                }
                // (Windows also sends this when the pointer has not moved: then the keys keep the highlight)
                if let Some(at) = self.by_key {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt) }.is_ok() && (pt.x, pt.y) == at {
                        return Some(LRESULT(0));
                    }
                    self.by_key = None;
                }
                if let Some(cur) = self.open {
                    let mut redraw = false;
                    // moving along the bar opens the next panel
                    if y <= BAR_H + 1.0 {
                        if let Some(pn) = self.bar_at(x, y).and_then(Self::panel_of) {
                            if pn.bar() != cur.bar() {
                                self.open_panel(Some(pn));
                                redraw = true;
                            }
                        }
                    }
                    let hot = self.hit_at(x, y).filter(|h| match h {
                        Hit::Row(k) => self.row_enabled(*k),
                        _ => true,
                    });
                    if hot != self.hot {
                        self.hot = hot;
                        self.armed = None;
                        redraw = true;
                    }
                    self.edit_cursor();
                    if redraw {
                        self.redraw(gfx);
                    }
                }
                Some(LRESULT(0))
            }
            MOUSELEAVE => {
                self.tracking = false;
                if self.unhover() {
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                if self.asleep {
                    self.catch_up();
                    self.stale = true;
                }
                // (not drawn while it was out of sight: its items are found where they are now)
                if self.stale {
                    self.draw(gfx);
                }
                let (x, y) = self.point(lp);
                if let Ok(mut g) = PRESS_AT.lock() {
                    *g = Some((x, y, std::time::Instant::now()));
                }
                PRESS_DOWN.store(true, Ordering::Relaxed);
                self.by_key = None;
                if self.open.is_none() && crate::toasts::click(x, y) {
                    self.take_toast_cmds();
                    // (a slider being dragged keeps the mouse, even off the pop-up)
                    if crate::toasts::dragging() {
                        unsafe {
                            let _ = SetCapture(self.hwnd);
                        }
                    }
                    return Some(LRESULT(0));
                }
                if self.bar_at(x, y) == Some(Bar::Side(Side::Siri)) {
                    self.open_panel(None);
                    if let Some((r, _)) = self.lay.items.iter().find(|(_, b)| *b == Bar::Side(Side::Siri)) {
                        let mut wr = windows::Win32::Foundation::RECT::default();
                        unsafe {
                            let _ = GetWindowRect(self.hwnd, &mut wr);
                        }
                        self.cmds.push(BarCmd::Siri(
                            wr.left + (r.cx() * self.scale) as i32,
                            wr.top + (BAR_H * self.scale) as i32,
                        ));
                    }
                    self.redraw(gfx);
                    return Some(LRESULT(0));
                }
                if self.open.is_some() {
                    if let Some(h) = self.hit_at(x, y) {
                        self.pressed = Some(h);
                        self.slide = matches!(h, Hit::Row(_)) && self.open.is_some_and(Panel::is_list);
                        if let Hit::Grip(i) = h {
                            let at = ctl_spots(&self.ctls).get(i).copied().flatten();
                            if let (Some(&(c, sz)), Some(cell), Ok(mut g)) = (self.ctls.get(i), at, SIZING.lock()) {
                                let (w, h) = ctl_dims(c, sz);
                                let r = cc_rect(self.win_w - 380.0, cell.0, cell.1, w, h);
                                *g = Some((c, cell, (r.right() - x, r.bottom() - y)));
                            }
                        }
                        if self.open == Some(Panel::Control) {
                            self.redraw(gfx);
                        }
                        if matches!(h, Hit::Display | Hit::Sound | Hit::Seek) {
                            if let Some((track, _)) = self.lay.tracks.iter().find(|(_, t)| *t == h).copied() {
                                self.drag = Some((h, track));
                                self.drag_value = self.slider_value(track, x, y);
                                if h == Hit::Sound {
                                    self.volume = self.drag_value;
                                    self.cmds.push(BarCmd::Volume(self.drag_value));
                                }
                                self.redraw(gfx);
                            }
                        }
                        return Some(LRESULT(0));
                    }
                    if self.in_panel(x, y) {
                        return Some(LRESULT(0));
                    }
                    match self.bar_at(x, y) {
                        Some(b) => match Self::panel_of(b) {
                            // a second click on the open item closes it
                            Some(pn) if Some(pn.bar()) != self.open.map(|k| k.bar()) => {
                                self.open_panel(Some(pn));
                                self.slide = true;
                            }
                            _ => self.open_panel(None),
                        },
                        None => self.open_panel(None),
                    }
                } else if let Some(b) = self.bar_at(x, y) {
                    match Self::panel_of(b) {
                        Some(pn) => {
                            self.open_panel(Some(pn));
                            self.slide = true;
                        }
                        None => match b {
                            Bar::Side(Side::Input) => send_keys(false, false, false, true, 0x20),
                            _ => {}
                        },
                    }
                }
                self.redraw(gfx);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = self.point(lp);
                PRESS_DOWN.store(false, Ordering::Relaxed);
                // (p622: a control that was held goes into its place)
                if self.edit_drop() {
                    self.pressed = None;
                    self.hot = self.hit_at(x, y);
                    self.edit_cursor();
                    self.redraw(gfx);
                    return Some(LRESULT(0));
                }
                let was_drag = crate::toasts::dragging();
                crate::toasts::release();
                self.take_toast_cmds();
                if was_drag && self.open.is_none() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                let down = self.pressed.take();
                if let Some((h, _)) = self.drag.take() {
                    if h == Hit::Seek {
                        // the song goes to where the time line was let go (and the player shows it there at once)
                        let dur = MEDIA_TL.lock().map(|g| g.1).unwrap_or(0.0);
                        let at = self.drag_value * dur;
                        if let Ok(mut g) = MEDIA_TL.lock() {
                            *g = (at, dur, Some(Instant::now()));
                        }
                        seek_to(at);
                    }
                    if h == Hit::Display {
                        self.brightness = self.drag_value;
                        self.cmds.push(BarCmd::Brightness((self.drag_value * 100.0).round() as u8));
                    }
                    self.redraw(gfx);
                    return Some(LRESULT(0));
                }
                // press, slide and let go, as on a Mac: whatever row the button is let go over is picked, whether it went
                // down on the title or on another row; let go away from the menu, it closes
                let slid = std::mem::take(&mut self.slide);
                if slid && self.open.is_some_and(Panel::is_list) {
                    match self.hit_at(x, y) {
                        Some(Hit::Row(k)) => self.activate_row(k),
                        _ if y > BAR_H + 1.0 && !self.lay.panel.expand(10.0).contains(x, y) => self.open_panel(None),
                        _ => {}
                    }
                    self.redraw(gfx);
                    return Some(LRESULT(0));
                }
                if let (Some(h), Some(_)) = (down, self.open) {
                    let up = self.hit_at(x, y);
                    if up == Some(h) {
                        match h {
                            Hit::Row(k) => self.activate_row(k),
                            _ => self.activate(h),
                        }
                        self.redraw(gfx);
                    } else if let (Hit::WTile(a), Some(Hit::WTile(b))) = (h, up) {
                        self.move_wid(a, b);
                        self.redraw(gfx);
                    }
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP => {
                // a right click on a control shows its menu
                let (x, y) = self.point(lp);
                if self.open == Some(Panel::Tray) {
                    // a right click on a tray program shows its own menu (rows 0 and 1 are the title and a line)
                    if let Some(Hit::Row(k)) = self.hit_at(x, y) {
                        if k >= 2 && k - 2 < self.tray.len() {
                            self.tray_sel = k - 2;
                            self.open_panel(Some(Panel::TrayMenu));
                            self.redraw(gfx);
                        }
                    }
                } else if self.open.is_some() && !self.cedit && !self.wedit {
                    if let Some(c) = self.hit_at(x, y).and_then(|h| self.ctl_of_hit(h)) {
                        // in the Control Center a right click offers the control's sizes (as macOS 27 does); its menu is a
                        // left click away
                        let i = self.ctls.iter().position(|(k, _)| *k == c);
                        if self.open == Some(Panel::Control) && i.is_some() && ctl_sizes(c).len() > 1 {
                            if let Ok(mut g) = SIZE_MENU.lock() {
                                *g = i;
                            }
                        } else {
                            self.open_ctl_menu(c);
                        }
                        self.redraw(gfx);
                    }
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONDOWN => Some(LRESULT(0)),
            // p609: what is behind the glass turned light or dark: its words turn with it
            crate::glasscap::WM_INK => {
                if self.open.is_some() || self.pan.is_some() || crate::toasts::active() {
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            x if x == crate::toasts::WM_TOAST => {
                self.redraw(gfx);
                Some(LRESULT(0))
            }
            WM_FRAME => {
                // p562: the next frame is asked for only once this one is done, so between frames the app is idle for a
                // moment: Windows puts the glass's changes on the screen then (and runs the app's timers). Asked for at
                // once, a frame that took longer than the screen's refresh left the app never idle during an animation,
                // and the glass stood still until it ended.
                if self.anim_on {
                    self.step(gfx);
                }
                crate::pacer::drawn(self.hwnd);
                Some(LRESULT(0))
            }
            WM_RIMS => {
                self.rim_take();
                Some(LRESULT(0))
            }
            WM_BLUR => {
                self.blur_take(gfx);
                Some(LRESULT(0))
            }
            WM_PROCS => {
                if matches!(self.open, Some(Panel::Cpu | Panel::Ram)) {
                    self.take_procs();
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_REVEAL => {
                let mut pt = POINT::default();
                let (wx, wy, ww, _) = self.win_px;
                let at_edge = unsafe { GetCursorPos(&mut pt) }.is_ok()
                    && pt.x >= wx
                    && pt.x < wx + ww
                    && pt.y >= wy
                    && pt.y <= wy + if self.cfg.auto_hide { STRIP_PX as i32 + 2 } else { (BAR_H * self.scale) as i32 };
                if self.hide_to <= 0.5 || !at_edge {
                    self.reveal = None;
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_REVEAL);
                    }
                } else if self
                    .reveal
                    .is_some_and(|t| t.elapsed().as_secs_f32() >= if self.cfg.auto_hide { REVEAL_SECS } else { 0.12 })
                {
                    self.reveal = None;
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_REVEAL);
                    }
                    self.hide_to = 0.0;
                    self.region = None;
                    self.set_region();
                    self.start_anim();
                    self.start_poll();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_CARET => {
                // (one shot: drawing sets the next one, only while a password is typed)
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_CARET);
                }
                if gal_typing()
                    || matches!(self.pan, Some(Panel::Wifi | Panel::Ctl(Ctl::Wifi)))
                        && WIFI_PW.lock().map(|g| g.is_some()).unwrap_or(false)
                {
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_POLL => {
                if let Some(at) = self.by_key {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt) }.is_ok() && (pt.x, pt.y) != at {
                        self.by_key = None;
                    }
                }
                // a click elsewhere closes the panel at once (the bar's window sees those near it itself, not the ones
                // further down the screen)
                if self.open.is_some()
                    && !self.slide
                    && self.pressed.is_none()
                    && self.drag.is_none()
                    && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0
                    && !self.pointer_near()
                {
                    self.open_panel(None);
                    self.redraw(gfx);
                }
                if self.hide_to > 0.5 {
                    self.stop_poll();
                } else if self.by_key.is_some() || self.drag.is_some() || self.pointer_near() {
                    self.away = None;
                } else {
                    let since = *self.away.get_or_insert_with(Instant::now);
                    if since.elapsed().as_secs_f32() >= AWAY_SECS {
                        // away from the bar and its panel: close the panel and slide the bar away together
                        if self.open.is_some() {
                            self.open_panel(None);
                        }
                        self.stop_poll();
                        self.hide_to = 1.0;
                        self.region = None;
                        self.set_region();
                        self.start_anim();
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_SAMPLE => {
                // p612: only while the bar can be seen (`catch_up` starts it again)
                if self.unseen() {
                    self.watch(false);
                    return Some(LRESULT(0));
                }
                if self.shown && !self.anim_on && self.hide_t < 0.5 && self.sample_ink() {
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_TICK => {
                crate::roundscreen::raise();
                self.ticks = self.ticks.wrapping_add(1);
                // p612: out of sight nothing is read for the bar: it catches up as it comes back. (Only how fast the battery
                // goes is still followed, now and then.)
                let unseen = self.unseen();
                if unseen {
                    self.asleep = true;
                    if let Some((p, ac)) = (self.ticks % 15 == 0).then(battery).flatten() {
                        track_batt(p, ac);
                    }
                } else {
                    self.watch(true);
                }
                // (every minute: each look starts a worker)
                if self.ticks % 60 == 0 && !self.anim_on && !unseen {
                    self.radio_at = Instant::now();
                    self.probe(P_RADIO);
                }
                // (nothing is read from the system while the bar moves: it could stall a frame)
                let reads = !self.anim_on && !unseen;
                let changed = reads && self.refresh();
                let load_changed = reads && self.ticks % 2 == 0 && self.read_loads();
                if self.shown && self.keep_top {
                    self.raise();
                }
                if fs_hidden == self.shown {
                    self.shown = !fs_hidden;
                    // (a panel does not stay open out of sight: it would go on holding its keys)
                    if fs_hidden && self.open.is_some() {
                        self.open_panel(None);
                    }
                    // (what changed while it was put away)
                    if self.shown && !self.hidden() && (self.stale || self.asleep) {
                        self.catch_up();
                        self.draw(gfx);
                    }
                    unsafe {
                        let _ = ShowWindow(self.hwnd, if fs_hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                    }
                }
                // the clock card shows the seconds; the timer counts down in the control center
                let timer = timer_tick();
                let timer_shown = timer && matches!(self.open, Some(Panel::Control | Panel::Ctl(Ctl::Timer)));
                if unseen && self.unseen() {
                    return Some(LRESULT(0));
                }
                // p566: the stopwatch shows its time running (once a second, only while it runs and shows)
                let timer_shown = timer_shown
                    || (stopwatch().1 && matches!(self.open, Some(Panel::Control | Panel::Ctl(Ctl::Stopwatch))));
                if changed || load_changed || timer_shown || self.open == Some(Panel::Clock) {
                    self.redraw(gfx);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    /// Whether a dropdown row answers the pointer (greyed rows and separators do not).
    fn row_enabled(&self, k: usize) -> bool {
        let Some(pn) = self.open else { return false };
        self.items(pn).get(k).is_some_and(|m| !m.dim && !m.sep)
    }

    fn activate_row(&mut self, k: usize) {
        let Some(pn) = self.open else { return };
        let items = self.items(pn);
        let Some(m) = items.get(k) else { return };
        if m.dim || m.sep {
            return;
        }
        if matches!(pn, Panel::AddCtl | Panel::ClockEdit) {
            self.gallery_pick(pn, k);
            return;
        }
        if m.confirm && self.armed != Some(k) {
            self.armed = Some(k);
            self.hot = Some(Hit::Row(k));
            return;
        }
        let act = m.act.clone();
        match act {
            Act::Run(ref c) if c.starts_with(WIFI_JOIN_CMD) => {
                let name = c[WIFI_JOIN_CMD.len()..].to_string();
                self.hot = None;
                self.wifi_new(name);
                return;
            }
            Act::Run(ref c) if c == WIFI_PW_CMD => {
                self.pw_focus(true);
                return;
            }
            Act::Run(ref c) if c == WIFI_GO_CMD => {
                self.pw_join();
                return;
            }
            Act::Run(ref c) if c == WIFI_STOP_CMD => {
                self.hot = None;
                self.pw_cancel();
                return;
            }
            Act::Run(ref c) if c == WIFI_MORE_CMD => {
                // (the row stays where it is, under the pointer, and keeps its highlight)
                let page = self.open == Some(Panel::Ctl(Ctl::Wifi));
                if page { &WIFI_LESS } else { &WIFI_MORE }.fetch_xor(true, Ordering::Relaxed);
                return;
            }
            Act::Back => {
                self.open_panel(Some(Panel::Control));
                return;
            }
            // these keep the panel open
            Act::About => {
                self.open_panel(Some(Panel::About));
                return;
            }
            Act::Radio(_)
            | Act::Dark(_)
            | Act::Level(..)
            | Act::Power(_)
            | Act::Timer(_)
            | Act::Stopwatch(_)
            | Act::Join(_)
            | Act::Leave => {
                if let Act::Radio(w) = &act {
                    radio_flip(*w);
                    self.start_anim();
                }
                self.perform(&act);
                return;
            }
            Act::Keys { vk, .. } if matches!(pn, Panel::Ctl(_)) && (0xAD..=0xB3).contains(&vk) => {
                self.perform(&act);
                return;
            }
            Act::None if matches!(pn, Panel::Cpu | Panel::Ram | Panel::About) => return,
            _ => {}
        }
        self.open_panel(None);
        // (the row picked keeps its highlight while the menu fades away)
        self.hot = Some(Hit::Row(k));
        PICKED.with(|c| c.set((pn.is_menu() && !STILL.load(Ordering::Relaxed)).then(|| (k, Instant::now()))));
        self.perform(&act);
    }

    /// The rows of a dropdown.
    fn items(&self, pn: Panel) -> Vec<It> {
        match pn {
            Panel::Menu(i) => {
                let names = menu_names(self.kind, &self.exe);
                let name = if i >= 2 { names.get(i - 2).copied().unwrap_or("") } else { "" };
                menu_items(i, name, &self.app_name, &self.user)
            }
            Panel::Wifi => {
                // the macOS 27 Wi-Fi menu: the switch, the known networks, the others behind a chevron, settings
                let on = WIFI_ON.load(Ordering::Relaxed) != 0;
                let ssid = SSID.lock().map(|s| s.clone()).unwrap_or_default();
                let more = if self.open == Some(Panel::Ctl(Ctl::Wifi)) {
                    !WIFI_LESS.load(Ordering::Relaxed)
                } else {
                    WIFI_MORE.load(Ordering::Relaxed)
                };
                let mut v = vec![It { style: 1, check: Some(on), ..it("Wi-Fi", "", Act::Radio(true)) }];
                if on {
                    let (read, nets) = NETS.lock().map(|g| g.clone()).unwrap_or_default();
                    let is_here = |n: &String| !ssid.is_empty() && *n == ssid;
                    let mut known: Vec<&(String, bool)> =
                        nets.iter().filter(|(n, saved)| *saved || is_here(n)).collect();
                    let others: Vec<&(String, bool)> =
                        nets.iter().filter(|(n, saved)| !*saved && !is_here(n)).collect();
                    // the network in use comes first
                    known.sort_by_key(|(n, _)| !is_here(n));
                    v.push(sep());
                    v.push(heading(if known.len() == 1 { "Known Network" } else { "Known Networks" }));
                    if !read {
                        v.push(info("Looking for networks\u{2026}"));
                    } else if known.is_empty() {
                        v.push(info("None nearby"));
                    }
                    for (name, _) in known.iter() {
                        let here = is_here(name);
                        let act = if here { Act::Leave } else { Act::Join(name.clone()) };
                        v.push(It { style: 3, check: Some(here), ..it(name, "lock", act) });
                    }
                    v.push(sep());
                    v.push(It { style: 4, check: Some(more), ..it("Other Networks", "", run(WIFI_MORE_CMD)) });
                    if more {
                        if read && others.is_empty() {
                            v.push(info("No other networks"));
                        }
                        let pw = WIFI_PW.lock().ok().and_then(|g| g.clone());
                        for (name, _) in others.iter() {
                            let lock = if net_auth(name).0 == "open" { "" } else { "lock" };
                            v.push(It {
                                style: 3,
                                check: Some(false),
                                ..it(name, lock, run(&format!("{WIFI_JOIN_CMD}{name}")))
                            });
                            // its password, typed right here (Enter joins, Esc cancels)
                            if let Some((_, typed, note)) = pw.as_ref().filter(|p| p.0.as_str() == name.as_str()) {
                                v.push(It { style: 6, ..it(typed, "", run(WIFI_PW_CMD)) });
                                if !note.is_empty() {
                                    v.push(if note == JOINING { info(note) } else { warn(note) });
                                }
                                v.push(it("Join", "", run(WIFI_GO_CMD)));
                                v.push(it("Cancel", "", run(WIFI_STOP_CMD)));
                            }
                        }
                    }
                }
                v.push(sep());
                v.push(it("Network Settings\u{2026}", "", run("ms-settings:network")));
                v.push(it("Wi-Fi Settings\u{2026}", "", run("ms-settings:network-wifi")));
                v
            }
            Panel::Bluetooth => {
                let on = BT_ON.load(Ordering::Relaxed) != 0;
                let mut v = vec![It { style: 1, check: Some(on), ..it("Bluetooth", "", Act::Radio(false)) }];
                if on {
                    // the devices: the connected ones first, in blue
                    let devs = crate::modules::bluetooth::DEVICES.lock().ok().and_then(|g| g.clone());
                    if let Some(mut devs) = devs {
                        devs.sort_by_key(|(_, c)| !*c);
                        v.push(sep());
                        v.push(heading("Devices"));
                        if devs.is_empty() {
                            v.push(info("No devices"));
                        }
                        for (name, connected) in devs.iter() {
                            v.push(It {
                                style: 5,
                                check: Some(*connected),
                                ..it(name, "", run("ms-settings:bluetooth"))
                            });
                        }
                    }
                }
                v.push(sep());
                v.push(it("Connect Device\u{2026}", "", run("ms-settings:connecteddevices")));
                v.push(it("Bluetooth Settings\u{2026}", "", run("ms-settings:bluetooth")));
                v
            }
            Panel::Battery => {
                let (pct, ac) = self.battery.unwrap_or((0, false));
                let (charging, secs) = power_extra();
                let status = if charging {
                    if pct >= 100 {
                        "Status: Fully Charged".to_string()
                    } else {
                        "Status: Charging".to_string()
                    }
                } else if ac {
                    "Status: Plugged In".to_string()
                } else {
                    let run = RUN_MINS.load(Ordering::Relaxed);
                    let left = secs.or(if run > 0 { Some(run as u32 * 60) } else { None }).or_else(|| est_secs(pct));
                    match left {
                        Some(s) => format!("Time Remaining: {}:{:02}", s / 3600, s % 3600 / 60),
                        None => "Time Remaining: Estimating\u{2026}".to_string(),
                    }
                };
                let (done, health, cycles) = BATT.lock().map(|b| *b).unwrap_or((true, 0, 0));
                let hl = if !done {
                    "Battery Health: Checking\u{2026}".to_string()
                } else if health == 0 {
                    "Battery Health: Unavailable".to_string()
                } else {
                    format!("Battery Health: {health}% ({})", if health >= 80 { "Normal" } else { "Worn" })
                };
                // (as macOS 27's battery menu: the name with the charge, where the power comes from, then the energy mode)
                let mut v = vec![
                    title("Battery", &format!("{pct}%")),
                    info(&format!("Power Source: {}", if ac { "Power Adapter" } else { "Battery" })),
                    info(&status),
                    info(&hl),
                ];
                if cycles > 0 {
                    v.push(info(&format!("Charge Cycles: {cycles}")));
                }
                v.push(sep());
                v.push(heading("Energy Mode"));
                v.push(It { style: 9, ..it("Energy Saver", "", run("ms-settings:batterysaver")) });
                v.push(sep());
                v.push(it("Battery Settings\u{2026}", "", run("ms-settings:batterysaver")));
                v
            }
            Panel::Tray => {
                let mut v = vec![title("Hidden Icons", "Right-click for options"), sep()];
                if self.tray.is_empty() {
                    v.push(info("No hidden icons found"));
                } else {
                    for (name, path, img) in &self.tray {
                        v.push(It { img: img.clone(), ..it(name, "", Act::App(path.clone())) });
                    }
                }
                v.push(sep());
                v.push(it("Taskbar Settings\u{2026}", "", run("ms-settings:taskbar")));
                v
            }
            Panel::Cpu => {
                let mut v = vec![title("Processor", &format!("{}%", CPU_PCT.load(Ordering::Relaxed))), sep()];
                if self.top_cpu.is_empty() {
                    v.push(info("Reading\u{2026}"));
                }
                for (name, hint, img) in &self.top_cpu {
                    v.push(It { style: 10, img: img.clone(), hint: hint.clone(), ..dim(name) });
                }
                v.push(sep());
                v.push(it("Open Task Manager", "", run("taskmgr.exe")));
                v
            }
            Panel::Ram => {
                let head = if self.ram_sum.1 > 0 {
                    format!("{} of {}", crate::procs::mem_text(self.ram_sum.0), crate::procs::mem_text(self.ram_sum.1))
                } else {
                    format!("{}%", RAM_PCT.load(Ordering::Relaxed))
                };
                let mut v = vec![title("Memory", &head), sep()];
                if self.top_ram.is_empty() {
                    v.push(info("Reading\u{2026}"));
                }
                for (name, hint, img) in &self.top_ram {
                    v.push(It { style: 10, img: img.clone(), hint: hint.clone(), ..dim(name) });
                }
                v.push(sep());
                v.push(it("Open Task Manager", "", run("taskmgr.exe")));
                v
            }
            Panel::About => {
                let a = ABOUT.lock().map(|g| g.clone()).unwrap_or_default();
                let mut v = vec![title("About This PC", ""), sep()];
                if a.is_empty() {
                    v.push(info("Reading\u{2026}"));
                }
                for (k, val) in &a {
                    v.push(info(&format!("{k}: {val}")));
                }
                v.push(sep());
                v.push(it("More Info\u{2026}", "", run("ms-settings:about")));
                v
            }
            Panel::TrayMenu => {
                let (name, path) =
                    self.tray.get(self.tray_sel).map(|t| (t.0.clone(), tray_path(&t.1))).unwrap_or_default();
                vec![
                    title(&name, ""),
                    sep(),
                    sure("Quit App", Act::Quit(path.clone())),
                    sure("Restart App", Act::Restart(path)),
                    sep(),
                    it("Tray Icon Settings\u{2026}", "", run("ms-settings:taskbar")),
                ]
            }
            Panel::Ctl(c) => self.ctl_items(c),
            Panel::AddCtl | Panel::ClockEdit => self.gallery_items(pn),
            _ => Vec::new(),
        }
    }
}

impl MenuBar {
    /// The tiles moved or changed size: make their glass edges again and draw.
    fn relayout(&mut self) {
        self.rims.clear();
        self.blurs.clear();
        self.stop_live();
        self.rims_for = None;
        self.start_anim();
    }

    /// Show another panel without the pop (for the gallery over the control center and back). `redo`: the
    /// tiles changed, so their glass edges are made again.
    fn go_to(&mut self, pn: Panel, redo: bool) {
        // (p621: a gallery opens at its top, with everything in it)
        if matches!(pn, Panel::AddCtl | Panel::ClockEdit) && self.open != Some(pn) {
            gal_top();
            GAL_KIND.store(0, Ordering::Relaxed);
            WGAL_KIND.store(0, Ordering::Relaxed);
            GAL_FULL.store(false, Ordering::Relaxed);
        }
        // (p622: the panel stays where it is, with its glass: only the gallery comes or goes)
        GROWN_SWAP.with(|g| g.set(self.pan.is_some()));
        self.open = Some(pn);
        self.pan = Some(pn);
        self.hot = None;
        self.armed = None;
        self.hold_keys();
        if redo {
            self.relayout();
        }
    }

    fn save_layout(&self) {
        write_layout(&self.ctls, &self.wids);
    }

    fn missing_ctls(&self) -> Vec<Ctl> {
        ALL_CTL.iter().copied().filter(|c| !self.ctls.iter().any(|(k, _)| k == c)).collect()
    }

    fn missing_wids(&self) -> Vec<Wid> {
        ALL_WID.iter().copied().filter(|w| !self.wids.iter().any(|(k, _)| k == w)).collect()
    }

    /// p622: these controls, each where it is `want`ed (the one at `first` before all others). False, and nothing changes, when there
    /// is no room for them.
    fn place_ctls(&mut self, v: Vec<(Ctl, Sz)>, want: Vec<Option<Cell>>, first: Option<usize>) -> bool {
        let sizes: Vec<Cell> = v.iter().map(|&(c, s)| ctl_dims(c, s)).collect();
        let at = settle(&sizes, &want, first, 4, cc_rows());
        if at.iter().any(|a| a.is_none()) {
            return false;
        }
        if let Ok(mut g) = CELLS.lock() {
            *g = v.iter().zip(&at).filter_map(|(k, a)| a.map(|a| (k.0, a))).collect();
        }
        self.ctls = v;
        self.save_layout();
        self.relayout();
        true
    }

    /// p622: another size for a control: its top left corner stays where it is, the ones in its way make room.
    fn size_ctl(&mut self, i: usize, sz: Sz) -> bool {
        if self.ctls.get(i).map_or(true, |&(c, was)| was == sz || !ctl_sizes(c).contains(&sz)) {
            return false;
        }
        let at = ctl_spots(&self.ctls);
        let mut v = self.ctls.clone();
        v[i].1 = sz;
        self.place_ctls(v, at, Some(i))
    }

    /// Click on a control in edit mode: the next size that fits.
    fn cycle_ctl(&mut self, i: usize) {
        let Some(&(c, sz)) = self.ctls.get(i) else { return };
        let opts = ctl_sizes(c);
        let at = opts.iter().position(|&s| s == sz).unwrap_or(0);
        (1..opts.len()).any(|step| self.size_ctl(i, opts[(at + step) % opts.len()]));
    }

    /// p622: the edit mode's pointer: a control held up follows it, a corner that is dragged changes its control's size, and one that
    /// is pressed and pulled comes out of its place (or out of the gallery). True: that is all this movement does.
    fn edit_drag(&mut self, x: f32, y: f32) -> bool {
        if !matches!(self.open, Some(Panel::Control | Panel::AddCtl)) || !self.cedit {
            return false;
        }
        let x0 = self.win_w - 380.0;
        if let Some(mut l) = lifted() {
            l.at = (x, y);
            // (its place shows where there is room for it; over the others it stays where it was)
            if let Some(cell) = l.over(x0).filter(|c| self.free_at(*c, l)) {
                (l.cell, l.placed) = (cell, true);
            }
            if let Ok(mut g) = LIFT.lock() {
                *g = Some(l);
            }
            self.start_anim();
            return true;
        }
        let sizing = SIZING.lock().ok().and_then(|g| *g);
        if let Some((c, home, off)) = sizing {
            if let Some(i) = self.ctls.iter().position(|k| k.0 == c) {
                let sz = size_at(c, self.ctls[i].1, home, x + off.0 - x0, y + off.1);
                if sz != self.ctls[i].1 && self.size_ctl(i, sz) {
                    crate::haptic::tick();
                }
            }
            self.start_anim();
            return true;
        }
        let Some((px, py, _)) = PRESS_AT.lock().ok().and_then(|g| *g) else { return false };
        if (x - px).hypot(y - py) < 5.0 {
            return false;
        }
        let l = match self.pressed {
            Some(Hit::Tile(i)) if i < self.ctls.len() => {
                let (c, sz) = self.ctls[i];
                let Some(cell) = ctl_spots(&self.ctls)[i] else { return false };
                let (w, h) = ctl_dims(c, sz);
                let r = cc_rect(x0, cell.0, cell.1, w, h);
                Lift { c, sz, hold: (px - r.x, py - r.y), at: (x, y), cell, new: false, placed: true }
            }
            Some(Hit::Row(k)) if self.open == Some(Panel::AddCtl) && cc26() => {
                let missing = self.missing_ctls();
                let Some(&c) = k.checked_sub(2).and_then(|k| missing.get(k)) else { return false };
                let sz = gal_size(c);
                let (w, h) = ctl_dims(c, sz);
                let r = cc_rect(0.0, 0, 0, w, h);
                Lift { c, sz, hold: (r.w * 0.5, r.h * 0.5), at: (x, y), cell: (0, 0), new: true, placed: false }
            }
            _ => return false,
        };
        self.hot = None;
        if let Ok(mut g) = LIFT.lock() {
            *g = Some(l);
        }
        crate::haptic::tick();
        self.start_anim();
        true
    }

    /// Whether the places a held control would take there are all free (its own are).
    fn free_at(&self, (col, row): Cell, l: Lift) -> bool {
        let (w, h) = ctl_dims(l.c, l.sz);
        let all = self.ctls.iter().zip(ctl_spots(&self.ctls)).filter(|(k, _)| k.0 != l.c);
        !all.filter_map(|(k, s)| s.map(|s| (ctl_dims(k.0, k.1), s)))
            .any(|((kw, kh), (kc, kr))| kc < col + w && col < kc + kw && kr < row + h && row < kr + kh)
    }

    /// p622: the button is let go: the control that was held goes into the places under it (what stands there makes room), or back to
    /// where it was. True when there was one, or a corner was being dragged.
    fn edit_drop(&mut self) -> bool {
        let sized = SIZING.lock().ok().and_then(|mut g| g.take()).is_some();
        let Some(l) = LIFT.lock().ok().and_then(|mut g| g.take()) else { return sized };
        let to = l.over(self.win_w - 380.0);
        let (mut v, mut at) = (self.ctls.clone(), ctl_spots(&self.ctls));
        let i = v.iter().position(|k| k.0 == l.c).unwrap_or_else(|| {
            v.push((l.c, l.sz));
            at.push(None);
            v.len() - 1
        });
        let mut done = false;
        if let Some(cell) = to {
            at[i] = Some(cell);
            done = self.place_ctls(v, at, Some(i));
            GAL_FULL.store(l.new && !done, Ordering::Relaxed);
        }
        if l.new && !done {
            glide_drop(l.c);
        }
        crate::haptic::tick();
        self.start_anim();
        true
    }

    /// p622: the pointer over a control's corner shows that it can be pulled.
    fn edit_cursor(&self) {
        thread_local! {
            static SIZE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        let on = self.cedit
            && self.open.is_some()
            && (matches!(self.hot, Some(Hit::Grip(_))) || SIZING.lock().is_ok_and(|g| g.is_some()));
        if on || SIZE.with(|s| s.get()) {
            let which = if on { IDC_SIZENWSE } else { IDC_ARROW };
            unsafe {
                if let Ok(c) = LoadCursorW(None, which) {
                    SetCursor(Some(c));
                }
            }
        }
        SIZE.with(|s| s.set(on));
    }

    fn cycle_wid(&mut self, i: usize) {
        let Some(&(_, sz)) = self.wids.get(i) else { return };
        let all = [Sz::S, Sz::M, Sz::L];
        let at = all.iter().position(|&s| s == sz).unwrap_or(0);
        for step in 1..=all.len() {
            let mut v = self.wids.clone();
            v[i].1 = all[(at + step) % all.len()];
            if fits_wid(&v) {
                self.wids = v;
                self.save_layout();
                self.relayout();
                return;
            }
        }
    }

    fn move_wid(&mut self, a: usize, b: usize) {
        if !self.wedit || a == b || a >= self.wids.len() || b >= self.wids.len() {
            return;
        }
        let mut v = self.wids.clone();
        let item = v.remove(a);
        v.insert(b, item);
        if fits_wid(&v) {
            self.wids = v;
            self.save_layout();
            self.relayout();
        }
    }

    /// p621: puts a control into the Control Center: in the size the gallery shows it in, or, with no room for that, in its smallest.
    /// False when it does not fit at all.
    fn add_ctl(&mut self, c: Ctl) -> bool {
        let sizes = if cc26() { [gal_size(c), ctl_sizes(c)[0]] } else { [ctl_sizes(c)[0]; 2] };
        let at = ctl_spots(&self.ctls);
        let done = sizes.iter().any(|sz| {
            let mut v = self.ctls.clone();
            v.push((c, *sz));
            self.place_ctls(v, at.clone(), None)
        });
        GAL_FULL.store(!done, Ordering::Relaxed);
        done
    }

    /// A pick in the gallery of controls or widgets (row 0 and 1 are the heading, then the things that can be added).
    fn gallery_pick(&mut self, pn: Panel, k: usize) {
        if pn == Panel::AddCtl {
            let missing = self.missing_ctls();
            if k >= 2 && k < 2 + missing.len() {
                let added = self.add_ctl(missing[k - 2]);
                // (macOS 26: the gallery stays open for the next one; p621: and when there is no room, to say so)
                if cc26() {
                    self.relayout();
                    return;
                }
                if added {
                    self.go_to(Panel::Control, true);
                    return;
                }
            }
            self.go_to(Panel::Control, false);
        } else {
            let missing = self.missing_wids();
            if k >= 2 && k < 2 + missing.len() {
                let w = missing[k - 2];
                let mut v = self.wids.clone();
                v.push((w, Sz::S));
                if fits_wid(&v) {
                    self.wids = v;
                    self.save_layout();
                    self.go_to(Panel::Clock, true);
                    return;
                }
            }
            self.go_to(Panel::Clock, false);
        }
    }

    /// The control a part of the panel belongs to (for the right click).
    fn ctl_of_hit(&self, h: Hit) -> Option<Ctl> {
        match h {
            Hit::Tile(i) => self.ctls.get(i).map(|x| x.0),
            Hit::Wifi => Some(Ctl::Wifi),
            Hit::Bluetooth => Some(Ctl::Bluetooth),
            Hit::Dark => Some(Ctl::Dark),
            Hit::Mute => Some(Ctl::Audio),
            Hit::Prev | Hit::Play | Hit::Next => Some(Ctl::Media),
            Hit::Display => Some(Ctl::Display),
            Hit::Sound => Some(Ctl::Sound),
            _ => None,
        }
    }

    /// The menu of a control (Focus has its own panel).
    fn open_ctl_menu(&mut self, c: Ctl) {
        if c == Ctl::Focus {
            self.open_panel(Some(Panel::Focus));
        } else {
            self.open_panel(Some(Panel::Ctl(c)));
        }
    }

    /// A click on the body of a control: switches (on a small button) flip, everything else shows its menu.
    fn primary(&mut self, i: usize) {
        let Some(&(c, sz)) = self.ctls.get(i) else { return };
        match c {
            Ctl::Wifi if sz == Sz::S => self.toggle_radio(true),
            Ctl::Bluetooth if sz == Sz::S => self.toggle_radio(false),
            Ctl::Dark if sz == Sz::S => self.activate(Hit::Dark),
            Ctl::Audio if sz == Sz::S => send_keys(false, false, false, false, 0xAD),
            // p622: the small Now Playing is a play button
            Ctl::Media if sz == Sz::S => self.activate(Hit::Play),
            // p566: the small stopwatch starts and stops with a click; Quick Note opens a new note at once
            Ctl::Stopwatch if sz == Sz::S => stopwatch_act(0),
            Ctl::Note => {
                self.open_panel(None);
                self.perform(&Act::Run(STICKY.to_string()));
            }
            _ => self.open_ctl_menu(c),
        }
    }

    /// Light or dark: the registry is written on a thread of its own (PowerShell takes a moment).
    fn set_dark(&mut self, dark: bool) {
        DARK_ON.store(dark as i8, Ordering::Relaxed);
        let light = if dark { 0 } else { 1 };
        let _ = std::thread::Builder::new().name("bar-theme".into()).spawn(move || {
            let script = format!(
                "$p='HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize'; \
                 Set-ItemProperty $p AppsUseLightTheme {light}; Set-ItemProperty $p SystemUsesLightTheme {light}"
            );
            let _ = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", script.as_str()])
                .creation_flags(0x0800_0000)
                .status();
        });
    }

    /// The rows of the menu a control opens.
    fn ctl_items(&self, c: Ctl) -> Vec<It> {
        // p608: the menu fills a page as big as the Control Center: beside what the control itself does, the things that
        // belong with it (rows between two lines are one group; plain ones are drawn as buttons)
        let mut v = vec![it("\u{2039}  Control Center", "", Act::Back), sep()];
        let chord = |win: bool, ctrl: bool, shift: bool, alt: bool, vk: u16| Act::Chord { ctrl, shift, alt, win, vk };
        let levels = |v: &mut Vec<It>, sound: bool, now: f32| {
            let now = (now * 100.0).round() as i32;
            let all = [if sound { 0u8 } else { 10 }, 25, 50, 75, 100];
            let near = all.into_iter().min_by_key(|l| (*l as i32 - now).abs()).unwrap_or(100);
            for l in all {
                v.push(It { check: Some(l == near), ..it(&format!("{l}%"), "", Act::Level(sound, l)) });
            }
            v.push(sep());
        };
        let screens = |v: &mut Vec<It>| {
            v.push(it("Duplicate", "", run("displayswitch.exe /clone")));
            v.push(it("Extend", "", run("displayswitch.exe /extend")));
            v.push(it("This Screen Only", "", run("displayswitch.exe /internal")));
            v.push(it("Second Screen Only", "", run("displayswitch.exe /external")));
        };
        match c {
            // (the whole Wi-Fi, Bluetooth and battery menus of the bar)
            Ctl::Wifi => {
                v.extend(self.items(Panel::Wifi));
                v.push(it("Mobile Hotspot", "", run("ms-settings:network-mobilehotspot")));
                v.push(it("Airplane Mode", "", run("ms-settings:network-airplanemode")));
            }
            Ctl::Bluetooth => {
                v.extend(self.items(Panel::Bluetooth));
                v.push(it("Nearby Sharing", "", run("ms-settings:crossdevice")));
                v.push(it("Sound Settings", "", run("ms-settings:sound")));
            }
            Ctl::Battery => {
                if self.battery.is_some() {
                    v.extend(self.items(Panel::Battery));
                } else {
                    v.push(info("No battery found"));
                    v.push(sep());
                    v.push(it("Power Settings", "", run("ms-settings:powersleep")));
                    v.push(it("Turn Display Off", "", Act::DisplayOff));
                }
                v.push(sep());
                v.push(heading("Power Mode"));
                for (k, name) in ["Balanced", "Best Performance", "Battery Saver"].iter().enumerate() {
                    v.push(It { check: Some(self.power as usize == k), ..it(name, "", Act::Power(k as u8)) });
                }
            }
            Ctl::AirDrop => {
                v.push(it("Nearby Sharing", "", run("ms-settings:crossdevice")));
                v.push(it("Mobile Devices", "", run("ms-settings:mobile-devices")));
                v.push(it("Bluetooth Devices", "", run("control.exe bthprops.cpl")));
                v.push(it("Mobile Hotspot", "", run("ms-settings:network-mobilehotspot")));
                v.push(it("Wireless Display", "", Act::WinKey(0x4B)));
                v.push(it("File Explorer", "", Act::WinKey(0x45)));
            }
            // (it has a page of its own: the player)
            Ctl::Media => {}
            Ctl::Tasks => {
                v.push(it("Task View", "", Act::WinKey(0x09)));
                v.push(it("Show Desktop", "", Act::WinKey(0x44)));
                v.push(it("Notifications", "", Act::WinKey(0x4E)));
                v.push(it("Quick Settings", "", Act::WinKey(0x41)));
                v.push(it("Widgets", "", Act::WinKey(0x57)));
                v.push(it("New Desktop", "", chord(true, true, false, false, 0x44)));
                v.push(it("Previous Desktop", "", chord(true, true, false, false, 0x25)));
                v.push(it("Next Desktop", "", chord(true, true, false, false, 0x27)));
            }
            Ctl::Cast => {
                v.push(it("Wireless Display", "", Act::WinKey(0x4B)));
                v.push(it("Project to Screen", "", Act::WinKey(0x50)));
                v.push(sep());
                v.push(heading("Screens"));
                screens(&mut v);
                v.push(sep());
                v.push(it("Display Settings\u{2026}", "", run("ms-settings:display")));
            }
            Ctl::Dark => {
                let dark = DARK_ON.load(Ordering::Relaxed) == 1;
                v.push(It { check: Some(!dark), ..it("Light", "", Act::Dark(false)) });
                v.push(It { check: Some(dark), ..it("Dark", "", Act::Dark(true)) });
                v.push(sep());
                v.push(it("Night Light", "", run("ms-settings:nightlight")));
                v.push(it("Colors", "", run("ms-settings:personalization-colors")));
                v.push(it("Wallpaper", "", run("ms-settings:personalization-background")));
                v.push(it("Themes", "", run("ms-settings:themes")));
            }
            Ctl::Shot => {
                v.push(it("Capture Region", "", chord(true, false, true, false, 0x53)));
                v.push(it("Capture Screen", "", keys(false, false, false, 0x2C)));
                v.push(it("Capture Window", "", keys(false, false, true, 0x2C)));
                v.push(it("Snipping Tool", "", run("snippingtool.exe")));
                v.push(sep());
                v.push(heading("Recording"));
                v.push(it("Start or Stop", "", chord(true, false, false, true, 0x52)));
                v.push(it("Last 30 Seconds", "", chord(true, false, false, true, 0x47)));
            }
            Ctl::Focus => {}
            Ctl::Display => {
                levels(&mut v, false, self.brightness);
                v.push(it("Night Light", "", run("ms-settings:nightlight")));
                v.push(it("Turn Display Off", "", Act::DisplayOff));
                v.push(it("Project to Screen", "", Act::WinKey(0x50)));
                v.push(it("Display Settings", "", run("ms-settings:display")));
            }
            Ctl::Sound | Ctl::Audio => {
                levels(&mut v, true, self.volume);
                v.push(it("Mute or Unmute", "", keys(false, false, false, 0xAD)));
                v.push(it("Play or Pause", "", keys(false, false, false, 0xB3)));
                v.push(it("Volume Mixer", "", run("dn:mixer")));
                v.push(it("Sound Settings", "", run("ms-settings:sound")));
            }
            Ctl::Timer => {
                for m in [1u32, 3, 5, 10, 15, 20, 30, 45, 60] {
                    v.push(it(&format!("{m} min"), "", Act::Timer(m * 60)));
                }
                v.push(sep());
                if timer_state().is_some() {
                    v.push(it("Stop Timer", "", Act::Timer(0)));
                    v.push(sep());
                }
                v.push(it("Open Clock", "", run("ms-clock:")));
            }
            Ctl::Lock => {
                v.push(it("Lock Screen", "", run("rundll32.exe user32.dll,LockWorkStation")));
                v.push(it("Turn Display Off", "", Act::DisplayOff));
                v.push(it("Sleep", "", run("rundll32.exe powrprof.dll,SetSuspendState 0,1,0")));
                v.push(sure("Log Out", run("shutdown /l")));
                v.push(sure("Restart", run("shutdown /r /t 0")));
                v.push(sure("Shut Down", run("shutdown /s /t 0")));
                v.push(sep());
                v.push(it("Power Settings\u{2026}", "", run("ms-settings:powersleep")));
                v.push(it("Sign-in Options\u{2026}", "", run("ms-settings:signinoptions")));
            }
            Ctl::Project => {
                screens(&mut v);
                v.push(sep());
                v.push(it("Wireless Display\u{2026}", "", Act::WinKey(0x4B)));
                v.push(it("Display Settings\u{2026}", "", run("ms-settings:display")));
            }
            Ctl::Record => {
                v.push(it("Start or Stop", "", chord(true, false, false, true, 0x52)));
                v.push(it("Last 30 Seconds", "", chord(true, false, false, true, 0x47)));
                v.push(it("Microphone", "", chord(true, false, false, true, 0x4D)));
                v.push(it("Screenshot", "", chord(true, false, false, true, 0x2C)));
                v.push(it("Game Bar", "", Act::WinKey(0x47)));
                v.push(it("Capture Settings", "", run("ms-settings:gaming-gamedvr")));
            }
            Ctl::Apps => {
                v.push(it("Calculator", "", run("calc.exe")));
                v.push(it("Notepad", "", run("notepad.exe")));
                v.push(it("Paint", "", run("mspaint.exe")));
                v.push(it("Command Prompt", "", run("cmd.exe")));
                v.push(it("File Explorer", "", Act::WinKey(0x45)));
                v.push(it("Task Manager", "", run("taskmgr.exe")));
                v.push(it("Clock", "", run("ms-clock:")));
                v.push(it("Settings", "", run("ms-settings:")));
            }
            Ctl::Access => {
                v.push(it("Magnifier", "", run("magnify.exe")));
                v.push(it("Narrator", "", run("narrator.exe")));
                v.push(it("On-Screen Keyboard", "", run("osk.exe")));
                v.push(it("Voice Typing", "", Act::WinKey(0x48)));
                v.push(it("Live Captions", "", chord(true, true, false, false, 0x4C)));
                v.push(it("Color Filters", "", chord(true, true, false, false, 0x43)));
                v.push(it("Text Size", "", run("ms-settings:easeofaccess-display")));
                v.push(it("Contrast", "", run("ms-settings:easeofaccess-highcontrast")));
            }
            Ctl::Clipboard => {
                v.push(it("Clipboard History", "", Act::WinKey(0x56)));
                v.push(it("Emoji and Symbols", "", Act::WinKey(0xBE)));
                v.push(it("Copy", "", ctrl(b'C')));
                v.push(it("Paste", "", ctrl(b'V')));
                v.push(it("New Sticky Note", "", run(STICKY)));
                v.push(it("Clipboard Settings", "", run("ms-settings:clipboard")));
            }
            Ctl::Tile => {
                v.push(it("Snap Left", "", Act::WinKey(0x25)));
                v.push(it("Snap Right", "", Act::WinKey(0x27)));
                v.push(it("Maximize", "", Act::WinKey(0x26)));
                v.push(it("Minimize", "", Act::WinKey(0x28)));
                v.push(it("Snap Layouts", "", Act::WinKey(0x5A)));
                v.push(it("Other Screen", "", chord(true, false, true, false, 0x27)));
                v.push(it("Task View", "", Act::WinKey(0x09)));
                v.push(it("Show Desktop", "", Act::WinKey(0x44)));
            }
            Ctl::Stopwatch => {
                let (t, run_on) = stopwatch();
                let start = if run_on {
                    "Stop"
                } else if t > 0.0 {
                    "Resume"
                } else {
                    "Start"
                };
                v.push(it(start, "", Act::Stopwatch(0)));
                v.push(It { dim: t <= 0.0, ..it("Reset", "", Act::Stopwatch(1)) });
                v.push(sep());
                v.push(heading("Timer"));
                for m in [1u32, 5, 10] {
                    v.push(it(&format!("{m} min"), "", Act::Timer(m * 60)));
                }
                v.push(sep());
                v.push(it("Open Clock", "", run("ms-clock:")));
            }
            Ctl::Note => {
                v.push(it("New Sticky Note", "", run(STICKY)));
                v.push(it("Notepad", "", run("notepad.exe")));
                v.push(it("Voice Typing", "", Act::WinKey(0x48)));
                v.push(it("Clipboard History", "", Act::WinKey(0x56)));
                v.push(it("Capture Region", "", chord(true, false, true, false, 0x53)));
                v.push(it("Emoji and Symbols", "", Act::WinKey(0xBE)));
            }
        }
        v
    }

    /// The rows of the gallery that adds a control or a widget.
    fn gallery_items(&self, pn: Panel) -> Vec<It> {
        let (head, names): (&str, Vec<&'static str>) = if pn == Panel::AddCtl {
            ("Add a Control", self.missing_ctls().into_iter().map(ctl_label).collect())
        } else {
            ("Add a Widget", self.missing_wids().into_iter().map(wid_label).collect())
        };
        let mut v = vec![dim(head), sep()];
        if names.is_empty() {
            v.push(dim("Everything is already here"));
        }
        for n in names {
            v.push(it(n, "Add", Act::None));
        }
        v.push(sep());
        v.push(it("Close", "", Act::None));
        v
    }
}

impl Drop for MenuBar {
    fn drop(&mut self) {
        crate::barshade::sync(None);
        self.appbar(false);
        unsafe {
            crate::pacer::rest(self.hwnd);
            if let Some(k) = self.procs_keep.take() {
                k.store(false, Ordering::Relaxed);
            }
            let _ = KillTimer(Some(self.hwnd), T_TICK);
            let _ = KillTimer(Some(self.hwnd), T_POLL);
            let _ = KillTimer(Some(self.hwnd), T_SAMPLE);
            let _ = KillTimer(Some(self.hwnd), T_CARET);
            if self.open.take().is_some() {
                let _ = ReleaseCapture();
            }
            self.hold_keys();
            if let Some(h) = self.hook.take() {
                let _ = UnhookWinEvent(h);
            }
            BAR_HWND.store(0, Ordering::Relaxed);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

// -- panels -----------------------------------------------------------------------------------------

const FILL: Color = Color::rgba(0.14, 0.13, 0.15, 0.40);
const TILE: Color = Color::rgba(0.20, 0.19, 0.21, 0.26);

/// The bending glass edges, where they have been made for the tiles of the open panel.
/// The blurred screen behind the cards, under everything else the panel draws.
fn draw_blurs(p: &mut Painter, blurs: &[(Rect, RimPic)], cards: &[(Rect, f32)], a: f32) {
    let Some((_, pic)) = blurs.first() else { return };
    let swollen = CC_BULGE_LAST.lock().map(|g| g.clone()).unwrap_or_default();
    for (r, rad) in cards {
        // (a held tile's blur swells with it)
        let k = swollen.iter().find(|(q, _)| q == r).map_or(1.0, |(_, k)| *k);
        if (k - 1.0).abs() > 0.0005 {
            let prev = p.push_scale(k, r.cx(), r.cy());
            p.fill_rim_rounded(pic, *r, *rad, a);
            p.pop_local(prev);
        } else {
            p.fill_rim_rounded(pic, *r, *rad, a);
        }
    }
}

fn draw_rims(p: &mut Painter, lay: &Lay, rims: &[(Rect, RimPic)], a: f32) {
    for (r, rad) in &lay.rims {
        own_ink(p, *r);
        if a > 0.002 {
            let same = |k: &Rect| (k.x - r.x).abs() < 0.6 && (k.y - r.y).abs() < 0.6 && (k.w - r.w).abs() < 0.6;
            if let Some((_, pic)) = rims.iter().find(|(k, _)| same(k)) {
                // (a held tile's bending edge swells with it: no line left where its edge was)
                let k =
                    CC_BULGE.lock().ok().and_then(|g| g.iter().find(|(q, _)| q == r).map(|(_, k)| *k)).unwrap_or(1.0);
                if (k - 1.0).abs() > 0.0005 {
                    let prev = p.push_scale(k, r.cx(), r.cy());
                    p.draw_rim_to(pic, pic.rect, a);
                    p.pop_local(prev);
                } else {
                    p.draw_rim_to(pic, pic.rect, a);
                }
            }
        }
        // the light goes over the glass edge, so that it always shows
        // (rims on the control center and its widgets; the menus and lists have none)
        // a held tile's rim swells with it
        // (only with the white rims on; off, the glass bends harder at the corners instead)
        // (the thick look: the tiles' rims are drawn with their glass, and here only while one swells)
        let thick = thick_glass();
        if !CC_RIMS.load(Ordering::Relaxed) && !thick {
            continue;
        }
        let k = CC_BULGE.lock().ok().and_then(|g| g.iter().find(|(q, _)| q == r).map(|(_, k)| *k)).unwrap_or(1.0);
        if (k - 1.0).abs() > 0.0005 {
            let prev = p.push_scale(k, r.cx(), r.cy());
            if thick {
                thick_rim(p, *r, *rad);
            } else {
                lit_edge(p, r.inset(0.75), (rad - 0.75).max(0.0), 1.5, &LIT);
            }
            p.pop_local(prev);
        } else if !thick {
            lit_edge(p, r.inset(0.75), (rad - 0.75).max(0.0), 1.5, &LIT);
        }
    }
}

/// The light on the edge of a button, along the diagonal from its top left to its bottom right: bright in
/// those two corners, fading out toward the middle.
// (iOS 27: the light runs a little further round, and a faint line of it stays along the whole edge)
const LIT: [(f32, Color); 6] = [
    (0.00, Color::rgba(1.0, 1.0, 1.0, 0.54)),
    (0.14, Color::rgba(1.0, 1.0, 1.0, 0.27)),
    (0.34, Color::rgba(1.0, 1.0, 1.0, 0.07)),
    (0.66, Color::rgba(1.0, 1.0, 1.0, 0.07)),
    (0.86, Color::rgba(1.0, 1.0, 1.0, 0.25)),
    (1.00, Color::rgba(1.0, 1.0, 1.0, 0.48)),
];

/// A glass edge's light: along the top and the foot, in the middle of each (p623: it leaned to the pointer, or sat on two corners).
fn lit_edge(p: &Painter, r: Rect, rad: f32, w: f32, stops: &[(f32, Color)]) {
    // (p625: and round the corners as Apple's)
    crate::gfx::round_light(|| p.stroke_rounded_lit_from(r, rad, w, stops, r.cx(), r.y - 100_000.0));
}

/// The color of the words and icons: dark over something light, white over something dark.
fn ink(dark: bool) -> Color {
    if dark {
        Color::rgba(0.07, 0.07, 0.09, 0.90)
    } else {
        Color::white(0.96)
    }
}

/// A piece of blur behind part of a panel.
fn glass(lay: &mut Lay, r: Rect, rad: f32) {
    // the blur is solid: nothing of the unblurred screen shows through it
    lay.glass.push((r, rad, 1.0));
}

/// p622: what is drawn next is on the button (or the widget) `r`: white words where it is dark behind that button, dark words where
/// it is light, whatever the others have.
fn own_ink(p: &Painter, r: Rect) {
    let (x, y) = p.in_window(r.cx(), r.cy());
    crate::gfx::set_ink(crate::glasscap::ink_at(x, y));
    crate::gfx::set_deep(crate::glasscap::deep_at(x, y));
    crate::gfx::set_over(crate::glasscap::over_at(x, y));
}

/// What is drawn next is on no button: its words go by the look of all of this window's glass together.
fn panel_ink() {
    crate::gfx::set_ink(crate::glasscap::words_ink());
    crate::gfx::set_deep(crate::glasscap::deep_at(f32::MIN, f32::MIN));
    crate::gfx::set_over(crate::glasscap::over_at(f32::MIN, f32::MIN));
}

/// The blur behind one button or card (strong, so the words on it read on any wallpaper).
fn bglass(lay: &mut Lay, r: Rect, rad: f32) {
    // the blur is solid: nothing of the unblurred screen shows through it
    lay.glass.push((r, rad, 1.0));
}

/// Where a dropdown sits: left edge, width and top. `need` is the width its words ask for (see `list_width`). Its left
/// edge is the left edge of its title's capsule.
fn drop_geom(pn: Panel, capr: Rect, win_w: f32, need: f32) -> (f32, f32, f32) {
    let least = match pn {
        Panel::Wifi | Panel::Bluetooth | Panel::Battery => 372.0,
        Panel::About => 420.0,
        Panel::Tray | Panel::TrayMenu | Panel::Cpu | Panel::Ram => 340.0,
        _ => MENU_W,
    };
    let w = need.clamp(least, MENU_W_MAX).ceil();
    let (x, top) = (capr.x, PANEL_TOP);
    (x.min(win_w - w - 6.0).max(6.0), w, top)
}

/// Where the words of a row start, from the panel's left edge: one column for the whole menu when any of its rows can
/// be ticked.
fn row_in(m: &It, checks: bool) -> f32 {
    if m.style == 10 || m.img.is_some() || matches!(m.act, Act::App(_)) {
        ROW_IN_PIC
    } else if checks && m.act != Act::Back {
        ROW_IN_CHECK
    } else if let Some((_, w)) = m.sym {
        // (Apple's: 8 points after the widest symbol of the menu)
        ROW_IN + (w + 8.0) * APPLE_PT
    } else {
        ROW_IN
    }
}

/// p634: a menu's symbol, centred on (`cx`, `cy`): measured on Apple's own (a laptop 15 by 8.7 points, a gear wheel 11.7 across), drawn as one
/// shape each, so they are as sharp as its words; the store's bag in the same lines.
fn draw_sym(p: &Painter, s: Sym, cx: f32, cy: f32, c: Color) {
    let u = APPLE_PT;
    let key = |k: i32| (91, k, (u * 100.0) as i32, 0, 0);
    let at = |x: f32, y: f32, w: f32, h: f32| Rect::new((8.0 + x) * u, (8.0 + y) * u, w * u, h * u);
    let (x0, y0) = (cx - 8.0 * u, cy - 8.0 * u);
    match s {
        Sym::Laptop => {
            // (its screen is lit a little)
            p.fill_rounded(Rect::new(cx - 5.2 * u, cy - 3.7 * u, 10.4 * u, 6.4 * u), 0.4 * u, c.alpha(0.32));
            p.fill_cached(key(0), x0, y0, c, |b| {
                b.smooth_rounded_rect(at(-5.95, -4.45, 11.9, 8.0), 1.7 * u);
                b.smooth_rounded_rect_ccw(at(-4.65, -3.15, 9.3, 6.0), 0.5 * u);
                b.smooth_rounded_rect(at(-7.55, 2.75, 15.1, 1.5), 0.75 * u);
            });
        }
        Sym::Gear => p.fill_cached(key(1), x0, y0, c, |b| {
            use std::f32::consts::TAU;
            let o = 8.0 * u;
            let spot = |a: f32, d: f32| (o + a.cos() * d * u, o + a.sin() * d * u);
            const TEETH: usize = 24;
            for i in 0..TEETH {
                let a = i as f32 / TEETH as f32 * TAU;
                for (k, (da, d)) in [(-0.29, 4.95), (-0.16, 5.85), (0.16, 5.85), (0.29, 4.95)].into_iter().enumerate() {
                    let (x, y) = spot(a + da * TAU / TEETH as f32, d);
                    if i == 0 && k == 0 {
                        b.move_to(x, y);
                    } else {
                        b.line_to(x, y);
                    }
                }
            }
            b.close();
            b.circle(o, o, 3.95 * u, false);
            // (three spokes, one to the right)
            for i in 0..3 {
                let a = i as f32 / 3.0 * TAU;
                let (dx, dy) = (-a.sin() * 0.52 * u, a.cos() * 0.52 * u);
                let (far, near) = (spot(a, 4.4), spot(a, 0.35));
                b.move_to(near.0 - dx, near.1 - dy);
                b.line_to(far.0 - dx, far.1 - dy);
                b.line_to(far.0 + dx, far.1 + dy);
                b.line_to(near.0 + dx, near.1 + dy);
                b.close();
            }
        }),
        Sym::Bag => p.fill_cached(key(2), x0, y0, c, |b| {
            b.smooth_rounded_rect(at(-5.4, -2.9, 10.8, 8.6), 2.0 * u);
            b.smooth_rounded_rect_ccw(at(-4.15, -1.65, 8.3, 6.1), 0.9 * u);
            // (its handle: a ring whose lower part lies in the bag's upper line)
            b.smooth_rounded_rect(at(-2.9, -5.6, 5.8, 3.9), 2.4 * u);
            b.smooth_rounded_rect_ccw(at(-1.7, -4.4, 3.4, 2.7), 1.2 * u);
        }),
    }
}

fn has_checks(items: &[It]) -> bool {
    items.iter().any(|m| m.style == 0 && m.check.is_some())
}

/// The space between the titles: as it is meant while they fit in `room`, tighter when they do not. `words` is the width
/// of all `n` titles together.
fn title_gap(words: f32, n: usize, room: f32) -> f32 {
    ((room - words) / n.max(1) as f32).clamp(TITLE_GAP_MIN, TITLE_GAP)
}

/// How wide a menu has to be for its longest row: words, the gap, and the shortcut at the right.
/// The room of the warning sign in front of its words.
const WARN_IN: f32 = 27.0;

/// p614: the most room a name, and a line of information, gets in a list.
const LONG_NAME: f32 = 220.0;
const LONG_INFO: f32 = 350.0;

fn list_width(p: &mut Painter, items: &[It]) -> f32 {
    let st = list_styles();
    let bold = st.item.semibold();
    let checks = has_checks(items);
    let mut w = 0.0f32;
    for m in items.iter().filter(|m| !m.sep) {
        let (words, inset, after) = match m.style {
            1 => (&bold, ROW_IN, 94.0),
            2 => (&st.head, ROW_IN, ROW_IN),
            3 | 5 => (&st.item, ROW_IN_ROUND, 44.0),
            4 => (&bold, ROW_IN, 48.0),
            6 => continue,
            7 => (&bold, ROW_IN, ROW_IN),
            8 => (&st.info, ROW_IN, ROW_IN),
            11 => (&st.item, ROW_IN + WARN_IN, ROW_IN),
            9 => (&st.item, ROW_IN_ROUND, ROW_IN),
            _ => (&st.item, row_in(m, checks), if m.hint.is_empty() { ROW_IN } else { HINT_IN }),
        };
        let mut lw = p.measure(&m.label, words).0;
        // (p614: a very long name of a network, a device or a program does not make the whole list wide: its end fades out. They
        // were cut after 24 letters, with three dots)
        if matches!(m.style, 3 | 5 | 7 | 8) {
            lw = lw.min(if m.style == 8 { LONG_INFO } else { LONG_NAME });
        }
        if m.confirm {
            lw = lw.max(p.measure(CONFIRM, words).0);
        }
        if !m.hint.is_empty() && m.style != 3 {
            lw += HINT_GAP + p.measure(&m.hint, &st.hint).0;
        }
        w = w.max(inset + lw.ceil() + after);
    }
    w
}

/// Wi-Fi is drawn from pieces around the bottom point: a ring segment pointing up, `half` radians each side.
fn fan(p: &mut Painter, cx: f32, base_y: f32, r_in: f32, r_out: f32, half: f32, c: Color) {
    let g = p.path(|pb| {
        let n = 14;
        for s in 0..=n {
            let t = -half + 2.0 * half * s as f32 / n as f32;
            let (x, y) = (cx + r_out * t.sin(), base_y - r_out * t.cos());
            if s == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        if r_in <= 0.1 {
            pb.line_to(cx, base_y);
        } else {
            for s in (0..=n).rev() {
                let t = -half + 2.0 * half * s as f32 / n as f32;
                pb.line_to(cx + r_in * t.sin(), base_y - r_in * t.cos());
            }
        }
        pb.close();
    });
    if let Some(g) = g {
        p.fill_geometry(&g, c);
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let t: String = s.chars().take(n.saturating_sub(1)).collect();
        format!("{t}\u{2026}")
    }
}

/// The kinds of words in a menu row.
struct RowSt {
    item: TextStyle,
    dim: TextStyle,
    hint: TextStyle,
    /// A small heading.
    head: TextStyle,
    /// A line of information.
    info: TextStyle,
}

/// What a row that needs a second click says after the first.
const CONFIRM: &str = "Click Again to Confirm";

fn row_styles() -> RowSt {
    RowSt {
        item: TextStyle::new(FONT, Color::white(0.96)).medium(),
        dim: TextStyle::new(FONT, Color::white(0.40)).medium(),
        hint: TextStyle::new(FONT, Color::white(0.70)).medium(),
        head: TextStyle::new(FONT * 0.86, Color::white(0.70)).semibold(),
        info: TextStyle::new(FONT * 0.94, Color::white(0.80)).medium(),
    }
}

// p631: menus, dialogs, the dock, the app switcher and Settings in macOS 27's own sizes, measured on its screenshots, as asked.
/// p631: the words of a list as in Apple's menus: 85 of 100 of black (or of white, over something dark), and 26 of 100 for a shortcut
/// and for what can't be chosen now.
fn list_styles() -> RowSt {
    let (words, faint) = (Color::white(0.85), Color::white(0.26));
    RowSt {
        item: TextStyle::new(FONT, words),
        dim: TextStyle::new(FONT, faint),
        hint: TextStyle::new(FONT, faint),
        ..row_styles()
    }
}

/// The picture in front of a program's row (a plain tile for one without a picture, so the rows of a group match).
fn row_pic(p: &mut Painter, x: f32, r: Rect, m: &It) {
    let at = Rect::centered(x + 33.0, r.cy(), 22.0, 22.0);
    if let Some(img) = &m.img {
        p.image(img, at, 5.0, 1.0);
    } else if m.style == 10 || matches!(m.act, Act::App(_)) {
        p.fill_rounded(at, 5.0, Color::white(0.18));
    }
}

/// One row of a menu inside the panel or card that starts at `x`: its highlight, picture or check, words and hint. `lit` is the color of the highlight under the pointer (it turns red while a click is awaited).
#[allow(clippy::too_many_arguments)]
fn menu_row(
    p: &mut Painter,
    st: &RowSt,
    x: f32,
    r: Rect,
    m: &It,
    k: usize,
    on: bool,
    armed: Option<usize>,
    lit: Color,
    rad: f32,
    checks: bool,
) {
    // p609: on the blue (or red) of the row that is pointed at, words are white on any glass
    let solid = lit.b - lit.r > 0.5 || armed == Some(k);
    if solid && on && !m.dim && !matches!(m.style, 1 | 6) && crate::gfx::ink() > 0.0 {
        crate::gfx::raw(|| menu_row(p, st, x, r, m, k, on, armed, lit, rad, checks));
        return;
    }
    if m.style != 0 {
        styled_row(p, st, x, r, m, on, lit, rad);
        return;
    }
    if on && !m.dim {
        p.fill_rounded(r, rad, if armed == Some(k) { Color::rgba(0.80, 0.20, 0.20, 1.0) } else { lit });
    }
    let label = if armed == Some(k) { CONFIRM } else { m.label.as_str() };
    // (p631: on the blue the words are plain white, as Apple's)
    let bright = TextStyle::new(FONT, Color::white(1.0));
    let words = if m.dim {
        &st.dim
    } else if on && solid {
        &bright
    } else {
        &st.item
    };
    let tx = x + row_in(m, checks);
    row_pic(p, x, r, m);
    if let Some((s, wide)) = m.sym {
        draw_sym(p, s, x + ROW_IN + wide * 0.5 * APPLE_PT, r.cy(), words.color);
    }
    p.text(label, Rect::new(tx, r.y - 4.0, r.right() - tx - 8.0, r.h + 8.0), words);
    if m.check == Some(true) {
        p.icon(Icon::Check, Rect::centered(x + 30.5, r.cy(), 15.0, 15.0), words.color);
    }
    if !m.hint.is_empty() && armed != Some(k) {
        let hs = if on && !m.dim { bright } else { st.hint };
        p.text(&m.hint, Rect::new(r.x, r.y - 4.0, r.w - (HINT_IN - PANEL_PAD), r.h + 8.0), &hs.right());
    }
}

/// p611: on the page that shows, something lies to the left of row `k`.
fn page_beside(k: usize) -> bool {
    PAGE.with(|g| {
        let g = g.borrow();
        let rows: Vec<usize> = (0..g.tall.len()).collect();
        g.toward(&rows, k, VK_LEFT).is_some()
    })
}

/// The row a key goes to, of those that can be picked (`rows`, from the top): it stops at both ends.
fn next_row(rows: &[usize], now: Option<usize>, vk: VIRTUAL_KEY) -> Option<usize> {
    match (vk, now) {
        (VK_HOME, _) | (VK_DOWN, None) => rows.first().copied(),
        (VK_END, _) | (VK_UP, None) => rows.last().copied(),
        (VK_DOWN, Some(k)) => rows.iter().copied().find(|&r| r > k).or(now),
        (_, Some(k)) => rows.iter().rev().copied().find(|&r| r < k).or(now),
        _ => now,
    }
}

/// How tall a row of a menu is (the network rows are taller, for their round icon).
fn item_h(m: &It) -> f32 {
    if m.sep {
        SEP_H
    } else if m.style == 3 || m.style == 5 || m.style == 6 || m.style == 9 {
        48.0
    } else if m.style == 1 || m.style == 7 {
        ROW_H + 8.0
    } else {
        ROW_H
    }
}

/// The macOS 27 rows: 1 a bold title with an on/off switch (on: `check`), 2 a small heading, 3 a network (a round
/// icon, blue while connected: `check`; a lock when `hint` is "lock"), 4 a bold row with a chevron that points down
/// while it is open (`check`).
#[allow(clippy::too_many_arguments)]
fn styled_row(p: &mut Painter, st: &RowSt, x: f32, r: Rect, m: &It, on: bool, lit: Color, rad: f32) {
    let bold = TextStyle::new(FONT, Color::white(0.96)).semibold();
    if on && !m.dim && m.style != 1 && m.style != 6 {
        p.fill_rounded(r, rad, lit);
    }
    let tx = x + ROW_IN;
    match m.style {
        1 => {
            p.text(&m.label, Rect::new(tx, r.y - 4.0, r.w - 90.0, r.h + 8.0), &bold);
            let onv = m.check == Some(true);
            // the macOS 27 switch: a long track (blue while on) and a white capsule knob, not a round one
            // it slides: the knob glides across and the track turns from grey to blue with it
            let wifi = m.act == Act::Radio(true);
            let kpos = radio_pos(wifi, onv);
            let kc = kpos.clamp(0.0, 1.0);
            // p576: on whole screen pixels, with a knob 22 tall 2 in from the edge (its outline was soft and chipped)
            let tr = crate::modules::widgets::px_snap(
                Rect::new(r.right() - (ROW_IN - PANEL_PAD) - 54.0, r.cy() - 13.0, 54.0, 26.0),
                p.scale,
            );
            let (dark, light) = (Color::white(0.20).lerp(blue(), kc), Color::black(0.16).lerp(blue(), kc));
            p.fill_rounded(tr, tr.h * 0.5, crate::gfx::either(dark, light));
            // Liquid Glass: the knob lifts into a glass lens as it springs across, then settles back
            let off = Color::rgba(0.27, 0.27, 0.29, 1.0).lerp(Color::rgba(0.80, 0.80, 0.82, 1.0), crate::gfx::ink());
            let under = crate::gfx::keep(off.lerp(blue(), kc));
            crate::modules::widgets::glass_knob(
                p,
                tr,
                kpos,
                radio_lift(wifi),
                radio_pull(wifi),
                under,
                (32.0, tr.h - 4.0),
                2.0,
                MENU_BEHIND,
            );
        }
        2 => {
            p.text(&m.label, Rect::new(tx, r.y - 4.0, r.w - 30.0, r.h + 8.0), &st.head);
        }
        3 | 5 => {
            let (cx, cy) = (x + 39.0, r.cy());
            let here = m.check == Some(true);
            // (the one in use: a white circle with a blue symbol, so it stands out)
            let on = crate::gfx::either(Color::white(0.97), blue());
            let ring = if here { on } else { soft_circle(0.16) };
            p.fill_circle(cx, cy, 17.0, ring);
            p.icon_keep(
                if m.style == 5 { Icon::Bluetooth } else { Icon::Wifi },
                Rect::centered(cx, cy, 19.0, 19.0),
                if here { crate::gfx::either(blue(), Color::white(0.97)) } else { Color::white(0.97) },
            );
            p.text(&m.label, Rect::new(x + ROW_IN_ROUND, r.y - 4.0, r.w - ROW_IN_ROUND - 30.0, r.h + 8.0), &st.item);
            if m.hint == "lock" {
                p.icon(Icon::Lock, Rect::centered(r.right() - 20.0, cy, 15.0, 15.0), Color::white(0.62));
            }
        }
        6 => {
            // the password being typed: a field with a dot for each letter and the caret after them
            let f = Rect::new(r.x + 10.0, r.y + 5.0, r.w - 16.0, r.h - 10.0);
            p.fill_rounded(f, 8.0, Color::white(0.10));
            p.stroke_rounded(f.inset(0.75), 7.25, 1.5, blue());
            let n = m.label.chars().count();
            let dots = "\u{2022}".repeat(n.min(32));
            let tr = Rect::new(f.x + 12.0, f.y - 4.0, f.w - 24.0, f.h + 8.0);
            if n == 0 {
                p.text("Password", tr, &TextStyle::new(FONT, Color::white(0.62)).medium());
            } else {
                p.text(&dots, tr, &st.item);
            }
            let w = if n == 0 { 0.0 } else { p.measure(&dots, &st.item).0 };
            let cx = (f.x + 12.0 + w + 1.0).min(f.right() - 10.0);
            // (it fades softly in and out, as every caret of the app, and stays lit while typing)
            let lit = crate::ui::caret_level(crate::ui::caret_clock(CARET_ID, &m.label));
            p.fill_rounded(Rect::new(cx, f.cy() - 8.0, 1.6, 16.0), 0.8, blue().alpha(lit));
        }
        7 => {
            // a title with its value at the right (the battery and its charge)
            // (p614: a long name ends before the word at the right)
            let right = if m.hint.is_empty() { 0.0 } else { HINT_GAP + p.measure(&m.hint, &st.hint).0 };
            p.text(&m.label, Rect::new(tx, r.y - 4.0, r.w - 30.0 - right, r.h + 8.0), &bold);
            p.text(
                &m.hint,
                Rect::new(r.x, r.y - 4.0, r.w - (ROW_IN - PANEL_PAD), r.h + 8.0),
                &TextStyle::new(FONT, Color::white(0.80)).medium().right(),
            );
        }
        8 => {
            // a line of information
            p.text(&m.label, Rect::new(tx, r.y - 4.0, r.w - 30.0, r.h + 8.0), &st.info);
        }
        11 => {
            // what went wrong: a warning sign, then the words as bright as any row's
            let (cx, cy) = (tx + 9.0, r.cy());
            p.fill_circle(cx, cy, 9.0, Color::rgba(1.0, 0.62, 0.04, 1.0));
            let mark = crate::gfx::keep(Color::black(0.85));
            p.line(cx, cy - 4.6, cx, cy + 1.0, 2.0, mark);
            p.fill_circle(cx, cy + 4.4, 1.25, mark);
            p.text(&m.label, Rect::new(tx + WARN_IN, r.y - 4.0, r.w - 30.0 - WARN_IN, r.h + 8.0), &st.item);
        }
        10 => {
            // a program and what it uses
            row_pic(p, x, r, m);
            p.text(&m.label, Rect::new(x + ROW_IN_PIC, r.y - 4.0, r.w - ROW_IN_PIC, r.h + 8.0), &st.item);
            p.text(&m.hint, Rect::new(r.x, r.y - 4.0, r.w - (ROW_IN - PANEL_PAD), r.h + 8.0), &st.hint.right());
        }
        9 => {
            // the energy mode: a round grey icon with a battery in it
            let (cx, cy) = (x + 39.0, r.cy());
            p.fill_circle(cx, cy, 17.0, soft_circle(0.16));
            crate::gfx::icons::battery(p, Rect::centered(cx, cy, 20.0, 10.0), 0.3, false, Color::white(0.92));
            p.text(&m.label, Rect::new(x + ROW_IN_ROUND, r.y - 4.0, r.w - ROW_IN_ROUND, r.h + 8.0), &st.item);
        }
        _ => {
            p.text(&m.label, Rect::new(tx, r.y - 4.0, r.w - 50.0, r.h + 8.0), &bold);
            let (cx, cy) = (r.right() - 18.0, r.cy());
            let c = Color::white(0.80);
            if m.check == Some(true) {
                p.line(cx - 5.0, cy - 2.5, cx, cy + 2.5, 2.0, c);
                p.line(cx, cy + 2.5, cx + 5.0, cy - 2.5, 2.0, c);
            } else {
                p.line(cx - 2.5, cy - 5.0, cx + 2.5, cy, 2.0, c);
                p.line(cx + 2.5, cy, cx - 2.5, cy + 5.0, 2.0, c);
            }
        }
    }
}

/// A dropdown: panel, then rows. Returns the panel and the rows that can be clicked (rect, index).
fn dropdown(
    p: &mut Painter,
    key: Panel,
    x: f32,
    top: f32,
    w: f32,
    items: &[It],
    hot: Option<Hit>,
    armed: Option<usize>,
) -> (Rect, Vec<(Rect, usize)>) {
    let mut h = 2.0 * PANEL_PAD;
    for m in items {
        h += item_h(m);
    }
    let full = h;
    let (h, head, tail, age) = list_move(key, items, full);
    let tail_from = items.len() - tail.min(items.len());
    // (how far the rows at the end are from their place, riding on the lower edge)
    let shift = h - full;
    // (a list longer than the screen stops above its lower edge, and its rows scroll)
    let room = menu_room(top);
    let scroll = MENU_SCROLL.lock().map_or(Scroll::default(), |mut g| {
        let now = crate::pacer::now();
        let dt = g.1.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32().min(0.05));
        g.0.fit(full, room);
        g.0.step(dt, STILL.load(Ordering::Relaxed));
        g.1 = Some(now);
        g.0
    });
    let h = h.min(room);
    // p576: on whole screen pixels, so its outline and rim are crisp
    let panel = crate::modules::widgets::px_snap(Rect::new(x, top, w, h), p.scale);
    let menu_r = LIST_R;
    if clear_glass() {
        crate::desk::menu::shade(p, panel, menu_r);
        // (the clear look: clear liquid glass; p610: no tint of its own)
        crate::gfx::with_edge_of(crate::gfx::Edge::Menu, APPLE_PT, || glass_skin_bare(p, panel, menu_r));
    } else {
        p.fill_rounded(panel.inset(-1.5), menu_r + 1.5, Color::rgba(0.0, 0.0, 0.0, 0.16));
        // (macOS 27 in dark mode: a dark frosted glass)
        // p567: lighter, so the liquid glass under it shows (as the Control Center's: a soft dark, a breath of white at
        // the top); the words still read on any wallpaper
        // p576: more solid (0.36 let what is behind show through the list)
        p.fill_rounded(panel, menu_r, Color::rgba(0.07, 0.07, 0.08, 0.58));
        if let Some(g) = p.path(|b| b.smooth_rounded_rect(panel, menu_r)) {
            p.fill_geometry_vgrad(
                &g,
                panel.y,
                panel.bottom(),
                &[(0.0, Color::white(0.07)), (0.4, Color::white(0.035)), (1.0, Color::white(0.025))],
            );
        }
        // (the thick look's rim on the frosted lists too: p595, the Control Center's)
        if thick_glass() {
            crate::gfx::with_edge_of(crate::gfx::Edge::Menu, APPLE_PT, || cc_rim(p, panel, menu_r));
        } else {
            crate::gfx::dark_sides(|| p.side_lines(panel, menu_r, RIM_BRIGHT));
        }
    }
    // (Apple's interactive light: a soft glow under the pointer across the menu, brighter while it is pressed)
    let on = crate::gfx::pointer().is_some_and(|(x, y)| panel.contains(x, y));
    let press = if PRESS_DOWN.load(Ordering::Relaxed) { 0.20 } else { 0.11 };
    touch_light(p, panel, menu_r, 150.0, if on { press } else { 0.0 });
    let whole_a = p.alpha;
    let st = list_styles();
    let checks = has_checks(items);
    let mut y = top + PANEL_PAD - scroll.at;
    let mut rows = Vec::new();
    // (the rows fade out at an edge there is more behind)
    let soft = scroll.max > 0.0 && {
        let (a, b) = scroll.edges();
        p.push_fade_clip(panel, a, b)
    };
    // where the rows riding on the lower edge begin: the new ones show in the room above it
    let floor = top - scroll.at + full - PANEL_PAD - items[tail_from..].iter().map(item_h).sum::<f32>() + shift;
    let base_a = p.alpha;
    for (k, m) in items.iter().enumerate() {
        let rh = item_h(m);
        let mut ry = y;
        y += rh;
        p.alpha = base_a;
        if k >= tail_from {
            ry += shift;
        } else if k >= head {
            let t = ((age - 0.02 * (k - head).min(6) as f32) / ROW_IN_S).clamp(0.0, 1.0);
            let room = ((floor - ry) / rh * 2.0 - 1.0).clamp(0.0, 1.0);
            p.alpha = base_a * (1.0 - (1.0 - t) * (1.0 - t)) * room;
            if p.alpha <= 0.004 {
                continue;
            }
        }
        if ry + rh <= panel.y || ry >= panel.bottom() {
            continue;
        }
        if m.sep {
            let line = Rect::new(x + ROW_IN, ry + (SEP_H - SEP_LINE) * 0.5, w - 2.0 * ROW_IN, SEP_LINE);
            let line = crate::modules::widgets::px_snap(line, p.scale);
            p.fill_rect(line, crate::gfx::either(Color::white(0.14), Color::black(0.10)));
            continue;
        }
        let r = Rect::new(x + PANEL_PAD, ry, w - 2.0 * PANEL_PAD, rh);
        let on = hot == Some(Hit::Row(k)) && !picked_dark(k);
        menu_row(p, &st, x, r, m, k, on, armed, blue(), ROW_R, checks);
        if !m.dim {
            // (only the part in view can be clicked)
            let (a, b) = (r.y.max(panel.y), r.bottom().min(panel.bottom()));
            rows.push((Rect::new(r.x, a, r.w, b - a), k));
        }
    }
    if soft {
        p.pop_round_clip();
    }
    p.alpha = whole_a;
    (panel, rows)
}

/// A dropdown in the look of the control center: every group of rows (between the lines) is a glass card of its
/// own, with the blur behind it and the bending glass edge. Returns what `dropdown` does.
#[allow(clippy::too_many_arguments)]
fn dropdown_glass(
    p: &mut Painter,
    lay: &mut Lay,
    x: f32,
    top: f32,
    w: f32,
    items: &[It],
    hot: Option<Hit>,
    armed: Option<usize>,
) -> (Rect, Vec<(Rect, usize)>) {
    const GAP: f32 = 8.0;
    const PAD: f32 = 5.0;
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut fresh = true;
    for (k, m) in items.iter().enumerate() {
        if m.sep {
            fresh = true;
            continue;
        }
        if fresh {
            groups.push(Vec::new());
            fresh = false;
        }
        if let Some(g) = groups.last_mut() {
            g.push(k);
        }
    }
    let st = row_styles();
    let checks = has_checks(items);
    let mut rows = Vec::new();
    let mut y = top;
    let mut panel = Rect::new(x, top, w, 0.0);
    for g in &groups {
        let card = Rect::new(x, y, w, g.len() as f32 * ROW_H + 2.0 * PAD);
        tile(p, lay, card, 20.0);
        let mut ry = y + PAD;
        for &k in g {
            let r = Rect::new(x + 6.0, ry, w - 12.0, ROW_H);
            ry += ROW_H;
            let m = &items[k];
            menu_row(p, &st, x, r, m, k, hot == Some(Hit::Row(k)), armed, Color::white(0.20), ROW_H * 0.5, checks);
            if !m.dim {
                rows.push((r, k));
            }
        }
        panel = panel.union(&card);
        y += card.h + GAP;
    }
    (panel, rows)
}

/// A dropdown in the style that is chosen (glass cards, or the one plain panel with its own blur).
#[allow(clippy::too_many_arguments)]
fn menu_list(
    p: &mut Painter,
    key: Panel,
    lay: &mut Lay,
    cards: bool,
    x: f32,
    top: f32,
    w: f32,
    items: &[It],
    hot: Option<Hit>,
    armed: Option<usize>,
) -> (Rect, Vec<(Rect, usize)>) {
    if cards && !MAC_MENUS {
        dropdown_glass(p, lay, x, top, w, items, hot, armed)
    } else {
        // (p634: in the words of its sheet)
        let was = crate::gfx::ink();
        crate::gfx::set_ink(menu_sheet(GREY_HERE.with(|g| g.get())));
        let out = dropdown(p, key, x, top, w, items, hot, armed);
        crate::gfx::set_ink(was);
        glass(lay, out.0, LIST_R);
        // p567: the lists have the Control Center's liquid glass (the app's own clear blur with rich colour, bending
        // what is behind at the edge), not only Windows' plain blur
        lay.menus.push((out.0, LIST_R));
        out
    }
}

/// The square for the cover of the music playing: the picture when there is one (as on the notch), otherwise a
/// note on a grey square.
/// p629: another song's cover comes up over the last one.
fn art_box(p: &mut Painter, r: Rect, rad: f32) {
    thread_local! {
        /// The song whose cover shows, that cover, and the one before it while they change places.
        static COVER: std::cell::RefCell<(String, Option<ImageData>, Option<ImageData>)> =
            const { std::cell::RefCell::new((String::new(), None, None)) };
    }
    let (song, cover) = ART.lock().map(|g| (g.0.clone(), g.1.clone())).unwrap_or_default();
    let (was, k) = motion::words(Who::Bar, ("cover", 0), &song);
    let old = COVER.with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != song {
            c.2 = c.1.take();
            c.0 = song;
        }
        c.1.clone_from(&cover);
        if was.is_none() {
            c.2 = None;
        }
        c.2.clone()
    });
    let mut one = |img: Option<&ImageData>, a: f32| match img {
        Some(img) => p.image(img, r, rad, a),
        // p569: a plain light squircle (p627: as faint as Apple's in its Control Center: a tenth of white, the same all over;
        // p634: 0.13 on five pictures)
        None => p.fill_rounded(r, rad, Color::white(0.13 * a)),
    };
    if was.is_some() {
        // (the old one stays under the new one until that covers it, so what is behind never shows through)
        one(old.as_ref(), if old.is_some() && cover.is_some() { 1.0 } else { 1.0 - k });
    }
    one(cover.as_ref(), if was.is_some() { k } else { 1.0 });
}

/// p629: the name of the song and who plays it: another song's come up as the last one's go.
fn song_words(p: &mut Painter, name: (&str, Rect, &TextStyle), by: (&str, Rect, &TextStyle)) {
    for (n, (s, r, st)) in [name, by].into_iter().enumerate() {
        let (was, k) = motion::words(Who::Bar, ("song", n), s);
        p.text_to(was.as_deref(), s, k, r, st);
    }
}

/// p629: back, play or pause, next: play turns into pause and back, and each gives a little while it is held down.
fn play_key(p: &mut Painter, h: Hit, icon: Icon, r: Rect, c: Color) {
    let n = match h {
        Hit::Prev => 0,
        Hit::Play => 1,
        _ => 2,
    };
    let (was, k) = motion::symbol(Who::Bar, ("play", n), icon);
    p.icon_to(was, icon, k, r, c);
}

/// A glass tile of the control center.
fn tile(p: &Painter, lay: &mut Lay, r: Rect, rad: f32) {
    bglass(lay, r, rad);
    own_ink(p, r);
    lay.rims.push((r, rad));
    // (p607: the control that is growing into its menu: the menu's own panel is drawn over it already)
    if GROWING.with(|g| g.get()).is_some_and(|g| g.from == r) {
        return;
    }
    milk_clear(p, r, rad);
}

/// p634: on whole pixels, as all of Apple's are: at 100 % the tiles' tops lay between two pixels, and their one pixel of light on both.
fn cc_rect(x0: f32, col: usize, row: usize, w: usize, h: usize) -> Rect {
    crisp(Rect::new(
        x0 + col as f32 * (CC_COLW + CC_COLG),
        CC_TOP + row as f32 * (CC_ROWH + CC_ROWG),
        w as f32 * CC_COLW + (w - 1) as f32 * CC_COLG,
        h as f32 * CC_ROWH + (h - 1) as f32 * CC_ROWG,
    ))
}

/// Every side of it on a whole pixel (as it is while nothing was drawn yet).
fn crisp(r: Rect) -> Rect {
    let s = f32::from_bits(PX.load(Ordering::Relaxed));
    if s < 0.5 {
        return r;
    }
    let w = |v: f32| (v * s).round() / s;
    let (x, y) = (w(r.x), w(r.y));
    Rect::new(x, y, w(r.right()) - x, w(r.bottom()) - y)
}

/// The half-filled circle of dark mode, `k` times the size it has on a small button.
fn dark_glyph(p: &mut Painter, cx: f32, cy: f32, k: f32, c: Color) {
    p.stroke_circle(cx, cy, 13.0 * k, 2.6 * k, c);
    let half = p.path(|pb| {
        pb.move_to(cx, cy - 8.2 * k);
        for s in 0..=24 {
            let a = -std::f32::consts::FRAC_PI_2 - std::f32::consts::PI * s as f32 / 24.0;
            pb.line_to(cx + 8.2 * k * a.cos(), cy + 8.2 * k * a.sin());
        }
        pb.close();
    });
    if let Some(g) = half {
        p.fill_geometry(&g, c);
    }
}

/// p609: a control that is on: its circle and its symbol. Over something light a blue circle with a white symbol, as in the
/// light Control Center (a white circle would not show on light glass); the ones without a colour turn dark.
fn on_inks(tinted: bool) -> (Color, Color) {
    use crate::gfx::either;
    let white = Color::white(1.0);
    if tinted {
        (either(white, blue()), either(blue(), white))
    } else {
        let dark = Color::rgba(0.10, 0.10, 0.12, 1.0);
        (either(white, dark), either(dark, white))
    }
}

/// p609: the soft circle behind a symbol, `a` strong on dark glass.
fn soft_circle(a: f32) -> Color {
    // (p616: 0.10 before, a grey patch on light glass)
    crate::gfx::either(Color::white(a), Color::black(0.07))
}

/// What a tile looks like while the controls are being edited: a remove badge in its corner, `a` of it.
fn edit_chrome(p: &mut Painter, lay: &mut Lay, r: Rect, rad: f32, remove: Hit, a: f32) {
    if a <= 0.004 {
        return;
    }
    let old = p.alpha;
    p.alpha = old * a;
    // (p622: on the curve of its corner, as Apple's, however big the tile is: on a large one it stood well inside)
    let off = rad.min(r.w * 0.5).min(r.h * 0.5) * 0.25 + 1.0;
    let (bx, by) = (r.x + off, r.y + off);
    // (macOS 26: the tile stays as it is; a light grey badge with a dark minus sits on its corner)
    if cc26() {
        // (p622: the same on every tile, whatever colour its words are)
        crate::gfx::raw(|| {
            p.fill_circle(bx, by + 1.0, 11.0, Color::black(0.20));
            p.fill_circle(bx, by, 10.5, Color::rgba(0.88, 0.88, 0.90, 0.97));
            p.line(bx - 5.0, by, bx + 5.0, by, 2.2, Color::rgba(0.20, 0.20, 0.22, 1.0));
        });
    } else {
        p.fill_rounded(r, rad, Color::white(0.05));
        p.fill_circle(bx, by, 11.0, Color::rgba(0.12, 0.12, 0.14, 0.96));
        p.stroke_circle(bx, by, 10.5, 1.0, Color::white(0.35));
        p.line(bx - 5.0, by, bx + 5.0, by, 2.2, Color::white(0.95));
    }
    p.alpha = old;
    if a > 0.5 {
        lay.hits.push((Rect::centered(bx, by, 28.0, 28.0), remove));
    }
}

/// p622: the grip in the lower right corner of the control under the pointer, as Apple's: a thick white line on the curve of that
/// corner, `a` of it. Dragged, it changes the control's size.
fn grip(p: &Painter, r: Rect, rad: f32, a: f32) {
    if a <= 0.004 {
        return;
    }
    let rad = rad.min(r.w * 0.5).min(r.h * 0.5);
    let (cx, cy) = (r.right() - rad, r.bottom() - rad);
    crate::gfx::raw(|| {
        // (a soft shade under it, so it shows on a white page too)
        // (the angles are from the top, clockwise: the corner's middle is at 135)
        let (from, over) = (108f32.to_radians(), 54f32.to_radians());
        p.arc(cx, cy + 0.8, rad, from, over, 7.0, Color::black(0.16 * a));
        p.arc(cx, cy, rad, from, over, 5.5, Color::rgba(0.97, 0.97, 1.0, 0.97 * a));
    });
}

/// A glass button (Edit Controls, Done, Add Widget).
fn pill(p: &mut Painter, lay: &mut Lay, r: Rect, label: &str, lit: bool, h: Hit) {
    let rad = r.h * 0.5;
    bglass(lay, r, rad);
    own_ink(p, r);
    lay.rims.push((r, rad));
    milk_clear(p, r, rad);
    if lit {
        p.fill_rounded(r, rad, Color::white(0.08));
    }
    // (p622: Apple's: a little smaller, and a soft grey-white)
    p.text(label, r, &TextStyle::new(14.0, Color::white(if lit { 0.97 } else { 0.80 })).medium().center());
    lay.hits.push((r, h));
}

/// iOS 27's tall slider: the tile is the track, white fills it from the bottom, and the symbol sits at the
/// bottom (a yellow sun, a blue speaker, while the white is under them).
#[allow(clippy::too_many_arguments)]
fn ios_slider(p: &mut Painter, lay: &mut Lay, r: Rect, rad: f32, v: f32, sound: bool, h: Hit, edit: bool) {
    let v = v.clamp(0.0, 1.0);
    if v > 0.001 {
        // (p624: exactly over the grey glass under it)
        let r = if GREY_HERE.with(|g| g.get()) != 0 { crate::modules::widgets::px_snap(r, p.scale) } else { r };
        if let Some(g) = p.path(|b| b.smooth_rounded_rect(r, rad)) {
            let f = 1.0 - v;
            // (p609: on light glass the level is blue: white would not show on it)
            let of = |a: f32| crate::gfx::either(Color::white(a), blue().with_a(a));
            let (clear, white) = (of(0.0), of(0.96));
            p.fill_geometry_vgrad(
                &g,
                r.y,
                r.bottom(),
                &[(0.0, clear), (f, clear), ((f + 0.002).min(1.0), white), (1.0, white)],
            );
        }
    }
    let ic = Rect::centered(r.cx(), r.bottom() - 30.0, 26.0, 26.0);
    let covered = v * r.h > 30.0 + 6.0;
    let (icon, on) = if sound {
        (if v <= 0.01 { Icon::Mute } else { Icon::Volume }, Color::rgba(0.20, 0.67, 0.86, 1.0))
    } else {
        (Icon::Brightness, Color::rgba(1.0, 0.78, 0.0, 1.0))
    };
    // (p622: with icons in one colour the symbol was white on the white level: nothing to be seen. It is dark there.)
    let on = if crate::ui::mono_icons() { Color::rgba(0.17, 0.17, 0.18, 0.92) } else { on };
    let c = if covered { crate::gfx::either(on, Color::white(0.97)) } else { Color::white(0.85) };
    let (was, k) = motion::symbol(Who::Bar, ("tall", usize::from(sound)), icon);
    if was.is_some() {
        p.icon_to(was, icon, k, ic, c);
    } else {
        p.icon_keep(icon, ic, c);
    }
    if !edit {
        lay.tracks.push((r, h));
        lay.hits.push((r, h));
    }
}

fn mix_rect(a: Rect, b: Rect, k: f32) -> Rect {
    let m = |a: f32, b: f32| a + (b - a) * k;
    Rect::new(m(a.x, b.x), m(a.y, b.y), m(a.w, b.w), m(a.h, b.h))
}

/// p622: where the things on a Now Playing tile are in one of its sizes.
#[derive(Clone, Copy)]
struct Player {
    art: Rect,
    art_a: f32,
    name: Rect,
    by: Rect,
    words: f32,
    /// Back, play and next: the middle, how big, how much of it shows.
    keys: [(f32, f32, f32, f32); 3],
}

fn player_at(sz: Sz, r: Rect) -> Player {
    let key = |x: f32, y: f32| (x, y, 24.0, 1.0);
    // p633: the big tile's things where Apple's are, on seven pictures of it (in points: the picture 13.5 in and 13 down, 40 wide; the
    // words' middle 80 down; the three buttons at 29.5, 71 and 111, 110.7 down, play 17.5 x 20 and the others 22 x 12.5)
    let pt = 1.2417;
    match sz {
        // (a round play button)
        Sz::S => Player {
            art: Rect::centered(r.cx(), r.cy(), 40.0, 40.0),
            art_a: 0.0,
            name: Rect::new(r.x + 19.0, r.cy() - 25.0, 142.0, 30.0),
            by: Rect::new(r.x + 19.0, r.cy() - 4.0, 142.0, 30.0),
            words: 0.0,
            keys: [(r.cx() - 24.0, r.cy(), 20.0, 0.0), (r.cx(), r.cy(), 30.0, 1.0), (r.cx() + 24.0, r.cy(), 20.0, 0.0)],
        },
        Sz::L => Player {
            // (p634: pixel on pixel: the picture 14 in and 14 down; the words and the buttons as their own shapes lie in their boxes)
            art: crisp(Rect::new(r.x + 14.0 * pt, r.y + 14.0 * pt, 40.0 * pt, 40.0 * pt)),
            art_a: 1.0,
            name: Rect::new(r.x + 14.5 * pt, r.y + 83.8, (r.w - 30.0).max(20.0), 30.0),
            by: Rect::new(r.x + 14.5 * pt, r.y + 102.8, (r.w - 30.0).max(20.0), 30.0),
            words: 1.0,
            keys: [(30.2, 111.7), (68.6, 111.2), (109.5, 111.7)]
                .map(|(x, y)| (r.x + x * pt, r.y + r.h * (y * pt / 174.0), 33.0, 1.0)),
        },
        Sz::M => Player {
            art: Rect::new(r.x + 11.0, r.cy() - 29.25, 58.5, 58.5),
            art_a: 1.0,
            name: Rect::new(r.x + 80.0, r.cy() - 25.0, (r.w - 220.0).max(20.0), 30.0),
            by: Rect::new(r.x + 80.0, r.cy() - 4.0, (r.w - 220.0).max(20.0), 30.0),
            words: 1.0,
            keys: [120.0, 80.0, 38.0].map(|x| key(r.right() - x, r.cy())),
        },
    }
}

/// p622: where the things on a button are in one of its sizes: the circle behind the symbol (its middle, how wide, how much of it
/// shows while the control is off), the symbol, and the words.
#[derive(Clone, Copy)]
struct Button {
    c: (f32, f32),
    d: f32,
    ring: f32,
    icon: f32,
    glyph: f32,
    name: Rect,
    sub: Rect,
    words: f32,
}

fn button_at(sz: Sz, r: Rect, alone: bool) -> Button {
    let line = |x: f32, y: f32, w: f32| Rect::new(x, y, w.max(20.0), 30.0);
    match sz {
        Sz::S => {
            // (the whole of it is the circle when it is on; its middle stays where it is while the tile grows)
            let (w, h) = (r.w.min(CC_COLW + 0.5), r.h.min(CC_ROWH));
            let m = if r.w - w < 1.0 && r.h - h < 1.0 { (r.cx(), r.cy()) } else { (r.x + w * 0.5, r.y + h * 0.5) };
            let (name, sub) = (line(r.x + 70.1, m.1 - 25.0, r.w - 75.5), line(r.x + 70.1, m.1 - 4.4, r.w - 75.5));
            // (p633: Apple's round ones: 23 points across, on six pictures; ours were 18.6)
            Button { c: m, d: r.w.min(w), ring: 0.0, icon: 35.0, glyph: 1.0, name, sub, words: 0.0 }
        }
        Sz::M => {
            let tw = r.w - 75.5;
            let name =
                if alone { Rect::new(r.x + 70.1, r.y, tw.max(20.0), r.h) } else { line(r.x + 70.1, r.cy() - 25.0, tw) };
            Button {
                // (as wide as Apple's, and as far from the end of the capsule)
                c: (r.x + 17.5 + 22.5, r.cy()),
                d: 45.0,
                ring: 1.0,
                // (p633: its Wi-Fi 19.4 x 14 points, Bluetooth 11 x 17.7, moon 17 x 17, on seven pictures: a sixth larger than ours)
                icon: 45.0 * 0.61,
                glyph: 45.0 / 62.0,
                name,
                sub: line(r.x + 70.1, r.cy() - 4.4, tw),
                words: 1.0,
            }
        }
        Sz::L => Button {
            c: (r.x + 19.0 + 29.0, r.y + 19.0 + 29.0),
            d: 58.0,
            ring: 1.0,
            icon: 58.0 * 0.61,
            glyph: 58.0 / 62.0,
            name: line(r.x + 19.0, r.bottom() - 66.0, r.w - 30.0),
            sub: line(r.x + 19.0, r.bottom() - 44.0, r.w - 30.0),
            words: 1.0,
        },
    }
}

/// One control, in its place and size.
#[allow(clippy::too_many_arguments)]
fn draw_ctl(
    p: &mut Painter,
    lay: &mut Lay,
    hot: Option<Hit>,
    i: usize,
    c: Ctl,
    sz: Sz,
    r: Rect,
    volume: f32,
    brightness: f32,
    battery: Option<(u8, bool)>,
    edit: bool,
    // p622: the size it is changing from and how far; how much of its badge and of its grip shows; whether it is held up under
    // the pointer
    from: Option<(Sz, f32)>,
    (mark, pull): (f32, f32),
    held_up: bool,
) {
    let white = Color::white(0.97);
    // (Apple's sizes, as measured on its Control Center)
    // (p633: its words 3 % larger than ours, and the lower line as white as the upper: "Bluetooth" 55.5 points wide and "On" beside it, on
    // seven pictures)
    // (p634: once more, pixel on pixel on four of them: the upper line is bold and a tenth short of white on dark glass, all white on light;
    // the lower one a good half point larger)
    let title = TextStyle::new(14.8, cc_soft(0.90)).weight(700);
    let subst = TextStyle::new(13.6, cc_soft(if cc26() { 0.92 } else { 0.55 })).medium();
    let own = own_hit(c);
    let hov = !edit && hot.is_some() && (hot == Some(Hit::Tile(i)) || hot == own);
    // (Sound and Display as wide cards: Apple's gentler corners, not a capsule)
    let round = |s: Sz| {
        if matches!(c, Ctl::Sound | Ctl::Display) && s != Sz::L {
            (r.h * 0.35).clamp(14.0, 28.0)
        } else {
            (r.w.min(r.h) * 0.5).min(40.0)
        }
    };
    let rad = from.map_or(round(sz), |(was, k)| round(was) + (round(sz) - round(was)) * k);
    // Liquid Glass: a held button swells and goes softly back when let go; a dragged slider swells a little
    let press = CC_PRESS.lock().ok().and_then(|g| *g);
    let drag = matches!((c, CC_DRAG.load(Ordering::Relaxed)), (Ctl::Sound, 1) | (Ctl::Display, 2));
    let held = !edit && (drag || (press.is_some() && (press == Some(Hit::Tile(i)) || press == own)));
    // (p628: a small round one swells by a fifth, as Apple's does)
    let small = r.w.max(r.h) < 90.0;
    let most = if small { 1.21 } else { 1.13 };
    let (jk, jv) = cc_jelly(
        i,
        if !held {
            1.0
        } else if drag {
            1.06
        } else {
            most
        },
    );
    // (p607: a control beside one that is growing into its menu makes way for it)
    p.alpha *= grown_near(r);
    let jprev = if (jk - 1.0).abs() > 0.0005 {
        if let Ok(mut g) = CC_BULGE.lock() {
            g.push((r, jk));
        }
        Some(p.push_scale(jk, r.cx(), r.cy()))
    } else {
        None
    };
    tile(p, lay, r, rad);
    // (Apple's interactive light on a tile under the pointer: it comes and goes softly)
    touch_light(p, r, rad, r.w.max(r.h) * 0.9, if hov { 0.13 } else { 0.0 });
    if jk > 1.0 || held {
        // and it glows while it is held
        let jl = crate::glasscap::jelly();
        let k = if jl > 0.05 {
            ((jk - 1.0) / ((most - 1.0) * jl)).min(1.0)
        } else if held {
            1.0
        } else {
            0.0
        };
        // (light from where it is pressed, spreading out over the glass)
        match crate::gfx::pointer() {
            Some((lx, ly)) => {
                let (lx, ly) = (lx.clamp(r.x, r.right()), ly.clamp(r.y, r.bottom()));
                p.glow_rounded(r, rad, lx, ly, r.w.max(r.h) * 1.15, 0.30 * k, 0.5 * k)
            }
            None => p.fill_rounded(r, rad, Color::white(k * 0.10)),
        }
    }
    if !held_up {
        lay.hits.push((r, Hit::Tile(i)));
    }
    // (p628: what is on a small one is a breath out of focus while it swells and shrinks, as Apple's; still, it is sharp)
    let blur = if small { 3.0 * (jv.abs() / 2.3).min(1.0) } else { 0.0 };
    let soft = if blur > 0.25 { p.begin_soft() } else { None };
    // (p622: from the size it had to the one it gets: what both have glides, the rest fades)
    let (was, k) = from.unwrap_or((sz, 1.0));
    let mix = |a: f32, b: f32| a + (b - a) * k;
    let a0 = p.alpha;
    match c {
        Ctl::Display | Ctl::Sound => {
            let (name, v, h) =
                if c == Ctl::Display { ("Display", brightness, Hit::Display) } else { ("Sound", volume, Hit::Sound) };
            let v = level_now(v, c == Ctl::Sound);
            // (how much of the tall one shows, and how much of the wide one's own button)
            let tall = mix(f32::from(u8::from(was == Sz::L)), f32::from(u8::from(sz == Sz::L)));
            let wide = |s: Sz| f32::from(u8::from(s == Sz::M && c == Ctl::Sound));
            let own = mix(wide(was), wide(sz));
            if tall > 0.004 {
                p.alpha = a0 * tall;
                ios_slider(p, lay, r, rad, v, c == Ctl::Sound, h, edit || sz != Sz::L);
            }
            if tall < 0.996 {
                p.alpha = a0 * (1.0 - tall);
                // (p622: the small one has its name above its line too, as Apple's)
                p.text(name, Rect::new(r.x + 19.0, r.y + 7.5, (r.w - 34.0).clamp(20.0, 200.0), 30.0), &title);
                let left = 44.0;
                let right = 47.5 + 45.0 * own;
                // (p629: the line and its groove as they were before 628, as asked)
                let track = Rect::new(r.x + left, r.y + 47.0, (r.w - left - right).max(8.0), 8.0);
                // Apple's Liquid Glass slider: the knob lifts into a glass lens while it is dragged
                let fill = slider_ink(crate::modules::widgets::GLASS_GREY).0;
                crate::modules::widgets::knob_show(cc_show(h, hov || hot == Some(h) || drag));
                if cc26() {
                    thin_slider(p, track, v, cc_lift(h));
                } else {
                    let track_bg = slider_ink(groove()).1;
                    crate::modules::widgets::glass_slider(
                        p,
                        track,
                        v,
                        cc_lift(h),
                        fill,
                        track_bg,
                        (28.0, 20.0),
                        TILE_BEHIND,
                    );
                }
                let (small, big) =
                    if c == Ctl::Display { (Icon::Brightness, Icon::Brightness) } else { (Icon::Mute, Icon::Volume) };
                p.icon_solid(small, Rect::centered(r.x + 25.0, track.cy(), 19.0, 19.0), white);
                p.icon_solid(big, Rect::centered(track.right() + 22.0, track.cy(), 23.5, 23.5), white);
                if own > 0.004 {
                    let b0 = p.alpha;
                    p.alpha = b0 * own;
                    let out = Rect::centered(r.right() - 29.0, r.y + 52.0, 35.0, 35.0);
                    if clear_glass() {
                        p.fill_circle(out.cx(), out.cy(), 17.5, soft_circle(0.22));
                    }
                    p.icon(Icon::Headphones, out.center_square(20.0), white);
                    p.alpha = b0;
                }
                if !edit && sz != Sz::L {
                    lay.tracks.push((track.inset_xy(0.0, -10.0), h));
                    lay.hits.push((Rect::new(r.x, r.y + 28.0, r.w, r.h - 28.0), h));
                }
            }
        }
        Ctl::Media => {
            let (mt, ma, playing) = MEDIA.lock().map(|m| m.clone()).unwrap_or_default();
            let mt_empty = mt.is_empty();
            let name = if mt_empty { "Not Playing".to_string() } else { mt };
            let play_icon = if playing { Icon::Pause } else { Icon::Play };
            let (a, b) = (player_at(was, r), player_at(sz, r));
            let art_a = mix(a.art_a, b.art_a);
            if art_a > 0.004 {
                p.alpha = a0 * art_a;
                let art = mix_rect(a.art, b.art, k);
                art_box(p, art, art.w * 0.25);
            }
            let words = mix(a.words, b.words);
            if words > 0.004 {
                p.alpha = a0 * words * words;
                song_words(p, (&name, mix_rect(a.name, b.name, k), &title), (&ma, mix_rect(a.by, b.by, k), &subst));
            }
            let keys = [(Icon::Prev, Hit::Prev), (play_icon, Hit::Play), (Icon::Next, Hit::Next)];
            // (p633: with nothing playing Apple's are only a breath of white: a good third, on seven pictures. They still work.)
            let live = motion::soft(Who::Bar, ("a song", 0), f32::from(u8::from(!mt_empty)), motion::SMOOTH);
            for ((icon, h), (u, v)) in keys.into_iter().zip(a.keys.into_iter().zip(b.keys)) {
                let show = mix(u.3, v.3);
                if show <= 0.004 {
                    continue;
                }
                p.alpha = a0 * show;
                let (x, y, d) = (mix(u.0, v.0), mix(u.1, v.1), mix(u.2, v.2));
                let ink = if hot == Some(h) { Color::white(1.0) } else { Color::white(0.38 + 0.59 * live) };
                play_key(p, h, icon, Rect::centered(x, y, d, d), ink);
                if !edit && v.3 > 0.5 && sz != Sz::S {
                    lay.hits.push((Rect::centered(x, y, 34.0, 28.0), h));
                }
            }
        }
        _ => {
            let (icon, name, subtitle, on) = ctl_info(c, battery);
            let blue_ink = matches!(c, Ctl::Wifi | Ctl::Bluetooth) || (cc26() && c == Ctl::AirDrop);
            let alone = subtitle.is_empty();
            let (a, b) = (button_at(was, r, alone), button_at(sz, r, alone));
            // (p629: it goes on and off softly: the white circle comes up as its symbol takes its colour, and turns round half way if it is
            // pressed again)
            let of = c as usize;
            let lit = motion::soft(Who::Bar, ("on", of), f32::from(u8::from(on)), motion::SNAPPY);
            let c = (mix(a.c.0, b.c.0), mix(a.c.1, b.c.1));
            let (d, ring) = (mix(a.d, b.d), mix(a.ring, b.ring));
            // (as in the screenshot: on is a white circle with the symbol in colour; off a lighter glass circle behind the
            // symbol, as Apple's Focus; a small one has none)
            let (fill, ink) = on_inks(blue_ink);
            for (circle, much) in [(soft_circle(0.22), ring * (1.0 - lit)), (fill, lit)] {
                if much > 0.004 {
                    p.alpha = a0 * much;
                    p.fill_circle(c.0, c.1, d * 0.5, circle);
                }
            }
            let ir = Rect::centered(c.0, c.1, mix(a.icon, b.icon), mix(a.icon, b.icon));
            // (p634: Bluetooth's sign stands with its stem in the middle of the circle, as Apple's: ours lay a little to the right)
            let ir = if icon == Some(Icon::Bluetooth) { ir.translate(ir.w * -0.03, 0.0) } else { ir };
            let turn = icon.map(|ic| motion::symbol(Who::Bar, ("sign", of), ic));
            for (ink, lit, much) in [(white, false, 1.0 - lit), (ink, true, lit)] {
                if much <= 0.004 {
                    continue;
                }
                p.alpha = a0 * much;
                match icon.zip(turn) {
                    Some((ic, (was, t))) if was.is_some() => p.icon_to(was, ic, t, ir, ink),
                    // (the blue symbol keeps its blue, even in the monochrome look)
                    Some((ic, _)) if lit && blue_ink && ic != Icon::Wifi => p.icon_keep(ic, ir, ink),
                    Some((ic, _)) => p.icon_solid(ic, ir, ink),
                    None => dark_glyph(p, c.0, c.1, mix(a.glyph, b.glyph), ink),
                }
            }
            p.alpha = a0;
            // (words that go somewhere else are gone on the way there)
            let far = a.words > 0.5 && b.words > 0.5;
            let words = if far { (2.0 * k - 1.0).abs() } else { mix(a.words, b.words).powi(2) };
            let at = if b.words > 0.5 && (k >= 0.5 || !far) { b } else { a };
            if words > 0.004 {
                p.alpha = a0 * words;
                p.text(name, at.name, &title);
                if !alone {
                    let (was, t) = motion::words(Who::Bar, ("under", of), &subtitle);
                    p.text_to(was.as_deref(), &subtitle, t, at.sub, &subst);
                }
            }
            if let (false, Some(h), true) = (edit, own, sz != Sz::S) {
                lay.hits.push((Rect::centered(c.0, c.1, d, d), h));
            }
        }
    }
    p.alpha = a0;
    if !held_up {
        edit_chrome(p, lay, r, rad, Hit::Remove(i), mark);
        if edit {
            grip(p, r, rad, pull);
            // (on the curve of its corner, as big as a finger tip)
            if ctl_sizes(c).len() > 1 && mark > 0.5 {
                let off = rad.min(r.w * 0.5).min(r.h * 0.5) * 0.293;
                lay.hits.push((Rect::centered(r.right() - off, r.bottom() - off, 30.0, 30.0), Hit::Grip(i)));
            }
        }
    }
    if let Some(s) = soft {
        p.end_soft(s, blur);
    }
    if let Some(prev) = jprev {
        p.pop_local(prev);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_control(
    p: &mut Painter,
    win_w: f32,
    hot: Option<Hit>,
    volume: f32,
    brightness: f32,
    ctls: &[(Ctl, Sz)],
    edit: bool,
    // p622: how much of the edit mode's marks shows (its badges and its free places; the Edit Controls button is the rest)
    show: f32,
    battery: Option<(u8, bool)>,
    lay: &mut Lay,
) {
    let x0 = win_w - 380.0;
    let sizes: Vec<Cell> = ctls.iter().map(|&(c, s)| ctl_dims(c, s)).collect();
    let spots = ctl_spots(ctls);
    let held = lifted().filter(|_| edit);
    let is_held = |i: usize| held.is_some_and(|l| l.c == ctls[i].0);
    let place = |i: usize| spots[i].map(|(col, row)| cc_rect(x0, col, row, sizes[i].0, sizes[i].1));
    let bottom = (0..ctls.len()).filter_map(place).map(|r| r.bottom()).fold(CC_TOP - 17.5, f32::max);
    // p622: the pieces of glass, each always in the same place in the list: the gallery's, the button's under the controls, then
    // the controls'
    let base = lay.glass.len();
    let mut own: Vec<(Rect, f32, f32)> = vec![(Rect::default(), 0.0, 0.0); 2];
    let put = |own: &mut Vec<(Rect, f32, f32)>, lay: &mut Lay, at: usize, k: f32| {
        if let Some((r, rad, op)) = lay.glass.drain(base..).next() {
            own.resize(own.len().max(at + 1), (Rect::default(), 0.0, 0.0));
            own[at] = (r, rad, op * k);
        }
    };
    let a_all = p.alpha;
    // the free places first: everything else lies over them
    let mut slot_bottom = bottom;
    let old_look = !cc26();
    if !old_look {
        let mut free = [false; 4 * CC_ROWS];
        let mut last = 0usize;
        let mut taken = [false; 4 * CC_ROWS];
        let mut take = |(col, row): Cell, (w, h): Cell| {
            (row..(row + h).min(CC_ROWS)).for_each(|r| (col..(col + w).min(4)).for_each(|c| taken[r * 4 + c] = true));
        };
        for (i, spot) in spots.iter().enumerate() {
            let Some(at) = *spot else { continue };
            last = last.max(at.1 + sizes[i].1);
            if !is_held(i) {
                take(at, sizes[i]);
            }
        }
        let shape = held.filter(|l| l.placed);
        if let Some(l) = shape {
            take(l.cell, ctl_dims(l.c, l.sz));
        }
        // (two more rows under the controls)
        let rows = (last + 2).min(cc_rows());
        if edit {
            (0..rows * 4).for_each(|i| free[i] = !taken[i]);
        }
        let on = hot.filter(|_| edit && held.is_none()).and_then(|h| match h {
            Hit::Tile(i) | Hit::Grip(i) | Hit::Remove(i) => ctls.get(i).map(|k| k.0),
            _ => None,
        });
        let on = SIZING.lock().ok().and_then(|g| g.map(|s| s.0)).or(on);
        let m = marks(held.is_some(), on, &free);
        MARKS_NOW.with(|k| k.set((m.0, m.1)));
        panel_ink();
        if show > 0.004 {
            for (i, a) in m.2.iter().enumerate() {
                let r = cc_rect(x0, i % 4, i / 4, 1, 1);
                if free[i] {
                    slot_bottom = slot_bottom.max(r.bottom());
                }
                if *a > 0.004 {
                    // macOS 26: the free places of the grid show as faint round glass
                    p.alpha = a_all * show * a;
                    p.fill_circle(r.cx(), r.cy(), r.w * 0.5, gal_soft(0.13));
                    p.stroke_circle(r.cx(), r.cy(), r.w * 0.5 - 0.5, 1.0, Color::white(0.12));
                }
            }
            if let Some(l) = shape {
                // p622: where the control under the pointer goes when it is let go
                let (w, h) = ctl_dims(l.c, l.sz);
                let r = cc_rect(x0, l.cell.0, l.cell.1, w, h);
                p.alpha = a_all * show;
                p.fill_rounded(r, (r.w.min(r.h) * 0.5).min(40.0), gal_soft(0.20));
            }
            p.alpha = a_all;
        }
    } else {
        MARKS_NOW.with(|k| k.set((1.0, None)));
    }
    let (badge, grip_on) = MARKS_NOW.with(|k| k.get());
    let pull_of = |c: Ctl| grip_on.filter(|g| g.0 == c).map_or(0.0, |g| g.1);
    let over = held.map(|l| l.rect());
    for (i, &(c, sz)) in ctls.iter().enumerate() {
        let Some(to) = place(i).filter(|_| !is_held(i)) else { continue };
        let (r, from, shows) = glide(c, sz, to, edit);
        // (a control under the one that is held up steps back, so the two are not read as one)
        let under = over.map_or(0.0, |o| {
            let (w, h) = (r.right().min(o.right()) - r.x.max(o.x), r.bottom().min(o.bottom()) - r.y.max(o.y));
            (w.max(0.0) * h.max(0.0) / (r.w * r.h).max(1.0) * 2.0).min(1.0)
        });
        p.alpha = a_all * shows * (1.0 - 0.75 * under);
        let mark = (show * badge, pull_of(c) * show);
        draw_ctl(p, lay, hot, i, c, sz, r, volume, brightness, battery, edit, from, mark, false);
        p.alpha = a_all;
        put(&mut own, lay, 2 + seat(c, ctls), shows);
    }
    panel_ink();
    let lit = |h: Hit| hot == Some(h);
    let mut end = slot_bottom + 10.0;
    if edit && old_look {
        let y = bottom + 17.5;
        let add = Rect::new(x0 + 25.0, y, 150.0, 28.5);
        let done = Rect::new(x0 + 190.0, y, 147.5, 28.5);
        pill(p, lay, add, "Add Control", lit(Hit::AddCtl), Hit::AddCtl);
        put(&mut own, lay, 1, 1.0);
        pill(p, lay, done, "Done", lit(Hit::DoneC), Hit::DoneC);
        put(&mut own, lay, 2 + CC_ROWS * 4, 1.0);
        lay.add = add;
        panel_ink();
        p.text(
            "Click to resize \u{b7} Drag to move",
            Rect::new(x0, y + 34.0, 362.5, 24.0),
            &TextStyle::new(14.0, cc_soft(0.5)).medium().center(),
        );
        end = y + 58.0;
    } else {
        let r = Rect::new(x0 + 123.0, bottom + 20.0, 116.5, 29.0);
        // (p622: it fades out as the edit mode's marks come, and back in as they go)
        let left = if old_look { 1.0 } else { 1.0 - show } * grown_near(r);
        if left > 0.004 {
            p.alpha = a_all * left;
            let n = lay.hits.len();
            pill(p, lay, r, "Edit Controls", lit(Hit::EditControls), Hit::EditControls);
            put(&mut own, lay, 1, if old_look { 1.0 } else { 1.0 - show });
            if left < 0.6 || edit {
                lay.hits.truncate(n);
            }
            p.alpha = a_all;
        }
        if edit {
            lay.add = Rect::new(x0 + 112.5, slot_bottom + 17.5, 137.5, 28.5);
        } else {
            end = r.bottom();
        }
    }
    // the control that is held up, over everything
    if let Some(l) = held {
        let r = l.rect();
        let i = ctls.iter().position(|k| k.0 == l.c).unwrap_or(ctls.len());
        p.shadow(r.translate(0.0, 6.0), (r.w.min(r.h) * 0.5).min(40.0), 0.30);
        draw_ctl(p, lay, None, i, l.c, l.sz, r, volume, brightness, battery, true, None, (0.0, 0.0), true);
        put(&mut own, lay, 2 + seat(l.c, ctls), 1.0);
        glide_from(l.c, l.sz, r);
    }
    lay.glass.truncate(base);
    lay.glass.extend(own);
    // (the size menu of a control: where it is drawn, over everything)
    let menu_at = if edit { None } else { SIZE_MENU.lock().ok().and_then(|g| *g) }.and_then(|i| {
        let &(c, cur) = ctls.get(i)?;
        Some((spots.get(i).and_then(|_| place(i))?, c, cur))
    });
    if let Ok(mut g) = SIZE_MENU_AT.lock() {
        *g = menu_at;
    }
    lay.panel = Rect::new(x0, CC_TOP, 362.5, end - CC_TOP);
    // (p633: Apple's ends half way to "Edit Controls")
    lay.back = Rect::new(x0, CC_TOP, 362.5, bottom + 27.0 - CC_TOP);
    CC_H.store((end - CC_TOP).to_bits(), Ordering::Relaxed);
}

thread_local! {
    /// p622: how much of the badges, and of which control's grip, shows this frame.
    static MARKS_NOW: std::cell::Cell<(f32, Option<(Ctl, f32)>)> = const { std::cell::Cell::new((1.0, None)) };
}

/// p608: how the rows between two lines of a control's menu are drawn. p610: all of it on one plain sheet, as Apple's Control
/// Center opens its controls: the switch beside the page's name, rows with a round symbol, the same in the bar's look (a
/// network), the levels written under the slider, two little screens to choose from, capsules side by side, round buttons.
/// p611: what a control can do is a round button with its name under it, as the Control Center's own (`Round`: so many beside each
/// other); what is chosen from (a network, a device, a Focus) is a list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Switch,
    List,
    Rows,
    Ticks,
    Looks,
    Pair,
    Grid(usize),
    Round(usize),
}

/// p608: one group of a page: its rows (first, one past the last), whether the first is its heading, how it is drawn, and
/// where it goes (its top below the page's start, and how tall one row or button of it is).
#[derive(Clone, Copy, Debug)]
struct Group {
    from: usize,
    to: usize,
    head: bool,
    kind: Kind,
    y: f32,
    row: f32,
    /// p611: it stays where it is while the rest scrolls (the switch, and what is at the page's foot).
    still: bool,
}

/// p608: a control's page as it is laid out now: its groups, how tall the picture at its top is, how tall all of it is, and
/// the room it has.
#[derive(Default)]
struct Page {
    groups: Vec<Group>,
    /// How tall each row of the menu is when it is a plain row.
    tall: Vec<f32>,
    /// Where along the slider the levels written under it are (0 - 1).
    tick: Vec<f32>,
    hero: f32,
    full: f32,
    room: f32,
}

thread_local! {
    static PAGE: std::cell::RefCell<Page> = std::cell::RefCell::new(Page::default());
}

/// The bar at a page's top (back, the control's name, and its switch or how much it is).
const PAGE_HEAD: f32 = 64.0;
/// Between two groups (a thin line lies in the middle of it), between two capsules, a group's heading, under the last group.
const PAGE_GAP: f32 = 17.0;
const CAPSULE_GAP: f32 = 10.0;
const PAGE_TITLE: f32 = 28.0;
const PAGE_FOOT: f32 = 10.0;
/// p610: the one left edge of a page: its name and the names of its rows begin here; a round symbol's middle, and where what
/// has no symbol begins.
const LIST_IN: f32 = 63.0;
const LIST_MID: f32 = 35.0;
const PAGE_IN: f32 = 20.0;
/// How far a row's light stays from the sheet's edge, and its corners (one centre with the sheet's own).
const LIT_IN: f32 = 8.0;
const LIT_R: f32 = MENU_R - LIT_IN;
/// The slider's part of the page, and where its line begins and ends.
const LEVEL_H: f32 = 58.0;
const TRACK_IN: f32 = 52.0;

impl Group {
    /// How many lines of it there are (without its heading).
    fn lines(&self) -> usize {
        let n = self.to - self.from - usize::from(self.head);
        match self.kind {
            Kind::List | Kind::Rows => n,
            Kind::Grid(c) | Kind::Round(c) => n.div_ceil(c),
            Kind::Switch | Kind::Ticks | Kind::Looks | Kind::Pair => 1,
        }
    }

    /// How tall one line of it is with `s` (0 - 1) of the room there is to spare (a plain row: how much taller than in a menu).
    fn line(&self, s: f32) -> f32 {
        let (a, b) = match self.kind {
            Kind::Switch => (PAGE_HEAD, PAGE_HEAD),
            Kind::List => (44.0, 74.0),
            Kind::Rows => (1.0, 1.30),
            Kind::Ticks => (28.0, 28.0),
            Kind::Looks => (112.0, 190.0),
            Kind::Pair => (46.0, 54.0),
            Kind::Grid(_) => (58.0, 92.0),
            // (three beside each other are a page's foot, or a choice of three)
            Kind::Round(3) => (86.0, 112.0),
            Kind::Round(_) => (84.0, 168.0),
        };
        a + (b - a) * s
    }

    fn high(&self, tall: &[f32], s: f32) -> f32 {
        let (n, h) = (self.lines() as f32, self.line(s));
        (if self.head { PAGE_TITLE } else { 0.0 })
            + match self.kind {
                // (it is up in the page's bar)
                Kind::Switch => 0.0,
                Kind::List => n * h,
                Kind::Rows => tall[self.from + usize::from(self.head)..self.to].iter().sum::<f32>() * h,
                Kind::Round(_) => n * h,
                Kind::Grid(_) => n * h + (n - 1.0).max(0.0) * CAPSULE_GAP,
                Kind::Ticks | Kind::Looks | Kind::Pair => h,
            }
    }
}

impl Page {
    /// Lays the groups out in `room` (the page under its top bar), so that they fill it. `hero` is what is at the page's top (a
    /// slider, a clock): the least it needs and its greatest. The room to spare goes to the rows first, then to it, and the
    /// last of it lies above the last group: what opens Settings is at the foot, as in Apple's menus.
    fn plan(mut groups: Vec<Group>, tall: Vec<f32>, hero: [f32; 2], room: f32) -> Page {
        let gap = |g: &Group| if matches!(g.kind, Kind::Switch) { 0.0 } else { PAGE_GAP };
        let gaps = (groups.iter().map(gap).sum::<f32>() - PAGE_GAP).max(0.0) + PAGE_FOOT;
        let all = |s: f32| groups.iter().map(|g| g.high(&tall, s)).sum::<f32>() + gaps;
        let (h0, h1) = (all(0.0), all(1.0));
        let mut free = (room - h0 - hero[0]).max(0.0);
        let s = if h1 - h0 > 0.5 { (free / (h1 - h0)).min(1.0) } else { 0.0 };
        free -= s * (h1 - h0);
        let top = hero[0] + free.min(hero[1] - hero[0]);
        free -= top - hero[0];
        // p611: the last group is at the foot and stays there, however long what is above it is (a list of networks)
        let last = groups.len().saturating_sub(1);
        let own = groups.iter().filter(|g| g.kind != Kind::Switch).count();
        let foot =
            groups.last().filter(|g| matches!(g.kind, Kind::List | Kind::Round(_))).map_or(0.0, |g| g.high(&tall, s));
        let keep = (own > 1 || hero[0] > 0.0) && foot > 0.0 && room - foot > 200.0;
        let end = if keep { last } else { groups.len() };
        // (what is left over goes evenly above and below each group, so no one gap stands out)
        let parts = groups[..end].iter().filter(|g| g.kind != Kind::Switch).count() + usize::from(hero[0] > 0.0);
        let air = (free / (parts as f32 + 1.0)).min(if parts > 1 || !keep { 40.0 } else { 0.0 });
        let mut y = if hero[0] > 0.0 { top + air } else { top + air * 0.5 };
        for g in groups[..end].iter_mut() {
            g.y = y;
            g.row = g.line(s);
            y += g.high(&tall, s) + gap(g) + if g.kind == Kind::Switch { 0.0 } else { air };
        }
        let mut full = y - PAGE_GAP - air + PAGE_FOOT;
        let mut view = room;
        if keep {
            let g = &mut groups[last];
            (g.y, g.row, g.still) = (room - PAGE_FOOT - foot, g.line(s), true);
            view = g.y - PAGE_GAP * 0.5;
            full -= PAGE_FOOT;
        }
        let full = if full <= view + 0.5 { view } else { full };
        Page { groups, tall, tick: Vec::new(), hero: top, full, room: view }
    }

    /// Where row `k` is, from the page's start, inside a page as wide as `w` (dips): its place, or none (a line, a heading).
    fn place(&self, k: usize, w: f32) -> Option<Rect> {
        let g = self.groups.iter().find(|g| k >= g.from && k < g.to)?;
        let first = g.from + usize::from(g.head);
        let top = g.y + if g.head { PAGE_TITLE } else { 0.0 };
        if k < first {
            return Some(Rect::new(0.0, g.y, w, PAGE_TITLE));
        }
        let (n, all) = (k - first, g.to - first);
        let beside = |c: usize, gap: f32| {
            let bw = (w - (c - 1) as f32 * gap) / c as f32;
            Rect::new((n % c) as f32 * (bw + gap), top + (n / c) as f32 * (g.row + gap), bw, g.row)
        };
        let mid = |r: Rect| Rect::new(PAGE_IN + r.x * (w - 2.0 * PAGE_IN) / w, r.y, r.w * (w - 2.0 * PAGE_IN) / w, r.h);
        Some(match g.kind {
            Kind::Switch => Rect::new(w - 90.0, -PAGE_HEAD, 90.0, PAGE_HEAD),
            Kind::List => Rect::new(0.0, top + n as f32 * g.row, w, g.row),
            Kind::Rows => {
                let above: f32 = self.tall[first..k].iter().sum();
                Rect::new(0.0, top + above * g.row, w, self.tall[k] * g.row)
            }
            // (each under its place on the slider's line)
            Kind::Ticks => {
                let at = TRACK_IN + (w - 2.0 * TRACK_IN) * self.tick.get(n).copied().unwrap_or(0.0);
                Rect::centered(at, top + g.row * 0.5, 36.0, g.row)
            }
            Kind::Looks | Kind::Pair => mid(beside(all, CAPSULE_GAP)),
            Kind::Grid(c) => mid(beside(c, CAPSULE_GAP)),
            Kind::Round(c) => {
                let bw = (w - 2.0 * LIT_IN) / c as f32;
                Rect::new(LIT_IN + (n % c) as f32 * bw, top + (n / c) as f32 * g.row, bw, g.row)
            }
        })
    }

    /// p611: for the keys: the middle of a row, with what stays at the foot under everything that scrolls.
    fn middle(&self, k: usize) -> Option<(f32, f32)> {
        if k == 0 {
            return Some((LIST_MID, -PAGE_HEAD * 0.5));
        }
        let g = self.groups.iter().find(|g| k >= g.from && k < g.to)?;
        let r = self.place(k, 362.0)?;
        Some((r.cx(), r.cy() + if g.still && g.kind != Kind::Switch { self.full } else { 0.0 }))
    }

    /// p611: the nearest of `rows` from row `k` the way the arrow points (up and down: the next line, there the one nearest
    /// across), or none.
    fn toward(&self, rows: &[usize], k: usize, vk: VIRTUAL_KEY) -> Option<usize> {
        let (x, y) = self.middle(k)?;
        let all = rows.iter().filter_map(|&r| self.middle(r).map(|(a, b)| (r, a - x, b - y)));
        let near = |it: &mut dyn Iterator<Item = (usize, f32, f32)>| {
            it.min_by(|a, b| (a.2.abs().round() * 1e3 + a.1.abs()).total_cmp(&(b.2.abs().round() * 1e3 + b.1.abs())))
        };
        let to = match vk {
            VK_UP => near(&mut all.filter(|r| r.2 < -4.0)),
            VK_DOWN => near(&mut all.filter(|r| r.2 > 4.0)),
            VK_LEFT => near(&mut all.filter(|r| r.2.abs() <= 4.0 && r.1 < -4.0)),
            _ => near(&mut all.filter(|r| r.2.abs() <= 4.0 && r.1 > 4.0)),
        };
        to.map(|r| r.0)
    }

    /// For the keys: a row's top and bottom, how tall the page is and the room it has.
    fn row(&self, k: usize) -> Option<(f32, f32, f32, f32)> {
        // (what stays in its place needs no scrolling to)
        if self.groups.iter().any(|g| g.still && k >= g.from && k < g.to) {
            return None;
        }
        let r = self.place(k, 100.0)?;
        Some((r.y, r.bottom(), self.full, self.room))
    }
}

/// p608: the groups of a control's menu (what lies between its lines; the way back at its top is drawn by itself).
fn page_groups(items: &[It]) -> Vec<Group> {
    let mut out = Vec::new();
    let mut from = 1;
    for k in 1..=items.len() {
        if k < items.len() && !items[k].sep {
            continue;
        }
        if k > from {
            let head = items[from].style == 2 && k > from + 1;
            let g = &items[from + usize::from(head)..k];
            let plain = g.iter().all(|m| m.style == 0 && m.img.is_none());
            // (a control's own switch is beside the page's name, and so is how full the battery is)
            if g.len() == 1 && g[0].style == 1 {
                out.push(Group { from, to: k, head: false, kind: Kind::Switch, y: 0.0, row: 0.0, still: true });
                from = k + 1;
                continue;
            }
            let own = usize::from(g.len() > 1 && g[0].style == 7);
            from += own;
            let g = &g[own..];
            let kind = if !plain {
                Kind::Rows
            } else if g.iter().all(|m| matches!(m.act, Act::Level(..))) {
                Kind::Ticks
            } else if g.iter().all(|m| matches!(m.act, Act::Dark(_))) {
                Kind::Looks
            } else if g.iter().all(|m| minutes(&m.label).is_some()) {
                Kind::Grid(3)
            } else if g.iter().all(|m| main_act(&m.label).is_some()) {
                Kind::Pair
            } else if g.len() > 1 {
                Kind::Round(if g.len() == 3 { 3 } else { 2 })
            } else {
                Kind::List
            };
            out.push(Group { from, to: k, head, kind, y: 0.0, row: 0.0, still: false });
        }
        from = k + 1;
    }
    out
}

/// A button's label that is a number of minutes.
fn minutes(label: &str) -> Option<&str> {
    label.strip_suffix(" min")
}

/// p609: the few things that are a page's main button: 0 the thing to do (blue), 1 what ends it (red), 2 the other one.
fn main_act(label: &str) -> Option<u8> {
    match label {
        "Start" | "Resume" => Some(0),
        "Stop" | "Stop Timer" => Some(1),
        "Reset" => Some(2),
        _ => None,
    }
}

/// p608: what is on a growing panel lies where it will be on the whole one, about the panel's middle: it is uncovered, and
/// does not slide along with a corner.
fn page_origin(now: Rect, full: Rect) -> (f32, f32) {
    (now.cx() - full.w * 0.5, now.cy() - full.h * 0.5)
}

/// The symbol on a button of a control's menu.
fn act_icon(label: &str) -> Icon {
    match label.trim_end_matches('\u{2026}') {
        "Nearby Sharing" | "Wireless Display" => Icon::Send,
        "Mobile Devices" => Icon::Phone,
        "Bluetooth Devices" => Icon::Bluetooth,
        "Wi-Fi Settings" | "Network Settings" => Icon::Wifi,
        "Mobile Hotspot" => Icon::Link,
        "Airplane Mode" => Icon::Send,
        "File Explorer" => Icon::Folder,
        "Task View" | "Snap Layouts" | "Calculator" => Icon::Grid,
        "Show Desktop" => Icon::Home,
        "Notifications" => Icon::Bell,
        "Quick Settings" | "Project to Screen" => Icon::Control,
        "Widgets" => Icon::Package,
        "New Desktop" | "New Sticky Note" | "Connect Device" => Icon::Plus,
        "Previous Desktop" => Icon::Prev,
        "Next Desktop" | "Other Screen" => Icon::Next,
        "Duplicate" | "Copy" => Icon::Copy,
        "Extend" | "Second Screen Only" => Icon::Link,
        "This Screen Only" | "Wallpaper" | "Capture Screen" => Icon::Image,
        "Themes" => Icon::Sparkle,
        "Light" | "Contrast" => Icon::Brightness,
        "Dark" | "Night Light" | "Sleep" => Icon::Moon,
        "Colors" | "Color Filters" | "Paint" => Icon::Edit,
        "Capture Region" | "Capture Window" | "Screenshot" => Icon::Camera,
        "Snipping Tool" => Icon::Sparkle,
        "Start or Stop" => Icon::Pulse,
        "Last 30 Seconds" => Icon::Refresh,
        "Microphone" | "Voice Typing" => Icon::Mic,
        "Game Bar" => Icon::Gamepad,
        "Turn Display Off" | "Stop" | "Stop Timer" => Icon::Stop,
        "Mute or Unmute" => Icon::Mute,
        "Play or Pause" | "Start" | "Resume" => Icon::Play,
        "Volume Mixer" => Icon::Volume,
        "Open Clock" | "Clock" => Icon::Timer,
        "Reset" | "Restart" => Icon::Refresh,
        "Lock Screen" | "Sign-in Options" => Icon::Lock,
        "Log Out" => Icon::Unlock,
        "Shut Down" | "Battery Saver" | "Battery Settings" => Icon::Bolt,
        "Balanced" => Icon::Control,
        "Best Performance" => Icon::Cpu,
        "Notepad" => Icon::File,
        "Command Prompt" => Icon::Keyboard,
        "Task Manager" => Icon::Pulse,
        "Magnifier" => Icon::Plus,
        "Narrator" => Icon::Volume,
        "On-Screen Keyboard" => Icon::Keyboard,
        "Live Captions" => Icon::Chat,
        "Text Size" => Icon::CapsLock,
        "Clipboard History" | "Paste" => Icon::Clipboard,
        "Emoji and Symbols" => Icon::Sparkle,
        "Snap Left" => Icon::Prev,
        "Snap Right" => Icon::Next,
        "Maximize" => Icon::Plus,
        "Minimize" => Icon::Minus,
        _ => Icon::Settings,
    }
}

/// p610: the bar at a page's top, on one line: the way back in a round button, the page's name, and `much` at its end (how loud,
/// how bright, how full). Returns the button's place.
fn page_head(p: &mut Painter, at: (f32, f32), w: f32, hot: bool, name: &str, much: &str) -> Rect {
    let white = Color::white(0.97);
    let back = Rect::centered(at.0 + LIST_MID, at.1 + 34.0, 34.0, 34.0);
    p.fill_circle(back.cx(), back.cy(), 17.0, row_lit(if hot { 2.0 } else { 1.0 }));
    // (a chevron in the middle of its circle to the eye: a touch to the left of the true one)
    let (x, y) = (back.cx() - 1.0, back.cy());
    p.line(x + 3.0, y - 6.5, x - 3.5, y, 2.3, white);
    p.line(x - 3.5, y, x + 3.0, y + 6.5, 2.3, white);
    let r = Rect::new(at.0 + LIST_IN, y - 18.0, w - LIST_IN - 92.0, 36.0);
    p.text(name, r, &TextStyle::new(22.0, white).weight(700));
    let r = Rect::new(at.0 + w - 100.0, y - 18.0, 100.0 - PAGE_IN, 36.0);
    p.text(much, r, &TextStyle::new(17.0, cc_soft(0.72)).medium().right());
    back
}

/// p609: the grey of a row or a round button: 1 as it is, 2 under the pointer.
fn row_lit(k: f32) -> Color {
    crate::gfx::either(Color::white(0.12 * k.min(1.0) + 0.09 * (k - 1.0).max(0.0)), Color::black(0.055 * k))
}

/// p610: the thin line between two groups of a page.
fn page_line(p: &Painter, x: f32, y: f32, w: f32) {
    let px = 1.0 / p.scale.max(0.5);
    let y = (y * p.scale).round() * px;
    p.fill_rect(Rect::new(x + PAGE_IN, y, w - 2.0 * PAGE_IN, px), Color::white(0.18));
}

/// p609: one row of a page: its symbol in a circle, its name (and a line under it), and at its end a check or a chevron. p610: the
/// circle grows a little with the row.
#[allow(clippy::too_many_arguments)]
fn list_row(p: &mut Painter, r: Rect, icon: Icon, name: &str, under: &str, lit: bool, sure: bool, dim: bool, end: End) {
    let d = (r.h * 0.62).clamp(30.0, 38.0);
    let (cx, cy) = (r.x + LIST_MID, r.cy());
    let sym = Rect::centered(cx, cy, d * 0.52, d * 0.52);
    let light = Rect::new(r.x + LIT_IN, r.y + 1.0, r.w - 2.0 * LIT_IN, r.h - 2.0);
    let round = LIT_R.min(light.h * 0.5);
    if sure {
        // (white on red, on any glass)
        crate::gfx::raw(|| {
            let c = Color::white(0.97);
            p.fill_rounded(light, round, Color::rgba(0.80, 0.20, 0.20, 1.0));
            p.fill_circle(cx, cy, d * 0.5, Color::white(0.20));
            p.icon(icon, sym, c);
            let words = Rect::new(r.x + LIST_IN, r.y, r.w - LIST_IN - PAGE_IN, r.h);
            p.text(CONFIRM, words, &TextStyle::new(17.0, c).semibold());
        });
        return;
    }
    if lit {
        p.fill_rounded(light, round, row_lit(1.0));
    }
    let c = Color::white(if dim { 0.40 } else { 0.97 });
    // (p629: another one chosen: its circle fills as the last one's empties)
    let pick = motion::soft(Who::Bar, ("pick", name_key(name)), f32::from(u8::from(end == End::Check)), motion::SNAPPY);
    let a0 = p.alpha;
    for ((ring, glyph), a) in [((soft_circle(0.16), c), 1.0 - pick), (on_inks(false), pick)] {
        if a > 0.004 {
            p.alpha = a0 * a;
            p.fill_circle(cx, cy, d * 0.5, ring);
            p.icon(icon, sym, glyph);
        }
    }
    p.alpha = a0;
    let words = Rect::new(r.x + LIST_IN, r.y, r.w - LIST_IN - 44.0, r.h);
    let st = TextStyle::new(17.0, c).medium();
    if under.is_empty() {
        p.text(name, words, &st);
    } else {
        p.text(name, Rect::new(words.x, cy - 21.0, words.w, 22.0), &st);
        p.text(under, Rect::new(words.x, cy + 1.0, words.w, 19.0), &TextStyle::new(14.0, cc_soft(0.66)).medium());
    }
    let (x, y) = (r.right() - PAGE_IN - 6.0, cy);
    if pick > 0.004 {
        // (the check comes up in its place)
        p.alpha = a0 * pick;
        let s = 16.0 * (0.62 + 0.38 * pick);
        p.icon(Icon::Check, Rect::centered(x, y, s, s), c);
        p.alpha = a0;
    }
    match end {
        End::Check => {}
        End::More => {
            let c = Color::white(0.45);
            p.line(x - 2.0, y - 5.0, x + 3.0, y, 2.0, c);
            p.line(x + 3.0, y, x - 2.0, y + 5.0, 2.0, c);
        }
        End::None => {}
    }
}

/// What is at the end of a list row: nothing, a check (it is the one in use), or a chevron (it opens something else).
#[derive(Clone, Copy, PartialEq)]
enum End {
    None,
    Check,
    More,
}

/// p610: Sound's and Display's slider across the page, straight on the sheet: a small and a large symbol at the ends of its line.
/// How much it is stands beside the page's name, and the levels to jump to are written under it.
fn page_level(p: &mut Painter, lay: &mut Lay, r: Rect, v: f32, sound: bool) {
    let v = level_now(v, sound);
    let h = if sound { Hit::Sound } else { Hit::Display };
    let track = Rect::new(r.x + TRACK_IN, r.bottom() - 26.0, r.w - 2.0 * TRACK_IN, 8.0);
    let c = Color::white(0.90);
    let small = if sound { Icon::Mute } else { Icon::Brightness };
    p.icon_solid(small, Rect::centered(r.x + 31.0, track.cy(), 17.0, 17.0), c);
    let big = if sound { Icon::Volume } else { Icon::Brightness };
    p.icon_solid(big, Rect::centered(r.right() - 29.0, track.cy(), 23.0, 23.0), c);
    crate::modules::widgets::knob_show(1.0);
    let (fill, empty) = (blue(), slider_ink(Color::white(0.24)).1);
    crate::modules::widgets::glass_slider(p, track, v, cc_lift(h), fill, empty, (28.0, 20.0), TILE_BEHIND);
    lay.tracks.push((track.inset_xy(0.0, -14.0), h));
    lay.hits.push((Rect::new(r.x, track.y - 16.0, r.w, 40.0), h));
}

/// p610: light or dark, shown as two small screens with a window on each, as in the Appearance pane of System Settings: the
/// one in use has a blue line round it and a bolder name.
fn look(p: &mut Painter, r: Rect, name: &str, dark: bool, on: bool, lit: bool) {
    let pic = Rect::new(r.x + 5.0, r.y + 5.0, r.w - 10.0, r.h - 37.0);
    crate::gfx::raw(|| {
        let (a, b) = if dark {
            (Color::rgba(0.16, 0.18, 0.42, 1.0), Color::rgba(0.05, 0.06, 0.16, 1.0))
        } else {
            (Color::rgba(0.48, 0.76, 1.0, 1.0), Color::rgba(0.25, 0.52, 0.95, 1.0))
        };
        if let Some(g) = p.path(|b| b.smooth_rounded_rect(pic, 14.0)) {
            p.fill_geometry_vgrad(&g, pic.y, pic.bottom(), &[(0.0, a), (1.0, b)]);
        }
        let of = |l: f32, d: f32| {
            Color::rgba(1.0, 1.0, 1.0, 1.0).lerp(Color::rgba(0.0, 0.0, 0.0, 1.0), if dark { d } else { l })
        };
        let win = Rect::new(pic.x + pic.w * 0.17, pic.y + pic.h * 0.22, pic.w * 0.66, pic.h * 0.58);
        p.fill_rounded(win, 7.0, of(0.02, 0.84));
        for i in 0..3 {
            p.fill_circle(win.x + 9.0 + i as f32 * 8.0, win.y + 9.0, 2.4, of(0.30, 0.55));
        }
        for (i, w) in [0.72, 0.52].into_iter().enumerate() {
            let y = win.y + win.h * 0.46 + i as f32 * win.h * 0.22;
            p.fill_rounded(Rect::new(win.x + 8.0, y, (win.w - 16.0) * w, 4.0), 2.0, of(0.16, 0.66));
        }
    });
    let pick = motion::soft(Who::Bar, ("look", usize::from(dark)), f32::from(u8::from(on)), motion::SNAPPY);
    if lit && !on {
        p.stroke_rounded(pic.inset(-3.5), 17.5, 3.0, row_lit(2.0));
    }
    if pick > 0.004 {
        p.stroke_rounded(pic.inset(-3.5), 17.5, 3.0, blue().with_a(pick));
    }
    let st = TextStyle::new(15.0, Color::white(0.97)).center();
    let words = Rect::new(r.x, r.bottom() - 26.0, r.w, 24.0);
    p.text(name, words, &if on { st.semibold() } else { st.medium() });
}

/// p611: one thing a page can do: a round button as on the Control Center, its name under it. `on`: it is the one in use.
#[allow(clippy::too_many_arguments)]
fn round_btn(p: &mut Painter, r: Rect, icon: Icon, name: &str, on: bool, lit: bool, sure: bool, dim: bool) {
    let d = (r.h * 0.50).clamp(44.0, 74.0);
    let (cx, cy) = (r.cx(), r.cy() - 13.0);
    let c = Color::white(if dim { 0.40 } else { 0.97 });
    let (ring, glyph) = if sure {
        (Color::rgba(0.86, 0.20, 0.18, 1.0), crate::gfx::keep(Color::white(1.0)))
    } else if on {
        (blue(), crate::gfx::keep(Color::white(1.0)))
    } else {
        (row_lit(if lit { 2.4 } else { 1.35 }), c)
    };
    // (p629: as softly as the Control Center's own buttons)
    let pick = motion::soft(Who::Bar, ("round", name_key(name)), f32::from(u8::from(on)), motion::SNAPPY);
    if pick > 0.0 && pick < 1.0 && !sure {
        let a0 = p.alpha;
        for (ring, glyph, a) in [(row_lit(1.35), c, 1.0 - pick), (blue(), crate::gfx::keep(Color::white(1.0)), pick)] {
            p.alpha = a0 * a;
            p.fill_circle(cx, cy, d * 0.5, ring);
            p.icon(icon, Rect::centered(cx, cy, d * 0.44, d * 0.44), glyph);
        }
        p.alpha = a0;
    } else {
        p.fill_circle(cx, cy, d * 0.5, ring);
        p.icon(icon, Rect::centered(cx, cy, d * 0.44, d * 0.44), glyph);
    }
    let words = Rect::new(r.x, cy + d * 0.5 + 7.0, r.w, 20.0);
    let name = if sure { "Click to Confirm" } else { name };
    let st = TextStyle::new(if r.w < 130.0 { 13.0 } else { 14.0 }, c).center();
    p.text(name, words, &if on || sure { st.semibold() } else { st.medium() });
}

/// p610: one of the round buttons of a page: so many minutes, the number over its unit.
fn round_act(p: &mut Painter, r: Rect, much: &str, unit: &str, lit: bool, dim: bool) {
    let d = r.w.min(r.h);
    let c = Color::white(if dim { 0.40 } else { 0.97 });
    p.fill_circle(r.cx(), r.cy(), d * 0.5, row_lit(if lit { 2.0 } else { 1.0 }));
    let num = TextStyle::new((d * 0.31).max(19.0), c).medium().center();
    p.text(much, Rect::new(r.x, r.cy() - d * 0.34, r.w, d * 0.42), &num);
    let small = TextStyle::new(12.5, cc_soft(0.72)).medium().center();
    p.text(unit, Rect::new(r.x, r.cy() + d * 0.09, r.w, 18.0), &small);
}

/// p609: a capsule button: `main` 0 blue with white words (the thing to do), 1 a red tint with red words (what ends it), 2 grey.
fn capsule(p: &mut Painter, r: Rect, label: &str, main: u8, lit: bool, dim: bool) {
    use crate::gfx::{either, keep};
    let (fill, words) = match main {
        0 => (if lit { blue().lerp(Color::white(1.0), 0.22) } else { blue() }, keep(Color::white(1.0))),
        1 => (
            Color::rgba(1.0, 0.26, 0.22, if lit { 0.34 } else { 0.24 }),
            either(Color::rgba(1.0, 0.56, 0.52, 1.0), Color::rgba(0.76, 0.06, 0.05, 1.0)),
        ),
        _ => (row_lit(if lit { 2.0 } else { 1.0 }), Color::white(0.97)),
    };
    let k = if dim { 0.40 } else { 1.0 };
    p.fill_rounded(r, r.h * 0.5, fill.alpha(if dim { 0.6 } else { 1.0 }));
    p.text(label, r, &TextStyle::new(17.0, words.alpha(k)).semibold().center());
}

/// p608: a control's menu: a page as big as the Control Center, filled from its top to its bottom. p610: one sheet of glass with
/// nothing laid on it but what is said: the way back, the control's name and its switch on one line, then the rows, a thin
/// line only where one kind of thing ends (609 put a large picture at the top and every group on a card of its own).
#[allow(clippy::too_many_arguments)]
fn draw_page(
    p: &mut Painter,
    full: Rect,
    c: Ctl,
    items: &[It],
    hot: Option<Hit>,
    armed: Option<usize>,
    levels: (f32, f32),
    battery: Option<(u8, bool)>,
    lay: &mut Lay,
) {
    let full = crate::modules::widgets::px_snap(full, p.scale);
    let grow = GROWING.with(|g| g.get());
    let (panel, rad) = grow.map_or((full, MENU_R), |g| (g.now, g.rad));
    tile(p, lay, panel, rad);
    let whole_a = p.alpha;
    let cut = grow.is_some() && p.push_round_clip(panel, rad);
    p.alpha *= grow.map_or(1.0, |g| g.words);
    let (ox, oy) = page_origin(panel, full);
    let (_, name, _, on) = ctl_info(c, battery);
    let slider = matches!(c, Ctl::Sound | Ctl::Audio | Ctl::Display);
    let clock = matches!(c, Ctl::Timer | Ctl::Stopwatch);
    let sound = c != Ctl::Display;
    let v = if sound { levels.0 } else { levels.1 };
    let (name, much) = match c {
        // (p629: it counts along with the slider)
        Ctl::Sound | Ctl::Audio => ("Sound", format!("{:.0}%", level_now(v, true) * 100.0)),
        Ctl::Display => ("Display", format!("{:.0}%", level_now(v, false) * 100.0)),
        Ctl::Battery => (name, battery.map_or(String::new(), |(b, _)| format!("{b}%"))),
        _ => (name, String::new()),
    };
    // -- the page's layout
    let area = Rect::new(ox, oy + PAGE_HEAD, full.w, full.h - PAGE_HEAD);
    let hero = if slider {
        [LEVEL_H, LEVEL_H + 26.0]
    } else if clock {
        [100.0, 230.0]
    } else {
        [0.0, 0.0]
    };
    let mut page = Page::plan(page_groups(items), items.iter().map(item_h).collect(), hero, area.h);
    page.tick =
        items.iter().filter_map(|m| if let Act::Level(_, l) = m.act { Some(l as f32 / 100.0) } else { None }).collect();
    let scroll = MENU_SCROLL.lock().map_or(Scroll::default(), |mut g| {
        let now = crate::pacer::now();
        let dt = g.1.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32().min(0.05));
        g.0.fit(page.full, page.room);
        g.0.step(dt, STILL.load(Ordering::Relaxed));
        g.1 = Some(now);
        g.0
    });
    let view = Rect::new(area.x, area.y, area.w, page.room);
    let hb = Hit::Row(0);
    let back = page_head(p, (ox, oy), full.w, hot == Some(hb), name, &much);
    let soft = scroll.max > 0.0 && {
        let (a, b) = scroll.edges();
        p.push_fade_clip(view, a, b)
    };
    let y0 = area.y - scroll.at;
    // -- what is at its top
    if slider {
        page_level(p, lay, Rect::new(area.x, y0, area.w, page.hero), v, sound);
    } else if clock {
        let h = Rect::new(area.x, y0, area.w, page.hero);
        let big = match c {
            Ctl::Stopwatch => mmss(stopwatch().0.floor()),
            _ => timer_state().map_or("0:00".to_string(), |(l, _)| mmss(l)),
        };
        let note = match (c, on) {
            (Ctl::Timer, true) => "Remaining",
            (Ctl::Timer, _) => "Choose how long",
            (_, true) => "Running",
            _ => "Stopped",
        };
        let runs = motion::soft(Who::Bar, ("clock", c as usize), f32::from(u8::from(on)), motion::SMOOTH);
        let st = TextStyle::new(64.0, Color::white(0.80 + 0.17 * runs)).weight(300).center();
        p.text(&big, Rect::new(h.x, h.cy() - 50.0, h.w, 72.0), &st);
        let under = TextStyle::new(15.0, cc_soft(0.72)).medium().center();
        let (was, k) = motion::words(Who::Bar, ("clock", c as usize), note);
        p.text_to(was.as_deref(), note, k, Rect::new(h.x, h.cy() + 25.0, h.w, 22.0), &under);
    }
    // -- the groups
    let st = row_styles();
    let head = TextStyle::new(15.0, cc_soft(0.72)).semibold();
    let mut hits: Vec<(Rect, Hit)> = vec![(back.expand(4.0), hb)];
    let mut above = slider;
    let mut soft = soft;
    // (what scrolls first, then what stays in its place)
    for g in page.groups.iter().filter(|g| !g.still).chain(page.groups.iter().filter(|g| g.still)) {
        if g.still && std::mem::take(&mut soft) {
            p.pop_round_clip();
        }
        let first = g.from + usize::from(g.head);
        let (up, view) = if g.still { (area.y, area) } else { (y0, view) };
        let at = |k: usize| page.place(k, area.w).map(|q| q.translate(area.x, up));
        let lit = |k: usize| hot == Some(Hit::Row(k)) && !items[k].dim;
        // (a line above it: not above what belongs to the slider or the clock)
        if above && !matches!(g.kind, Kind::Ticks | Kind::Switch) {
            page_line(p, area.x, up + g.y - PAGE_GAP * 0.5, area.w);
        }
        above |= g.kind != Kind::Switch;
        if g.head {
            if let Some(r) = at(g.from) {
                p.text(&items[g.from].label, Rect::new(r.x + PAGE_IN, r.y, r.w - 2.0 * PAGE_IN, r.h - 4.0), &head);
            }
        }
        for k in first..g.to {
            let Some(r) = at(k) else { continue };
            let m = &items[k];
            if g.kind == Kind::Switch {
                // (its switch alone: the name beside it is the page's own)
                let only = It { label: String::new(), ..m.clone() };
                let rr = r.translate(-6.0, 2.0);
                menu_row(p, &st, rr.x, rr, &only, k, false, armed, row_lit(1.0), LIT_R, false);
                if !m.dim {
                    hits.push((r, Hit::Row(k)));
                }
                continue;
            }
            if r.bottom() <= view.y || r.y >= view.bottom() {
                continue;
            }
            let sure = armed == Some(k);
            let label = m.label.trim_end_matches('\u{2026}');
            match g.kind {
                Kind::Switch => {}
                Kind::Ticks => {
                    let here = m.check == Some(true);
                    let c = Color::white(if here || lit(k) { 0.97 } else { 0.66 });
                    let t = TextStyle::new(13.0, c).center();
                    let words = Rect::new(r.x, r.y - 6.0, r.w, 20.0);
                    p.text(label.trim_end_matches('%'), words, &if here { t.semibold() } else { t.medium() });
                }
                Kind::Looks => look(p, r, label, label == "Dark", m.check == Some(true), lit(k)),
                Kind::Grid(_) => {
                    let (n, unit) = label.split_once(' ').unwrap_or((label, ""));
                    round_act(p, r, n, unit, lit(k), m.dim);
                }
                Kind::Round(_) => {
                    // ("Wi-Fi Settings" on the Wi-Fi page is just its Settings)
                    let own = label.strip_prefix(name).is_some_and(|r| r == " Settings");
                    let (label, icon) = if own { ("Settings", Icon::Settings) } else { (label, act_icon(&m.label)) };
                    round_btn(p, r, icon, label, m.check == Some(true), lit(k), sure, m.dim);
                }
                Kind::Pair => capsule(p, r, label, main_act(label).unwrap_or(2), lit(k), m.dim),
                Kind::List => {
                    let end = match &m.act {
                        _ if m.check == Some(true) => End::Check,
                        Act::Run(s) if s.starts_with("ms-settings:") => End::More,
                        _ => End::None,
                    };
                    list_row(p, r, act_icon(&m.label), label, "", lit(k), sure, m.dim, end);
                }
                Kind::Rows => {
                    let rr = Rect::new(r.x + LIT_IN, r.y + 1.0, r.w - 2.0 * LIT_IN, r.h - 2.0);
                    let round = LIT_R.min(rr.h * 0.5);
                    // (their own symbols begin 39 in from where a menu starts, and their words 23)
                    let x = r.x + if matches!(m.style, 3 | 5 | 9) { LIST_MID - 39.0 } else { PAGE_IN - ROW_IN };
                    menu_row(p, &st, x, rr, m, k, lit(k), armed, row_lit(1.0), round, false);
                }
            }
            if !m.dim {
                // (only the part in view can be clicked)
                let (a, b) = (r.y.max(view.y), r.bottom().min(view.bottom()));
                hits.push((Rect::new(r.x, a, r.w, b - a), Hit::Row(k)));
            }
        }
    }
    if soft {
        p.pop_round_clip();
    }
    if cut {
        p.pop_round_clip();
    }
    p.alpha = whole_a;
    lay.hits.extend(hits);
    lay.panel = full;
    PAGE.with(|g| *g.borrow_mut() = page);
}

fn draw_focus(p: &mut Painter, win_w: f32, hot: Option<Hit>, lay: &mut Lay) {
    // p607: one panel, exactly as big as the Control Center, every Focus a row on it (they were glass pills of their own);
    // it grows out of the Focus control
    let full = crate::modules::widgets::px_snap(cc_full(win_w), p.scale);
    let grow = GROWING.with(|g| g.get());
    let (panel, rad) = grow.map_or((full, MENU_R), |g| (g.now, g.rad));
    tile(p, lay, panel, rad);
    let whole_a = p.alpha;
    let cut = grow.is_some() && p.push_round_clip(panel, rad);
    p.alpha *= grow.map_or(1.0, |g| g.words);
    // p608: laid out for the whole page and uncovered as the panel grows, about its middle
    let (ox, oy) = page_origin(panel, full);
    // p610: the same sheet as every control's: a row for each Focus, and the settings at the foot
    let back = page_head(p, (ox, oy), full.w, hot == Some(Hit::CcBack), "Focus", "");
    lay.hits.push((back.expand(4.0), Hit::CcBack));
    let top = oy + PAGE_HEAD;
    let n = FOCUS.len() as f32;
    let last = 58.0;
    let row = ((full.h - PAGE_HEAD - PAGE_GAP - PAGE_FOOT - last) / n).clamp(40.0, 104.0);
    let icons = [Icon::Moon, Icon::Package, Icon::Moon, Icon::Mouse];
    let subs = ["Silence all notifications", "", "", "Only important notifications"];
    for (k, name) in FOCUS.iter().enumerate() {
        let r = Rect::new(ox, top + k as f32 * row, full.w, row);
        let hit = Hit::Focus(k);
        list_row(p, r, icons[k], name, subs[k], hot == Some(hit), false, false, End::None);
        lay.hits.push((r, hit));
    }
    let r = Rect::new(ox, oy + full.h - PAGE_FOOT - last, full.w, last);
    page_line(p, ox, r.y - PAGE_GAP * 0.5, full.w);
    let lit = hot == Some(Hit::FocusSettings);
    list_row(p, r, Icon::Settings, "Focus Settings", "", lit, false, false, End::More);
    lay.hits.push((r, Hit::FocusSettings));
    if cut {
        p.pop_round_clip();
    }
    p.alpha = whole_a;
    lay.panel = full;
}

/// A ring that fills clockwise from the top.
#[allow(clippy::too_many_arguments)]
fn ring(p: &mut Painter, cx: f32, cy: f32, r_in: f32, r_out: f32, frac: f32, c: Color, track: Color) {
    let mid = (r_in + r_out) * 0.5;
    let wd = r_out - r_in;
    p.stroke_circle(cx, cy, mid, wd, track);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.004 {
        p.arc(cx, cy, mid, -std::f32::consts::FRAC_PI_2, f * std::f32::consts::TAU, wd, c);
    }
}

/// The month as a grid of days with today marked.
fn month_grid(p: &mut Painter, r: Rect, n: &Now) {
    let (cw, ch) = (r.w / 7.0, r.h / 7.0);
    let fs = (ch * 0.52).min(cw * 0.52).clamp(9.0, 22.0);
    let head = TextStyle::new(fs, Color::white(0.45)).semibold().center();
    let num = TextStyle::new(fs, Color::white(0.97)).medium().center();
    for (k, l) in ["S", "M", "T", "W", "T", "F", "S"].iter().enumerate() {
        p.text(l, Rect::new(r.x + k as f32 * cw, r.y, cw, ch), &head);
    }
    let first = (n.dow - (n.d - 1)).rem_euclid(7);
    for day in 1..=month_days(n.y, n.mo) {
        let slot = first + day - 1;
        let cell = Rect::new(r.x + (slot % 7) as f32 * cw, r.y + (slot / 7 + 1) as f32 * ch, cw, ch);
        if day == n.d {
            p.fill_circle(cell.cx(), cell.cy(), cw.min(ch) * 0.46, Color::white(0.30));
        }
        p.text(&day.to_string(), cell, &num);
    }
}

/// The round clock face with three hands, `rad` big (the small card has 87.7).
fn analog(p: &mut Painter, cx: f32, cy: f32, rad: f32, n: &Now) {
    let k = rad / 87.7;
    let white = Color::white(0.97);
    p.fill_circle(cx, cy, rad, Color::rgba(0.055, 0.055, 0.065, 1.0));
    let num = TextStyle::new(17.5 * k, white).semibold().center();
    for h in 1..=12 {
        let a = h as f32 * std::f32::consts::PI / 6.0 - std::f32::consts::FRAC_PI_2;
        let (nx, ny) = (cx + 68.0 * k * a.cos(), cy + 68.0 * k * a.sin());
        p.text(&h.to_string(), Rect::centered(nx, ny, 40.0 * k, 30.0 * k), &num);
    }
    let (h, m, s) = ((n.h % 12) as f32, n.mi as f32, n.s as f32);
    let hand = |p: &Painter, ang: f32, len: f32, tail: f32, w: f32, c: Color| {
        let (sn, cs) = (ang.sin(), ang.cos());
        p.line(cx - tail * k * sn, cy + tail * k * cs, cx + len * k * sn, cy - len * k * cs, w * k, c);
    };
    let tau = std::f32::consts::TAU;
    hand(p, (h + m / 60.0) / 12.0 * tau, 47.0, 0.0, 5.2, white);
    hand(p, (m + s / 60.0) / 60.0 * tau, 70.0, 0.0, 4.0, white);
    let orange = MONO;
    hand(p, s / 60.0 * tau, 78.0, 18.0, 2.0, orange);
    p.fill_circle(cx, cy, 4.2 * k, orange);
}

/// The day card: the weekday in red, the number, and what is on.
fn calendar_day(p: &mut Painter, r: Rect, n: &Now) {
    let white = Color::white(0.97);
    p.text(
        DAYS[n.dow as usize],
        Rect::new(r.x + 19.3, r.y + 6.0, r.w - 30.0, 40.0),
        &TextStyle::new(16.0, MONO).semibold(),
    );
    p.text(
        &n.d.to_string(),
        Rect::new(r.x + 17.0, r.y + 38.0, r.w - 30.0, 80.0),
        &TextStyle::new(66.0, white).weight(300),
    );
    p.text(
        "No events today",
        Rect::new(r.x + 19.3, r.y + 150.0, r.w - 30.0, 40.0),
        &TextStyle::new(17.0, Color::white(0.55)).medium(),
    );
}

/// A card with a ring, a big number and a few lines.
#[allow(clippy::too_many_arguments)]
fn gauge_card(p: &mut Painter, r: Rect, sz: Sz, title: &str, accent: Color, frac: f32, big: &str, lines: &[String]) {
    let white = Color::white(0.97);
    let sub = Color::white(0.55);
    let track = Color::white(0.12);
    p.text(title, Rect::new(r.x + 19.3, r.y + 6.0, r.w - 30.0, 40.0), &TextStyle::new(16.0, accent).semibold());
    match sz {
        Sz::S => {
            let (cx, cy) = (r.cx(), r.y + 104.0);
            ring(p, cx, cy, 38.0, 50.0, frac, accent, track);
            p.text(big, Rect::centered(cx, cy, 80.0, 40.0), &TextStyle::new(27.0, white).semibold().center());
            if let Some(l) = lines.first() {
                p.text(
                    l,
                    Rect::new(r.x + 14.0, r.bottom() - 34.0, r.w - 28.0, 28.0),
                    &TextStyle::new(14.5, sub).medium().center(),
                );
            }
        }
        Sz::M => {
            let (cx, cy) = (r.x + 112.0, r.cy() + 10.0);
            ring(p, cx, cy, 52.0, 66.0, frac, accent, track);
            p.text(big, Rect::centered(cx, cy, 100.0, 50.0), &TextStyle::new(34.0, white).semibold().center());
            for (k, l) in lines.iter().take(4).enumerate() {
                let c = if k == 0 { white } else { sub };
                p.text(
                    l,
                    Rect::new(r.x + 215.0, r.y + 70.0 + k as f32 * 30.0, r.w - 230.0, 30.0),
                    &TextStyle::new(17.0, c).medium(),
                );
            }
        }
        Sz::L => {
            let (cx, cy) = (r.cx(), r.y + 175.0);
            ring(p, cx, cy, 78.0, 98.0, frac, accent, track);
            p.text(big, Rect::centered(cx, cy, 150.0, 70.0), &TextStyle::new(52.0, white).semibold().center());
            for (k, l) in lines.iter().take(4).enumerate() {
                let c = if k == 0 { white } else { sub };
                p.text(
                    l,
                    Rect::new(r.x + 24.0, r.y + 300.0 + k as f32 * 30.0, r.w - 48.0, 30.0),
                    &TextStyle::new(18.0, c).medium().center(),
                );
            }
        }
    }
}

/// A card with a big word and a few lines.
fn text_card(p: &mut Painter, r: Rect, sz: Sz, title: &str, accent: Color, big: &str, lines: &[String]) {
    let white = Color::white(0.97);
    let sub = Color::white(0.55);
    p.text(title, Rect::new(r.x + 19.3, r.y + 6.0, r.w - 30.0, 40.0), &TextStyle::new(16.0, accent).semibold());
    let fs = match sz {
        Sz::S => 26.0,
        Sz::M => 46.0,
        Sz::L => 64.0,
    };
    let top = r.y + r.h * 0.30;
    p.text(big, Rect::new(r.x + 19.3, top, r.w - 30.0, fs * 1.6), &TextStyle::new(fs, white).semibold());
    let max = if sz == Sz::S { 2 } else { 4 };
    for (k, l) in lines.iter().take(max).enumerate() {
        p.text(
            l,
            Rect::new(r.x + 19.3, top + fs * 1.6 + 4.0 + k as f32 * 26.0, r.w - 30.0, 28.0),
            &TextStyle::new(16.0, sub).medium(),
        );
    }
}

/// One widget, in its place and size.
#[allow(clippy::too_many_arguments)]
fn draw_wid(
    p: &mut Painter,
    lay: &mut Lay,
    i: usize,
    w: Wid,
    sz: Sz,
    r: Rect,
    edit: bool,
    n: &Now,
    battery: Option<(u8, bool)>,
    ram_sum: (u64, u64),
) {
    let white = Color::white(0.97);
    let sub = Color::white(0.55);
    // (monochrome: every accent in white)
    let red = MONO;
    let orange = MONO;
    let green = MONO;
    bglass(lay, r, WD_R);
    own_ink(p, r);
    lay.rims.push((r, WD_R));
    // (the same glass as every other piece: grey or not as set)
    if clear_glass() {
        glass_fill(p, r, WD_R);
    } else {
        p.fill_rounded(r, WD_R, Color::rgba(0.0, 0.0, 0.0, card_a()));
        // (a smooth light toward the top, with no step halfway down)
        if let Some(g) = p.path(|b| b.smooth_rounded_rect(r, WD_R)) {
            p.fill_geometry_vgrad(
                &g,
                r.y,
                r.bottom(),
                &[(0.0, Color::white(0.05)), (0.55, Color::white(0.012)), (1.0, Color::white(0.0))],
            );
        }
    }
    // (the thick look's rim on the notification center's widgets: p595, the Control Center's)
    if thick_glass() && !swollen(r) {
        crate::gfx::dark_sides(|| cc_rim(p, r, WD_R));
    }
    // p607: what is on the widget is drawn smaller with it, all in step
    let out = r;
    let before = p.push_scale(WD_K, r.x, r.y);
    let r = Rect::new(r.x, r.y, r.w / WD_K, r.h / WD_K);
    match w {
        Wid::Calendar => match sz {
            Sz::S => calendar_day(p, r, n),
            Sz::M => {
                calendar_day(p, Rect::new(r.x, r.y, 202.7, r.h), n);
                month_grid(p, Rect::new(r.x + 214.0, r.y + 24.0, r.w - 214.0 - 24.0, r.h - 48.0), n);
            }
            Sz::L => {
                p.text(
                    &format!("{} {}", MONTHS[(n.mo - 1) as usize], n.y),
                    Rect::new(r.x + 24.0, r.y + 14.0, r.w - 48.0, 40.0),
                    &TextStyle::new(18.0, red).semibold(),
                );
                month_grid(p, Rect::new(r.x + 24.0, r.y + 62.0, r.w - 48.0, r.h - 120.0), n);
                p.text(
                    "No events today",
                    Rect::new(r.x + 24.0, r.bottom() - 50.0, r.w - 48.0, 34.0),
                    &TextStyle::new(17.0, sub).medium(),
                );
            }
        },
        Wid::Clock => match sz {
            Sz::S => analog(p, r.cx(), r.cy(), 87.7, n),
            Sz::M => {
                analog(p, r.x + 101.4, r.cy(), 87.7, n);
                p.text(
                    &time12(n),
                    Rect::new(r.x + 210.0, r.y + 50.0, r.w - 224.0, 80.0),
                    &TextStyle::new(54.0, white).weight(300),
                );
                let date = format!("{} {} {}", &DAYS[n.dow as usize][..3], n.d, &MONTHS[(n.mo - 1) as usize][..3]);
                p.text(
                    &date,
                    Rect::new(r.x + 212.0, r.y + 124.0, r.w - 224.0, 34.0),
                    &TextStyle::new(18.0, sub).medium(),
                );
            }
            Sz::L => {
                analog(p, r.cx(), r.y + 195.0, 160.0, n);
                p.text(
                    &time12(n),
                    Rect::new(r.x, r.y + 362.0, r.w, 56.0),
                    &TextStyle::new(42.0, white).weight(300).center(),
                );
            }
        },
        Wid::Battery => {
            let (frac, big, line) = match battery {
                Some((pct, ac)) => {
                    (pct as f32 / 100.0, format!("{pct}%"), String::from(if ac { "Plugged in" } else { "On battery" }))
                }
                None => (0.0, String::from("\u{2013}"), String::from("No battery found")),
            };
            let low = matches!(battery, Some((pct, false)) if pct < 20);
            gauge_card(p, r, sz, "BATTERY", if low { red } else { green }, frac, &big, &[line]);
        }
        Wid::Processor => {
            let v = CPU_PCT.load(Ordering::Relaxed);
            gauge_card(p, r, sz, "PROCESSOR", MONO, v as f32 / 100.0, &format!("{v}%"), &[String::from("In use")]);
        }
        Wid::Memory => {
            let v = RAM_PCT.load(Ordering::Relaxed);
            let mut lines = Vec::new();
            if ram_sum.1 > 0 {
                lines.push(format!("{} of {}", crate::procs::mem_text(ram_sum.0), crate::procs::mem_text(ram_sum.1)));
            }
            lines.push(String::from("In use"));
            gauge_card(p, r, sz, "MEMORY", MONO, v as f32 / 100.0, &format!("{v}%"), &lines);
        }
        Wid::Playing => {
            let (mt, ma, playing) = MEDIA.lock().map(|m| m.clone()).unwrap_or_default();
            let name = if mt.is_empty() { String::from("Not Playing") } else { mt };
            let art_s = match sz {
                Sz::S => 64.0,
                Sz::M => 110.0,
                Sz::L => 220.0,
            };
            let art = match sz {
                Sz::S => Rect::new(r.x + 19.3, r.y + 24.0, art_s, art_s),
                Sz::M => Rect::new(r.x + 24.0, r.cy() - art_s * 0.5, art_s, art_s),
                Sz::L => Rect::new(r.cx() - art_s * 0.5, r.y + 28.0, art_s, art_s),
            };
            art_box(p, art, art_s * 0.18);
            let icon = if playing { Icon::Pause } else { Icon::Play };
            match sz {
                Sz::S => {
                    play_key(p, Hit::Play, icon, Rect::centered(r.right() - 44.0, art.cy(), 30.0, 30.0), white);
                    song_words(
                        p,
                        (
                            &name,
                            Rect::new(r.x + 19.3, r.y + 104.0, r.w - 30.0, 34.0),
                            &TextStyle::new(17.0, white).semibold(),
                        ),
                        (
                            &ma,
                            Rect::new(r.x + 19.3, r.y + 136.0, r.w - 30.0, 30.0),
                            &TextStyle::new(15.0, sub).medium(),
                        ),
                    );
                }
                Sz::M => {
                    song_words(
                        p,
                        (
                            &name,
                            Rect::new(r.x + 156.0, r.cy() - 38.0, r.w - 176.0, 34.0),
                            &TextStyle::new(20.0, white).semibold(),
                        ),
                        (
                            &ma,
                            Rect::new(r.x + 156.0, r.cy() - 8.0, r.w - 176.0, 30.0),
                            &TextStyle::new(16.0, sub).medium(),
                        ),
                    );
                    play_key(p, Hit::Play, icon, Rect::centered(r.x + 170.0, r.cy() + 40.0, 28.0, 28.0), white);
                }
                Sz::L => {
                    song_words(
                        p,
                        (
                            &name,
                            Rect::new(r.x + 24.0, r.y + 266.0, r.w - 48.0, 40.0),
                            &TextStyle::new(24.0, white).semibold().center(),
                        ),
                        (
                            &ma,
                            Rect::new(r.x + 24.0, r.y + 304.0, r.w - 48.0, 32.0),
                            &TextStyle::new(18.0, sub).medium().center(),
                        ),
                    );
                    play_key(p, Hit::Play, icon, Rect::centered(r.cx(), r.y + 372.0, 40.0, 40.0), white);
                }
            }
        }
        Wid::Timer => {
            let (frac, big, lines) = match timer_state() {
                Some((left, total)) => (left / total.max(1) as f32, mmss(left), vec![String::from("Remaining")]),
                None => (
                    0.0,
                    String::from("\u{2013}"),
                    vec![String::from("No timer running"), String::from("Start one in Control Center")],
                ),
            };
            gauge_card(p, r, sz, "TIMER", orange, frac, &big, &lines);
        }
        Wid::World => {
            p.text(
                "WORLD CLOCK",
                Rect::new(r.x + 19.3, r.y + 6.0, r.w - 30.0, 40.0),
                &TextStyle::new(16.0, orange).semibold(),
            );
            let u = unsafe { GetSystemTime() };
            let um = u.wHour as i32 * 60 + u.wMinute as i32;
            let cities = [("UTC", 0), ("Mumbai", 330), ("Singapore", 480), ("Tokyo", 540)];
            let rowh = (r.h - 62.0) / 4.0;
            let fs = match sz {
                Sz::S => 16.0,
                Sz::M => 19.0,
                Sz::L => 24.0,
            };
            for (k, (name, off)) in cities.iter().enumerate() {
                let m = (um + off).rem_euclid(1440);
                let row = Rect::new(r.x + 22.0, r.y + 52.0 + k as f32 * rowh, r.w - 44.0, rowh);
                if k > 0 {
                    p.fill_rounded(Rect::new(row.x, row.y, row.w, 1.0), 0.5, Color::white(0.10));
                }
                p.text(name, row, &TextStyle::new(fs, white).medium());
                p.text(&format!("{:02}:{:02}", m / 60, m % 60), row, &TextStyle::new(fs, white).semibold().right());
            }
        }
        Wid::Month => {
            p.text(
                &format!("{} {}", MONTHS[(n.mo - 1) as usize], n.y),
                Rect::new(r.x + 19.3, r.y + 6.0, r.w - 30.0, 40.0),
                &TextStyle::new(16.0, red).semibold(),
            );
            month_grid(p, Rect::new(r.x + 16.0, r.y + 48.0, r.w - 32.0, r.h - 62.0), n);
        }
        Wid::Year => {
            let total = if is_leap(n.y) { 366 } else { 365 };
            let yd = year_day(n);
            let frac = yd as f32 / total as f32;
            gauge_card(
                p,
                r,
                sz,
                &format!("{}", n.y),
                red,
                frac,
                &format!("{}%", (frac * 100.0) as i32),
                &[format!("Day {yd} of {total}"), format!("{} days left", total - yd)],
            );
        }
        Wid::Uptime => {
            let secs = unsafe { GetTickCount64() } / 1000;
            let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
            let big = if d > 0 {
                format!("{d}d {h}h")
            } else if h > 0 {
                format!("{h}h {m}m")
            } else {
                format!("{m} min")
            };
            text_card(p, r, sz, "UPTIME", green, &big, &[String::from("Since the last restart")]);
        }
        Wid::Network => {
            let on = WIFI_ON.load(Ordering::Relaxed);
            let ssid = SSID.lock().map(|s| s.clone()).unwrap_or_default();
            let (big, line) = if on == 0 {
                (String::from("Wi-Fi Off"), String::from("Turned off"))
            } else if ssid.is_empty() {
                (String::from("Not Connected"), String::from("Wi-Fi"))
            } else {
                (ssid, String::from("Wi-Fi \u{b7} Connected"))
            };
            text_card(p, r, sz, "NETWORK", MONO, &big, &[line]);
        }
    }
    p.pop_local(before);
    let r = out;
    if edit {
        lay.hits.push((r, Hit::WTile(i)));
        edit_chrome(p, lay, r, WD_R, Hit::WRemove(i), 1.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clock_panel(
    p: &mut Painter,
    win_w: f32,
    hot: Option<Hit>,
    wids: &[(Wid, Sz)],
    edit: bool,
    battery: Option<(u8, bool)>,
    ram_sum: (u64, u64),
    lay: &mut Lay,
) {
    let white = Color::white(0.97);
    // p607: as wide as the Control Center and on its grid: a small widget is two of its places each way (they were a sixth
    // bigger than its tiles)
    let gx = win_w - 380.0;
    // the notifications (grouped by app, dark cards), then the widgets under them
    let wy = CC_TOP + crate::toasts::draw_center(p, gx, CC_TOP - 2.0, 362.5) + 8.0;
    let n = now_local();
    let sizes: Vec<(usize, usize)> = wids.iter().map(|&(_, s)| wid_dims(s)).collect();
    let spots = pack(&sizes, 2, WD_ROWS);
    let mut bottom: f32 = wy - CC_ROWG;
    for (i, spot) in spots.iter().enumerate() {
        let Some((col, row)) = *spot else { continue };
        let (w, h) = sizes[i];
        let r = crisp(cc_rect(gx, 2 * col, 2 * row, 2 * w, 2 * h).translate(0.0, wy - CC_TOP));
        bottom = bottom.max(r.bottom());
        draw_wid(p, lay, i, wids[i].0, wids[i].1, r, edit, &n, battery, ram_sum);
    }
    let y = bottom + 17.5;
    let lit = |h: Hit| hot == Some(h);
    let end;
    if edit {
        let add = Rect::new(gx + 25.0, y, 150.0, 28.5);
        let done = Rect::new(gx + 190.0, y, 147.5, 28.5);
        pill(p, lay, add, "Add Widget", lit(Hit::AddWid), Hit::AddWid);
        pill(p, lay, done, "Done", lit(Hit::DoneW), Hit::DoneW);
        lay.add = add;
        panel_ink();
        p.text(
            "Click to resize \u{b7} Drag to move",
            Rect::new(gx, y + 34.0, 362.5, 24.0),
            &TextStyle::new(14.0, Color::white(0.5)).medium().center(),
        );
        end = y + 58.0;
    } else {
        let edit_r = Rect::new(gx + 94.0, y, 134.0, 28.5);
        pill(p, lay, edit_r, "Edit Widgets\u{2026}", lit(Hit::EditWidgets), Hit::EditWidgets);
        let gear = Rect::new(edit_r.right() + 12.0, y, 28.5, 28.5);
        p.fill_circle(gear.cx(), gear.cy(), 14.25, Color::rgba(0.0, 0.0, 0.0, 0.30));
        crate::gfx::dark_sides(|| cc_rim(p, gear, 14.25));
        p.icon(Icon::Settings, gear.center_square(16.5), white);
        lay.hits.push((gear, Hit::Gear));
        end = y + 28.5;
    }
    lay.panel = Rect::new(gx, CC_TOP, 362.5, end - CC_TOP);
}

// -- data ------------------------------------------------------------------------------------------

/// Design capacity, full charge capacity (both in mWh) and charge cycles from the battery report of Windows
/// (0 for what it does not say). It is made into a file in the temp folder, read and removed.
fn battery_report() -> (u32, u32, u32) {
    let file = std::env::temp_dir().join("dynamic-notch-battery.html");
    let path = file.to_string_lossy().to_string();
    let _ = hidden_out("powercfg", &["/batteryreport", "/output", &path, "/duration", "1"]);
    let bytes = std::fs::read(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    // (the report is UTF-8 on most versions and UTF-16 on some)
    let html = if bytes.len() > 2 && bytes[1] == 0 {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).to_string()
    };
    let html = html.to_ascii_uppercase();
    // the first number after a label, with the tags skipped and the thousands commas dropped
    let after = |label: &str| -> u32 {
        let Some(i) = html.find(label) else { return 0 };
        let mut digits = String::new();
        let mut in_tag = false;
        for ch in html[i + label.len()..].chars().take(400) {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if in_tag => {}
                '0'..='9' => digits.push(ch),
                ',' if !digits.is_empty() => {}
                _ if !digits.is_empty() => break,
                _ => {}
            }
        }
        digits.parse().unwrap_or(0)
    };
    (after("FULL CHARGE CAPACITY"), after("DESIGN CAPACITY"), after("CYCLE COUNT"))
}

/// Run a program without a window and return what it printed.
fn hidden_out(prog: &str, args: &[&str]) -> Option<String> {
    std::process::Command::new(prog)
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
}

/// Whether Windows' apps are set to light (None: the setting is not there). Read right here: a program (`reg`) was
/// started for it every minute.
fn apps_light_theme() -> Option<bool> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let (mut v, mut size) = (0u32, 4u32);
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
    }
    .is_ok()
    .then_some(v != 0)
}

/// The name of the Wi-Fi network this PC is joined to ("" when none; reads the English `netsh` output).
fn read_ssid() -> String {
    hidden_out("netsh", &["wlan", "show", "interfaces"])
        .and_then(|t| {
            t.lines()
                .map(str::trim)
                .find(|l| l.starts_with("SSID") && !l.starts_with("BSSID"))
                .map(|l| l.splitn(2, ':').nth(1).unwrap_or("").trim().to_string())
        })
        .unwrap_or_default()
}

/// The Wi-Fi networks in range, saved ones first (the saved ones are the ones that can be joined without a password).
fn read_nets() {
    let saved: Vec<String> = hidden_out("netsh", &["wlan", "show", "profiles"])
        .map(|t| {
            t.lines()
                .filter(|l| l.contains("User Profile"))
                .filter_map(|l| l.splitn(2, ':').nth(1))
                .map(|n| n.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let mut nets: Vec<(String, bool)> = Vec::new();
    // and how each is secured (the lines under its name)
    let mut sec: Vec<(String, String, String)> = Vec::new();
    if let Some(t) = hidden_out("netsh", &["wlan", "show", "networks"]) {
        for l in t.lines().map(str::trim) {
            let val = || l.splitn(2, ':').nth(1).unwrap_or("").trim().to_string();
            if l.starts_with("SSID ") {
                let n = val();
                if !n.is_empty() && !nets.iter().any(|x| x.0 == n) {
                    let known = saved.contains(&n);
                    nets.push((n.clone(), known));
                    sec.push((n, String::new(), String::new()));
                }
            } else if l.starts_with("Authentication") {
                if let Some(s) = sec.last_mut().filter(|s| s.1.is_empty()) {
                    s.1 = val();
                }
            } else if l.starts_with("Encryption") {
                if let Some(s) = sec.last_mut().filter(|s| s.2.is_empty()) {
                    s.2 = val();
                }
            }
        }
    }
    if let Ok(mut g) = NET_SEC.lock() {
        *g = sec;
    }
    nets.sort_by_key(|n| !n.1);
    if let Ok(mut g) = NETS.lock() {
        *g = (true, nets);
    }
}

/// How a network in range is secured: "open", "wep", "wpa", "wpa2", "wpa3" or "enterprise" (from what `netsh`
/// said; "wpa2" when it did not say), and the cipher its profile needs.
fn net_auth(name: &str) -> (&'static str, &'static str) {
    let (a, e) = NET_SEC
        .lock()
        .ok()
        .and_then(|g| g.iter().find(|s| s.0 == name).map(|s| (s.1.to_ascii_lowercase(), s.2.to_ascii_lowercase())))
        .unwrap_or_default();
    let kind = if a.contains("enterprise") || a.contains("802.1x") {
        "enterprise"
    } else if a.contains("wpa3") {
        "wpa3"
    } else if a.contains("wpa2") {
        "wpa2"
    } else if a.starts_with("wpa") {
        "wpa"
    } else if a.contains("shared") || e.contains("wep") {
        "wep"
    } else if a.contains("open") {
        "open"
    } else {
        "wpa2"
    };
    let cipher = if e.contains("tkip") && !e.contains("ccmp") { "TKIP" } else { "AES" };
    (kind, cipher)
}

/// Saves a profile for a network that is not saved yet (with the password typed, when it has one) and joins it;
/// true once this PC is on it. A profile that does not get it joined (a wrong password) is taken away again.
fn join_new_network(name: &str, pw: &str) -> bool {
    let (kind, cipher) = net_auth(name);
    let esc = |s: &str| {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
    };
    let (auth, enc) = match kind {
        "open" => ("open", "none"),
        "wpa3" => ("WPA3SAE", "AES"),
        "wpa" => ("WPAPSK", cipher),
        "wep" => ("open", "WEP"),
        _ => ("WPA2PSK", cipher),
    };
    let key = if kind == "open" {
        String::new()
    } else {
        format!(
            "<sharedKey><keyType>{}</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
            if kind == "wep" { "networkKey" } else { "passPhrase" },
            esc(pw)
        )
    };
    let xml = format!(
        "<?xml version=\"1.0\"?>\n<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{n}</name><SSIDConfig><SSID><name>{n}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>auto</connectionMode><MSM><security><authEncryption><authentication>{auth}</authentication><encryption>{enc}</encryption><useOneX>false</useOneX></authEncryption>{key}</security></MSM></WLANProfile>",
        n = esc(name)
    );
    // the profile goes through a file for a moment (netsh reads it from the folder it runs in, so a user name with
    // spaces does not matter); it is deleted right after
    let dir = std::env::temp_dir();
    let file = format!("dn_wifi_{}.xml", std::process::id());
    if std::fs::write(dir.join(&file), xml).is_err() {
        return false;
    }
    let added = std::process::Command::new("netsh")
        .args(["wlan", "add", "profile", &format!("filename={file}"), "user=current"])
        .current_dir(&dir)
        .creation_flags(0x0800_0000)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(dir.join(&file));
    if !added {
        return false;
    }
    let _ = hidden_out("netsh", &["wlan", "connect", &format!("name={name}")]);
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(500));
        if read_ssid() == name {
            return true;
        }
    }
    let _ = hidden_out("netsh", &["wlan", "delete", "profile", &format!("name={name}")]);
    false
}

/// The tray icons from `reg query ... NotifyIconSettings /s`: the hidden ones (all of them when none is hidden),
/// one per program, by name. Each is (name, program).
fn parse_tray(t: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String, bool)> = Vec::new();
    let (mut path, mut tip, mut promoted) = (String::new(), String::new(), false);
    let mut flush = |path: &mut String, tip: &mut String, promoted: &mut bool| {
        if !path.is_empty() {
            all.push((std::mem::take(tip), std::mem::take(path), *promoted));
        }
        path.clear();
        tip.clear();
        *promoted = false;
    };
    let value = |l: &str| l.splitn(2, "REG_SZ").nth(1).map(|v| v.trim().to_string()).unwrap_or_default();
    for line in t.lines() {
        let l = line.trim();
        if l.starts_with("HKEY_") {
            flush(&mut path, &mut tip, &mut promoted);
        } else if l.starts_with("ExecutablePath") {
            path = value(l);
        } else if l.starts_with("InitialTooltip") {
            tip = value(l);
        } else if l.starts_with("IsPromoted") {
            promoted = l.ends_with("0x1");
        }
    }
    flush(&mut path, &mut tip, &mut promoted);
    let hidden: Vec<_> = all.iter().filter(|a| !a.2).cloned().collect();
    let pool = if hidden.is_empty() { all } else { hidden };
    let mut out: Vec<(String, String)> = Vec::new();
    for (tip, path, _) in pool {
        let file = path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
        if file.is_empty()
            || out.iter().any(|o| o.1.rsplit(['\\', '/']).next().unwrap_or("").eq_ignore_ascii_case(&file))
        {
            continue;
        }
        let stem = file.trim_end_matches(".exe");
        let name = if !tip.is_empty() && tip.chars().count() <= 40 { tip } else { pretty(stem) };
        out.push((name, path));
    }
    out.sort_by_key(|o| o.0.to_ascii_lowercase());
    out.truncate(14);
    out
}

/// A program path from the tray list with its folder written as a name between braces turned into the folder.
fn tray_path(p: &str) -> String {
    let p = p.trim();
    if let Some((guid, tail)) = p.strip_prefix('{').and_then(|r| r.split_once('}')) {
        let base = match guid.to_ascii_uppercase().as_str() {
            "7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E" => "C:\\Program Files (x86)".to_string(),
            "6D809377-6AF0-444B-8957-A3773F02200E" | "905E63B6-C1BF-494E-B29C-65B732D3D21A" => {
                "C:\\Program Files".to_string()
            }
            "1AC14E77-02E7-4E5D-B744-2EB1AE5198B7" => "C:\\Windows\\System32".to_string(),
            "F38BF404-1D43-42F2-9305-67DE0B28FC23" => "C:\\Windows".to_string(),
            "F1B32785-6FBA-4FCF-9D55-7B8E7F157091" => std::env::var("LOCALAPPDATA").unwrap_or_default(),
            "3EB685DB-65F9-4CF6-A03A-E3EF65729F3D" => std::env::var("APPDATA").unwrap_or_default(),
            _ => return p.to_string(),
        };
        return format!("{base}{tail}");
    }
    p.to_string()
}

/// Bring a program's window forward; when it has none, start it.
fn focus_or_launch(path: &str) {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let st = &mut *(lp.0 as *mut (String, isize));
        let tool = (GetWindowLongPtrW(h, GWL_EXSTYLE) as u32) & WS_EX_TOOLWINDOW.0 != 0;
        if IsWindowVisible(h).as_bool() && !tool && GetWindowTextLengthW(h) > 0 {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let exe = crate::dock::exe_of(pid).to_ascii_lowercase();
            if exe.rsplit('\\').next() == Some(st.0.as_str()) {
                st.1 = h.0 as isize;
                return false.into();
            }
        }
        true.into()
    }
    let full = tray_path(path);
    let want = full.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    let mut st = (want, 0isize);
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut st as *mut _ as isize));
        if st.1 != 0 {
            let h = HWND(st.1 as *mut _);
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
            return;
        }
    }
    if std::path::Path::new(&full).exists() {
        crate::sys::shell_open(&full);
    }
}

/// How bright the screen is under each half of the bar, 0 to 1, or None when it could not be read.
unsafe fn sample_luma(px: (i32, i32, i32, i32), scale: f32, win_w: f32, notch_half: f32) -> (Option<f32>, Option<f32>) {
    // p574: three lines through the bar (a quarter, half and three quarters of the way down) instead of one just
    // under the top edge, and the middle value of the 24 points on each side instead of their average: a thin light
    // strip along the top of a dark app, or a few bright bits (words, icons) no longer flip the bar's words to dark.
    // Each line is still one small copy of the screen, so the cost stays tiny (three one-pixel-high copies every
    // half second).
    let mid = win_w * 0.5;
    let sides = [(win_w * 0.03, mid - notch_half), (mid + notch_half, win_w * 0.97)];
    let mut xs = [[None::<i32>; 8]; 2];
    let (mut lo, mut hi) = (i32::MAX, i32::MIN);
    for (side, &(a, b)) in sides.iter().enumerate() {
        if b <= a {
            continue;
        }
        for i in 0..8 {
            let x = px.0 + ((a + (b - a) * (i as f32 + 0.5) / 8.0) * scale) as i32;
            xs[side][i] = Some(x);
            lo = lo.min(x);
            hi = hi.max(x);
        }
    }
    if hi < lo {
        return (None, None);
    }
    let w = hi - lo + 1;
    let bar = (BAR_H * scale) as i32;
    let rows = [bar / 4, bar / 2, bar * 3 / 4];
    let screen = GetDC(None);
    if screen.is_invalid() {
        return (None, None);
    }
    let hdc = CreateCompatibleDC(Some(screen));
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -(rows.len() as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut out = [None, None];
    if let Ok(bmp) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        if !bits.is_null() {
            let old = SelectObject(hdc, HGDIOBJ(bmp.0));
            // (plain copies, as a single-pixel read sees the screen; a line that fails is left out)
            let mut got = [false; 3];
            for (k, &dy) in rows.iter().enumerate() {
                got[k] = BitBlt(hdc, 0, k as i32, w, 1, Some(screen), lo, px.1 + dy, SRCCOPY).is_ok();
            }
            let all = std::slice::from_raw_parts(bits as *const u32, w as usize * rows.len());
            for (side, slot) in out.iter_mut().enumerate() {
                let mut v = [0.0f32; 24];
                let mut n = 0usize;
                for (k, ok) in got.iter().enumerate() {
                    if !ok {
                        continue;
                    }
                    for x in xs[side].iter().flatten() {
                        // (blue, green, red from the low byte up)
                        let c = all[k * w as usize + (x - lo) as usize];
                        let (bl, g, r) = ((c & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, ((c >> 16) & 0xFF) as f32);
                        v[n] = (0.2126 * r + 0.7152 * g + 0.0722 * bl) / 255.0;
                        n += 1;
                    }
                }
                if n > 0 {
                    let v = &mut v[..n];
                    v.sort_by(|a, b| a.total_cmp(b));
                    *slot = Some(if n % 2 == 1 { v[n / 2] } else { 0.5 * (v[n / 2 - 1] + v[n / 2]) });
                }
            }
            SelectObject(hdc, old);
        }
        let _ = DeleteObject(HGDIOBJ(bmp.0));
    }
    let _ = DeleteDC(hdc);
    ReleaseDC(None, screen);
    (out[0], out[1])
}

/// Processor and memory use of the whole computer in percent. The processor figure needs two looks, so it
/// keeps its old value on the first.
fn read_load(prev: &mut (u64, u64)) -> (i32, i32) {
    let mut cpu = CPU_PCT.load(Ordering::Relaxed);
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_ok() {
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        let (i, t) = (ft(idle), ft(kernel) + ft(user));
        let dt = t.saturating_sub(prev.1);
        if prev.1 > 0 && dt > 0 {
            cpu = ((1.0 - i.saturating_sub(prev.0) as f64 / dt as f64) * 100.0).round().clamp(0.0, 100.0) as i32;
        }
        *prev = (i, t);
    }
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let ram = if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
        m.dwMemoryLoad as i32
    } else {
        RAM_PCT.load(Ordering::Relaxed)
    };
    (cpu, ram)
}

/// Whether the battery is charging, and the seconds it should last (None when Windows does not know).
fn power_extra() -> (bool, Option<u32>) {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return (false, None);
    }
    let secs = if s.BatteryLifeTime == u32::MAX { None } else { Some(s.BatteryLifeTime) };
    (s.BatteryFlag & 8 != 0, secs)
}

/// "Sun Nov 22  18:42"
fn clock_text(h24: bool) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = unsafe { GetLocalTime() };
    let day = DAYS[(t.wDayOfWeek as usize).min(6)];
    let month = MONTHS[(t.wMonth as usize).clamp(1, 12) - 1];
    if h24 {
        format!("{day} {month} {}  {:02}:{:02}", t.wDay, t.wHour, t.wMinute)
    } else {
        let h = if t.wHour % 12 == 0 { 12 } else { t.wHour % 12 };
        format!("{day} {month} {}  {h}:{:02} {}", t.wDay, t.wMinute, if t.wHour < 12 { "AM" } else { "PM" })
    }
}

/// Percent and whether it is charging; None on a PC without a battery.
fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return None;
    }
    if s.BatteryFlag == 128 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

/// The app in front: its name as the bar shows it, its program (lower case), what kind of app (1 = browser),
/// its window, and the letter for its input language. None while one of our own windows has the focus (the bar
/// keeps what it showed).
/// The program file of a process, asked for again only when the app in front is another process.
fn exe_cached(pid: u32) -> String {
    static LAST: Mutex<(u32, String)> = Mutex::new((0, String::new()));
    if let Ok(mut g) = LAST.lock() {
        if g.0 != pid || g.1.is_empty() {
            *g = (pid, crate::dock::exe_of(pid));
        }
        return g.1.clone();
    }
    crate::dock::exe_of(pid)
}

fn front_app() -> Option<(String, String, u8, isize, String)> {
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == std::process::id() {
            return None;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls).max(0) as usize;
        let class = String::from_utf16_lossy(&cls[..n.min(64)]);
        let desktop = matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
        let exe = exe_cached(pid);
        let stem = std::path::Path::new(&exe).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let low = stem.to_ascii_lowercase();
        let name = if desktop { "Finder".to_string() } else { app_label(&stem) };
        let name = if name.is_empty() { title_of(h) } else { name };
        if name.is_empty() {
            return None;
        }
        let browser =
            ["chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "krypton", "zephium", "arc", "thorium"]
                .iter()
                .any(|b| low.contains(b));
        let hkl = GetKeyboardLayout(tid);
        let lang = match hkl.0 as usize & 0x3FF {
            0x11 => "\u{3042}",
            0x04 => "\u{4E2D}",
            0x12 => "\u{D55C}",
            0x19 => "\u{042F}",
            _ => "A",
        };
        Some((name, low, browser as u8, h.0 as isize, lang.to_string()))
    }
}

fn title_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    let t = String::from_utf16_lossy(&buf[..n.min(128)]);
    // long titles ("page - Browser") would push the menus away: keep the last part, which is the app
    match t.rsplit_once(" - ") {
        Some((_, last)) if !last.trim().is_empty() => last.trim().to_string(),
        _ => t.chars().take(24).collect(),
    }
}

/// "snipping-tool" -> "Snipping Tool"
/// An app's name, by its program's file (empty: its window's title says it). The menu bar and the app switcher use the same.
pub(crate) fn app_label(stem: &str) -> String {
    match stem.to_ascii_lowercase().as_str() {
        "" | "applicationframehost" | "textinputhost" | "systemsettings" => String::new(),
        "explorer" => "Finder".to_string(),
        "chrome" => "Google Chrome".to_string(),
        "msedge" => "Microsoft Edge".to_string(),
        "code" => "Visual Studio Code".to_string(),
        _ => pretty(stem),
    }
}

fn pretty(stem: &str) -> String {
    stem.split(['-', '_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn key_input(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Press a key with its modifiers, then let them all go.
fn send_keys(ctrl: bool, shift: bool, alt: bool, win: bool, vk: u16) {
    let mut mods: Vec<u16> = Vec::new();
    if ctrl {
        mods.push(VK_CONTROL.0);
    }
    if shift {
        mods.push(VK_SHIFT.0);
    }
    if alt {
        mods.push(VK_MENU.0);
    }
    if win {
        mods.push(VK_LWIN.0);
    }
    let mut seq: Vec<INPUT> = mods.iter().map(|m| key_input(*m, false)).collect();
    seq.push(key_input(vk, false));
    seq.push(key_input(vk, true));
    seq.extend(mods.iter().rev().map(|m| key_input(*m, true)));
    unsafe {
        SendInput(&seq, size_of::<INPUT>() as i32);
    }
}

// -- the window ------------------------------------------------------------------------------------

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(bar_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("Dynamic Notch Top Bar"),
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
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        Ok(hwnd)
    }
}

extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(|| crate::window::with_app(|a| a.menubar_message(msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// p621: the galleries of controls and widgets.
#[cfg(test)]
mod gal_tests {
    use super::*;

    /// p629: a row picked in a menu is dark for a moment, lit again, and then its menu goes; the rows beside it do nothing.
    #[test]
    fn a_picked_row_blinks_once() {
        let blink = Duration::from_secs_f32(crate::popmenu::BLINK);
        assert!(!picked_blinks() && !picked_dark(3));
        let at = |ago: f32| PICKED.with(|c| c.set(Some((3, Instant::now() - blink.mul_f32(ago)))));
        at(0.2);
        assert!(picked_dark(3) && !picked_dark(2) && picked_blinks());
        at(1.3);
        assert!(!picked_dark(3) && picked_blinks());
        at(2.1);
        assert!(!picked_blinks());
        PICKED.with(|c| c.set(None));
    }

    /// p629: a level goes with the hand while it is dragged and glides there otherwise; it is simply there when a panel opens.
    #[test]
    fn a_level_glides_unless_it_is_held() {
        motion::forget(Who::Bar);
        assert_eq!(level_now(0.3, true), 0.3);
        CC_DRAG.store(1, Ordering::Relaxed);
        assert_eq!(level_now(0.6, true), 0.6);
        CC_DRAG.store(0, Ordering::Relaxed);
        let v = level_now(1.0, true);
        assert!((0.6..0.8).contains(&v) && motion::turning(Who::Bar), "{v}");
        motion::forget(Who::Bar);
        assert!(level_now(1.0, true) == 1.0 && !motion::turning(Who::Bar));
    }

    /// p625: the light under the pointer glides after it: always nearer, never past it, there within half a second, and then nothing
    /// is left to draw.
    #[test]
    fn the_light_glides_after_the_pointer_and_stops() {
        for far in [180.0f32, -64.0, 3.0] {
            let (mut d, mut n) = (far, 0);
            while d != 0.0 {
                let next = trail(d, 1.0 / 60.0);
                assert!(next.abs() < d.abs() && next * far >= 0.0, "{far}: {d} to {next}");
                (d, n) = (next, n + 1);
            }
            assert!(n <= 36, "{far}: {n} frames");
        }
    }

    #[test]
    fn controls_keep_their_places() {
        // (nobody has a place yet: they go in one after the other, as they always did)
        let sizes = [(2, 1), (2, 2), (2, 1), (1, 1), (1, 1), (4, 1)];
        assert_eq!(settle(&sizes, &[], None, 4, 8), pack(&sizes, 4, 8));
        // a gap that was left stays
        let want = [Some((0, 0)), Some((2, 3)), None];
        let v = settle(&[(2, 1), (2, 2), (1, 1)], &want, None, 4, 8);
        assert_eq!(v, vec![Some((0, 0)), Some((2, 3)), Some((2, 0))]);
        // one put on two others: it has its place, they go to the nearest free ones, nobody lies over anybody
        let sizes = [(2, 2), (1, 1), (1, 1), (4, 1)];
        let want = [Some((2, 1)), Some((2, 2)), Some((3, 2)), Some((0, 3))];
        let v = settle(&sizes, &want, Some(0), 4, 8);
        assert_eq!((v[0], v[3]), (Some((2, 1)), Some((0, 3))));
        let mut used = [0u8; 32];
        for (s, at) in sizes.iter().zip(&v) {
            let (c, r) = at.unwrap();
            (r..r + s.1).for_each(|y| (c..c + s.0).for_each(|x| used[y * 4 + x] += 1));
        }
        assert!(used.iter().all(|u| *u <= 1), "{v:?}");
        // (as on Apple's: where the big one came down, the small ones go up into the places it left)
        assert_eq!((v[1], v[2]), (Some((1, 2)), Some((3, 0))), "they stay near");
        // past the edge it is put inside, and with no room there is none
        assert_eq!(settle(&[(4, 1)], &[Some((3, 9))], None, 4, 8), vec![Some((0, 7))]);
        assert_eq!(settle(&[(4, 1), (1, 1)], &[], None, 4, 1), vec![Some((0, 0)), None]);
    }

    #[test]
    fn the_file_keeps_the_places() {
        let text = "v layout 2\nc Wifi M 0 0\nc Media L 2 1\nc Sound M\nw Clock S\n";
        let (c, _, at) = parse_layout(text);
        assert_eq!(c.len(), 3);
        assert_eq!(at, vec![(Ctl::Wifi, (0, 0)), (Ctl::Media, (2, 1))]);
    }

    #[test]
    fn a_corner_snaps_to_the_sizes_there_are() {
        // Now Playing, two by two at the left: its corner pulled to the right makes it wide, back up to the left small
        let at = |sz: Sz| {
            let (w, h) = ctl_dims(Ctl::Media, sz);
            let r = cc_rect(0.0, 0, 0, w, h);
            (r.right(), r.bottom())
        };
        for sz in [Sz::S, Sz::M, Sz::L] {
            let (x, y) = at(sz);
            assert_eq!(size_at(Ctl::Media, Sz::L, (0, 0), x, y), sz);
        }
        // (a little pull changes nothing)
        let (x, y) = at(Sz::L);
        assert_eq!(size_at(Ctl::Media, Sz::L, (0, 0), x + 30.0, y - 10.0), Sz::L);
    }

    /// p626: a panel opens and closes in one piece: its glass is made once, and it shows exactly as much as the words do, in every
    /// picture. (The first step of the opening was an empty picture, and with it all the glass was thrown away and made again: the
    /// words came first, then the glass, all at once.)
    #[test]
    fn a_panel_opens_and_closes_in_one_piece() {
        // (how often its glass was made, and for each picture: how much of the words and of the glass shows)
        let run = |hz: f32, slow: usize, trace: bool| {
            let pan = Some(Panel::Control);
            OPEN_HOLD.with(|h| h.set((None, None, false)));
            let mut s = Spring::unit(0.0, PAN_IN, 1.0);
            let (mut gate, mut made, mut times, mut seen) = (false, None::<usize>, 0, Vec::new());
            for n in 0..(hz * 1.6) as usize {
                let to = if (n as f32) < hz * 0.9 { 1.0 } else { 0.0 };
                s.set_params(if to > 0.5 { PAN_IN } else { PAN_OUT }, 1.0);
                s.set_target(to);
                // (what the glass is made on, elsewhere, takes `slow` pictures)
                let waiting = made.is_some_and(|m| n - m <= slow);
                // `step`: one picture comes late
                let dt = if n == slow + 6 { 0.05 } else { 1.0 / hz };
                let wait = (gate && to > 0.5).then(|| !open_ready(pan, waiting));
                let e = pan_step(&mut s, dt, wait);
                // `draw`
                let hold = open_hold(pan, waiting);
                gate = hold < 0.5;
                let glass = glass_part(e * hold, trace && to > 0.5);
                if glass <= 0.002 {
                    made = None;
                } else if made.is_none() {
                    (made, times) = (Some(n), times + 1);
                }
                seen.push((e * hold, if made.is_some_and(|m| n - m > slow) { glass } else { 0.0 }));
            }
            (times, seen)
        };
        for hz in [60.0f32, 144.0] {
            for slow in [1usize, 3, 9] {
                let (times, seen) = run(hz, slow, true);
                assert_eq!(times, 1, "{hz}, {slow}: its glass is made once");
                for (n, (words, glass)) in seen.iter().enumerate() {
                    assert!((words - glass).abs() < 0.0035, "{hz}, {slow}, picture {n}: words {words}, glass {glass}");
                }
                // it only ever comes in, then it only ever goes, with no jump: not in the picture that was late either
                let turn = (hz * 0.9) as usize;
                assert!(seen[..turn].windows(2).all(|w| w[1].0 >= w[0].0) && seen[turn - 1].0 == 1.0);
                assert!(seen[turn..].windows(2).all(|w| w[1].0 <= w[0].0) && seen[seen.len() - 1].0 == 0.0);
                assert!(seen.windows(2).all(|w| (w[1].0 - w[0].0).abs() < 0.32), "{hz}, {slow}: {seen:?}");
                // (it begins in the picture after its glass is there)
                let first = seen.iter().position(|s| s.0 > 0.0).unwrap();
                assert!(first <= slow + 3, "{hz}, {slow}: begins at {first}");
            }
        }
        // (without that trace of it this very test finds the old fault)
        let (times, seen) = run(60.0, 5, false);
        assert!(times > 1 || seen.iter().any(|(w, g)| (w - g).abs() > 0.3), "{times}");
    }

    /// p635: a menu fades away as Apple's in five films, whatever the screen's speed.
    #[test]
    fn a_list_goes_as_apples() {
        for hz in [30.0f32, 60.0, 144.0] {
            let mut v = 1.0f32;
            let mut at = Vec::new();
            for n in 1..=(hz * 0.25) as usize {
                v = list_fade(v, 1.0 / hz);
                at.push((n as f32 / hz, v));
            }
            for (t, there) in
                [(1.0 / 30.0, 0.68f32), (2.0 / 30.0, 0.40), (0.1, 0.21), (4.0 / 30.0, 0.09), (5.0 / 30.0, 0.03)]
            {
                let near = at.iter().min_by(|a, b| (a.0 - t).abs().total_cmp(&(b.0 - t).abs())).unwrap();
                assert!((near.1 - there).abs() < 0.075, "{hz}, {t}: {near:?}");
            }
            assert!(at.last().unwrap().1 == 0.0 && at.windows(2).all(|w| w[1].1 <= w[0].1));
        }
    }

    #[test]
    fn the_edit_mode_comes_and_goes_as_apples() {
        let now = Instant::now();
        let on = |t: f32| edit_mix((true, now, 0.0, 0.0), t);
        // the gallery is there at once, the badges a moment later
        assert_eq!(on(0.0), (0.0, 0.0));
        assert!(on(0.10).0 > 0.8 && on(0.10).1 < 0.01);
        assert_eq!(on(0.40), (1.0, 1.0));
        // Done: the gallery goes first
        let off = |t: f32| edit_mix((false, now, 1.0, 1.0), t);
        assert!(off(0.13).0 < 0.2 && off(0.13).1 > 0.4);
        assert_eq!(off(0.31), (0.0, 0.0));
        // p623: on the very curve that opens and closes the Control Center
        for (pace, part) in [(PAN_IN, 0usize), (PAN_OUT, 1)] {
            let mut s = Spring::unit(0.0, pace, 1.0);
            s.target = 1.0;
            for n in 1..=60 {
                s.step(1.0 / 240.0);
                let t = n as f32 / 240.0;
                let gone = if part == 0 { on(t).0 } else { 1.0 - off(t).0 };
                assert!((s.value - gone).abs() < 0.03, "{pace} at {t}: {} and {gone}", s.value);
            }
        }
    }

    #[test]
    fn every_control_is_in_the_gallery_once() {
        for c in ALL_CTL {
            assert_eq!(CTL_KINDS.iter().filter(|k| k.1.contains(&c)).count(), 1, "{c:?}");
        }
        assert_eq!(CTL_KINDS.iter().map(|k| k.1.len()).sum::<usize>(), ALL_CTL.len());
        // (Apple's order: by name)
        assert!(CTL_KINDS.windows(2).all(|w| w[0].0 .0 < w[1].0 .0));
        // (and every widget, whichever kind is chosen)
        let n = |k: usize| wid_parts(&[], k, "").iter().map(|g| g.items.len()).sum::<usize>();
        assert_eq!((n(0), n(1) + n(2) + n(3)), (ALL_WID.len(), ALL_WID.len()));
    }

    /// Only what is not there yet can be added, and a click says which one it is: its place in the list of the missing ones.
    #[test]
    fn a_click_adds_what_is_under_it() {
        let missing = [Ctl::Record, Ctl::Timer, Ctl::Battery];
        let all = ctl_parts(&missing, 0, "");
        assert_eq!(all[0].name, "Suggestions");
        for it in all.iter().flat_map(|g| &g.items) {
            let GalFace::Ctl(c) = it.face else { panic!() };
            match it.hit {
                Some(Hit::Row(k)) => assert_eq!(missing[k - 2], c),
                None => assert!(!missing.contains(&c)),
                h => panic!("{h:?}"),
            }
        }
        // (nothing is left to suggest when everything is there)
        assert_ne!(ctl_parts(&[], 0, "")[0].name, "Suggestions");
        assert_eq!(ctl_parts(&missing, 2, "").len(), 1);
    }

    #[test]
    fn the_search_finds_controls_by_name_and_by_kind() {
        let names = |q: &str| -> Vec<&str> {
            ctl_parts(&[], 5, q).iter().flat_map(|g| g.items.iter().map(|i| i.name)).collect()
        };
        assert_eq!(names("stop"), ["Stopwatch"]);
        assert_eq!(names("wi"), ["Wi-Fi", "Tile Windows", "Task View"]);
        assert_eq!(names("clock"), ["Timer", "Stopwatch"]);
        assert!(names("xyz").is_empty());
    }

    /// The things under a heading lie beside and under each other, never over each other, and inside the window at any width.
    #[test]
    fn nothing_in_the_gallery_overlaps() {
        for w in [318.0f32, 420.0, 478.0] {
            let (cols, cw, u) = gal_grid(w);
            assert!(u >= 48.0 && cw * cols as f32 <= w + 0.01, "{w}");
            for part in ctl_parts(&ALL_CTL, 0, "") {
                let (spots, tall) = gal_place(&part, w);
                let mut used = std::collections::HashSet::new();
                for (it, s) in part.items.iter().zip(&spots) {
                    let (c, r) = s.expect("no room");
                    assert!(c + it.dims.0 <= cols, "{w} {}", it.name);
                    assert!(GAL_HEAD + (r + it.dims.1) as f32 * (u + GAL_NAME) <= tall, "{w} {}", it.name);
                    for x in c..c + it.dims.0 {
                        for y in r..r + it.dims.1 {
                            assert!(used.insert((x, y)), "{w} {}", it.name);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod music_tile_tests {
    use super::*;

    /// p633: what lies on the big music tile lies where Apple's does, on seven pictures of its Control Center (points from the tile's
    /// corner: the picture 13.5 to 53.5 and 13 to 53, back, play and next at 29.5, 71 and 111, 110.7 down).
    #[test]
    fn the_music_tile_is_apples() {
        let r = Rect::new(100.0, 50.0, 2.0 * CC_COLW + CC_COLG, 2.0 * CC_ROWH + CC_ROWG);
        let at = player_at(Sz::L, r);
        let pt = |v: f32| v / 1.2417;
        let (x, y) = (pt(at.art.x - r.x), pt(at.art.y - r.y));
        assert!((x - 14.0).abs() < 0.6 && (y - 14.0).abs() < 0.6 && (pt(at.art.w) - 40.0).abs() < 0.6, "{x} {y}");
        // (p634: the middles of the symbols themselves: play lies 2.2 points right of its box's middle, next 1.5, back 0.7 left)
        for ((k, x), off) in at.keys.iter().zip([29.5, 70.8, 111.0]).zip([-0.7, 2.2, 1.5]) {
            assert!((pt(k.0 - r.x) + off - x).abs() < 0.5 && (pt(k.1 - r.y) - 111.5).abs() < 1.0, "{} {}", k.0, k.1);
        }
        // (and the words between the picture and the buttons touch neither, with the singer's name under the song's)
        assert!(at.name.cy() - 7.5 > at.art.bottom() && at.by.cy() + 6.5 < at.keys[0].1 - 8.0);
    }
}
