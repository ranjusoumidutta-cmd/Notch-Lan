//! The Siri window: the conversation of the launcher's card, kept in a window of its own with the whole chat
//! history (the expand button of the card opens it). It has its own box to type in, scrolls, and goes on
//! asking the assistant with the turns before it as context. One window at a time. Every chat is saved
//! (`siri_chats.json` next to the settings): the Chats button lists them, and a click goes on with one.
//!
//! It is drawn with the app's graphics device: every message comes through `siri_handle`, which the app calls
//! with its `Gfx` (the window itself owns no device).

use std::cell::RefCell;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, ScreenToClient, ValidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_END,
    VK_ESCAPE, VK_NEXT, VK_PRIOR,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::gfx::{Gfx, Icon, Painter, Res, TextStyle};
use crate::host::Host;
use crate::sys::clip;
use crate::util::{Color, Rect, SendHwnd};

use super::super::AiShared;

const CLASS: PCWSTR = w!("DynamicNotch.SiriChat");
const WM_AI: u32 = WM_APP + 32;
const T_BEAT: usize = 7;
/// The frames of the window growing out of the card, and how long that takes.
const T_GROW: usize = 8;
const GROW_S: f32 = 0.42;
/// The window, in dips.
const WIN_W: f32 = 560.0;
const WIN_H: f32 = 720.0;
const RADIUS: f32 = 38.0;
const HEAD: f32 = 58.0;
const FOOT: f32 = 84.0;
/// The row of file chips over the box, when there are files.
const CHIPS: f32 = 44.0;
/// The height of the pictures that go with an answer.
const PIC_H: f32 = 104.0;
/// p561: the side list: the window's width with it, and the list's own width (in dips).
const SPLIT_W: f32 = 940.0;
const SIDE_W: f32 = 372.0;
/// p563: the side list's narrowest and widest (dragged by its edge), and how long it takes to slide in or out.
const SIDE_MIN: f32 = 250.0;
const SIDE_MAX: f32 = 560.0;
const SIDE_S: f32 = 0.22;
/// (Windows' "the pointer left the window", not in the windows crate's list)
const WM_MOUSELEAVE: u32 = 0x02A3;
/// p588: how long a deleted chat takes to fade and fold away.
const DIE_S: f32 = 0.34;
/// p588: the window's dark grey, darker than the other windows' (as Apple's Siri app's chat).
const WIN_DB: f32 = crate::gfx::DARK_BASE * 0.70;

/// One question and its answer.
struct Turn {
    q: String,
    a: String,
    err: bool,
    /// How many files went with the question.
    files: usize,
}

/// A question that is on its way.
struct Pending {
    shared: Arc<Mutex<AiShared>>,
    seq: u64,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
struct Hot {
    close: Option<Rect>,
    fresh: Option<Rect>,
    /// The Chats button, and in the list of chats: each row and its delete button (with the chat's place).
    chats: Option<Rect>,
    rows: Vec<(Rect, usize)>,
    dels: Vec<(Rect, usize)>,
    send: Option<Rect>,
    plus: Option<Rect>,
    chips: Vec<Rect>,
    copies: Vec<(Rect, usize)>,
    /// Back (to the conversations, or to the chat), search, and a new chat (iOS 27).
    back: Option<Rect>,
    search: Option<Rect>,
    compose: Option<Rect>,
    /// p561: the side list: each card and its delete button (with the chat's place), and its search button.
    side_rows: Vec<(Rect, usize)>,
    side_dels: Vec<(Rect, usize)>,
    side_search: Option<Rect>,
    /// p563: the side list's button (puts it away, or brings it back).
    side_toggle: Option<Rect>,
    /// p589: rows or squircle cards.
    side_mode: Option<Rect>,
    /// p566: the yellow and green window lights (the red one is `close`).
    min: Option<Rect>,
    zoom: Option<Rect>,
    /// p591: Allow and Don't Allow, for a command Siri wants to run.
    ask_yes: Option<Rect>,
    ask_no: Option<Rect>,
}

struct Win {
    hwnd: HWND,
    host: Host,
    res: Res,
    scale: f32,
    w: f32,
    h: f32,
    cfg: crate::config::GeminiCfg,
    turns: Vec<Turn>,
    input: String,
    pending: Option<Pending>,
    /// Files that go with the next question, and a word about the last that failed.
    atts: Vec<super::Att>,
    note: String,
    seq: u64,
    scroll: f32,
    max_scroll: f32,
    stick: bool,
    hot: Hot,
    born: Instant,
    fast: bool,
    /// The saved chat this is (0: not saved yet), and the list of chats when it is showing.
    chat_id: u64,
    list: Option<Vec<super::SavedChat>>,
    /// Searching the conversations (what is typed filters the list).
    search: bool,
    /// Where the launcher's card was (the window grows out of it, in its own dips), and when that began.
    from: Option<Rect>,
    grow_at: Instant,
    /// The newest answer wiping in: its turn and when it began.
    reveal: Option<(usize, Instant)>,
    /// p561: the side list: shown (a wide window), the saved chats in it, how far it is scrolled, and its search.
    split: bool,
    side: Vec<super::SavedChat>,
    side_scroll: f32,
    side_max: f32,
    side_q: String,
    side_search: bool,
    /// p588: chats being deleted (they fade and fold away before they leave the lists), and when each started.
    dying: Vec<(u64, Instant)>,
    /// p563: the side list: its width, whether it is put away (and how far in it is, 0 - 1), whether it peeks in over
    /// the chat while the pointer is at the left edge (and how far), its edge being dragged (and the pointer on it),
    /// the last frame's time, quick frames while it slides, and whether the pointer's leaving is watched.
    side_w: f32,
    side_hide: bool,
    side_open: f32,
    peek_on: bool,
    peek: f32,
    side_drag: bool,
    div_hot: bool,
    side_at: Option<Instant>,
    side_quick: bool,
    tracking: bool,
    /// p566: the answer copied last, and when (its button shows a tick for a moment).
    copied: Option<(usize, Instant)>,
    /// p566: the pointer is over the three window lights (their signs show), the window is the one in front (they are
    /// grey when not), and where the window was before the green light filled the screen with it.
    lights_on: bool,
    active: bool,
    zoom_from: Option<(i32, i32, i32, i32)>,
    /// p576: an edge or corner being dragged to size the window: which (left 1, right 2, top 4, bottom 8), the window
    /// where it was when the drag began, and the pointer then (pixels)
    edge: Option<(u8, (i32, i32, i32, i32), (i32, i32))>,
}

/// p576: how near an edge (dips) the pointer sizes the window, and the smallest the window goes.
const EDGE: f32 = 6.0;
const MIN_W: f32 = 420.0;
const MIN_H: f32 = 440.0;

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
    /// The chat that was open last (a closed window opens again with it), and its saved chat.
    static KEPT: RefCell<(u64, Vec<(String, String)>)> = const { RefCell::new((0, Vec::new())) };
    /// p563: the side list's width and whether it was put away (kept while the app runs).
    static SIDE_PREF: std::cell::Cell<(f32, bool)> = const { std::cell::Cell::new((SIDE_W, false)) };
    /// p589: the side list shows its chats as squircle cards (else as rows, as Apple's).
    static SIDE_CARDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// p576: the size the window was last given by its edges (dips; kept while the app runs)
    static SIZE_PREF: std::cell::Cell<Option<(f32, f32)>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// Where the launcher's card is on the screen (pixels), for the next window to grow out of.
    static GROW_FROM: std::cell::Cell<Option<[i32; 4]>> = const { std::cell::Cell::new(None) };
}

/// The next window grows out of this spot (the launcher's card: x, y, width, height, in pixels).
pub fn grow_from(r: [i32; 4]) {
    GROW_FROM.with(|g| g.set(Some(r)));
}

/// Open the window (or bring the open one forward). `convo` is the conversation of the card: the turns so far,
/// the last one included, and `chat_id` its saved chat (0: none). When it is empty the chat that was kept from
/// before comes back. `chats`: open on the list of saved chats.
pub fn open(
    gfx: &Gfx,
    comp: &Compositor,
    cfg: &crate::config::GeminiCfg,
    convo: Vec<(String, String)>,
    chat_id: u64,
    chats: bool,
    scale: f32,
) {
    let grow = GROW_FROM.with(|g| g.take());
    let existing = WIN.with(|w| {
        let Ok(mut g) = w.try_borrow_mut() else { return true };
        if let Some(win) = g.as_mut() {
            // already open: take over what the card said and bring it forward
            if !convo.is_empty() && win.pending.is_none() {
                win.turns =
                    convo.iter().map(|(q, a)| Turn { q: q.clone(), a: a.clone(), err: false, files: 0 }).collect();
                win.chat_id = if chat_id != 0 { chat_id } else { super::chat_now() };
                win.list = None;
                win.stick = true;
            }
            if chats {
                win.show_list();
            }
            unsafe {
                let _ = ShowWindow(win.hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(win.hwnd);
                let _ = SetFocus(Some(win.hwnd));
            }
            win.draw(gfx);
            return true;
        }
        false
    });
    if existing {
        return;
    }
    let (chat_id, turns): (u64, Vec<Turn>) = if convo.is_empty() {
        KEPT.with(|k| {
            let k = k.borrow();
            (
                k.0,
                k.1.iter()
                    .map(|(q, a)| Turn { q: q.clone(), a: a.clone(), err: false, files: 0 })
                    .collect::<Vec<Turn>>(),
            )
        })
    } else {
        (
            if chat_id != 0 { chat_id } else { super::chat_now() },
            convo.into_iter().map(|(q, a)| Turn { q, a, err: false, files: 0 }).collect(),
        )
    };
    let sc = scale.max(0.5);
    let (ax, ay, aw, ah) = work_area();
    // p561: the side list: a screen wide enough gets the wide window, conversations at the left
    let split = aw as f32 / sc >= SPLIT_W + 60.0;
    let w_dips = if split { SPLIT_W } else { WIN_W };
    let h_dips = WIN_H.min((ah as f32 / sc) * 0.92);
    // p576: the size it was last given, as far as the screen allows
    let (w_dips, h_dips) = match SIZE_PREF.with(|c| c.get()) {
        Some((w, h)) => (w.min(aw as f32 / sc - 16.0).max(MIN_W), h.min(ah as f32 / sc - 16.0).max(MIN_H)),
        None => (w_dips, h_dips),
    };
    let (px, py) = ((w_dips * sc).round() as i32, (h_dips * sc).round() as i32);
    let (x, y) = (ax + (aw - px) / 2, ay + (ah - py) / 2);
    let Ok(hwnd) = create_window(x, y, px, py) else { return };
    // the card's spot in the window's own dips (the window grows out of it)
    let from = grow
        .filter(|r| r[2] > 8 && r[3] > 8)
        .map(|r| Rect::new((r[0] - x) as f32 / sc, (r[1] - y) as f32 / sc, r[2] as f32 / sc, r[3] as f32 / sc));
    let Ok(mut host) = Host::new_shared(hwnd, gfx, px.max(8), py.max(8), comp.clone()) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    };
    let Ok(res) = Res::new(gfx) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    };
    host.renew_glass(false);
    let mut win = Win {
        hwnd,
        host,
        res,
        scale: sc,
        w: w_dips,
        h: h_dips,
        cfg: cfg.clone(),
        turns,
        input: String::new(),
        pending: None,
        atts: Vec::new(),
        note: String::new(),
        seq: 0,
        scroll: 0.0,
        max_scroll: 0.0,
        stick: true,
        hot: Hot::default(),
        born: Instant::now(),
        fast: false,
        chat_id,
        list: None,
        search: false,
        from,
        grow_at: Instant::now(),
        reveal: None,
        split,
        side: Vec::new(),
        side_scroll: 0.0,
        side_max: 0.0,
        side_q: String::new(),
        side_search: false,
        dying: Vec::new(),
        side_w: SIDE_PREF.with(|c| c.get().0),
        side_hide: SIDE_PREF.with(|c| c.get().1),
        side_open: if SIDE_PREF.with(|c| c.get().1) { 0.0 } else { 1.0 },
        peek_on: false,
        peek: 0.0,
        side_drag: false,
        div_hot: false,
        side_at: None,
        side_quick: false,
        tracking: false,
        copied: None,
        lights_on: false,
        active: true,
        zoom_from: None,
        edge: None,
    };
    if chats {
        win.show_list();
    }
    // what the card brought along is saved right away (it may be a chat that was never saved)
    win.keep();
    if win.split {
        win.side = super::chats_load();
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        SetTimer(Some(hwnd), T_BEAT, 530, None);
        if win.from.is_some() {
            SetTimer(Some(hwnd), T_GROW, 15, None);
        }
    }
    win.draw(gfx);
    WIN.with(|w| {
        if let Ok(mut g) = w.try_borrow_mut() {
            *g = Some(win);
        }
    });
}

/// The work area of the screen the pointer is on: x, y, width, height (pixels).
fn work_area() -> (i32, i32, i32, i32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let r = mi.rcWork;
            return (r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
        (0, 0, 1280, 720)
    }
}

fn create_window(x: i32, y: i32, w: i32, h: i32) -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(siri_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
            CLASS,
            w!("Siri"),
            WS_POPUP,
            x,
            y,
            w,
            h,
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
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
        // Windows is told that this window shows its blur behind it (without this its glass had no blur at all), and
        // the glass's live picture leaves the window out
        let on = windows::core::BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_USE_HOSTBACKDROPBRUSH,
            &on as *const _ as _,
            4,
        );
        crate::glasscap::hide_from_capture(hwnd);
        Ok(hwnd)
    }
}

extern "system" fn siri_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::window::with_app(|a| a.siri_message(hwnd, msg, wp, lp)).flatten()
    }));
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// p566: after Windows lost the graphics device (a driver update, waking from sleep): the open window draws with the new
/// one (it stayed frozen until it was closed before).
pub fn recover(gfx: &Gfx) {
    WIN.with(|cell| {
        let Ok(mut g) = cell.try_borrow_mut() else { return };
        if let Some(win) = g.as_mut() {
            let _ = win.host.set_rendering_device(gfx);
            if let Ok(r) = Res::new(gfx) {
                win.res = r;
            }
            win.draw(gfx);
        }
    });
}

/// A message for the Siri window (None: not ours, or nothing to do).
pub fn handle(gfx: &Gfx, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    WIN.with(|cell| {
        let mut g = cell.try_borrow_mut().ok()?;
        let win = g.as_mut()?;
        if win.hwnd != hwnd {
            return None;
        }
        let (out, close) = win.message(gfx, msg, wp, lp);
        if close {
            // the chat is kept for the next time
            let kept: Vec<(String, String)> =
                win.turns.iter().filter(|t| !t.err).map(|t| (t.q.clone(), t.a.clone())).collect();
            let id = win.chat_id;
            KEPT.with(|k| *k.borrow_mut() = (id, kept));
            *g = None;
        }
        out
    })
}

impl Win {
    fn message(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, bool) {
        match msg {
            WM_ERASEBKGND => (Some(LRESULT(1)), false),
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(self.hwnd), None);
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let (x, y) = (pt.x as f32 / self.scale, pt.y as f32 / self.scale);
                let on_button = [
                    self.hot.close,
                    self.hot.fresh,
                    self.hot.chats,
                    self.hot.back,
                    self.hot.compose,
                    self.hot.side_search,
                    self.hot.side_toggle,
                    self.hot.side_mode,
                    self.hot.min,
                    self.hot.zoom,
                ]
                .iter()
                .flatten()
                .any(|r| r.contains(x, y));
                // p563: the side list's edge (dragged to size it), and the side list while it peeks in, are the window's
                // own (not the handle)
                let side = self.near_div(x, y) || (self.peek_on && x < self.side_w);
                // p576: the edges and corners size the window (its own, not the handle)
                if self.edge.is_some() || self.edge_at(x, y) != 0 {
                    return (Some(LRESULT(1)), false);
                }
                // the header is a handle: Windows moves the window itself
                (Some(LRESULT(if y < HEAD && !on_button && !side { 2 } else { 1 })), false)
            }
            WM_LBUTTONUP if self.edge.is_some() => {
                // p576: the end of sizing the window: the size is kept for the next window
                self.edge = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                SIZE_PREF.with(|c| c.set(Some((self.w, self.h))));
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_LBUTTONUP => {
                let (x, y) = self.pt(lp);
                // p563: the end of dragging the side list's edge
                if self.side_drag {
                    self.side_drag = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    SIDE_PREF.with(|c| c.set((self.side_w, self.side_hide)));
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                // p563: the side list's button puts it away, or brings it back (from where it peeks in, if it does)
                // p589: rows or squircle cards in the side list
                if self.split && self.hot.side_mode.is_some_and(|r| r.contains(x, y)) {
                    super::btn_fire("s-mode");
                    SIDE_CARDS.with(|c| c.set(!c.get()));
                    self.side_scroll = 0.0;
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                if self.split && self.hot.side_toggle.is_some_and(|r| r.contains(x, y)) {
                    super::btn_fire("s-side");
                    self.side_hide = !self.side_hide;
                    if !self.side_hide {
                        self.side_open = self.side_open.max(self.peek);
                    }
                    self.peek_on = false;
                    self.peek = 0.0;
                    self.set_search(false);
                    self.side_q.clear();
                    SIDE_PREF.with(|c| c.set((self.side_w, self.side_hide)));
                    self.kick();
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                if S_SCREEN_BTN.with(|b| b.get()).is_some_and(|r| r.contains(x, y)) {
                    let mut wr = windows::Win32::Foundation::RECT::default();
                    unsafe {
                        let _ = GetWindowRect(self.hwnd, &mut wr);
                    }
                    super::screen_btn_press((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                if self.hot.close.is_some_and(|r| r.contains(x, y)) {
                    return (Some(LRESULT(0)), true);
                }
                // p591: a command Siri wants to run: allowed, or not
                if let Some(yes) = [(self.hot.ask_yes, true), (self.hot.ask_no, false)]
                    .iter()
                    .find(|(r, _)| r.is_some_and(|r| r.contains(x, y)))
                    .map(|(_, v)| *v)
                {
                    super::ask_answer(yes);
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                // p566: the yellow light puts the window in the taskbar; the green one fills the screen with it, and back
                if self.hot.min.is_some_and(|r| r.contains(x, y)) {
                    self.lights_on = false;
                    unsafe {
                        let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                    }
                    return (Some(LRESULT(0)), false);
                }
                if self.hot.zoom.is_some_and(|r| r.contains(x, y)) {
                    self.zoom(gfx);
                    return (Some(LRESULT(0)), false);
                }
                // p561: the side list: a new chat, its search, and its cards
                if self.split {
                    if self.hot.compose.is_some_and(|r| r.contains(x, y)) {
                        super::btn_fire("s-new");
                        self.fresh();
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                    if self.hot.side_search.is_some_and(|r| r.contains(x, y)) {
                        super::btn_fire("s-search");
                        self.set_search(!self.side_search);
                        // p566: the search is at the top right of the chat now: with the side list put away, it comes back
                        // to show what is found
                        if self.side_search && self.side_hide {
                            self.side_hide = false;
                            self.side_open = self.side_open.max(self.peek);
                            self.peek_on = false;
                            self.peek = 0.0;
                            SIDE_PREF.with(|c| c.set((self.side_w, self.side_hide)));
                            self.kick();
                        }
                        self.side_q.clear();
                        self.side_scroll = 0.0;
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                    if x < self.side_x() && y > HEAD {
                        if let Some(&(_, i)) = self.hot.side_dels.iter().find(|(r, _)| r.contains(x, y)) {
                            // p588: it fades and folds away first, the rows under it sliding up
                            if let Some(id) = self.side.get(i).map(|c| c.id) {
                                self.start_dying(id);
                            }
                        } else if let Some(&(_, i)) = self.hot.side_rows.iter().find(|(r, _)| r.contains(x, y)) {
                            self.load_side(i);
                        }
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                }
                if self.hot.back.is_some_and(|r| r.contains(x, y)) {
                    super::btn_fire("s-back");
                    if self.list.is_some() {
                        self.list = None;
                        self.search = false;
                        self.input.clear();
                        self.stick = true;
                    } else {
                        self.show_list();
                    }
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                if self.list.is_some() && self.hot.search.is_some_and(|r| r.contains(x, y)) {
                    super::btn_fire("s-search");
                    self.search = !self.search;
                    self.input.clear();
                    self.scroll = 0.0;
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                if self.list.is_some() && self.hot.compose.is_some_and(|r| r.contains(x, y)) {
                    super::btn_fire("s-new");
                    self.fresh();
                    self.search = false;
                    self.input.clear();
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                let in_area = y > HEAD && y < self.h - self.foot();
                if self.hot.fresh.is_some_and(|r| r.contains(x, y)) {
                    self.fresh();
                } else if self.hot.chats.is_some_and(|r| r.contains(x, y)) {
                    if self.list.is_some() {
                        self.list = None;
                        self.stick = true;
                    } else {
                        self.show_list();
                    }
                } else if let Some(&(_, i)) =
                    self.hot.dels.iter().find(|(r, _)| r.contains(x, y) && in_area).filter(|_| self.list.is_some())
                {
                    // p588: it fades and folds away first
                    if let Some(id) = self.list.as_ref().and_then(|l| l.get(i)).map(|c| c.id) {
                        self.start_dying(id);
                    }
                } else if let Some(&(_, i)) =
                    self.hot.rows.iter().find(|(r, _)| r.contains(x, y) && in_area).filter(|_| self.list.is_some())
                {
                    self.load_chat(i);
                } else if self.hot.send.is_some_and(|r| r.contains(x, y)) {
                    self.send();
                } else if self.hot.plus.is_some_and(|r| r.contains(x, y)) {
                    self.pick();
                } else if let Some(i) = self.hot.chips.iter().position(|r| r.contains(x, y)) {
                    if i < self.atts.len() {
                        self.atts.remove(i);
                    }
                } else if let Some(&(_, i)) =
                    self.hot.copies.iter().find(|(r, _)| r.contains(x, y) && y > HEAD && y < self.h - self.foot())
                {
                    if let Some(t) = self.turns.get(i) {
                        clip::set_text(self.hwnd, &t.a);
                        // (p566: a tick in its place for a moment)
                        self.copied = Some((i, Instant::now()));
                    }
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                // p561: over the side list, the list scrolls
                if self.split {
                    let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                    unsafe {
                        let _ = ScreenToClient(self.hwnd, &mut pt);
                    }
                    if (pt.x as f32 / self.scale) < self.side_x() {
                        self.side_scroll = (self.side_scroll - delta * 64.0).clamp(0.0, self.side_max);
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                }
                self.scroll = (self.scroll - delta * 64.0).clamp(0.0, self.max_scroll);
                self.stick = self.scroll >= self.max_scroll - 1.0;
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_CHAR => {
                let c = char::from_u32(wp.0 as u32).unwrap_or('\0');
                // p561: typing while the side list searches goes to its search (Enter opens the first one found)
                if self.split && self.side_search {
                    match c {
                        '\r' => {
                            if let Some(&i) = self.side_shown().first() {
                                self.load_side(i);
                                self.set_search(false);
                                self.side_q.clear();
                            }
                        }
                        '\u{8}' => {
                            self.side_q.pop();
                        }
                        c if !c.is_control() && self.side_q.chars().count() < 100 => {
                            self.side_q.push(c);
                            self.side_scroll = 0.0;
                        }
                        _ => {}
                    }
                    self.draw(gfx);
                    return (Some(LRESULT(0)), false);
                }
                // typing over the list of conversations searches it
                if self.list.is_some() && !self.search && !c.is_control() {
                    self.search = true;
                    self.input.clear();
                    self.scroll = 0.0;
                }
                match c {
                    '\r' => self.send(),
                    '\u{8}' => {
                        // Backspace in an empty box takes the last file away
                        if self.input.pop().is_none() {
                            self.atts.pop();
                        }
                    }
                    c if !c.is_control() && self.input.chars().count() < 2000 => self.input.push(c),
                    _ => {}
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                if vk == VK_ESCAPE.0 {
                    // p561: Esc ends the side list's search first
                    if self.split && self.side_search {
                        self.set_search(false);
                        self.side_q.clear();
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                    if self.search {
                        self.search = false;
                        self.input.clear();
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                    if self.list.is_some() {
                        self.list = None;
                        self.stick = true;
                        self.draw(gfx);
                        return (Some(LRESULT(0)), false);
                    }
                    return (Some(LRESULT(0)), true);
                }
                if ctrl && vk == b'O' as u16 {
                    self.pick();
                } else if ctrl && vk == b'V' as u16 {
                    if let Some(t) = clip::get_text(self.hwnd) {
                        let room = 2000usize.saturating_sub(self.input.chars().count());
                        self.input.extend(t.replace(['\r', '\n'], " ").chars().take(room));
                    }
                } else if vk == VK_PRIOR.0 {
                    self.scroll = (self.scroll - self.h * 0.7).max(0.0);
                    self.stick = false;
                } else if vk == VK_NEXT.0 {
                    self.scroll = (self.scroll + self.h * 0.7).min(self.max_scroll);
                    self.stick = self.scroll >= self.max_scroll - 1.0;
                } else if vk == VK_END.0 {
                    self.stick = true;
                } else {
                    return (None, false);
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_AI => {
                self.poll();
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_TIMER if wp.0 == T_GROW => {
                if self.grow_at.elapsed().as_secs_f32() >= GROW_S {
                    self.from = None;
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_GROW);
                    }
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_TIMER if wp.0 == T_BEAT => {
                // the caret pulses; the dots turn faster while an answer is awaited
                let want_fast = self.pending.is_some() || self.animating();
                // p563: the side list has slid: back to the usual pace (set again just below)
                if self.side_quick && !self.side_moving() {
                    self.side_quick = false;
                    self.fast = !want_fast;
                }
                if want_fast != self.fast {
                    self.fast = want_fast;
                    unsafe {
                        SetTimer(Some(self.hwnd), T_BEAT, if want_fast { 33 } else { 530 }, None);
                    }
                }
                // (the caret only pulses in the window being typed in: nothing to show while it is in the background)
                let front = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } == self.hwnd;
                // p566: nothing to draw while the window is put away in the taskbar (it drew 30 times a second while an
                // answer was awaited); it draws again as it comes back
                let down = unsafe { IsIconic(self.hwnd) }.as_bool();
                if !down && (want_fast || front) {
                    self.draw(gfx);
                }
                // p569: at the usual pace the next frame comes when the caret next fades (one every 33 ms while it does)
                if !self.fast {
                    let ms = if front && !down {
                        let t = crate::ui::caret_clock(2, &self.input).min(self.born.elapsed().as_secs_f32());
                        crate::ui::caret_wait_ms(t)
                    } else {
                        1000
                    };
                    unsafe {
                        SetTimer(Some(self.hwnd), T_BEAT, ms, None);
                    }
                }
                (Some(LRESULT(0)), false)
            }
            // p563: the side list's edge is dragged to size it
            WM_LBUTTONDOWN => {
                let (x, y) = self.pt(lp);
                // p576: an edge or a corner: the window is sized with the pointer
                let e = self.edge_at(x, y);
                if e != 0 {
                    let mut wr = windows::Win32::Foundation::RECT::default();
                    let mut pt = POINT::default();
                    unsafe {
                        let _ = GetWindowRect(self.hwnd, &mut wr);
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetCapture(self.hwnd);
                    }
                    self.edge = Some((e, (wr.left, wr.top, wr.right, wr.bottom), (pt.x, pt.y)));
                    self.zoom_from = None;
                    return (Some(LRESULT(0)), false);
                }
                if self.near_div(x, y) {
                    self.side_drag = true;
                    unsafe {
                        let _ = SetCapture(self.hwnd);
                    }
                    return (Some(LRESULT(0)), false);
                }
                (None, false)
            }
            // p566: the three lights show their signs while the pointer is over them
            WM_MOUSEMOVE if self.edge.is_some() => {
                self.edge_drag(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_MOUSEMOVE if !self.split => {
                let (x, y) = self.pt(lp);
                self.track_leave();
                // p567: (and whenever a hover light would come on or go)
                let lit = self.lights_hover(x, y);
                if lit || S_HOV.with(|h| h.borrow().wants(x, y)) {
                    self.beat();
                    self.draw(gfx);
                }
                (None, false)
            }
            WM_MOUSEMOVE if self.split => {
                let (x, y) = self.pt(lp);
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
                if self.side_drag {
                    let most = SIDE_MAX.min(self.w - 380.0).max(SIDE_MIN);
                    let sw = x.clamp(SIDE_MIN, most);
                    if (sw - self.side_w).abs() > 0.4 {
                        self.side_w = sw;
                        self.draw(gfx);
                    }
                    return (Some(LRESULT(0)), false);
                }
                let on = self.near_div(x, y);
                let lit = self.lights_hover(x, y);
                // p567: (and whenever a hover light would come on or go)
                let lit = lit || S_HOV.with(|h| h.borrow().wants(x, y));
                if lit {
                    self.beat();
                }
                let mut redraw = on != self.div_hot || lit;
                self.div_hot = on;
                // put away, the side list peeks in over the chat while the pointer is at the window's left edge, and goes
                // once the pointer leaves it
                if self.side_hide {
                    let want = if self.peek_on { x < self.side_w + 12.0 } else { x < 12.0 && y > HEAD };
                    if want != self.peek_on {
                        self.peek_on = want;
                        self.kick();
                        redraw = true;
                    }
                }
                if redraw {
                    self.draw(gfx);
                }
                (Some(LRESULT(0)), false)
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                let mut redraw = std::mem::replace(&mut self.div_hot, false);
                redraw |= std::mem::replace(&mut self.lights_on, false);
                // p567: what was lit dims away
                if S_HOV.with(|h| h.borrow().lit()) {
                    self.beat();
                    redraw = true;
                }
                if self.peek_on && !self.side_drag {
                    self.peek_on = false;
                    self.kick();
                    redraw = true;
                }
                if redraw {
                    self.draw(gfx);
                }
                (Some(LRESULT(0)), false)
            }
            // p576: the sizing pointer over the edges and corners
            WM_SETCURSOR if (lp.0 & 0xFFFF) == 1 && (self.edge.is_some() || self.edge_here() != 0) => {
                let e = self.edge.map_or_else(|| self.edge_here(), |d| d.0);
                let which = match e {
                    5 | 10 => IDC_SIZENWSE,
                    6 | 9 => IDC_SIZENESW,
                    1 | 2 => IDC_SIZEWE,
                    _ => IDC_SIZENS,
                };
                unsafe {
                    if let Ok(c) = LoadCursorW(None, which) {
                        SetCursor(Some(c));
                    }
                }
                (Some(LRESULT(1)), false)
            }
            WM_CAPTURECHANGED if self.edge.is_some() => {
                self.edge = None;
                SIZE_PREF.with(|c| c.set(Some((self.w, self.h))));
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) == 1 && self.split => {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let (x, y) = (pt.x as f32 / self.scale, pt.y as f32 / self.scale);
                if self.side_drag || self.near_div(x, y) {
                    unsafe {
                        if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                            SetCursor(Some(c));
                        }
                    }
                    return (Some(LRESULT(1)), false);
                }
                (None, false)
            }
            WM_CAPTURECHANGED if self.side_drag => {
                self.side_drag = false;
                SIDE_PREF.with(|c| c.set((self.side_w, self.side_hide)));
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            // p566: Windows' light or dark mode may have changed: the window follows at once, even in the background
            WM_SETTINGCHANGE => {
                forget_light();
                self.draw(gfx);
                (None, false)
            }
            // p566: in front or behind: the window lights are coloured, or grey
            WM_ACTIVATE => {
                let on = (wp.0 & 0xFFFF) != 0;
                if on != self.active {
                    self.active = on;
                    self.draw(gfx);
                }
                (None, false)
            }
            WM_CLOSE => (Some(LRESULT(0)), true),
            _ => (None, false),
        }
    }

    /// Is something moving that needs frames: the newest answer wiping in, or its pictures on their way.
    fn animating(&self) -> bool {
        let wiping = self.reveal.is_some_and(|(_, t)| t.elapsed().as_secs_f32() < 2.6);
        // (and the round buttons turning into lenses, or doing their little animations)
        let lens_in = S_LENS_K.with(|c| c.get().0 < 1.0) && S_LENS.with(|l| !l.borrow().is_empty());
        let wiping = wiping || lens_in || super::btn_moving() || self.side_moving();
        // p567: and the hover lights easing, or the tick of a copy popping in and going
        let wiping = wiping
            || S_HOV.with(|h| h.borrow().moving())
            || self.copied.is_some_and(|(_, at)| at.elapsed().as_secs_f32() < 1.5)
            || !self.dying.is_empty()
            // p591: and while a command waits for a yes (so its card shows as soon as Siri asks)
            || super::ask_pending().is_some();
        let loading = self.turns.last().is_some_and(|t| super::pic_tags(&t.a).iter().any(|g| super::pic_loading(g)));
        wiping || loading
    }

    fn pt(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    /// How tall the bottom is: the box, and the chips over it when there are files.
    fn foot(&self) -> f32 {
        FOOT + if self.atts.is_empty() { 0.0 } else { CHIPS }
    }

    /// p567: frames come quickly for a moment (a hover light is easing in or out).
    fn beat(&mut self) {
        if !self.fast {
            self.fast = true;
            unsafe {
                SetTimer(Some(self.hwnd), T_BEAT, 33, None);
            }
        }
    }

    /// p566: Windows says when the pointer leaves the window (asked once, until it has).
    fn track_leave(&mut self) {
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
    }

    /// p566: the pointer over the three window lights (their signs show). True when that changed.
    fn lights_hover(&mut self, x: f32, y: f32) -> bool {
        let on = lights_area().contains(x, y);
        on != std::mem::replace(&mut self.lights_on, on)
    }

    /// p566: the green light: the window fills the screen's work area (a small margin round it, as macOS's zoom), or
    /// goes back to the size and the place it had.
    fn zoom(&mut self, gfx: &Gfx) {
        let (x, y, w, h) = match self.zoom_from.take() {
            Some(r) => r,
            None => {
                let mut wr = windows::Win32::Foundation::RECT::default();
                unsafe {
                    let _ = GetWindowRect(self.hwnd, &mut wr);
                }
                self.zoom_from = Some((wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top));
                let (ax, ay, aw, ah) = work_area();
                let m = (8.0 * self.scale).round() as i32;
                (ax + m, ay + m, aw - 2 * m, ah - 2 * m)
            }
        };
        let (w, h) = (w.max(8), h.max(8));
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let _ = self.host.resize(w, h);
        self.w = w as f32 / self.scale;
        self.h = h as f32 / self.scale;
        self.side_w = self.side_w.clamp(SIDE_MIN, SIDE_MAX.min(self.w - 380.0).max(SIDE_MIN));
        self.lights_on = false;
        self.draw(gfx);
    }

    /// p576: which edges the pointer at (`x`, `y`) is on (left 1, right 2, top 4, bottom 8; 0 none). The corners
    /// reach a little further in, so they are easy to catch.
    fn edge_at(&self, x: f32, y: f32) -> u8 {
        if x < -1.0 || y < -1.0 || x > self.w + 1.0 || y > self.h + 1.0 {
            return 0;
        }
        let c = EDGE * 2.5;
        let near = |d: f32, r: f32| d <= r;
        let (l, r, t, b) = (x, self.w - x, y, self.h - y);
        let corner = (near(l, c) || near(r, c)) && (near(t, c) || near(b, c));
        let lim = if corner { c } else { EDGE };
        let mut e = 0u8;
        if near(l, lim) {
            e |= 1;
        } else if near(r, lim) {
            e |= 2;
        }
        if near(t, lim) {
            e |= 4;
        } else if near(b, lim) {
            e |= 8;
        }
        e
    }

    /// The edges the pointer is on right now.
    fn edge_here(&self) -> u8 {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        self.edge_at(pt.x as f32 / self.scale, pt.y as f32 / self.scale)
    }

    /// p576: the window follows the pointer while an edge or corner is dragged (never smaller than it can be drawn).
    fn edge_drag(&mut self, gfx: &Gfx) {
        let Some((e, (l0, t0, r0, b0), (px, py))) = self.edge else { return };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let (dx, dy) = (pt.x - px, pt.y - py);
        let sc = self.scale;
        let min_w = (if self.split { MIN_W.max(self.side_w + 380.0) } else { MIN_W } * sc).round() as i32;
        let min_h = (MIN_H * sc).round() as i32;
        let (mut l, mut t, mut r, mut b) = (l0, t0, r0, b0);
        if e & 1 != 0 {
            l = (l0 + dx).min(r0 - min_w);
        }
        if e & 2 != 0 {
            r = (r0 + dx).max(l0 + min_w);
        }
        if e & 4 != 0 {
            t = (t0 + dy).min(b0 - min_h);
        }
        if e & 8 != 0 {
            b = (b0 + dy).max(t0 + min_h);
        }
        let (w, h) = (r - l, b - t);
        if (w as f32 - self.w * sc).abs() < 0.5 && (h as f32 - self.h * sc).abs() < 0.5 {
            return;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, l, t, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let _ = self.host.resize(w, h);
        self.w = w as f32 / sc;
        self.h = h as f32 / sc;
        self.side_w = self.side_w.clamp(SIDE_MIN, SIDE_MAX.min(self.w - 380.0).max(SIDE_MIN));
        self.draw(gfx);
    }

    /// p563: how far the chat is pushed right by the side list (its width while it is shown, less while it slides).
    fn lay(&self) -> f32 {
        if self.split {
            self.side_w * side_ease(self.side_open)
        } else {
            0.0
        }
    }

    /// How far the side list reaches into the window as it shows now (shown, or peeking in over the chat).
    fn side_x(&self) -> f32 {
        if self.split {
            self.side_w * side_ease(self.side_open).max(side_ease(self.peek))
        } else {
            0.0
        }
    }

    /// The pointer is on the side list's edge (where it is dragged to size it).
    fn near_div(&self, x: f32, y: f32) -> bool {
        self.split && !self.side_hide && self.side_open >= 0.999 && y > HEAD && (x - self.side_w).abs() < 5.0
    }

    /// Frames come quickly while the side list slides.
    fn kick(&mut self) {
        if !self.side_quick {
            self.side_quick = true;
            self.fast = true;
            self.side_at = Some(Instant::now());
            unsafe {
                SetTimer(Some(self.hwnd), T_BEAT, 16, None);
            }
        }
    }

    /// The side list is still sliding in or out (or peeking).
    fn side_moving(&self) -> bool {
        let open_to = if self.side_hide { 0.0 } else { 1.0 };
        let peek_to = if self.peek_on && self.side_hide { 1.0 } else { 0.0 };
        (self.side_open - open_to).abs() > 1e-4 || (self.peek - peek_to).abs() > 1e-4
    }

    /// Moves the side list's slides on by the time since the last frame.
    fn step_side(&mut self) {
        let now = Instant::now();
        let dt = self.side_at.map_or(0.0, |l| now.duration_since(l).as_secs_f32()).min(0.05);
        self.side_at = Some(now);
        let go = |v: f32, on: bool| if on { (v + dt / SIDE_S).min(1.0) } else { (v - dt / SIDE_S).max(0.0) };
        self.side_open = go(self.side_open, !self.side_hide);
        self.peek = go(self.peek, self.peek_on && self.side_hide);
    }

    /// Choose files for the next question.
    fn pick(&mut self) {
        let files = super::pick_files(self.hwnd);
        self.note.clear();
        for f in files {
            if self.atts.len() >= 6 {
                break;
            }
            match super::Att::load(&f) {
                Ok(a) => {
                    let used: usize = self.atts.iter().map(|x| x.data.len()).sum();
                    if used + a.data.len() > super::ATT_MAX {
                        self.note = "Those files are too big together (18 MB at most).".into();
                        break;
                    }
                    self.atts.push(a);
                }
                Err(e) => self.note = e,
            }
        }
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// Start a new chat: the old one stays saved (an answer on its way is dropped).
    fn fresh(&mut self) {
        if let Some(p) = self.pending.take() {
            p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.turns.clear();
        self.chat_id = 0;
        self.list = None;
        self.scroll = 0.0;
        self.stick = true;
    }

    /// Save this chat as it is now (the answered turns; nothing when there are none).
    fn keep(&mut self) {
        let turns: Vec<(String, String)> =
            self.turns.iter().filter(|t| !t.err && !t.a.is_empty()).map(|t| (t.q.clone(), t.a.clone())).collect();
        if turns.is_empty() {
            return;
        }
        if self.chat_id == 0 {
            self.chat_id = super::chat_now();
        }
        super::chat_save(self.chat_id, &turns);
        // p561: the side list shows it at once
        if self.split {
            self.side = super::chats_load();
        }
    }

    /// Show the list of saved chats (read from the file now; the newest first).
    fn show_list(&mut self) {
        // p561: the side list already shows them
        if self.split {
            self.side = super::chats_load();
            self.side_scroll = 0.0;
            return;
        }
        self.list = Some(super::chats_load());
        self.search = false;
        self.scroll = 0.0;
        self.stick = false;
    }

    /// Go on with a saved chat from the list.
    fn load_chat(&mut self, i: usize) {
        let Some(c) = self.list.as_ref().and_then(|l| l.get(i)).cloned() else { return };
        if let Some(p) = self.pending.take() {
            p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.turns = c.turns.into_iter().map(|(q, a)| Turn { q, a, err: false, files: 0 }).collect();
        self.chat_id = c.id;
        self.list = None;
        self.stick = true;
    }

    /// p561: the side list: go on with one of its chats.
    fn load_side(&mut self, i: usize) {
        let Some(c) = self.side.get(i).cloned() else { return };
        if let Some(p) = self.pending.take() {
            p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.turns = c.turns.into_iter().map(|(q, a)| Turn { q, a, err: false, files: 0 }).collect();
        self.chat_id = c.id;
        self.list = None;
        self.scroll = 0.0;
        self.stick = true;
    }

    /// p588: the side list's search on or off (its box at the top right grows open and folds back).
    fn set_search(&mut self, on: bool) {
        if self.side_search != on {
            self.side_search = on;
            self.beat();
        }
    }

    /// p588: a chat is deleted: it is gone from the disk at once, and fades and folds away in the lists before it
    /// leaves them (see `reap`).
    fn start_dying(&mut self, id: u64) {
        if self.dying.iter().any(|d| d.0 == id) {
            return;
        }
        super::chat_delete(id);
        if id == self.chat_id {
            if let Some(p) = self.pending.take() {
                p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            self.turns.clear();
            self.chat_id = 0;
        }
        KEPT.with(|k| {
            let mut k = k.borrow_mut();
            if k.0 == id {
                *k = (0, Vec::new());
            }
        });
        self.dying.push((id, Instant::now()));
        self.beat();
    }

    /// p588: the chats whose going has played out leave the lists.
    fn reap(&mut self) {
        let gone: Vec<u64> = self.dying.iter().filter(|d| d.1.elapsed().as_secs_f32() >= DIE_S).map(|d| d.0).collect();
        if gone.is_empty() {
            return;
        }
        self.side.retain(|c| !gone.contains(&c.id));
        if let Some(l) = self.list.as_mut() {
            l.retain(|c| !gone.contains(&c.id));
        }
        self.dying.retain(|d| !gone.contains(&d.0));
    }

    /// p588: how far each chat being deleted has gone (0 - 1).
    fn dying_k(&self) -> Vec<(u64, f32)> {
        self.dying.iter().map(|d| (d.0, (d.1.elapsed().as_secs_f32() / DIE_S).min(1.0))).collect()
    }

    /// p561: the side list's chats that show: all, or those that match what is typed in its search.
    fn side_shown(&self) -> Vec<usize> {
        let q = self.side_q.trim().to_lowercase();
        if !self.side_search || q.is_empty() {
            return (0..self.side.len()).collect();
        }
        self.side
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.title.to_lowercase().contains(&q)
                    || c.turns.first().is_some_and(|(a, b)| {
                        a.to_lowercase().contains(&q)
                            || b.chars().take(400).collect::<String>().to_lowercase().contains(&q)
                    })
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Ask what is typed, with the turns before it as the context.
    fn send(&mut self) {
        // in the list of conversations, Enter opens the first one found
        if self.list.is_some() {
            if self.search {
                if let Some(&i) = self.shown().first() {
                    self.load_chat(i);
                    self.search = false;
                    self.input.clear();
                }
            }
            return;
        }
        let mut q = self.input.trim().to_string();
        if (q.is_empty() && self.atts.is_empty()) || self.pending.is_some() {
            return;
        }
        if q.is_empty() {
            q = "What is this? Describe it and point out anything that matters.".into();
        }
        crate::haptic::tick();
        // asking from the list goes on with the chat that was open
        self.list = None;
        if self.chat_id == 0 {
            self.chat_id = super::chat_now();
        }
        self.input.clear();
        self.note.clear();
        let atts = std::mem::take(&mut self.atts);
        let history: Vec<(String, String)> =
            self.turns.iter().filter(|t| !t.err && !t.a.is_empty()).map(|t| (t.q.clone(), t.a.clone())).collect();
        self.turns.push(Turn { q: q.clone(), a: String::new(), err: false, files: atts.len() });
        self.stick = true;
        let provs = super::ai_providers(&self.cfg);
        if provs.is_empty() {
            if let Some(t) = self.turns.last_mut() {
                t.a = super::NO_KEY.into();
                t.err = true;
            }
            return;
        }
        self.seq += 1;
        let shared = Arc::new(Mutex::new(AiShared { seq: self.seq, text: String::new(), done: false, err: None }));
        let cancel = Arc::new(AtomicBool::new(false));
        super::spawn_ai_att(
            shared.clone(),
            SendHwnd::new(self.hwnd),
            self.seq,
            cancel.clone(),
            self.cfg.clone(),
            provs,
            q,
            history,
            // p585: the Siri window can do what the launcher's Siri does: look through the files on the PC (by name
            // and by what is in them, with Windows' own search), act on the PC, search the web and look at the screen
            Vec::new(),
            true,
            atts,
        );
        self.pending = Some(Pending { shared, seq: self.seq, cancel });
        self.born = Instant::now();
    }

    /// More of the answer has come.
    fn poll(&mut self) {
        let (shared, seq) = match &self.pending {
            Some(p) => (p.shared.clone(), p.seq),
            None => return,
        };
        let (text, done, err) = {
            let Ok(sh) = shared.lock() else { return };
            if sh.seq != seq {
                return;
            }
            (sh.text.clone(), sh.done, sh.err.clone())
        };
        let mut revealed = false;
        if let Some(t) = self.turns.last_mut() {
            match err {
                Some(e) => {
                    t.a = e;
                    t.err = true;
                    self.pending = None;
                }
                None => {
                    t.a = text;
                    if done {
                        self.pending = None;
                        revealed = !t.a.is_empty();
                    }
                }
            }
        }
        if revealed {
            self.reveal = Some((self.turns.len().saturating_sub(1), Instant::now()));
        }
        if self.pending.is_none() {
            self.keep();
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(err) => {
                crate::log!("siri window: begin_draw failed: {err}");
                return;
            }
        };
        let (w, h, sc) = (self.w, self.h, self.scale);
        // p567: where the pointer is (the hover lights ease in and out with it), and a new frame for them
        {
            let mut pt = POINT::default();
            let ok = unsafe { GetCursorPos(&mut pt).is_ok() && ScreenToClient(self.hwnd, &mut pt).as_bool() };
            crate::gfx::set_pointer(ok.then(|| (pt.x as f32 / sc, pt.y as f32 / sc)));
            S_HOV.with(|h| h.borrow_mut().frame());
        }
        // p588: deleted chats whose going has played out leave the lists
        self.reap();
        let die = self.dying_k();
        // p563: the side list's slides, and where it is
        self.step_side();
        let (lay, side_w, open_k) = (self.lay(), self.side_w, side_ease(self.side_open));
        let peek_k = if self.side_hide { side_ease(self.peek) } else { 0.0 };
        let t = self.born.elapsed().as_secs_f32();
        // p569: the text cursor fades out and in as Apple's does (lit 0.6 s, out over 0.1 s, off 0.17 s, in over 0.13 s)
        let pulse = crate::ui::caret_level(crate::ui::caret_clock(2, &self.input).min(t));
        let waiting = self.pending.is_some();
        // (the thinking words' own clock: from when the question went out)
        let wait_t = WAIT_AT.with(|c| {
            if !waiting {
                c.set(None);
                return 0.0;
            }
            let at = c.get().unwrap_or_else(Instant::now);
            c.set(Some(at));
            at.elapsed().as_secs_f32()
        });
        // iOS 27: the window grows out of the launcher's card, with a small jelly settle at the end
        let gt = match self.from {
            Some(_) => (self.grow_at.elapsed().as_secs_f32() / GROW_S).min(1.0),
            None => 1.0,
        };
        let body = match self.from {
            Some(f) if gt < 1.0 => {
                let j = 1.0 - (-5.0 * gt).exp() * (1.5 * std::f32::consts::PI * gt).cos();
                let l = |a: f32, b: f32| a + (b - a) * j;
                let (x0, y0) = (l(f.x, 0.0).max(0.0), l(f.y, 0.0).max(0.0));
                let (x1, y1) = (l(f.right(), w).min(w), l(f.bottom(), h).min(h));
                Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
            }
            _ => Rect::new(0.0, 0.0, w, h),
        };
        let body_r = RADIUS;
        // p565: the Siri window is a real window: solid (dark grey, or white in light mode), with no glass or blur
        // behind it; its round buttons bend the window's own picture (see `glass_btn`)
        S_LENS.with(|l| l.borrow_mut().clear());
        let _ = s_lens_step(false);
        // p588: the side list floats on its own glass, as Apple's Siri app: Windows' own blur of what is behind the
        // window, very softly tinted (plain blur: no bend, so nothing is filmed and nothing is redrawn for it)
        let pan = Rect::new(lay - side_w + 8.0, body.y + 8.0, (side_w - 12.0).max(1.0), (body.h - 16.0).max(1.0));
        let pan_r = (body_r - 8.0).max(12.0);
        let side_glass = self.split && open_k > 0.001 && gt >= 1.0;
        self.host.set_glass_bend(0.0);
        // (p589: frostier, as Apple's sidebar: Windows' blur blurred more on top)
        self.host.set_glass_heavy(16.0 * sc);
        self.host.set_glass_styles(&[0]);
        if side_glass {
            self.host.set_glass(&[(Rect::new(pan.x * sc, pan.y * sc, pan.w * sc, pan.h * sc), pan_r * sc, open_k)]);
        } else {
            self.host.set_glass(&[]);
        }
        // the contents come in once the glass has mostly grown
        let ca = ((gt - 0.35) / 0.5).clamp(0.0, 1.0);
        let ca = ca * ca * (3.0 - 2.0 * ca);
        let mut hot = Hot::default();
        #[allow(unused_assignments)]
        let mut max_scroll = self.max_scroll;
        let mut scroll = self.scroll;
        let shown = self.shown();
        let side_shown = self.side_shown();
        let (mut side_max, mut side_scroll) = (self.side_max, self.side_scroll);
        for t in self.turns.iter().rev().take(6) {
            for g in super::pic_tags(&t.a) {
                super::pic_request(&g, self.hwnd);
            }
        }
        let pics = self
            .turns
            .iter()
            .map(|t| super::pic_tags(&t.a).iter().filter_map(|g| super::pic_ready(g)).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        {
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            p.smooth = true;
            // p592: corners half as smoothed as the rest of the app (they looked too soft at full smoothing)
            p.smoothing = super::SIRI_SMOOTHING;
            p.clear();
            let light = apps_light();
            // (p565: the window's dark grey: the fades and the cards on it are worked out from it)
            // (p588: darker, as Apple's Siri app's chat)
            const DB: f32 = WIN_DB;
            // dark mode: black glass, a touch lighter toward the bottom
            // (the round buttons that are lenses are cut out of the black, so their own glass shows through)
            let holes: Vec<(Rect, f32)> = S_LENS
                .with(|l| l.borrow().iter().map(|e| (Rect::centered(e.0, e.1, e.2 * 2.0, e.2 * 2.0), e.2)).collect());
            if let Some(g) = p.path(|b| {
                super::rr(b, body, body_r);
                for (hr, hrad) in &holes {
                    b.smooth_rounded_rect_ccw(*hr, *hrad);
                }
                // p588: the side list's glass shows through
                if side_glass {
                    b.rounded_rect(pan, pan_r, false);
                }
            }) {
                // p565: solid, as Windows' apps are set (dark grey, or white), and a hairline edge
                let solid = if light { Color::rgba(1.0, 1.0, 1.0, 1.0) } else { Color::rgba(DB, DB, DB, 1.0) };
                p.fill_geometry(&g, solid);
            }
            let edge = if light { Color::black(0.16) } else { Color::white(0.14) };
            p.stroke_rounded(body.inset(0.25), (body_r - 0.25).max(0.0), 0.5, edge);
            // (in light mode everything drawn on it from here on has its greys turned round: black words on white)
            crate::gfx::set_grey_flip(light);
            // p588: the side list: a floating panel of soft glass (Apple's Siri app), a faint tint and a fine edge over
            // the blur; while the window grows it is a plain panel
            if self.split && open_k > 0.001 {
                p.push_clip(body);
                let rc = p.push_round_clip(body, body_r);
                let base = p.alpha;
                p.alpha = base * open_k;
                let tint = match (light, side_glass) {
                    (true, true) => Color::rgba(0.97, 0.97, 0.98, 0.62),
                    (true, false) => Color::rgba(0.95, 0.95, 0.96, 1.0),
                    (false, true) => Color::rgba(0.13, 0.13, 0.15, 0.58),
                    (false, false) => Color::rgba(0.15, 0.15, 0.17, 1.0),
                };
                p.fill_rounded(pan, pan_r, tint);
                if let Some(g) = p.path(|b| {
                    b.rounded_rect(pan, pan_r, true);
                    b.rounded_rect(pan.inset(1.0), (pan_r - 1.0).max(0.0), false);
                }) {
                    let stops: &[(f32, Color)] = if light {
                        &[(0.0, Color::black(0.06)), (1.0, Color::black(0.10))]
                    } else {
                        &[
                            (0.0, Color::white(0.16)),
                            (0.3, Color::white(0.06)),
                            (0.7, Color::white(0.05)),
                            (1.0, Color::white(0.10)),
                        ]
                    };
                    p.fill_geometry_vgrad(&g, pan.y, pan.bottom(), stops);
                }
                p.alpha = base;
                // (p563: the edge can be dragged: a line shows while the pointer is on it)
                if body.right() > lay && lay > 1.0 && (self.side_drag || self.div_hot) {
                    p.line(lay - 2.0, body.y + 22.0, lay - 2.0, body.bottom() - 22.0, 2.0, Color::white(0.28));
                }
                if rc {
                    p.pop_round_clip();
                }
                p.pop_clip();
            }
            if ca > 0.001 {
                p.alpha = ca;
                p.push_clip(body);
                // (and round: nothing inside, like the list's fade at the bottom, squares off the corners)
                let mut rounded = p.push_round_clip(body, body_r);
                let listing = self.list.is_some();
                let white = Color::white(0.96);
                // p561: the side list (p563: it slides out and in as it is put away and brought back)
                if self.split && open_k > 0.001 {
                    let off = lay - side_w;
                    p.set_local(1.0, 0.0, 0.0, off, 0.0);
                    (side_max, side_scroll) = side_panel(
                        &mut p,
                        &self.side,
                        &side_shown,
                        if self.turns.is_empty() { 0 } else { self.chat_id },
                        self.side_search,
                        &self.side_q,
                        side_scroll,
                        h,
                        side_w,
                        pulse,
                        self.hwnd,
                        &mut hot,
                        &die,
                    );
                    p.reset_local();
                    shift_side(&mut hot, off);
                }

                if let Some(list) = &self.list {
                    // -- Conversations (macOS 27): a big title, then the chats as tall squircle cards in two columns
                    // (when it was, the title in bold, the first words of the answer); the open one is ringed in
                    // blue; each day starts a new row of them
                    const SEC: f32 = 36.0;
                    const TOP: f32 = 56.0;
                    const GAP: f32 = 12.0;
                    let area = Rect::new(20.0, HEAD, w - 40.0, h - HEAD);
                    let cw = ((area.w - GAP) * 0.5).floor();
                    // p568: the cards' heights come from their titles as they really wrap (measured once each and
                    // kept) and from how long their first words are
                    let title_st = TextStyle::new(17.0, Color::white(0.96)).weight(700).top().wrap();
                    let mut lay: Vec<(Rect, Result<&'static str, usize>)> = Vec::with_capacity(shown.len() + 6);
                    let mut col_y = [TOP, TOP];
                    let mut last_sec = "";
                    for &i in &shown {
                        let sec = section_of(list[i].at);
                        if sec != last_sec {
                            let y = col_y[0].max(col_y[1]);
                            lay.push((Rect::new(0.0, y, area.w, SEC), Ok(sec)));
                            col_y = [y + SEC, y + SEC];
                            last_sec = sec;
                        }
                        let c = &list[i];
                        let pv_n = c.turns.first().map(|(_, a)| a.chars().count().min(160)).unwrap_or(0);
                        let th = title_h(&mut p, &c.title, &title_st, cw - 28.0, 3.0);
                        let pl = ((pv_n as f32 * 6.6 / (cw - 28.0).max(20.0)).ceil()).clamp(0.0, 6.0);
                        let ch = (40.0 + th + if pl > 0.0 { 8.0 + pl * 16.0 } else { 0.0 } + 18.0).max(cw * 0.72);
                        let k = if col_y[1] < col_y[0] { 1 } else { 0 };
                        lay.push((Rect::new(k as f32 * (cw + GAP), col_y[k], cw, ch), Err(i)));
                        col_y[k] += ch + GAP;
                    }
                    // room under the last one for the floating buttons
                    let total = col_y[0].max(col_y[1]) + 84.0;
                    max_scroll = (total - area.h).max(0.0);
                    scroll = scroll.clamp(0.0, max_scroll);
                    p.push_clip(area);
                    let y0 = area.y - scroll;
                    p.text(
                        if self.search { "Search" } else { "Conversations" },
                        Rect::new(area.x + 4.0, y0 + 4.0, area.w - 8.0, 42.0),
                        &TextStyle::new(30.0, Color::white(0.97)).weight(700),
                    );
                    let prev_st = TextStyle::new(12.5, Color::white(0.50)).top().wrap();
                    let when_st = TextStyle::new(11.5, Color::white(0.45)).semibold();
                    let sec_st = TextStyle::new(13.0, Color::white(0.42)).semibold();
                    if shown.is_empty() {
                        let (big, small) = if self.search && !self.input.trim().is_empty() {
                            ("No results", "Try other words.")
                        } else {
                            ("No conversations yet", "Every chat with Siri is kept here.")
                        };
                        let cy = area.y + area.h * 0.42;
                        p.text(
                            big,
                            Rect::new(area.x, cy - 24.0, area.w, 24.0),
                            &TextStyle::new(17.0, Color::white(0.80)).semibold().center(),
                        );
                        p.text(
                            small,
                            Rect::new(area.x, cy + 2.0, area.w, 20.0),
                            &TextStyle::new(12.5, Color::white(0.42)).center(),
                        );
                    }
                    for (lr, it) in &lay {
                        let r = Rect::new(area.x + lr.x, y0 + lr.y, lr.w, lr.h);
                        // only what shows is drawn (a long list stays cheap)
                        if r.y > area.bottom() || r.bottom() < area.y {
                            continue;
                        }
                        match it {
                            Ok(sec) => p.text(sec, Rect::new(r.x + 6.0, r.y + 12.0, r.w, 20.0), &sec_st),
                            Err(i) => {
                                let c = &list[*i];
                                // p588: deleted: it shrinks and fades away
                                let dk = die.iter().find(|d| d.0 == c.id).map_or(0.0, |d| side_ease(d.1));
                                let a_card = p.alpha;
                                p.alpha = a_card * (1.0 - dk);
                                let shrink = p.push_scale(1.0 - 0.18 * dk, r.cx(), r.cy());
                                let open = c.id == self.chat_id && !self.turns.is_empty();
                                p.fill_rounded(r, 26.0, Color::rgba(0.17, 0.17, 0.17, 0.97));
                                // p567: a little lighter while the pointer is on it
                                let rk = shov(&p, r);
                                if rk > 0.001 {
                                    p.fill_rounded(r, 26.0, Color::white(0.04 * rk));
                                }
                                super::rim(&mut p, r, 26.0, 0.5);
                                if open {
                                    p.stroke_rounded(r.inset(1.0), 25.0, 2.0, Color::rgba(0.26, 0.53, 1.0, 1.0));
                                }
                                p.text(
                                    &super::chat_when(c.at),
                                    Rect::new(r.x + 14.0, r.y + 13.0, r.w - 46.0, 16.0),
                                    &when_st,
                                );
                                let inner = Rect::new(r.x + 14.0, r.y + 34.0, r.w - 28.0, r.h - 34.0 - 14.0);
                                p.push_clip(inner);
                                // p568: the title's real height (its words never run under the first words of the answer)
                                let th = title_h(&mut p, &c.title, &title_st, inner.w, 3.0);
                                p.push_clip(Rect::new(inner.x, inner.y, inner.w, th + 1.0));
                                p.text(&c.title, Rect::new(inner.x, inner.y, inner.w, th + 4.0), &title_st);
                                p.pop_clip();
                                let pv = c.turns.first().map(|(_, a)| preview(a)).unwrap_or_default();
                                if !pv.is_empty() {
                                    p.text(&pv, Rect::new(inner.x, inner.y + th + 8.0, inner.w, 200.0), &prev_st);
                                }
                                p.pop_clip();
                                let del = Rect::centered(r.right() - 20.0, r.y + 21.0, 24.0, 24.0);
                                p.icon(Icon::Trash, del.inset(6.0), Color::white(0.28 + 0.5 * shov(&p, del)));
                                p.pop_local(shrink);
                                p.alpha = a_card;
                                if dk <= 0.0 {
                                    hot.dels.push((del.expand(2.0), *i));
                                    hot.rows.push((r, *i));
                                }
                            }
                        }
                    }
                    p.pop_clip();
                    // the list fades out under the buttons
                    let fade = Rect::new(body.x, h - 104.0, body.w, 104.0);
                    if let Some(g) = p.path(|b| {
                        super::rr(b, fade, 0.0);
                        for (hr, hrad) in holes.iter().filter(|(hr, _)| hr.cy() > fade.y) {
                            b.smooth_rounded_rect_ccw(*hr, *hrad);
                        }
                    }) {
                        p.fill_geometry_vgrad(
                            &g,
                            fade.y,
                            fade.bottom(),
                            &[(0.0, Color::rgba(0.0, 0.0, 0.0, 0.0)), (0.7, Color::rgba(DB, DB, DB, 0.92))],
                        );
                    }
                    // the glass buttons soften what scrolls under them (Liquid Glass: a light blur, not sharp words)
                    if gt >= 0.999 && ca >= 0.999 {
                        // (the clips are let go first: the blur works on what is already in the window)
                        if rounded {
                            p.pop_round_clip();
                        }
                        p.pop_clip();
                        let (sbx, nbx) = (
                            Rect::centered(44.0, h - 42.0, 48.0, 48.0),
                            Rect::centered(w - 44.0, h - 42.0, 48.0, 48.0),
                        );
                        let mut ok = p.frost_under(sbx, 24.0, 1.4) && p.frost_under(nbx, 24.0, 1.4);
                        if self.search {
                            let fr = Rect::new(sbx.right() + 10.0, sbx.y, nbx.x - 10.0 - (sbx.right() + 10.0), 48.0);
                            ok &= p.frost_under(fr, 24.0, 1.4);
                        }
                        if !ok && !FROST_SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                            crate::log!("siri window: the glass buttons could not blur what is under them");
                        }
                        p.push_clip(body);
                        rounded = p.push_round_clip(body, body_r);
                    }
                    // search at the left, a new chat at the right (round glass), the search field between them
                    let sb = Rect::centered(44.0, h - 42.0, 48.0, 48.0);
                    glass_btn(&mut p, sb, self.search);
                    // search: the glass pops
                    let sa = super::btn_age("s-search");
                    magnifier(
                        &mut p,
                        sb.cx(),
                        sb.cy(),
                        super::btn_press(sa) * (1.0 + 0.25 * super::btn_bump(sa, 0.35)),
                        white,
                    );
                    hot.search = Some(sb.expand(3.0));
                    let nb = Rect::centered(w - 44.0, h - 42.0, 48.0, 48.0);
                    glass_btn(&mut p, nb, false);
                    // a new chat: the pencil wiggles
                    let na = super::btn_age("s-new");
                    let wig = if na < 0.6 { 14.0 * (na * 30.0).sin() * (1.0 - na / 0.6) } else { 0.0 };
                    let prev = p.push_rotate(wig, nb.cx(), nb.cy());
                    super::sf_compose(&mut p, nb.cx(), nb.cy(), 18.0 * super::btn_press(na), white);
                    p.pop_local(prev);
                    hot.compose = Some(nb.expand(3.0));
                    // p567: the search field opens out from the search button (and folds back), it does not just appear
                    let sk = S_HOV.with(|h| h.borrow_mut().ease(2, if self.search { 1.0 } else { 0.0 }, 0.2));
                    let a_srch = p.alpha;
                    if sk > 0.001 {
                        p.alpha = a_srch * sk.min(1.0);
                        let full = nb.x - 10.0 - (sb.right() + 10.0);
                        let fr = Rect::new(sb.right() + 10.0, sb.y, full * (0.55 + 0.45 * super::glide(sk)), 48.0);
                        p.fill_rounded(fr, 24.0, Color::rgba(0.20, 0.20, 0.22, 0.80));
                        super::rim(&mut p, fr, 24.0, 0.55);
                        let ir = Rect::new(fr.x + 18.0, fr.y, fr.w - 36.0, fr.h);
                        if self.input.is_empty() {
                            p.text("Search", ir, &TextStyle::new(15.0, Color::white(0.42)));
                            super::caret(&mut p, ir.x - 1.0, fr.cy(), 20.0, pulse);
                        } else {
                            let st = TextStyle::new(15.0, Color::white(0.96));
                            let s = super::tail(&self.input, 30);
                            let (qw, _) = p.measure(&s, &st);
                            p.text(&s, ir, &st);
                            super::caret(&mut p, ir.x + qw.min(ir.w) + 1.5, fr.cy(), 20.0, pulse);
                        }
                        p.alpha = a_srch;
                    }
                } else {
                    // -- the chat: what was asked in grey bubbles at the right, the answers as plain text ---------
                    // p561: beside the side list, the chat is the window's right-hand part
                    let (w, body) = if self.split { (w - lay, Rect::new(0.0, 0.0, w - lay, h)) } else { (w, body) };
                    if self.split {
                        p.set_local(1.0, 0.0, 0.0, lay, 0.0);
                    }
                    let foot = FOOT + if self.atts.is_empty() { 0.0 } else { CHIPS };
                    let area = Rect::new(24.0, HEAD, w - 48.0, (h - HEAD - foot).max(10.0));
                    let bub_one = TextStyle::new(14.0, Color::white(0.96));
                    let bub_st = TextStyle::new(14.0, Color::white(0.96)).top().wrap();
                    let ans_st = TextStyle::new(15.0, Color::white(0.93)).top().wrap();
                    if self.turns.is_empty() {
                        p.text(
                            "Ask Siri anything",
                            Rect::new(area.x, area.cy() - 24.0, area.w, 24.0),
                            &TextStyle::new(17.0, Color::white(0.80)).semibold().center(),
                        );
                        p.text(
                            "Your whole conversation stays here.",
                            Rect::new(area.x, area.cy() + 2.0, area.w, 20.0),
                            &TextStyle::new(12.5, Color::white(0.42)).center(),
                        );
                        max_scroll = 0.0;
                        scroll = 0.0;
                    } else {
                        let bmax = area.w * 0.78;
                        let answers: Vec<String> = self.turns.iter().map(|t| super::plain(&t.a)).collect();
                        let mut sizes: Vec<(f32, f32, f32)> = Vec::with_capacity(self.turns.len());
                        let mut total = 12.0;
                        for (ti, (t, a)) in self.turns.iter().zip(&answers).enumerate() {
                            let (tw, _) = p.measure(&t.q, &bub_one);
                            let bw = (tw + 30.0).min(bmax);
                            let bh = p.measure_wrapped(&t.q, &bub_st, bw - 30.0) + 20.0;
                            // (p574: room for the bigger thinking dots and their glow)
                            let ah = if a.is_empty() { 48.0 } else { p.measure_wrapped(a, &ans_st, area.w) + 4.0 };
                            sizes.push((bw, bh, ah));
                            total += bh
                                + 16.0
                                + if t.files > 0 { 18.0 } else { 0.0 }
                                + ah
                                + if a.is_empty() { 0.0 } else { 34.0 }
                                + if pics.get(ti).is_some_and(|v| !v.is_empty()) { PIC_H + 12.0 } else { 0.0 }
                                + 18.0;
                        }
                        max_scroll = (total - area.h).max(0.0);
                        if self.stick {
                            scroll = max_scroll;
                        }
                        scroll = scroll.clamp(0.0, max_scroll);
                        p.push_clip(area);
                        let mut y = area.y + 12.0 - scroll;
                        for (i, ((t, a), (bw, bh, ah))) in self.turns.iter().zip(&answers).zip(&sizes).enumerate() {
                            let b = Rect::new(area.right() - bw - 5.0, y, *bw, *bh);
                            super::bubble(&mut p, b, 18.0, Color::rgba(0.17, 0.17, 0.18, 1.0));
                            p.text(&t.q, Rect::new(b.x + 15.0, b.y + 10.0, b.w - 30.0, b.h - 12.0), &bub_st);
                            y += bh + 16.0;
                            if t.files > 0 {
                                let word = if t.files == 1 {
                                    "1 file attached".to_string()
                                } else {
                                    format!("{} files attached", t.files)
                                };
                                p.text(
                                    &word,
                                    Rect::new(area.x, y - 12.0, area.w, 16.0),
                                    &TextStyle::new(11.0, Color::white(0.45)).right(),
                                );
                                y += 18.0;
                            }
                            if let Some(pv) = pics.get(i).filter(|v| !v.is_empty()) {
                                super::draw_pic_strip(&mut p, pv, area.x, y, area.w, PIC_H);
                                y += PIC_H + 12.0;
                            }
                            if a.is_empty() {
                                if waiting && i + 1 == self.turns.len() {
                                    // the dots and the grey words of what Siri is doing (as in macOS 27)
                                    super::think_line(
                                        &mut p,
                                        // p574: bigger dots and words, with room for the glow (the animation is the same)
                                        area.x,
                                        y + 24.0,
                                        12.0,
                                        wait_t,
                                        t_spin(self.born),
                                        &TextStyle::new(17.0, Color::white(0.50)),
                                    );
                                }
                            } else {
                                let col = if t.err { Color::rgba(1.0, 0.62, 0.58, 0.95) } else { Color::white(0.93) };
                                let st = TextStyle { color: col, ..ans_st };
                                let ar = Rect::new(area.x, y, area.w, *ah);
                                match self.reveal {
                                    Some((ri, t0)) if ri == i && !t.err => {
                                        let rpx = super::wipe_px(*ah, t0.elapsed().as_secs_f32());
                                        if rpx < *ah + super::REVEAL_EDGE {
                                            super::draw_reveal(&mut p, a, ar, &st, rpx);
                                        } else {
                                            p.text(a, ar, &st);
                                        }
                                    }
                                    _ => p.text(a, ar, &st),
                                }
                            }
                            y += ah;
                            if !a.is_empty() {
                                // p566: in a faint capsule that starts where the answer's words do (as macOS 27
                                // has it; it was cut off at the left), and a tick for a moment once it is copied
                                let cap = Rect::new(area.x, y + 2.0, 42.0, 30.0);
                                // p567: lit while the pointer is on it; once copied, the tick pops in
                                let ck = shov(&p, cap);
                                p.fill_rounded(cap, 15.0, Color::white(0.04 + 0.06 * ck));
                                let cp = Rect::centered(cap.cx(), cap.cy(), 18.0, 18.0);
                                let age = self
                                    .copied
                                    .filter(|(ci, _)| *ci == i)
                                    .map_or(9.0, |(_, at)| at.elapsed().as_secs_f32());
                                let done = age < 1.4;
                                let (ic, ia) = if done { (Icon::Check, 0.85) } else { (Icon::Copy, 0.62 + 0.3 * ck) };
                                let pk = if done { 0.6 + 0.4 * super::pop((age / 0.2).min(1.0)) } else { 1.0 };
                                p.icon(ic, grow_r(cp, pk), Color::white(ia));
                                hot.copies.push((cap.expand(2.0), i));
                                y += 34.0;
                            }
                            y += 18.0;
                        }
                        p.pop_clip();
                    }
                    // the words fade out under the top and above the box (no hard edge)
                    let top = Rect::new(body.x, HEAD - 1.0, body.w, 30.0);
                    if let Some(g) = p.path(|b| super::rr(b, top, 0.0)) {
                        p.fill_geometry_vgrad(
                            &g,
                            top.y,
                            top.bottom(),
                            &[(0.0, Color::rgba(DB, DB, DB, 0.985)), (1.0, Color::rgba(DB, DB, DB, 0.0))],
                        );
                    }
                    let low = Rect::new(body.x, h - foot - 36.0, body.w, 52.0);
                    if let Some(g) = p.path(|b| super::rr(b, low, 0.0)) {
                        p.fill_geometry_vgrad(
                            &g,
                            low.y,
                            low.bottom(),
                            &[
                                (0.0, Color::rgba(DB, DB, DB, 0.0)),
                                (0.69, Color::rgba(DB, DB, DB, 0.6)),
                                (1.0, Color::rgba(DB, DB, DB, 0.0)),
                            ],
                        );
                    }

                    // -- the box at the bottom: a capsule of glass, + at the left, send at the right -----------------
                    let inp = Rect::new(16.0, h - 16.0 - 52.0, w - 32.0, 52.0);
                    // (the same smoky glass as the window's buttons, lighter: the window still shows faintly through it)
                    glass_bar(&mut p, inp, 26.0);
                    let ist = TextStyle::new(15.0, Color::white(0.96));
                    let sroom = if self.cfg.see_screen { 36.0 } else { 0.0 };
                    let ir = Rect::new(inp.x + 50.0, inp.y, inp.w - 50.0 - 60.0 - sroom, inp.h);
                    let plus = Rect::centered(inp.x + 26.0, inp.cy(), 30.0, 30.0);
                    // p567: a soft round light behind it while the pointer is on it
                    let pk = shov(&p, plus);
                    if pk > 0.001 {
                        p.fill_circle(plus.cx(), plus.cy(), 15.0, Color::white(0.09 * pk));
                    }
                    p.icon(Icon::Plus, plus.inset(7.5), Color::white(0.94));
                    hot.plus = Some(plus.expand(4.0));
                    // the files that go with the next question
                    let mut cx0 = inp.x + 6.0;
                    for a in &self.atts {
                        let name: String = if a.name.chars().count() > 18 {
                            a.name.chars().take(17).collect::<String>() + "\u{2026}"
                        } else {
                            a.name.clone()
                        };
                        let (tw, _) = p.measure(&name, &TextStyle::new(12.0, Color::white(0.9)));
                        let chip = Rect::new(cx0, inp.y - CHIPS + 6.0, (tw + 66.0).min(w - 40.0 - (cx0 - inp.x)), 30.0);
                        p.fill_rounded(chip, 15.0, Color::white(0.12));
                        super::rim(&mut p, chip, 15.0, 0.5);
                        p.icon(
                            if a.mime.starts_with("image/") { Icon::Image } else { Icon::File },
                            Rect::centered(chip.x + 17.0, chip.cy(), 14.0, 14.0),
                            Color::white(0.82),
                        );
                        p.text(
                            &name,
                            Rect::new(chip.x + 32.0, chip.y, chip.w - 32.0 - 26.0, chip.h),
                            &TextStyle::new(12.0, Color::white(0.9)),
                        );
                        let xr = Rect::centered(chip.right() - 15.0, chip.cy(), 16.0, 16.0);
                        p.fill_circle(xr.cx(), xr.cy(), 8.0, Color::white(0.16 + 0.14 * shov(&p, xr)));
                        p.icon(Icon::Close, xr.inset(4.5), Color::white(0.82));
                        hot.chips.push(xr.expand(4.0));
                        cx0 += chip.w + 8.0;
                    }
                    if self.input.is_empty() {
                        p.text(
                            if waiting {
                                "Waiting for the answer\u{2026}"
                            } else if !self.note.is_empty() {
                                self.note.as_str()
                            } else if !self.atts.is_empty() {
                                "Ask about the files"
                            } else {
                                "Ask Siri"
                            },
                            ir,
                            &TextStyle::new(15.0, Color::white(0.42)),
                        );
                        super::caret(&mut p, ir.x - 1.0, inp.cy(), 22.0, pulse);
                    } else {
                        let shown_q = super::tail(&self.input, 40);
                        let (qw, _) = p.measure(&shown_q, &ist);
                        p.text(&shown_q, ir, &ist);
                        super::caret(&mut p, ir.x + qw.min(ir.w) + 1.5, inp.cy(), 22.0, pulse);
                    }
                    // the send button: a white circle with a dark arrow once there is something to send
                    let sbr = Rect::centered(inp.right() - 28.0, inp.cy(), 34.0, 34.0);
                    let ready = (!self.input.trim().is_empty() || !self.atts.is_empty()) && !waiting;
                    // (nothing behind the arrow until there is something to send: then Apple's white circle)
                    // p567: the white circle grows in (a small spring) as there is something to send, and goes again; the
                    // arrow turns dark with it
                    let rk = S_HOV.with(|h| h.borrow_mut().ease(1, if ready { 1.0 } else { 0.0 }, 0.16));
                    if rk > 0.001 {
                        p.fill_circle(
                            sbr.cx(),
                            sbr.cy(),
                            15.0 * (0.55 + 0.45 * super::pop(rk)),
                            Color::white(0.95 * rk.min(1.0)),
                        );
                    }
                    let ink = {
                        let l = 1.0 - rk.clamp(0.0, 1.0);
                        Color::rgba(l, l, l, 0.50 + 0.45 * rk.clamp(0.0, 1.0))
                    };
                    let (ax, ay) = (sbr.cx(), sbr.cy());
                    p.line(ax, ay + 6.5, ax, ay - 6.0, 2.2, ink);
                    p.line(ax, ay - 6.5, ax - 5.5, ay - 1.0, 2.2, ink);
                    p.line(ax, ay - 6.5, ax + 5.5, ay - 1.0, 2.2, ink);
                    hot.send = Some(sbr.expand(4.0));
                    // p591: a command Siri wants to run waits for a yes here too, as in the launcher: the command as it
                    // will run, Don't Allow and Allow (nothing runs until Allow is pressed)
                    if let Some(cmd) = super::ask_pending() {
                        let ch = 150.0;
                        let card = Rect::new(inp.x, inp.y - 12.0 - ch, inp.w, ch);
                        glass_bar(&mut p, card, 22.0);
                        p.text(
                            "Siri wants to run this command",
                            Rect::new(card.x + 18.0, card.y + 12.0, card.w - 36.0, 20.0),
                            &TextStyle::new(14.0, Color::white(0.95)).semibold(),
                        );
                        let cb = Rect::new(card.x + 14.0, card.y + 40.0, card.w - 28.0, 54.0);
                        p.fill_rounded(cb, 10.0, Color::white(0.07));
                        p.push_clip(cb.inset(8.0));
                        let shown: String = cmd.chars().take(400).collect();
                        p.text(
                            &shown,
                            Rect::new(cb.x + 10.0, cb.y + 7.0, cb.w - 20.0, 200.0),
                            &TextStyle::new(12.0, Color::white(0.88)).mono().top().wrap(),
                        );
                        p.pop_clip();
                        let yes = Rect::new(card.right() - 14.0 - 96.0, card.bottom() - 14.0 - 32.0, 96.0, 32.0);
                        let no = Rect::new(yes.x - 10.0 - 120.0, yes.y, 120.0, 32.0);
                        p.fill_rounded(no, 16.0, Color::white(0.12 + 0.08 * shov(&p, no)));
                        p.text("Don't Allow", no, &TextStyle::new(13.0, Color::white(0.92)).medium().center());
                        let flip = crate::gfx::grey_flip();
                        crate::gfx::set_grey_flip(false);
                        p.fill_rounded(
                            yes,
                            16.0,
                            Color::rgba(0.04, 0.47, 1.0, 1.0).lerp(Color::white(1.0), 0.12 * shov(&p, yes)),
                        );
                        p.text("Allow", yes, &TextStyle::new(13.0, Color::white(1.0)).semibold().center());
                        crate::gfx::set_grey_flip(flip);
                        hot.ask_yes = Some(yes);
                        hot.ask_no = Some(no);
                    }
                    // the screen button: pressed, the picture of the screen goes with the next question for sure
                    S_SCREEN_BTN.with(|b| b.set(None));
                    if self.cfg.see_screen {
                        let (bx, by) = (inp.right() - 66.0, inp.cy());
                        super::screen_btn_draw_bare(
                            &mut p,
                            bx,
                            by,
                            super::SCREEN_ONCE.load(std::sync::atomic::Ordering::Relaxed),
                        );
                        S_SCREEN_BTN.with(|b| b.set(Some(Rect::centered(bx, by, 32.0, 32.0))));
                    }
                    // p561: back to the window's own place (and the chat's buttons with it)
                    if self.split {
                        p.reset_local();
                        let sh = |r: Rect| Rect::new(r.x + lay, r.y, r.w, r.h);
                        hot.send = hot.send.map(sh);
                        hot.ask_yes = hot.ask_yes.map(sh);
                        hot.ask_no = hot.ask_no.map(sh);
                        hot.plus = hot.plus.map(sh);
                        hot.chips = hot.chips.iter().map(|r| sh(*r)).collect();
                        for c in hot.copies.iter_mut() {
                            c.0 = sh(c.0);
                        }
                        S_SCREEN_BTN.with(|b| b.set(b.get().map(sh)));
                    }
                }

                // -- the top: back at the left (to the conversations, or back to the chat), close at the right --
                if listing {
                    // the small title once the big one has scrolled away
                    let k = ((scroll - 24.0) / 22.0).clamp(0.0, 1.0);
                    if k > 0.01 {
                        let base = p.alpha;
                        p.alpha = base * k;
                        p.text(
                            "Conversations",
                            Rect::new(110.0, 0.0, w - 220.0, HEAD),
                            &TextStyle::new(15.0, white).semibold().center(),
                        );
                        p.alpha = base;
                    }
                }
                // p561: beside the side list: a new chat at the top left of the chat (no back: the list is always there)
                if self.split {
                    // (p563: right of the side list's button while the list is put away)
                    // (p566: right of the side list's button, which is right of the window lights, while the list is put
                    // away)
                    let nb =
                        Rect::centered(lay + 34.0 + (LIGHTS_X + 78.0 + 46.0 - 34.0) * (1.0 - open_k), 30.0, 36.0, 36.0);
                    glass_btn(&mut p, nb, false);
                    let na = super::btn_age("s-new");
                    let wig = if na < 0.6 { 14.0 * (na * 30.0).sin() * (1.0 - na / 0.6) } else { 0.0 };
                    let prev = p.push_rotate(wig, nb.cx(), nb.cy());
                    // (p588: Apple's square and pencil)
                    super::sf_compose(&mut p, nb.cx(), nb.cy(), 15.0 * super::btn_press(na), white);
                    p.pop_local(prev);
                    if peek_k < 0.5 {
                        hot.compose = Some(nb.expand(4.0));
                    }
                    // p563: put away, the side list peeks in over the chat (the pointer at the window's left edge)
                    if peek_k > 0.001 && open_k < 0.001 {
                        let off = side_w * (peek_k - 1.0);
                        let pr = Rect::new(off, 0.0, side_w, h);
                        // (a soft shadow along its right edge, then the list on dark glass)
                        let sr = Rect::new(pr.right(), 0.0, 26.0, h);
                        if let Some(g) = p.path(|b| super::rr(b, sr, 0.0)) {
                            p.fill_geometry_hgrad(
                                &g,
                                sr.x,
                                sr.right(),
                                &[(0.0, Color::black(0.32 * peek_k)), (1.0, Color::black(0.0))],
                            );
                        }
                        p.fill_rect(pr, Color::rgba(DB + 0.03, DB + 0.03, DB + 0.03, 0.98));
                        p.line(pr.right(), 14.0, pr.right(), h - 14.0, 1.0, Color::white(0.09));
                        p.set_local(1.0, 0.0, 0.0, off, 0.0);
                        let mut ph = Hot::default();
                        (side_max, side_scroll) = side_panel(
                            &mut p,
                            &self.side,
                            &side_shown,
                            if self.turns.is_empty() { 0 } else { self.chat_id },
                            self.side_search,
                            &self.side_q,
                            side_scroll,
                            h,
                            side_w,
                            pulse,
                            self.hwnd,
                            &mut ph,
                            &die,
                        );
                        p.reset_local();
                        shift_side(&mut ph, off);
                        hot.side_rows = ph.side_rows;
                        hot.side_dels = ph.side_dels;
                        hot.side_search = ph.side_search;
                    }
                    // p563: the side list's button: puts it away, or brings it back
                    // p566: at the side list's top right while it shows (where Apple's Siri app has its round button),
                    // sliding to just right of the window lights as the list goes
                    let tb_x = LIGHTS_X + 78.0 + (side_w - 34.0 - LIGHTS_X - 78.0) * open_k;
                    let tb = Rect::centered(tb_x, 30.0, 36.0, 36.0);
                    glass_btn(&mut p, tb, false);
                    // (p588: Apple's three lines, each shorter)
                    super::sf_filter(
                        &mut p,
                        tb.cx(),
                        tb.cy(),
                        16.0 * super::btn_press(super::btn_age("s-side")),
                        white,
                    );
                    hot.side_toggle = Some(tb.expand(4.0));
                    // p589: beside it, the button that shows the chats as rows or as squircle cards (it shows what it
                    // turns them into); it comes and goes with the side list
                    if open_k > 0.02 {
                        let mb = Rect::centered(tb.cx() - 44.0, 30.0, 36.0, 36.0);
                        let base = p.alpha;
                        p.alpha = base * open_k;
                        glass_btn(&mut p, mb, false);
                        let mk = super::btn_press(super::btn_age("s-mode"));
                        if SIDE_CARDS.with(|c| c.get()) {
                            super::sf_list_rows(&mut p, mb.cx(), mb.cy(), 16.0 * mk, white);
                        } else {
                            super::sf_grid(&mut p, mb.cx(), mb.cy(), 15.0 * mk, white);
                        }
                        p.alpha = base;
                        if open_k > 0.9 {
                            hot.side_mode = Some(mb.expand(3.0));
                        }
                    }
                }
                if !self.split && (!listing || !self.turns.is_empty()) {
                    // (p566: right of the window lights)
                    let back = Rect::centered(LIGHTS_X + 78.0, 30.0, 36.0, 36.0);
                    glass_btn(&mut p, back, false);
                    // back: the arrow nudges the way it goes
                    let ba = super::btn_age("s-back");
                    chevron_left(&mut p, back.cx() - 4.0 * super::btn_bump(ba, 0.35), back.cy(), white);
                    hot.back = Some(back.expand(4.0));
                }
                // p566: the search at the top right of the chat, as Apple's Siri app (it was at the side list's top)
                // p588: a box of glass with "Search" in it, as Apple's; clicked, it grows open toward the left with a little
                // spring and takes what is typed (and folds back when the search ends)
                if self.split {
                    let sk = S_HOV.with(|h| h.borrow_mut().ease(5, if self.side_search { 1.0 } else { 0.0 }, 0.30));
                    let sp = if self.side_search { super::pop(sk) } else { sk * sk * (3.0 - 2.0 * sk) };
                    let left = lay.max(0.0) + 34.0 + 30.0 + 14.0;
                    let room = (w - 16.0 - left).max(96.0);
                    let rest_w = 176.0f32.min(room);
                    let open_w = 300.0f32.min(room).max(rest_w);
                    let bw = (rest_w + (open_w - rest_w) * sp).max(60.0);
                    let sb = Rect::new(w - 16.0 - bw, 30.0 - 17.0, bw, 34.0);
                    glass_bar(&mut p, sb, 17.0);
                    let hk = shov(&p, sb).max(sk);
                    if hk > 0.001 {
                        p.fill_rounded(sb, 17.0, Color::white(0.05 * hk));
                    }
                    let sa = super::btn_age("s-search");
                    let mk = super::btn_press(sa) * (1.0 + 0.2 * super::btn_bump(sa, 0.35));
                    super::sf_search(&mut p, sb.x + 19.0, sb.cy(), 14.0 * mk, Color::white(0.80));
                    let tr = Rect::new(sb.x + 34.0, sb.y, (sb.w - 44.0).max(1.0), sb.h);
                    p.push_clip(tr);
                    if self.side_search && !self.side_q.is_empty() {
                        let st = TextStyle::new(13.5, Color::white(0.96));
                        let q = super::tail(&self.side_q, 40);
                        let (qw, _) = p.measure(&q, &st);
                        p.text(&q, tr, &st);
                        super::caret(&mut p, tr.x + qw.min(tr.w - 2.0) + 1.5, sb.cy(), 16.0, pulse);
                    } else {
                        p.text("Search", tr, &TextStyle::new(13.5, Color::white(0.55)));
                        if self.side_search {
                            super::caret(&mut p, tr.x - 1.0, sb.cy(), 16.0, pulse);
                        }
                    }
                    p.pop_clip();
                    hot.side_search = Some(sb.expand(3.0));
                }
                // p566: close, minimise and zoom: the three window lights at the top left, as macOS (no x at the right)
                let flip = crate::gfx::grey_flip();
                crate::gfx::set_grey_flip(false);
                // p567: the signs fade in and out with the pointer; the colour comes and goes softly
                let lhk = shov(&p, lights_area());
                let lak = S_HOV.with(|h| h.borrow_mut().ease(3, if self.active { 1.0 } else { 0.0 }, 0.2));
                traffic_lights(&mut p, LIGHTS_X, 30.0, lhk, lak, apps_light());
                crate::gfx::set_grey_flip(flip);
                hot.close = Some(Rect::centered(LIGHTS_X, 30.0, LIGHTS_GAP - 1.0, 24.0));
                hot.min = Some(Rect::centered(LIGHTS_X + LIGHTS_GAP, 30.0, LIGHTS_GAP - 1.0, 24.0));
                hot.zoom = Some(Rect::centered(LIGHTS_X + 2.0 * LIGHTS_GAP, 30.0, LIGHTS_GAP - 1.0, 24.0));
                if rounded {
                    p.pop_round_clip();
                }
                p.pop_clip();
            }
        }
        crate::gfx::set_grey_flip(false);
        if let Err(err) = self.host.end_draw() {
            crate::log!("siri window: end_draw failed: {err}");
        }
        self.res.end_frame();
        self.hot = hot;
        self.max_scroll = max_scroll;
        self.scroll = scroll;
        self.side_max = side_max;
        self.side_scroll = side_scroll;
    }

    /// The conversations that show: all of them, or those that match what is typed while searching (the title and
    /// the start of the first answer are looked at).
    fn shown(&self) -> Vec<usize> {
        let Some(list) = &self.list else { return Vec::new() };
        let q = self.input.trim().to_lowercase();
        if !self.search || q.is_empty() {
            return (0..list.len()).collect();
        }
        list.iter()
            .enumerate()
            .filter(|(_, c)| {
                c.title.to_lowercase().contains(&q)
                    || c.turns.first().is_some_and(|(a, b)| {
                        a.to_lowercase().contains(&q)
                            || b.chars().take(400).collect::<String>().to_lowercase().contains(&q)
                    })
            })
            .map(|(i, _)| i)
            .collect()
    }
}

/// p561: the side list of the Siri window (as Apple's): the conversations as cards in two columns, each with when it
/// was, its title in bold, and its first picture (or the start of its answer); the open one ringed in blue; the list's
/// title and its search at the top. Returns how far it can scroll and how far it is scrolled.
#[allow(clippy::too_many_arguments)]
fn side_panel(
    p: &mut Painter,
    side: &[super::SavedChat],
    shown: &[usize],
    open_id: u64,
    searching: bool,
    q: &str,
    scroll: f32,
    h: f32,
    sw: f32,
    _pulse: f32,
    _hwnd: HWND,
    hot: &mut Hot,
    die: &[(u64, f32)],
) -> (f32, f32) {
    // p589: the squircle cards when they are chosen (the button beside the side list's)
    if SIDE_CARDS.with(|c| c.get()) {
        return side_cards(p, side, shown, open_id, searching, q, scroll, h, sw, _pulse, _hwnd, hot, die);
    }
    // p588: as Apple's Siri app: the chats as rows under "Today", "Yesterday" and so on (a bold title, then two lines
    // of the answer in grey, a hairline between them), the open one on a soft lighter rounded strip; a deleted one fades,
    // slides a little to the left and folds away, the rows under it sliding up. Its search is the box at the top right.
    const SEC: f32 = 30.0;
    const ROW: f32 = 64.0;
    let top = HEAD + 4.0;
    let area = Rect::new(12.0, top, (sw - 22.0).max(10.0), (h - top - 22.0).max(10.0));
    // (where each section's title and each row lie, and how far each row has gone)
    let mut lay: Vec<(f32, f32, Result<&'static str, usize>, f32)> = Vec::with_capacity(shown.len() + 8);
    let mut y = 0.0f32;
    let mut last = "";
    for &i in shown {
        let c = &side[i];
        let k = die.iter().find(|d| d.0 == c.id).map_or(0.0, |d| d.1);
        let sec = section_of(c.at);
        if sec != last {
            lay.push((y, SEC, Ok(sec), 0.0));
            y += SEC;
            last = sec;
        }
        let rh = ROW * (1.0 - side_ease(k));
        lay.push((y, rh, Err(i), k));
        y += rh;
    }
    let total = y + 24.0;
    let max = (total - area.h).max(0.0);
    let scroll = scroll.clamp(0.0, max);
    if shown.is_empty() {
        let (big, small) = if searching && !q.trim().is_empty() {
            ("No results", "Try other words.")
        } else {
            ("No conversations yet", "Every chat with Siri is kept here.")
        };
        let cy = area.y + area.h * 0.40;
        p.text(
            big,
            Rect::new(area.x, cy - 24.0, area.w, 24.0),
            &TextStyle::new(16.0, Color::white(0.80)).semibold().center(),
        );
        p.text(small, Rect::new(area.x, cy + 2.0, area.w, 20.0), &TextStyle::new(12.0, Color::white(0.42)).center());
    }
    let sec_st = TextStyle::new(13.0, Color::white(0.70)).weight(700);
    let title_st = TextStyle::new(13.5, Color::white(0.96)).weight(700);
    let prev_st = TextStyle::new(12.0, Color::white(0.52)).top().wrap();
    p.push_clip(area);
    for (n, (ly, rh, what, k)) in lay.iter().enumerate() {
        let r = Rect::new(area.x, area.y + ly - scroll, area.w, *rh);
        if *rh < 0.5 || r.y > area.bottom() || r.bottom() < area.y {
            continue;
        }
        match what {
            Ok(sec) => p.text(sec, Rect::new(r.x + 10.0, r.y + 9.0, r.w - 20.0, 18.0), &sec_st),
            Err(i) => {
                let c = &side[*i];
                let e = side_ease(*k);
                let base = p.alpha;
                p.alpha = base * (1.0 - (*k * 1.6).min(1.0));
                p.push_clip(r);
                // (the row is drawn whole and cut to what is left of its height as it folds)
                let rr = Rect::new(r.x - 18.0 * e, r.y, r.w, ROW);
                let sel = c.id == open_id;
                let hk = if *k > 0.0 { 0.0 } else { shov(p, r) };
                let strip = Rect::new(rr.x, rr.y + 2.0, rr.w, ROW - 4.0);
                if sel {
                    p.fill_rounded(strip, 11.0, Color::white(0.14));
                } else if hk > 0.001 {
                    p.fill_rounded(strip, 11.0, Color::white(0.06 * hk));
                }
                let trash = if hk > 0.02 { 26.0 } else { 0.0 };
                let tr = Rect::new(rr.x + 12.0, rr.y + 10.0, (rr.w - 24.0 - trash).max(1.0), 19.0);
                p.push_clip(tr);
                let tt = fit(p, &c.title, &title_st, tr.w);
                p.text(&tt, tr, &title_st);
                p.pop_clip();
                if let Some((_, a)) = c.turns.first() {
                    let pr = Rect::new(rr.x + 12.0, rr.y + 30.0, (rr.w - 24.0).max(1.0), 30.0);
                    p.push_clip(pr);
                    p.text(&preview(a), Rect::new(pr.x, pr.y, pr.w, 60.0), &prev_st);
                    p.pop_clip();
                }
                // (a hairline under it, unless it or the next one is on its strip)
                let next_sel = match lay.get(n + 1) {
                    Some((_, _, Err(j), _)) => side[*j].id == open_id,
                    _ => true,
                };
                if !sel && !next_sel && hk < 0.5 {
                    p.line(rr.x + 12.0, rr.y + ROW - 0.5, rr.right() - 12.0, rr.y + ROW - 0.5, 1.0, Color::white(0.08));
                }
                // the bin shows while the pointer is on the row
                let del = Rect::centered(rr.right() - 19.0, rr.y + 19.0, 22.0, 22.0);
                if hk > 0.01 {
                    p.icon(Icon::Trash, del.inset(5.0), Color::white((0.32 + 0.55 * shov(p, del)) * hk));
                }
                p.pop_clip();
                p.alpha = base;
                if *k <= 0.0 {
                    if hk > 0.3 {
                        hot.side_dels.push((del.expand(2.0), *i));
                    }
                    hot.side_rows.push((r, *i));
                }
            }
        }
    }
    p.pop_clip();
    (max, scroll)
}

/// p588: a line of text cut to `w` with "…" at the end when it is longer (each title is worked out once a width).
fn fit(p: &mut Painter, s: &str, st: &TextStyle, w: f32) -> String {
    thread_local! {
        static FIT: RefCell<std::collections::HashMap<(String, i32), String>> = RefCell::new(Default::default());
    }
    let key = (s.to_string(), w as i32);
    if let Some(v) = FIT.with(|f| f.borrow().get(&key).cloned()) {
        return v;
    }
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let out = if p.measure(&one, st).0 <= w {
        one
    } else {
        let ch: Vec<char> = one.chars().collect();
        let (mut lo, mut hi) = (0usize, ch.len());
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let t: String = ch[..mid].iter().collect::<String>().trim_end().to_string() + "\u{2026}";
            if p.measure(&t, st).0 <= w {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        ch[..lo].iter().collect::<String>().trim_end().to_string() + "\u{2026}"
    };
    FIT.with(|f| {
        let mut f = f.borrow_mut();
        if f.len() > 400 {
            f.clear();
        }
        f.insert(key, out.clone());
    });
    out
}

fn side_cards(
    p: &mut Painter,
    side: &[super::SavedChat],
    shown: &[usize],
    open_id: u64,
    searching: bool,
    q: &str,
    scroll: f32,
    h: f32,
    sw: f32,
    pulse: f32,
    hwnd: HWND,
    hot: &mut Hot,
    die: &[(u64, f32)],
) -> (f32, f32) {
    const GAP: f32 = 10.0;
    const PAD: f32 = 14.0;
    // p566: the side list's top holds the window lights at the left and its own button at the right, as Apple's Siri
    // app (no title; its search is at the top right of the chat now)
    let top = HEAD + 4.0;
    let _ = pulse;
    let area = Rect::new(PAD, top, sw - PAD * 2.0 - 2.0, (h - top - 20.0).max(10.0));
    // (p563: one column of cards once the list is narrow)
    let two = area.w >= 300.0;
    let cw = if two { ((area.w - GAP) * 0.5).floor() } else { area.w };
    // p568: the cards' heights come from their titles as they really wrap (measured once each and kept) and from how
    // long their first words are
    let title_st = TextStyle::new(15.0, Color::white(0.96)).weight(700).top().wrap();
    let mut lay: Vec<(Rect, usize, Option<String>)> = Vec::with_capacity(shown.len());
    let mut col_y = [0.0f32, 0.0];
    for &i in shown {
        let c = &side[i];
        let tag = c.turns.iter().find_map(|(_, a)| super::pic_tags(a).into_iter().next());
        let th = title_h(p, &c.title, &title_st, cw - 24.0, 4.0);
        let extra = if tag.is_some() {
            8.0 + cw * 0.78
        } else {
            let n = c.turns.first().map(|(_, a)| a.chars().count().min(150)).unwrap_or(0);
            let pl = ((n as f32 * 6.2 / (cw - 24.0).max(20.0)).ceil()).clamp(0.0, 5.0);
            if pl > 0.0 {
                8.0 + pl * 15.0
            } else {
                0.0
            }
        };
        let ch = (36.0 + th + extra + 14.0).max(if two { cw * 0.9 } else { 120.0 });
        let k = if two && col_y[1] < col_y[0] { 1 } else { 0 };
        lay.push((Rect::new(k as f32 * (cw + GAP), col_y[k], cw, ch), i, tag));
        col_y[k] += ch + GAP;
    }
    let total = col_y[0].max(col_y[1]) + 28.0;
    let max = (total - area.h).max(0.0);
    let scroll = scroll.clamp(0.0, max);
    if shown.is_empty() {
        let (big, small) = if searching && !q.trim().is_empty() {
            ("No results", "Try other words.")
        } else {
            ("No conversations yet", "Every chat with Siri is kept here.")
        };
        let cy = area.y + area.h * 0.40;
        p.text(
            big,
            Rect::new(area.x, cy - 24.0, area.w, 24.0),
            &TextStyle::new(16.0, Color::white(0.80)).semibold().center(),
        );
        p.text(small, Rect::new(area.x, cy + 2.0, area.w, 20.0), &TextStyle::new(12.0, Color::white(0.42)).center());
    }
    let prev_st = TextStyle::new(12.0, Color::white(0.50)).top().wrap();
    let when_st = TextStyle::new(11.0, Color::white(0.45)).semibold();
    p.push_clip(area);
    // (pictures are only asked for while their card shows, a few at a time)
    let mut asked = 0;
    for (lr, i, tag) in &lay {
        let r = Rect::new(area.x + lr.x, area.y + lr.y - scroll, lr.w, lr.h);
        // only what shows is drawn (a long list stays cheap)
        if r.y > area.bottom() || r.bottom() < area.y {
            continue;
        }
        let c = &side[*i];
        // p589: deleted: it shrinks and fades away
        let dk = die.iter().find(|d| d.0 == c.id).map_or(0.0, |d| side_ease(d.1));
        let a_card = p.alpha;
        p.alpha = a_card * (1.0 - dk);
        let shrink = p.push_scale(1.0 - 0.18 * dk, r.cx(), r.cy());
        // p567: a little lighter while the pointer is on it
        p.fill_rounded(r, 22.0, Color::white(0.075 + 0.04 * shov(p, r)));
        // (p583: the chat cards keep 582's rim, lit as Apple's icons)
        crate::gfx::set_icon_rims(true);
        super::rim(p, r, 22.0, 0.4);
        crate::gfx::set_icon_rims(false);
        if c.id == open_id {
            p.stroke_rounded(r.inset(1.0), 21.0, 2.0, Color::rgba(0.26, 0.53, 1.0, 1.0));
        }
        p.text(&super::chat_when(c.at), Rect::new(r.x + 12.0, r.y + 11.0, r.w - 40.0, 15.0), &when_st);
        // p568: the title's real height, so the picture or the words under it never cover it (and a title longer than
        // its four lines stops cleanly at the last one)
        let th = title_h(p, &c.title, &title_st, r.w - 24.0, 4.0);
        let inner = Rect::new(r.x + 12.0, r.y + 30.0, r.w - 24.0, (th + 1.0).min((r.h - 40.0).max(1.0)));
        p.push_clip(inner);
        p.text(&c.title, Rect::new(inner.x, inner.y, inner.w, th + 4.0), &title_st);
        p.pop_clip();
        let by = r.y + 30.0 + th + 8.0;
        let below = Rect::new(r.x + 8.0, by, r.w - 16.0, (r.bottom() - 8.0 - by).max(0.0));
        match tag {
            Some(g) => {
                if asked < 6 {
                    super::pic_request(g, hwnd);
                    asked += 1;
                }
                match super::pic_ready(g) {
                    Some(img) => p.image(&img, below, 16.0, 1.0),
                    None => p.fill_rounded(below, 16.0, Color::white(0.05)),
                }
            }
            None => {
                if let Some((_, a)) = c.turns.first() {
                    let pv = preview(a);
                    p.push_clip(below);
                    p.text(&pv, Rect::new(below.x + 4.0, below.y, below.w - 8.0, below.h + 40.0), &prev_st);
                    p.pop_clip();
                }
            }
        }
        let del = Rect::centered(r.right() - 17.0, r.y + 18.0, 22.0, 22.0);
        p.icon(Icon::Trash, del.inset(5.5), Color::white(0.28 + 0.5 * shov(p, del)));
        p.pop_local(shrink);
        p.alpha = a_card;
        if dk <= 0.0 {
            hot.side_dels.push((del.expand(2.0), *i));
            hot.side_rows.push((r, *i));
        }
    }
    p.pop_clip();
    (max, scroll)
}

/// p563: eased (slow at both ends).
fn side_ease(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    v * v * (3.0 - 2.0 * v)
}

/// p563: the side list's clickable places, moved by `dx` (it was drawn slid that far).
fn shift_side(hot: &mut Hot, dx: f32) {
    if dx.abs() < 0.01 {
        return;
    }
    let sh = |r: Rect| Rect::new(r.x + dx, r.y, r.w, r.h);
    for e in hot.side_rows.iter_mut().chain(hot.side_dels.iter_mut()) {
        e.0 = sh(e.0);
    }
    hot.side_search = hot.side_search.map(sh);
}

/// Which day group a chat goes under (iOS 27 groups the conversations by how long ago they were).
fn section_of(at: u64) -> &'static str {
    let days = super::chat_now().saturating_sub(at) / 86_400_000;
    match days {
        0 => "Today",
        1 => "Yesterday",
        2..=6 => "Previous 7 Days",
        7..=29 => "Previous 30 Days",
        _ => "Older",
    }
}

thread_local! {
    /// p568: how tall each chat's title is once wrapped (its words, its width, its size), kept so a long list stays
    /// cheap.
    static TITLE_H: RefCell<std::collections::HashMap<(u64, u32, u32), f32>> =
        RefCell::new(std::collections::HashMap::new());
}

/// p568: how tall a chat's title is drawn: its words wrapped in `w` as they will be (long words wrap early, so the
/// count of its letters is not enough), at most `most` lines. Measured once for each title and width, then kept.
fn title_h(p: &mut Painter, s: &str, st: &TextStyle, w: f32, most: f32) -> f32 {
    use std::hash::{Hash, Hasher};
    let w = w.max(20.0);
    let mut hs = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hs);
    let key = (hs.finish(), (w * 2.0).round() as u32, (st.size * 10.0).round() as u32);
    if let Some(h) = TITLE_H.with(|m| m.borrow().get(&key).copied()) {
        return h;
    }
    let one = p.measure("Ag", st).1.max(1.0);
    let h = p.measure_wrapped(s, st, w).clamp(one, one * most.max(1.0));
    TITLE_H.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() >= 2048 {
            m.clear();
        }
        m.insert(key, h);
    });
    h
}

/// The first words of an answer, on one line, for the list.
fn preview(a: &str) -> String {
    let flat = super::plain(a).split_whitespace().take(40).collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 150 {
        flat.chars().take(149).collect::<String>() + "\u{2026}"
    } else {
        flat
    }
}

/// The soft light along the inside of the Siri window's glass (iOS 27): blue, a little violet toward the bottom,
/// strongest along the lower edge and corners, thin up the sides and fading inward (`k` is how much shows).
#[allow(dead_code)]
fn edge_glow(p: &mut Painter, r: Rect, rad: f32, k: f32) {
    if k <= 0.01 || r.w < 40.0 || r.h < 40.0 {
        return;
    }
    const N: usize = 8;
    // a thin film all the way round
    for i in 0..N {
        let f = 1.0 - i as f32 / N as f32;
        let inset = 0.8 + i as f32 * 1.6;
        p.stroke_rounded(r.inset(inset), (rad - inset).max(2.0), 1.8, Color::rgba(0.36, 0.52, 1.0, 0.030 * f * f * k));
    }
    // and the same ring again over the lower part only, in layers, so the light builds toward the bottom edge
    for j in 0..4 {
        let band = r.h * (0.46 - 0.10 * j as f32);
        p.push_clip(Rect::new(r.x, r.bottom() - band, r.w, band));
        for i in 0..N {
            let f = 1.0 - i as f32 / N as f32;
            let inset = 0.8 + i as f32 * 1.6;
            let a = 0.022 * f * f * k;
            let col = if j < 2 { Color::rgba(0.34, 0.50, 1.0, a) } else { Color::rgba(0.62, 0.48, 1.0, a) };
            p.stroke_rounded(r.inset(inset), (rad - inset).max(2.0), 1.8, col);
        }
        p.pop_clip();
    }
}

thread_local! {
    /// The window's buttons that are lenses of clear glass this frame: (centre x, centre y, radius, how far in 0 - 1).
    static S_LENS: std::cell::RefCell<Vec<(f32, f32, f32, f32)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// How far they have turned into clear glass (eased), and the last frame's time.
    static S_LENS_K: std::cell::Cell<(f32, Option<Instant>)> = const { std::cell::Cell::new((0.0, None)) };
}

/// Eases the window's lenses in once it has grown, and drops them at once otherwise: how far in, and still moving.
fn s_lens_step(settled: bool) -> (f32, bool) {
    S_LENS_K.with(|c| {
        let (v, last) = c.get();
        let now = Instant::now();
        let dt = last.map_or(0.0, |l: Instant| now.duration_since(l).as_secs_f32()).min(0.1);
        let v = if settled { (v + dt / 0.28).min(1.0) } else { 0.0 };
        c.set((v, Some(now)));
        (v * v * (3.0 - 2.0 * v), settled && v < 1.0)
    })
}

/// The window's lens at (cx, cy), if that button is one this frame: how far in.
#[allow(dead_code)]
fn s_lens(cx: f32, cy: f32) -> Option<f32> {
    S_LENS.with(|l| l.borrow().iter().find(|e| (e.0 - cx).abs() < 2.0 && (e.1 - cy).abs() < 2.0).map(|e| e.3))
}

thread_local! {
    /// Where the screen button was last drawn in the window.
    static S_SCREEN_BTN: std::cell::Cell<Option<Rect>> = const { std::cell::Cell::new(None) };
}

/// Said once in notch.log when the glass buttons could not blur what is under them.
static FROST_SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A box of the window's glass (the "Ask Siri" box): the dark smoky glass of its buttons, a soft shadow under it, a
/// touch of light across its top half and the glass rim; lighter than the buttons, so the window still shows faintly
/// through it.
fn glass_bar(p: &mut Painter, r: Rect, rad: f32) {
    // p566: flat, as Apple's "Ask Siri" box is (a little lighter than a dark window, a breath of grey in a light one),
    // with the buttons' fine edge (brightest at the top and the bottom) and no gloss
    let light = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    p.fill_rounded(r, rad, if light { Color::black(0.03) } else { Color::white(0.075) });
    if let Some(g) = p.path(|b| {
        b.rounded_rect(r, rad, true);
        b.rounded_rect(r.inset(1.0), (rad - 1.0).max(0.0), false);
    }) {
        let stops: &[(f32, Color)] = if light {
            &[(0.0, Color::black(0.06)), (0.5, Color::black(0.07)), (1.0, Color::black(0.11))]
        } else {
            &[
                (0.0, Color::white(0.15)),
                (0.3, Color::white(0.05)),
                (0.7, Color::white(0.05)),
                (1.0, Color::white(0.11)),
            ]
        };
        p.fill_geometry_vgrad(&g, r.y, r.bottom(), stops);
    }
    crate::gfx::set_grey_flip(light);
}

/// A round button of glass (lit while its mode is on).
fn glass_btn(p: &mut Painter, r: Rect, lit: bool) {
    let rad = r.w.min(r.h) * 0.5;
    let (cx, cy) = (r.cx(), r.cy());
    // p565: clear glass that bends what is under it (the window's own picture), as Apple's buttons do: a soft shadow,
    // the bend, a faint tint (lighter while its mode is on), lit like a dome, and the rim. Drawn in its own colours
    // (greys are not turned round for it); its icon, drawn after it, is.
    let light = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    // p566: as Apple's measure (macOS 27's Siri window and panel): a flat tint over the bent picture (about a tenth
    // white in dark mode, a breath of grey in light mode), a fine line of light round the edge, brightest at the top and
    // the bottom, and a faint shadow below it; no shading inside. In the header (a flat colour that nothing scrolls
    // under) the lens would bend nothing: the tint goes straight over the window there, which looks the same and saves
    // the graphics card a copy and a bend per button each frame
    // p585: every button is liquid glass now, the header's too (it bends the window under it)
    if !p.lens_under(cx, cy, rad, 1.0) {
        let db = WIN_DB;
        let plain = if light { Color::rgba(1.0, 1.0, 1.0, 1.0) } else { Color::rgba(db, db, db, 1.0) };
        p.fill_circle(cx, cy, rad, plain);
    }
    let tint = match (light, lit) {
        (true, false) => Color::black(0.03),
        (true, true) => Color::black(0.085),
        (false, false) => Color::white(0.10),
        (false, true) => Color::white(0.20),
    };
    p.fill_circle(cx, cy, rad, tint);
    // p567: lit a little while the pointer is on it (eased in and out)
    let hk = shov(p, r);
    if hk > 0.001 {
        p.fill_circle(cx, cy, rad, if light { Color::black(0.045 * hk) } else { Color::white(0.075 * hk) });
    }
    super::glass_ring(p, cx, cy, rad, 1.0, light);
    super::glass_shadow(p, cx, cy, rad, if light { 0.04 } else { 0.16 });
    crate::gfx::set_grey_flip(light);
}

thread_local! {
    /// p567: the Siri window's hover lights (see `Hov`).
    static S_HOV: RefCell<super::Hov> = RefCell::new(super::Hov::default());
}

/// p567: how lit `r` is in the Siri window (see `Hov::at`).
fn shov(p: &Painter, r: Rect) -> f32 {
    S_HOV.with(|h| h.borrow_mut().at(p, r))
}

thread_local! {
    /// Whether Windows' apps are in light mode, and when that was read.
    static LIGHT: std::cell::Cell<(bool, Option<Instant>)> = const { std::cell::Cell::new((false, None)) };
}

/// p566: read the mode again at the next frame (Windows said its settings changed).
fn forget_light() {
    LIGHT.with(|c| c.set((false, None)));
}

/// p565: Windows' apps are set to light mode (read again at most once a second).
fn apps_light() -> bool {
    LIGHT.with(|c| {
        let (v, at) = c.get();
        if at.is_some_and(|t| t.elapsed().as_secs_f32() < 1.0) {
            return v;
        }
        let (mut d, mut sz) = (1u32, 4u32);
        let ok = unsafe {
            windows::Win32::System::Registry::RegGetValueW(
                windows::Win32::System::Registry::HKEY_CURRENT_USER,
                windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                windows::core::w!("AppsUseLightTheme"),
                windows::Win32::System::Registry::RRF_RT_REG_DWORD,
                None,
                Some(&mut d as *mut u32 as *mut _),
                Some(&mut sz),
            )
            .is_ok()
        };
        let v = ok && d == 1;
        c.set((v, Some(Instant::now())));
        v
    })
}

/// `r` grown (or shrunk) by `k` about its middle.
fn grow_r(r: Rect, k: f32) -> Rect {
    Rect::centered(r.cx(), r.cy(), r.w * k, r.h * k)
}

/// "<": the back arrow.
fn chevron_left(p: &mut Painter, cx: f32, cy: f32, c: Color) {
    p.line(cx + 3.0, cy - 7.0, cx - 3.5, cy, 2.4, c);
    p.line(cx - 3.5, cy, cx + 3.0, cy + 7.0, 2.4, c);
}

/// A magnifying glass, `k` times its usual size.
/// p566: where the first of the three window lights sits (its middle): as far in from the side as the header's buttons
/// are from the top, as in Apple's Siri app.
const LIGHTS_X: f32 = 30.0;

/// p566: the window's three lights as macOS draws them: close, minimise and zoom. Their signs show while the pointer is
/// over them; behind other windows they turn grey.
/// p567: a touch bigger (14 across, 22 apart; Apple's are 13 and 20), each lit from above as Apple's are (measured on the
/// video: deeper and richer at the top, lighter toward the bottom) with a fine darker edge. `hk`: how far the signs
/// show (they fade in and out with the pointer); `ak`: how much colour there is (it comes and goes softly as the window
/// is brought forward or left).
fn traffic_lights(p: &mut Painter, x0: f32, cy: f32, hk: f32, ak: f32, light: bool) {
    // (top, middle, bottom and edge, out of 255: red, yellow, green, from Apple's frames)
    const TOP: [(f32, f32, f32); 3] = [(238.0, 80.0, 93.0), (240.0, 180.0, 45.0), (96.0, 222.0, 47.0)];
    const MID: [(f32, f32, f32); 3] = [(238.0, 93.0, 99.0), (248.0, 191.0, 51.0), (122.0, 223.0, 82.0)];
    const BOT: [(f32, f32, f32); 3] = [(237.0, 114.0, 118.0), (247.0, 209.0, 69.0), (145.0, 224.0, 107.0)];
    const EDGE: [(f32, f32, f32); 3] = [(150.0, 38.0, 46.0), (150.0, 95.0, 10.0), (60.0, 115.0, 35.0)];
    const INK: [(f32, f32, f32); 3] = [(0.302, 0.0, 0.0), (0.600, 0.341, 0.0), (0.0, 0.396, 0.0)];
    let on = ak.max(hk).clamp(0.0, 1.0);
    // (grey behind other windows: a little lighter toward the bottom, too)
    let (g0, g1) = if light { (0.85, 0.89) } else { (0.28, 0.33) };
    let mix = |c: (f32, f32, f32), g: f32, a: f32| {
        Color::rgba(g + (c.0 / 255.0 - g) * on, g + (c.1 / 255.0 - g) * on, g + (c.2 / 255.0 - g) * on, a)
    };
    // (their colours are their own: greys are not turned round for them in light mode)
    let flip = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    for i in 0..3 {
        let cx = x0 + i as f32 * LIGHTS_GAP;
        if let Some(g) = p.path(|b| b.circle(cx, cy, LIGHTS_R, true)) {
            p.fill_geometry_vgrad(
                &g,
                cy - LIGHTS_R,
                cy + LIGHTS_R,
                &[(0.0, mix(TOP[i], g0, 1.0)), (0.5, mix(MID[i], (g0 + g1) * 0.5, 1.0)), (1.0, mix(BOT[i], g1, 1.0))],
            );
        }
        p.stroke_circle(cx, cy, LIGHTS_R - 0.35, 0.7, mix(EDGE[i], if light { 0.72 } else { 0.20 }, 0.55));
        if hk <= 0.01 {
            continue;
        }
        let ink = Color::rgba(INK[i].0, INK[i].1, INK[i].2, 0.9 * hk);
        // (the signs grow in a touch as they show)
        let s = LIGHTS_R / 6.0 * (0.85 + 0.15 * hk);
        match i {
            0 => {
                p.line(cx - 2.3 * s, cy - 2.3 * s, cx + 2.3 * s, cy + 2.3 * s, 1.15, ink);
                p.line(cx - 2.3 * s, cy + 2.3 * s, cx + 2.3 * s, cy - 2.3 * s, 1.15, ink);
            }
            1 => p.line(cx - 3.0 * s, cy, cx + 3.0 * s, cy, 1.25, ink),
            _ => {
                // the two arrows of zoom, pointing out to opposite corners
                if let Some(g) = p.path(|b| {
                    b.move_to(cx - 3.0 * s, cy - 3.0 * s);
                    b.line_to(cx + 1.4 * s, cy - 3.0 * s);
                    b.line_to(cx - 3.0 * s, cy + 1.4 * s);
                    b.close();
                    b.move_to(cx + 3.0 * s, cy + 3.0 * s);
                    b.line_to(cx - 1.4 * s, cy + 3.0 * s);
                    b.line_to(cx + 3.0 * s, cy - 1.4 * s);
                    b.close();
                }) {
                    p.fill_geometry(&g, ink);
                }
            }
        }
    }
    crate::gfx::set_grey_flip(flip);
}

/// p567: how big the lights are (their radius) and how far apart.
const LIGHTS_R: f32 = 7.0;
const LIGHTS_GAP: f32 = 22.0;

/// p567: where the pointer shows the lights' signs (all three, as macOS).
fn lights_area() -> Rect {
    Rect::new(
        LIGHTS_X - LIGHTS_R - 3.0,
        30.0 - LIGHTS_R - 5.0,
        2.0 * LIGHTS_GAP + 2.0 * LIGHTS_R + 6.0,
        2.0 * LIGHTS_R + 10.0,
    )
}

fn magnifier(p: &mut Painter, cx: f32, cy: f32, k: f32, c: Color) {
    // (p588: Apple's magnifying glass)
    super::sf_search(p, cx, cy, 19.0 * k, c);
}

thread_local! {
    /// When the Siri window started waiting for the answer (the clock of its thinking words).
    static WAIT_AT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// The turn of the dots (0 - 1), from when the question was asked.
fn t_spin(born: Instant) -> f32 {
    (born.elapsed().as_secs_f32() * 1.1).fract()
}

impl Drop for Win {
    fn drop(&mut self) {
        if let Some(p) = self.pending.take() {
            p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_BEAT);
            let _ = KillTimer(Some(self.hwnd), T_GROW);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
