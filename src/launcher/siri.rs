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
    GetDoubleClickTime, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::gfx::{Gfx, Icon, Painter, Res, TextStyle};
use crate::host::Host;
use crate::sys::clip;
use crate::util::{Color, Rect, SendHwnd};

use super::super::AiShared;

#[path = "siri_doc.rs"]
pub(super) mod doc;
#[path = "siri_text.rs"]
pub(super) mod text;

use super::siri_more as more;
use doc::{row, Do, Doc, Field, Menu, Scroll, Spot};

/// p635: is the window there (its answers' pictures are needed)?
static THERE: AtomicBool = AtomicBool::new(false);

pub(super) fn is_open() -> bool {
    THERE.load(std::sync::atomic::Ordering::Relaxed)
}

const CLASS: PCWSTR = w!("DynamicNotch.SiriChat");
/// p632: how far under a question its answer begins (16 before; 43 in Apple's own window, where nothing else is as close).
const ANSWER_GAP: f32 = 30.0;
const WM_AI: u32 = WM_APP + 32;
const T_BEAT: usize = 7;
/// The end of the moment a deleted chat can be brought back.
const T_BIN: usize = 9;
/// Milliseconds from frame to frame while an answer is awaited. (p612: while something moves the frames come with the
/// screen's own refresh, from the app's one clock: the timer gave them every 15 to 31 ms, never evenly.)
const EASY: u32 = 33;
/// How long the window takes to grow out of the card, and to fade as it closes.
const GROW_S: f32 = 0.50;
const SHUT_S: f32 = 0.15;
/// The window, in dips. p635: Apple's own, read off five pictures of it on macOS 27 (a point there is a dip here): 900 by 625, the chats'
/// 336 of it, a corner of 16.5, its buttons 37 across with their middles 26 from the edges. (Before: 504 by 720 and 280 for the chats, 26, 36, 30.)
const WIN_W: f32 = 564.0;
const WIN_H: f32 = 625.0;
const RADIUS: f32 = 16.5;
const HEAD: f32 = 52.0;
/// Where the middles of the buttons at the top are (from the top, and from the side they are at), and how large they are.
const TOP_Y: f32 = 26.0;
const TOP_BTN: f32 = 37.0;
/// The box while it holds one line, and the room round it. (p635: a field of 33, 10 above the foot, a round button at each side of it.)
const BOX_H: f32 = 33.0;
const BOX_PAD: f32 = 22.0;
/// Between the field and the round button at each side of it.
const FIELD_GAP: f32 = 10.5;
/// The most lines the box shows (more scroll in it), and the most letters it takes.
const BOX_LINES: f32 = 8.0;
const BOX_MOST: usize = 8000;
/// The widest the conversation gets (about ninety letters a line): a wide window has more room beside it, not longer
/// lines.
const COLUMN: f32 = 680.0;
/// The least room the chat needs beside the side list (with less, the list steps aside).
const CHAT_MIN: f32 = 380.0;
/// How long a deleted chat can be brought back (seconds).
const BIN_S: f32 = 8.0;
/// The row of file chips over the box, when there are files.
const CHIPS: f32 = 44.0;
/// The height of the pictures that go with an answer.
/// p561: the side list: how wide a screen it needs, and the list's own width (in dips). (p627: the window with it is the chat's width and
/// the list's: 784 in all, 940 before.)
const SPLIT_FROM: f32 = 1000.0;
const SIDE_W: f32 = 336.0;
/// p563: the side list's narrowest and widest (dragged by its edge), and how it slides in and out: the pace
/// of a spring with no bounce (p612: it keeps its speed when it is turned round half way, and goes quicker than it comes).
const SIDE_MIN: f32 = 250.0;
const SIDE_MAX: f32 = 560.0;
const SIDE_IN: f32 = 21.0;
const SIDE_OUT: f32 = 27.0;
/// (Windows' "the pointer left the window", not in the windows crate's list)
const WM_MOUSELEAVE: u32 = 0x02A3;
/// p612: how long another chat takes to fade in, the one before it to fade out, and a sent question to come up.
const SWAP_S: f32 = 0.22;
const OLD_S: f32 = 0.12;
const PUT_S: f32 = 0.26;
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
    /// Its answer was stopped before it came.
    stop: bool,
    /// The question and the answer as they are laid out (made again when the words or the width change).
    qd: Option<Doc>,
    ad: Option<Doc>,
}

impl Turn {
    fn new(q: String, a: String) -> Turn {
        // (kept without an answer: the window closed, or it was stopped, before one came)
        Turn { stop: a.trim().is_empty(), q, a, err: false, files: 0, qd: None, ad: None }
    }
}

/// A place in the conversation: which text (twice the turn, one more for its answer), and where in it.
type Place = (u32, Spot);

/// What the pointer drags: words of the conversation, or of a box.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Words,
    Box,
    Find,
}

/// A question that is on its way.
struct Pending {
    shared: Arc<Mutex<AiShared>>,
    seq: u64,
    cancel: Arc<AtomicBool>,
}

/// (whichever way it goes: the question stops, and what it waits to be allowed to do is a no)
impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        super::ASKS.deny(&self.cancel);
    }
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
    /// The card that asks (what the wheel scrolls in it).
    ask_card: Option<Rect>,
    /// A code box's copy button (its turn, and which piece of the answer), and "Try Again" (its turn).
    codes: Vec<(Rect, usize, usize)>,
    again: Vec<(Rect, usize)>,
    /// p635: in the answers: links, pictures (turn, and its picture line), the capsules with the sites, the thumbs (up or not) and "more".
    links: Vec<(Rect, String)>,
    pics: Vec<(Rect, usize, String)>,
    caps: Vec<(Rect, usize)>,
    thumbs: Vec<(Rect, usize, bool)>,
    mores: Vec<(Rect, usize)>,
    /// To the end of the conversation; the deleted chat back; the ideas of an empty chat.
    down: Option<Rect>,
    undo: Option<Rect>,
    ideas: Vec<(Rect, &'static str)>,
}

impl Hot {
    /// Is a button (not only a row of a list) at this point?
    fn button(&self, x: f32, y: f32) -> bool {
        let one = [
            self.close,
            self.fresh,
            self.chats,
            self.send,
            self.plus,
            self.back,
            self.search,
            self.compose,
            self.side_search,
            self.side_toggle,
            self.side_mode,
            self.min,
            self.zoom,
            self.ask_card,
            self.down,
            self.undo,
        ];
        one.iter().flatten().any(|r| r.contains(x, y))
            || self.copies.iter().chain(&self.again).any(|(r, _)| r.contains(x, y))
            || self.codes.iter().any(|(r, _, _)| r.contains(x, y))
            || self.ideas.iter().any(|(r, _)| r.contains(x, y))
            || self.chips.iter().any(|r| r.contains(x, y))
            || self.hand(x, y)
            || self.thumbs.iter().any(|(r, _, _)| r.contains(x, y))
            || self.mores.iter().any(|(r, _)| r.contains(x, y))
    }

    /// Something that leads somewhere (the pointer is a hand over it)?
    fn hand(&self, x: f32, y: f32) -> bool {
        self.links.iter().any(|(r, _)| r.contains(x, y))
            || self.caps.iter().any(|(r, _)| r.contains(x, y))
            || self.pics.iter().any(|(r, _, _)| r.contains(x, y))
    }
}

struct Win {
    hwnd: HWND,
    host: Host,
    res: Res,
    scale: f32,
    w: f32,
    h: f32,
    cfg: crate::config::GeminiCfg,
    /// p602: this chat has used the screen (a fresh picture of it goes with every question from then on)
    screen_chat: bool,
    turns: Vec<Turn>,
    /// What is typed: the question, and the search of the lists.
    ask: Field,
    find: Field,
    pending: Option<Pending>,
    /// Files that go with the next question, and a word about the last that failed.
    atts: Vec<super::Att>,
    note: String,
    seq: u64,
    /// How far the conversation is scrolled, whether it follows the newest question, and whether it goes there at once.
    sc: Scroll,
    stick: bool,
    /// p612: scrolled down to its very end by hand: it stays at the end as more words come.
    tail: bool,
    land: bool,
    hot: Hot,
    born: Instant,
    /// Frames come with every refresh now; if not, how often the timer comes (milliseconds, 0: not at all); and when the
    /// last frame was drawn.
    live: bool,
    rate: u32,
    last: Option<Instant>,
    /// How tall the box and all of the bottom are now (they glide to what they should be).
    box_h: f32,
    foot_h: f32,
    foot_want: f32,
    /// Words marked in the conversation (where that began, where it is), where each text was drawn last, what is being
    /// dragged, and the last click (when, where, how many in a row).
    sel: Option<(Place, Place)>,
    placed: Vec<(u32, f32, f32)>,
    drag: Option<Drag>,
    click: Option<(Instant, f32, f32, u32)>,
    /// Where the mouse went down (a button only does its job when the mouse is let go on it too).
    press: Option<(f32, f32)>,
    /// p635: it listens (what is said is written into the box and sent).
    voice: Option<super::Voice>,
    menu: Option<Menu>,
    /// p635: the small sheet with the sites of an answer, a picture shown large, and the answer whose row of buttons shows (how much of it).
    pop: Option<more::Pop>,
    big: Option<more::Big>,
    row_of: Option<(usize, f32)>,
    /// The chat deleted last (it can be brought back for a moment), and whether it was the open one.
    bin: Option<(super::SavedChat, Instant, bool)>,
    /// When the card that asks "allow this?" came up, which clicks on it count, and how far its box is scrolled.
    ask_at: Option<Instant>,
    ask_gate: super::siri_ask::Gate,
    ask_sc: Scroll,
    /// The window is closing since.
    shut: Option<Instant>,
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
    /// p612: the chat shown before this one, where its words were and how far the chat began then, and when it was left: it
    /// fades out as the new one fades in. And when a question was last sent (it comes up from the box).
    old: Option<(Vec<Turn>, Vec<(u32, f32, f32)>, f32, Instant)>,
    swap_at: Option<Instant>,
    put_at: Option<Instant>,
    /// p561: the side list: shown (a wide window), the saved chats in it, how far it is scrolled, and its search.
    split: bool,
    side: Vec<super::SavedChat>,
    ss: Scroll,
    side_search: bool,
    /// The search box has the keyboard (a search can stay open while the question is typed).
    find_on: bool,
    /// Which of the chats found is chosen with the keys.
    side_pick: usize,
    /// p588: chats being deleted (they fade and fold away before they leave the lists), and when each started.
    dying: Vec<(u64, Instant)>,
    /// p563: the side list: its width, whether it is put away (and how far in it is, 0 - 1), whether it peeks in over
    /// the chat while the pointer is at the left edge (and how far), its edge being dragged (and the pointer on it),
    /// the last frame's time, quick frames while it slides, and whether the pointer's leaving is watched.
    side_w: f32,
    /// (the width it was given: a small window makes it narrower only for as long)
    side_want: f32,
    side_hide: bool,
    side_open: crate::quick::Glide,
    /// In a window too narrow for both, its button lays the list over the chat until something is chosen.
    pin: bool,
    peek_on: bool,
    peek: crate::quick::Glide,
    side_drag: bool,
    div_hot: bool,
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
    /// What was typed and not sent when the window closed (it is there again when it opens).
    static DRAFT: RefCell<String> = const { RefCell::new(String::new()) };
    /// Windows' "animation effects" are off (read as the window opens, and when Windows says its settings changed).
    static CALM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Where the mouse is held down in the window.
    static S_PRESS: std::cell::Cell<Option<(f32, f32)>> = const { std::cell::Cell::new(None) };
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

thread_local! {
    /// p602: the conversation the window opens on has used the screen
    static CARRY_SCREEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// p602: the conversation handed to the window next has used the screen (so the window goes on showing it to Siri).
pub fn carry_screen(on: bool) {
    CARRY_SCREEN.with(|c| c.set(on));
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
    let carried = CARRY_SCREEN.with(|c| c.replace(false)) && !convo.is_empty();
    let existing = WIN.with(|w| {
        let Ok(mut g) = w.try_borrow_mut() else { return true };
        if let Some(win) = g.as_mut() {
            // (it was closing: it stays)
            win.shut = None;
            // already open: take over what the card said and bring it forward
            if !convo.is_empty() && win.pending.is_none() {
                win.show_turns(convo.clone(), if chat_id != 0 { chat_id } else { super::chat_now() });
                win.screen_chat = carried;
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
            (k.0, k.1.iter().map(|(q, a)| Turn::new(q.clone(), a.clone())).collect::<Vec<Turn>>())
        })
    } else {
        (
            if chat_id != 0 { chat_id } else { super::chat_now() },
            convo.into_iter().map(|(q, a)| Turn::new(q, a)).collect(),
        )
    };
    let sc = scale.max(0.5);
    let (ax, ay, aw, ah) = work_area();
    // p561: the side list: a screen wide enough gets the wide window, conversations at the left
    let split = aw as f32 / sc >= SPLIT_FROM;
    let chat = WIN_W * super::mac27::siri_k();
    let w_dips = (if split { chat + SIDE_W } else { chat }).max(MIN_W).min(aw as f32 / sc - 16.0);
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
    host.plain_glass(2.0);
    read_calm();
    let mut ask = Field::new(true, BOX_MOST);
    ask.ed.set(&DRAFT.with(|d| d.take()));
    let mut win = Win {
        hwnd,
        host,
        res,
        scale: sc,
        w: w_dips,
        h: h_dips,
        cfg: cfg.clone(),
        screen_chat: carried,
        turns,
        ask,
        find: Field::new(false, 100),
        pending: None,
        atts: Vec::new(),
        note: String::new(),
        seq: 0,
        sc: Scroll::default(),
        stick: true,
        tail: false,
        land: true,
        hot: Hot::default(),
        born: Instant::now(),
        live: false,
        rate: 0,
        last: None,
        box_h: 0.0,
        foot_h: 0.0,
        foot_want: 0.0,
        sel: None,
        placed: Vec::new(),
        drag: None,
        click: None,
        press: None,
        voice: None,
        menu: None,
        pop: None,
        big: None,
        row_of: None,
        bin: None,
        ask_at: None,
        ask_gate: Default::default(),
        ask_sc: Scroll::default(),
        shut: None,
        chat_id,
        list: None,
        search: false,
        from: from.filter(|_| !calm()),
        grow_at: Instant::now(),
        reveal: None,
        old: None,
        swap_at: None,
        put_at: None,
        split,
        side: Vec::new(),
        ss: Scroll::default(),
        side_search: false,
        find_on: false,
        side_pick: 0,
        dying: Vec::new(),
        side_w: SIDE_PREF.with(|c| c.get().0),
        side_want: SIDE_PREF.with(|c| c.get().0),
        side_hide: SIDE_PREF.with(|c| c.get().1),
        side_open: crate::quick::Glide::at(if SIDE_PREF.with(|c| c.get().1) { 0.0 } else { 1.0 }),
        pin: false,
        peek_on: false,
        peek: crate::quick::Glide::default(),
        side_drag: false,
        div_hot: false,
        tracking: false,
        copied: None,
        lights_on: false,
        active: true,
        zoom_from: None,
        edge: None,
    };
    THERE.store(true, std::sync::atomic::Ordering::Relaxed);
    if chats {
        win.show_list();
    }
    // what the card brought along is saved right away (it may be a chat that was never saved)
    win.keep();
    if win.split {
        win.side = super::chats_load();
    }
    win.fit_side();
    if win.hid() {
        win.side_open = crate::quick::Glide::at(0.0);
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    win.quick();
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
            // (an answer on its way stops, and what it waits to be allowed to do is a no)
            win.stop();
            // the chat is kept for the next time
            let kept: Vec<(String, String)> =
                win.turns.iter().filter(|t| !t.err).map(|t| (t.q.clone(), t.a.clone())).collect();
            let id = win.chat_id;
            KEPT.with(|k| *k.borrow_mut() = (id, kept));
            DRAFT.with(|d| *d.borrow_mut() = std::mem::take(&mut win.ask.ed.text));
            *g = None;
        }
        out
    })
}

impl Win {
    fn message(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, bool) {
        const DONE: (Option<LRESULT>, bool) = (Some(LRESULT(0)), false);
        match msg {
            WM_ERASEBKGND => (Some(LRESULT(1)), false),
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(self.hwnd), None);
                }
                self.draw(gfx);
                DONE
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let (x, y) = (pt.x as f32 / self.scale, pt.y as f32 / self.scale);
                // p563: the side list's edge (dragged to size it), and the side list while it peeks in, are the window's
                // own (not the handle)
                let side = self.near_div(x, y) || (self.peek_on && x < self.side_w && y > HEAD);
                // p576: the edges and corners size the window (its own, not the handle)
                // (while the menu is open a click anywhere is the window's: it puts the menu away)
                let over = self.pop.as_ref().is_some_and(|q| q.open()) || self.big.as_ref().is_some_and(|b| b.open());
                if self.edge.is_some()
                    || self.edge_at(x, y) != 0
                    || over
                    || self.menu.as_ref().is_some_and(|m| m.open())
                {
                    return (Some(LRESULT(1)), false);
                }
                // the header is a handle: Windows moves the window itself
                (Some(LRESULT(if y < HEAD && !self.hot.button(x, y) && !side { 2 } else { 1 })), false)
            }
            // a double click on the header zooms the window, as its green light does
            WM_NCLBUTTONDBLCLK if wp.0 == 2 => {
                self.zoom(gfx);
                DONE
            }
            WM_LBUTTONUP if self.edge.is_some() => {
                // p576: the end of sizing the window: the size is kept for the next window
                self.edge = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                SIZE_PREF.with(|c| c.set(Some((self.w, self.h))));
                self.draw(gfx);
                DONE
            }
            WM_LBUTTONUP if self.side_drag => {
                // p563: the end of dragging the side list's edge
                self.side_drag = false;
                unsafe {
                    let _ = ReleaseCapture();
                }
                SIDE_PREF.with(|c| c.set((self.side_want, self.side_hide)));
                self.quick();
                self.draw(gfx);
                DONE
            }
            WM_LBUTTONUP => {
                let (x, y) = self.pt(lp);
                let from = self.let_go();
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(m) = self.menu.as_mut().filter(|m| m.open()) {
                    m.point(x, y);
                    let what = m.choose();
                    self.quick();
                    if let Some(what) = what {
                        self.act(what);
                    }
                    self.draw(gfx);
                    return DONE;
                }
                let dragged = self.drag.take().is_some();
                let shut = match from {
                    Some((px, py)) if !dragged => self.clicked(gfx, x, y, px, py),
                    _ => false,
                };
                self.quick();
                if !shut {
                    self.draw(gfx);
                }
                (Some(LRESULT(0)), shut)
            }
            WM_RBUTTONUP if self.over_all(0.0, 0.0, false) => {
                self.draw(gfx);
                DONE
            }
            WM_RBUTTONUP => {
                let (x, y) = self.pt(lp);
                self.open_menu(x, y);
                self.draw(gfx);
                DONE
            }
            // (the keyboard's menu key: the menu of the box, at its caret)
            WM_CONTEXTMENU => {
                if lp.0 as i32 == -1 {
                    let r = self.ask.r;
                    self.open_menu(r.x + 4.0, r.y + 4.0);
                    self.draw(gfx);
                }
                DONE
            }
            WM_MOUSEWHEEL => {
                let raw = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let (x, y) = (pt.x as f32 / self.scale, pt.y as f32 / self.scale);
                // p561: over the side list, the list scrolls; over the card that asks (on top of all), what it would run
                if self.hot.ask_card.is_some_and(|r| r.contains(x, y)) {
                    self.ask_sc.wheel(raw, calm());
                } else if self.split && x < self.side_x() {
                    self.ss.wheel(raw, calm());
                } else {
                    self.sc.wheel(raw, calm());
                    self.scrolled();
                }
                if let Some(m) = self.menu.as_mut() {
                    m.close();
                }
                self.pop.iter_mut().for_each(|q| q.close());
                self.big.iter_mut().for_each(|b| b.close());
                self.quick();
                self.draw(gfx);
                DONE
            }
            WM_CHAR => {
                // (Enter, Backspace and the shortcuts are taken as keys)
                if self.menu.as_ref().is_some_and(|m| m.open()) || self.shut.is_some() {
                    return DONE;
                }
                let u = wp.0 as u16;
                // typing over the list of conversations searches it
                if self.list.is_some() && !self.search && u >= 32 && u != 127 {
                    self.search = true;
                    self.find.ed.set("");
                    self.sc.jump(0.0);
                    self.quick();
                }
                let finding = self.finding();
                let f = if finding { &mut self.find } else { &mut self.ask };
                if f.ed.unit(u) {
                    self.typed(finding);
                    self.draw(gfx);
                }
                DONE
            }
            WM_KEYDOWN => match self.key(wp.0 as u16) {
                Some(shut) => {
                    if !shut {
                        self.draw(gfx);
                    }
                    (Some(LRESULT(0)), shut)
                }
                None => (None, false),
            },
            WM_AI => {
                self.poll();
                self.quick();
                self.draw(gfx);
                DONE
            }
            super::super::WM_VOICE => {
                self.heard();
                self.quick();
                self.draw(gfx);
                DONE
            }
            WM_TIMER if wp.0 == T_BIN => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_BIN);
                }
                self.bin = None;
                self.quick();
                self.draw(gfx);
                DONE
            }
            WM_TIMER if wp.0 == T_BEAT => (Some(LRESULT(0)), self.frame(gfx)),
            crate::window::WM_APP_FRAME => {
                crate::pacer::turn(self.hwnd);
                let shut = self.live && self.frame(gfx);
                crate::pacer::drawn(self.hwnd);
                (Some(LRESULT(0)), shut)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = self.pt(lp);
                if self.over_all(x, y, true) {
                    self.draw(gfx);
                    return DONE;
                }
                if let Some(m) = self.menu.as_mut().filter(|m| m.open()) {
                    if !m.r.contains(x, y) {
                        m.close();
                    }
                    self.quick();
                    self.draw(gfx);
                    return DONE;
                }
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
                    return DONE;
                }
                unsafe {
                    let _ = SetCapture(self.hwnd);
                }
                // p563: the side list's edge is dragged to size it
                if self.near_div(x, y) {
                    self.side_drag = true;
                    return DONE;
                }
                self.pressed(x, y);
                self.draw(gfx);
                DONE
            }
            // p566: the three lights show their signs while the pointer is over them
            WM_MOUSEMOVE if self.edge.is_some() => {
                // (p617: sized once a refresh too: see `frame`)
                if crate::pacer::busy(self.hwnd) {
                    self.quick();
                } else {
                    self.edge_drag(gfx);
                }
                DONE
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.pt(lp);
                self.track_leave();
                if self.side_drag {
                    // (dragged well past its narrowest, the list steps aside; dragged back, it returns)
                    let hide = x < SIDE_MIN * 0.55;
                    let want = x.clamp(SIDE_MIN, SIDE_MAX.min(self.w - CHAT_MIN).max(SIDE_MIN));
                    if hide != self.side_hide || (!hide && (want - self.side_w).abs() > 0.4) {
                        self.side_hide = hide;
                        self.side_want = if hide { self.side_want } else { want };
                        self.side_w = if hide { self.side_w } else { want };
                        self.quick();
                        self.draw(gfx);
                    }
                    return DONE;
                }
                if let Some(m) = self.menu.as_mut().filter(|m| m.open()) {
                    if m.point(x, y) {
                        self.draw(gfx);
                    }
                    return DONE;
                }
                if self.drag.is_some() {
                    self.drag_to(x, y);
                    self.quick();
                    self.draw(gfx);
                    return DONE;
                }
                let on = self.split && self.near_div(x, y);
                let lit = self.lights_hover(x, y);
                // p567: (and whenever a hover light would come on or go)
                let lit = lit || self.press.is_some() || S_HOV.with(|h| h.borrow().wants(x, y));
                if lit {
                    self.quick();
                }
                let mut redraw = on != self.div_hot || lit;
                self.div_hot = on;
                // put away, the side list peeks in over the chat while the pointer is at the window's left edge, and goes
                // once the pointer leaves it
                if self.split && self.hid() && !self.pin {
                    let want = if self.peek_on { x < self.side_w + 12.0 } else { x < 12.0 && y > HEAD };
                    if want != self.peek_on {
                        self.peek_on = want;
                        self.quick();
                        redraw = true;
                    }
                }
                if redraw {
                    self.draw(gfx);
                }
                DONE
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                let mut redraw = std::mem::replace(&mut self.div_hot, false);
                redraw |= std::mem::replace(&mut self.lights_on, false);
                // p567: what was lit dims away
                if S_HOV.with(|h| h.borrow().lit()) {
                    self.quick();
                    redraw = true;
                }
                if self.peek_on && !self.side_drag && !self.pin {
                    self.peek_on = false;
                    self.quick();
                    redraw = true;
                }
                if redraw {
                    self.draw(gfx);
                }
                DONE
            }
            // p576: the sizing pointer over the edges and corners; the text pointer over what can be marked or typed in
            WM_SETCURSOR if (lp.0 & 0xFFFF) == 1 => {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let (x, y) = (pt.x as f32 / self.scale, pt.y as f32 / self.scale);
                let e = self.edge.map_or_else(|| self.edge_at(x, y), |d| d.0);
                let which = match e {
                    _ if self.menu.as_ref().is_some_and(|m| m.open()) => IDC_ARROW,
                    _ if self.pop.is_some() || self.big.is_some() => IDC_ARROW,
                    5 | 10 => IDC_SIZENWSE,
                    6 | 9 => IDC_SIZENESW,
                    1 | 2 => IDC_SIZEWE,
                    4 | 8 => IDC_SIZENS,
                    _ if self.side_drag || self.near_div(x, y) => IDC_SIZEWE,
                    _ if self.drag.is_none() && self.in_chat(x, y) && self.hot.hand(x, y) => IDC_HAND,
                    _ if self.drag.is_some() || self.over_text(x, y) => IDC_IBEAM,
                    _ => IDC_ARROW,
                };
                unsafe {
                    if let Ok(c) = LoadCursorW(None, which) {
                        SetCursor(Some(c));
                    }
                }
                (Some(LRESULT(1)), false)
            }
            WM_CAPTURECHANGED => {
                if self.edge.take().is_some() {
                    SIZE_PREF.with(|c| c.set(Some((self.w, self.h))));
                }
                if std::mem::take(&mut self.side_drag) {
                    SIDE_PREF.with(|c| c.set((self.side_want, self.side_hide)));
                }
                self.drag = None;
                self.let_go();
                self.draw(gfx);
                DONE
            }
            // p566: Windows' light or dark mode may have changed: the window follows at once, even in the background
            WM_SETTINGCHANGE => {
                forget_light();
                read_calm();
                self.draw(gfx);
                (None, false)
            }
            // p617: the window is moved: its clear foot shows what is behind it there at once
            WM_MOVE => {
                self.host.glass_follow();
                (None, false)
            }
            crate::glasscap::WM_INK => {
                self.draw(gfx);
                DONE
            }
            // p566: in front or behind: the window lights are coloured, or grey
            WM_ACTIVATE => {
                let on = (wp.0 & 0xFFFF) != 0;
                if on != self.active {
                    self.active = on;
                    if let Some(m) = self.menu.as_mut().filter(|_| !on) {
                        m.close();
                    }
                    // (the caret is lit as the window comes forward)
                    crate::ui::caret_restart(2);
                    self.quick();
                    self.draw(gfx);
                }
                (None, false)
            }
            WM_CLOSE => (Some(LRESULT(0)), self.close_soft()),
            _ => (None, false),
        }
    }

    /// p635: the small sheet or the large picture is over the window: a click (`on`) is theirs, anything else puts them away. False when neither
    /// is there.
    fn over_all(&mut self, x: f32, y: f32, on: bool) -> bool {
        self.quick();
        if let Some(b) = self.big.as_mut().filter(|b| b.open()) {
            if let Some(url) = b.press(x, y).filter(|_| on) {
                crate::sys::shell_open(&url);
            }
            return true;
        }
        let Some(q) = self.pop.as_mut().filter(|q| q.open()) else { return false };
        if !on {
            q.close();
            return true;
        }
        let of = q.of;
        match q.press(x, y) {
            more::Hit::Site(url) => crate::sys::shell_open(&url),
            more::Hit::Do(more::Act::Copy) => self.copy_answer(of),
            more::Hit::Do(more::Act::Again) => self.again(of),
            more::Hit::Beside | more::Hit::Nothing => {}
        }
        true
    }

    /// p635: a click on something in the answers. True when it was one of them.
    fn in_answer(&mut self, hot: &Hot, both: impl Fn(&Rect) -> bool) -> bool {
        if let Some((_, i, up)) = hot.thumbs.iter().find(|t| both(&t.0)) {
            if let Some(t) = self.turns.get(*i) {
                more::rate(&t.a, *up);
            }
        } else if let Some((r, i)) = hot.mores.iter().find(|m| both(&m.0)) {
            let mut lines = vec![more::Line::Do("Copy", more::Act::Copy)];
            if self.pending.is_none() && self.turns.get(*i).is_some_and(|t| t.files == 0) {
                lines.push(more::Line::Do("Ask Again", more::Act::Again));
            }
            self.pop = Some(more::Pop::new(lines, *r, *i));
        } else if let Some((_, url)) = hot.links.iter().find(|l| both(&l.0)) {
            crate::sys::shell_open(url);
        } else if let Some((r, i)) = hot.caps.iter().find(|c| both(&c.0)) {
            let srcs = self.turns.get(*i).and_then(|t| t.ad.as_ref()).map(|d| d.srcs.clone()).unwrap_or_default();
            match srcs.as_slice() {
                [one] if text::is_web(&one.url) => crate::sys::shell_open(&one.url),
                [] | [_] => {}
                _ => self.pop = Some(more::Pop::new(srcs.into_iter().map(more::Line::Site).collect(), *r, *i)),
            }
        } else if let Some((r, _, tag)) = hot.pics.iter().find(|c| both(&c.0)) {
            self.big = super::pic_ready(tag).map(|img| more::Big::new(img, tag, *r));
        } else {
            return false;
        }
        self.quick();
        true
    }

    /// The window fades and goes (at once when Windows' animations are off, or when it is asked again): true when it is
    /// to go now.
    fn close_soft(&mut self) -> bool {
        if calm() || self.shut.is_some() || unsafe { IsIconic(self.hwnd) }.as_bool() {
            return true;
        }
        self.shut = Some(Instant::now());
        self.quick();
        false
    }

    /// The mouse was let go: where it had gone down.
    fn let_go(&mut self) -> Option<(f32, f32)> {
        S_PRESS.with(|c| c.set(None));
        self.press.take()
    }

    /// A search is open.
    fn searching(&self) -> bool {
        if self.split {
            self.side_search
        } else {
            self.list.is_some() && self.search
        }
    }

    /// What is being typed in now is a search. (The list of chats has no other box to type in.)
    fn finding(&self) -> bool {
        self.searching() && (self.find_on || !self.split)
    }

    /// The keyboard goes to the search (while one is open), or to the question.
    fn focus(&mut self, find: bool) {
        if self.find_on != find {
            self.find_on = find;
            crate::ui::caret_restart(2);
            self.quick();
        }
    }

    /// The text the caret is in.
    fn typing(&self) -> &str {
        if self.finding() {
            &self.find.ed.text
        } else {
            &self.ask.ed.text
        }
    }

    /// Something was typed, or the caret moved.
    fn typed(&mut self, finding: bool) {
        crate::ui::caret_restart(2);
        self.sel = None;
        if finding {
            self.find.moved();
            self.side_pick = 0;
            if self.split {
                self.ss.jump(0.0);
            } else {
                self.sc.jump(0.0);
            }
        } else {
            self.ask.moved();
        }
        self.quick();
    }

    /// The mouse went down at (`x`, `y`), on nothing that is dragged by itself.
    fn pressed(&mut self, x: f32, y: f32) {
        self.press = Some((x, y));
        S_PRESS.with(|c| c.set(Some((x, y))));
        self.quick();
        self.ask_gate.down(self.ask_at_pt(x, y), Instant::now());
        if self.hot.ask_card.is_some_and(|r| r.contains(x, y)) {
            return;
        }
        // (how many clicks in a row: two mark a word, three all of it)
        let most = unsafe { GetDoubleClickTime() } as f32 / 1000.0;
        let n = match self.click {
            Some((t, cx, cy, n))
                if t.elapsed().as_secs_f32() <= most && (cx - x).abs() < 4.0 && (cy - y).abs() < 4.0 =>
            {
                n % 3 + 1
            }
            _ => 1,
        };
        self.click = Some((Instant::now(), x, y, n));
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        // (the list laid over a narrow window goes once the chat is clicked)
        if self.pin && x > self.side_x() && !self.hot.button(x, y) {
            self.pin = false;
            self.peek_on = false;
            return;
        }
        for (d, on) in [(Drag::Find, self.searching()), (Drag::Box, self.list.is_none())] {
            let f = if d == Drag::Find { &mut self.find } else { &mut self.ask };
            // (the room round the words belongs to the box too)
            if on && f.r.w > 0.0 && f.r.expand(12.0).contains(x, y) && (d == Drag::Find || !self.hot.button(x, y)) {
                let i = f.hit(x, y);
                match n {
                    2 => f.ed.select_word(i),
                    3 => f.ed.select_all(),
                    _ => f.ed.go(i, shift),
                }
                f.moved();
                self.sel = None;
                self.drag = (n == 1).then_some(d);
                self.focus(d == Drag::Find);
                crate::ui::caret_restart(2);
                return;
            }
        }
        if !self.in_chat(x, y) || self.hot.button(x, y) {
            return;
        }
        self.focus(false);
        let Some(at) = self.place_at(x, y) else { return };
        self.sel = match (n, self.sel) {
            (1, Some((a, _))) if shift => Some((a, at)),
            (1, _) => Some((at, at)),
            _ => self.doc(at.0).map(|d| {
                let (a, b) = d.word(at.1, n == 3);
                ((at.0, a), (at.0, b))
            }),
        };
        self.drag = (n == 1).then_some(Drag::Words);
    }

    /// Is this point over the conversation?
    fn in_chat(&self, x: f32, y: f32) -> bool {
        self.list.is_none() && x > self.side_x() && y > HEAD && y < self.h - self.foot_h
    }

    /// A text of the conversation (see `Place`).
    fn doc(&self, id: u32) -> Option<&Doc> {
        let t = self.turns.get(id as usize / 2)?;
        if id % 2 == 0 {
            t.qd.as_ref()
        } else {
            t.ad.as_ref()
        }
    }

    /// The place in the conversation nearest to a point of the window.
    fn place_at(&self, x: f32, y: f32) -> Option<Place> {
        let far = |&(id, _, dy): &(u32, f32, f32)| {
            let h = self.doc(id).map_or(0.0, |d| d.h);
            (dy - y).max(y - dy - h).max(0.0)
        };
        let best = self.placed.iter().min_by(|a, b| far(a).total_cmp(&far(b)))?;
        Some((best.0, self.doc(best.0)?.hit(x - best.1, y - best.2)))
    }

    /// Is the pointer over words that can be marked, or a box that can be typed in?
    fn over_text(&self, x: f32, y: f32) -> bool {
        if self.hot.button(x, y) {
            return self.searching() && self.find.r.contains(x, y);
        }
        if self.list.is_none() && self.ask.r.expand(8.0).contains(x, y) {
            return true;
        }
        self.in_chat(x, y)
            && self.placed.iter().any(|&(id, dx, dy)| self.doc(id).is_some_and(|d| d.on_text(x - dx, y - dy)))
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        match self.drag {
            Some(Drag::Words) => {
                if let (Some(at), Some((a, _))) = (self.place_at(x, y), self.sel) {
                    self.sel = Some((a, at));
                }
            }
            Some(d) => {
                let f = if d == Drag::Find { &mut self.find } else { &mut self.ask };
                let i = f.hit(x, y);
                f.ed.go(i, true);
            }
            None => {}
        }
    }

    /// Words are being marked and the pointer is past the top or the bottom: the conversation scrolls on under it.
    fn drag_on(&mut self) {
        if self.drag != Some(Drag::Words) {
            return;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let (x, y) = (pt.x as f32 / self.scale, pt.y as f32 / self.scale);
        let past = (y - HEAD - 12.0).min(0.0) + (y - self.h + self.foot_h + 12.0).max(0.0);
        if past != 0.0 {
            (self.stick, self.tail) = (false, false);
            self.sc.by((past * 0.25).clamp(-24.0, 24.0), true);
            self.drag_to(x, y);
        }
    }

    /// Marks the whole conversation.
    fn mark_all(&mut self) {
        let n = self.turns.len() as u32 * 2;
        let last = (0..n).rev().find_map(|id| self.doc(id).map(|d| (id, d.end())));
        self.sel = last.map(|l| ((0, (0, 0)), l));
    }

    /// The words marked in the conversation, as they are copied.
    fn marked(&self) -> Option<String> {
        let (a, b) = self.sel?;
        let (a, b) = (a.min(b), a.max(b));
        let mut out = String::new();
        for id in a.0..=b.0 {
            let Some(d) = self.doc(id) else { continue };
            let from = if id == a.0 { a.1 } else { (0, 0) };
            let to = if id == b.0 { b.1 } else { d.end() };
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&d.words(from, to));
        }
        (!out.is_empty()).then_some(out)
    }

    /// A key: Some(true) closes the window, None is not ours.
    fn key(&mut self, vk: u16) -> Option<bool> {
        let held = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        // (AltGr is Ctrl and Alt together: it writes letters, and is no shortcut)
        let (ctrl, shift) = (held(VK_CONTROL) && !held(VK_MENU), held(VK_SHIFT));
        let is = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| vk == k.0;
        let letter = |c: u8| ctrl && vk == c as u16;
        if self.shut.is_some() {
            return Some(false);
        }
        self.quick();
        // p635: Esc puts the large picture or the small sheet away; another key does too, and then does what it does
        if self.big.as_ref().is_some_and(|b| b.open()) || self.pop.as_ref().is_some_and(|q| q.open()) {
            self.big.iter_mut().for_each(|b| b.close());
            self.pop.iter_mut().for_each(|q| q.close());
            if is(VK_ESCAPE) {
                return Some(false);
            }
        }
        if let Some(m) = self.menu.as_mut().filter(|m| m.open()) {
            if is(VK_UP) || is(VK_DOWN) {
                m.step(is(VK_DOWN));
            } else if is(VK_RETURN) {
                if let Some(what) = m.choose() {
                    self.act(what);
                }
            } else {
                m.close();
            }
            return Some(false);
        }
        let finding = self.finding();
        if is(VK_ESCAPE) {
            // Esc takes back the last thing that opened: a command waiting for a yes is not run, a search ends, the list
            // over the chat goes, an answer on its way is stopped; then the window closes
            if let Some((p, card)) = self.pending.as_ref().zip(self.asked()) {
                super::ASKS.answer(&p.cancel, card.id, false);
            } else if finding {
                self.set_search(false);
            } else if self.pin {
                self.pin = false;
                self.peek_on = false;
            } else if self.sel.is_some_and(|(a, b)| a != b) {
                self.sel = None;
            } else if self.pending.is_some() {
                self.stop();
            } else if self.searching() {
                self.set_search(false);
            } else if self.list.is_some() {
                self.list = None;
                self.stick = true;
                self.land = true;
            } else {
                return Some(self.close_soft());
            }
            return Some(false);
        }
        // the window's own shortcuts
        if letter(b'W') {
            return Some(self.close_soft());
        } else if letter(b'M') {
            unsafe {
                // (p621: into its icon in the dock, as any app)
                crate::genie::look(self.hwnd.0 as isize);
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            }
            return Some(false);
        } else if letter(b'N') {
            super::btn_fire("s-new");
            self.fresh();
            return Some(false);
        } else if letter(b'F') {
            super::btn_fire("s-search");
            if !self.split && self.list.is_none() {
                self.show_list();
            }
            self.set_search(true);
            return Some(false);
        } else if letter(b'S') && shift && self.split {
            self.toggle_side();
            return Some(false);
        } else if letter(b'O') {
            self.pick();
            return Some(false);
        } else if vk == 0xBE && ctrl {
            // (Ctrl and the full stop, as on a Mac)
            self.stop();
            return Some(false);
        } else if ctrl && !finding && self.ask.ed.is_empty() && self.split && (is(VK_UP) || is(VK_DOWN)) {
            // the chat above or below in the list
            let shown = self.side_shown();
            let now = shown.iter().position(|&i| self.side[i].id == self.chat_id && !self.turns.is_empty());
            let to = match now {
                Some(n) if is(VK_DOWN) => n + 1,
                Some(n) => n.wrapping_sub(1),
                None => 0,
            };
            if let Some(&i) = shown.get(to) {
                self.load_side(i);
                self.show_row(to);
            }
            return Some(false);
        }
        if letter(b'C') {
            if let Some(t) = self.marked() {
                clip::set_text(self.hwnd, &t);
                return Some(false);
            }
        }
        // (while Siri waits to be allowed something, they read its card)
        if self.ask_sc.max > 1.0 && self.asked().is_some() {
            let d = match () {
                _ if is(VK_UP) => -34.0,
                _ if is(VK_DOWN) => 34.0,
                _ if is(VK_PRIOR) => -200.0,
                _ if is(VK_NEXT) => 200.0,
                _ => 0.0,
            };
            if d != 0.0 {
                self.ask_sc.by(d, calm());
                return Some(false);
            }
        }
        // the keys that scroll the conversation, when there is nothing typed they could move in
        let empty = !finding && self.ask.ed.is_empty();
        let page = (self.h - HEAD - self.foot_h - 40.0).max(80.0);
        let d = match () {
            _ if is(VK_PRIOR) => -page,
            _ if is(VK_NEXT) => page,
            _ if empty && is(VK_UP) => -54.0,
            _ if empty && is(VK_DOWN) => 54.0,
            _ if empty && is(VK_HOME) => -1e6,
            _ if empty && is(VK_END) => 1e6,
            _ => 0.0,
        };
        if d != 0.0 {
            self.sc.by(d, calm());
            self.scrolled();
            return Some(false);
        }
        if is(VK_RETURN) {
            if finding {
                self.open_found();
            } else if shift || ctrl {
                self.ask.ed.insert("\n");
                self.typed(false);
            } else {
                self.send();
            }
            return Some(false);
        }
        if finding && self.split && (is(VK_UP) || is(VK_DOWN)) {
            let n = self.side_shown().len();
            self.side_pick =
                if is(VK_DOWN) { (self.side_pick + 1).min(n.max(1) - 1) } else { self.side_pick.max(1) - 1 };
            self.show_row(self.side_pick);
            return Some(false);
        }
        // nothing typed: all of the conversation is marked; and the deleted chat comes back
        if letter(b'A') && empty && !self.placed.is_empty() {
            self.mark_all();
            return Some(false);
        }
        let hwnd = self.hwnd;
        let f = if finding { &mut self.find } else { &mut self.ask };
        let mut same = false;
        if is(VK_LEFT) {
            f.ed.left(ctrl, shift);
        } else if is(VK_RIGHT) {
            f.ed.right(ctrl, shift);
        } else if is(VK_UP) || is(VK_DOWN) {
            let down = is(VK_DOWN);
            if f.line(down, shift) {
                same = true;
            } else {
                f.ed.go(if down { f.ed.text.len() } else { 0 }, shift);
            }
        } else if is(VK_HOME) || is(VK_END) {
            if ctrl {
                f.ed.go(if is(VK_END) { f.ed.text.len() } else { 0 }, shift);
            } else {
                f.edge(is(VK_END), shift);
            }
        } else if is(VK_BACK) || is(VK_DELETE) {
            // Backspace in an empty box takes the last file away
            if !f.ed.erase(is(VK_DELETE), ctrl) && is(VK_BACK) && !finding && self.ask.ed.is_empty() {
                self.atts.pop();
            }
        } else if letter(b'A') {
            f.ed.select_all();
        } else if letter(b'C') || letter(b'X') {
            if f.ed.selected().is_empty() {
                return Some(false);
            }
            if clip::set_text(hwnd, f.ed.selected()) && letter(b'X') {
                f.ed.insert("");
            }
        } else if letter(b'V') {
            if let Some(t) = clip::get_text(hwnd) {
                f.ed.insert(&t);
            }
        } else if letter(b'Y') || (letter(b'Z') && shift) {
            f.ed.redo();
        } else if letter(b'Z') {
            if !f.ed.undo() {
                self.bring_back();
            }
        } else {
            return None;
        }
        if same {
            crate::ui::caret_restart(2);
        } else {
            self.typed(finding);
        }
        Some(false)
    }

    /// The first chat found (or the one chosen with the keys) opens.
    fn open_found(&mut self) {
        if self.split {
            if let Some(&i) = self.side_shown().get(self.side_pick) {
                self.load_side(i);
                self.set_search(false);
            }
        } else if let Some(&i) = self.shown().first() {
            self.load_chat(i);
        }
    }

    /// Scrolls the side list so its `n`th row shows.
    fn show_row(&mut self, n: usize) {
        let Some(&(top, h)) = SIDE_AT.with(|s| s.borrow().get(n).copied()).as_ref() else { return };
        let view = self.h - HEAD - 26.0;
        let at = self.ss.to();
        let to = at.max(top + h + 12.0 - view).min(top - 30.0);
        self.ss.by(to - at, calm());
    }

    /// The side list goes, or comes back (from where it peeks in, if it does); in a window too narrow for both it lies
    /// over the chat.
    fn toggle_side(&mut self) {
        super::btn_fire("s-side");
        if self.tight() {
            self.pin = !self.pin;
            self.peek_on = self.pin;
        } else {
            self.side_hide = !self.side_hide;
            if !self.side_hide {
                if self.peek.x > self.side_open.x {
                    self.side_open = self.peek;
                }
            }
            self.pin = false;
            self.peek_on = false;
            self.peek = crate::quick::Glide::default();
            SIDE_PREF.with(|c| c.set((self.side_want, self.side_hide)));
        }
        if self.side_hide {
            self.set_search(false);
        }
        self.quick();
    }

    /// The mouse was let go at (`x`, `y`) after it went down at (`px`, `py`): what is under both does its job. True when
    /// the window closes.
    fn clicked(&mut self, gfx: &Gfx, x: f32, y: f32, px: f32, py: f32) -> bool {
        let both = |r: &Rect| r.contains(x, y) && r.contains(px, py);
        let on = |r: &Option<Rect>| r.as_ref().is_some_and(both);
        // the card that asks "allow this?" lies over everything: only its own buttons do something there (nothing runs
        // until Allow is clicked)
        let said = self.ask_gate.up(self.ask_at_pt(x, y));
        if self.hot.ask_card.is_some_and(|r| r.contains(x, y) || r.contains(px, py)) {
            if let (Some((id, yes)), Some(p)) = (said, &self.pending) {
                super::ASKS.answer(&p.cancel, id, yes);
            }
            return false;
        }
        let hot = std::mem::take(&mut self.hot);
        let mut shut = false;
        if on(&hot.close) {
            shut = self.close_soft();
        } else if on(&hot.min) {
            // p566: the yellow light puts the window in the taskbar; the green one fills the screen with it, and back
            self.lights_on = false;
            unsafe {
                // (p621: into its icon in the dock, as any app)
                crate::genie::look(self.hwnd.0 as isize);
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            }
        } else if on(&hot.zoom) {
            self.zoom(gfx);
        } else if self.split && on(&hot.side_mode) {
            // p589: rows or squircle cards in the side list
            super::btn_fire("s-mode");
            SIDE_CARDS.with(|c| c.set(!c.get()));
            self.ss.jump(0.0);
        } else if self.split && on(&hot.side_toggle) {
            self.toggle_side();
        } else if self.split && on(&hot.side_search) {
            if !self.side_search {
                super::btn_fire("s-search");
            }
            self.set_search(true);
        } else if on(&hot.compose) {
            super::btn_fire("s-new");
            self.fresh();
        } else if self.split && x < self.side_x() && y > HEAD {
            if let Some((_, i)) = hot.side_dels.iter().find(|(r, _)| both(r)) {
                // p588: it fades and folds away first, the rows under it sliding up
                if let Some(id) = self.side.get(*i).map(|c| c.id) {
                    self.start_dying(id);
                }
            } else if let Some((_, i)) = hot.side_rows.iter().find(|(r, _)| both(r)) {
                self.load_side(*i);
            }
        } else if on(&hot.back) {
            if self.list.is_some() {
                self.list = None;
                self.search = false;
                self.stick = true;
                self.land = true;
            } else {
                self.show_list();
            }
        } else if self.list.is_some() {
            if on(&hot.undo) {
                self.bring_back();
            } else if on(&hot.search) {
                super::btn_fire("s-search");
                self.set_search(!self.search);
            } else if y > HEAD && y < self.h - 74.0 {
                if let Some((_, i)) = hot.dels.iter().find(|(r, _)| both(r)) {
                    if let Some(id) = self.list.as_ref().and_then(|l| l.get(*i)).map(|c| c.id) {
                        self.start_dying(id);
                    }
                } else if let Some((_, i)) = hot.rows.iter().find(|(r, _)| both(r)) {
                    self.load_chat(*i);
                }
            }
        } else if S_SCREEN_BTN.with(|b| b.get()).as_ref().is_some_and(both) {
            let mut wr = windows::Win32::Foundation::RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut wr);
            }
            super::screen_btn_press((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
        } else if on(&hot.send) {
            if self.pending.is_some() {
                self.stop();
            } else if self.ask.ed.text.trim().is_empty() && self.atts.is_empty() {
                self.listen();
            } else {
                self.voice = None;
                self.send();
            }
        } else if on(&hot.plus) {
            self.pick();
        } else if let Some(i) = hot.chips.iter().position(both) {
            if i < self.atts.len() {
                self.atts.remove(i);
            }
        } else if on(&hot.down) {
            self.sc.by(1e6, calm());
            self.scrolled();
        } else if on(&hot.undo) {
            self.bring_back();
        } else if let Some((_, words)) = hot.ideas.iter().find(|(r, _)| both(r)) {
            // (an idea goes into the box, where it can still be changed)
            self.focus(false);
            self.ask.ed.select_all();
            self.ask.ed.insert(words);
            self.typed(false);
        } else if y > HEAD && y < self.h - self.foot_h {
            if self.in_answer(&hot, &both) {
                // (done there)
            } else if let Some((_, i)) = hot.copies.iter().find(|(r, _)| both(r)) {
                self.copy_answer(*i);
            } else if let Some((_, i)) = hot.again.iter().find(|(r, _)| both(r)) {
                self.again(*i);
            } else if let Some((_, i, n)) = hot.codes.iter().find(|(r, _, _)| both(r)) {
                let code = self.turns.get(*i).and_then(|t| t.ad.as_ref()).map(|d| d.code(*n).to_string());
                if code.is_some_and(|c| clip::set_text(self.hwnd, &c)) {
                    self.copied = Some((code_tag(*i, *n), Instant::now()));
                }
            }
        }
        // (kept until the next frame says where things are now)
        self.hot = hot;
        shut
    }

    /// Copies an answer as it reads (no markdown marks); its button shows a tick for a moment.
    fn copy_answer(&mut self, i: usize) {
        if let Some(t) = self.turns.get(i) {
            if clip::set_text(self.hwnd, super::plain_with_sites(&t.a).trim()) {
                self.copied = Some((i, Instant::now()));
            }
        }
    }

    /// The menu of the right button, for what is at (`x`, `y`).
    fn open_menu(&mut self, x: f32, y: f32) {
        let line = |mut r: doc::Row| {
            r.line = true;
            r
        };
        let mut rows = Vec::new();
        if self.ask.r.expand(16.0).contains(x, y) {
            self.sel = None;
        }
        // (what the menu does is done in the box it was opened on)
        if self.searching() && self.find.r.expand(8.0).contains(x, y) {
            self.focus(true);
        } else if self.list.is_none() && self.ask.r.expand(16.0).contains(x, y) {
            self.focus(false);
        }
        let field = if self.searching() && self.find.r.expand(8.0).contains(x, y) {
            Some(&self.find)
        } else if self.list.is_none() && self.ask.r.expand(16.0).contains(x, y) {
            Some(&self.ask)
        } else {
            None
        };
        let at = |v: &[(Rect, usize)]| v.iter().find(|(r, _)| r.contains(x, y)).map(|e| e.1);
        if let Some(f) = field {
            let (some, any) = (!f.ed.selected().is_empty(), !f.ed.is_empty());
            rows.push(row("Undo", "Ctrl+Z", Do::Undo, true));
            rows.push(line(row("Cut", "Ctrl+X", Do::Cut, some)));
            rows.push(row("Copy", "Ctrl+C", Do::Copy, some));
            rows.push(row("Paste", "Ctrl+V", Do::Paste, true));
            rows.push(row("Select All", "Ctrl+A", Do::All, any));
        } else if self.split && x < self.side_x() || self.list.is_some() {
            let id = if self.list.is_some() {
                at(&self.hot.rows).and_then(|i| self.list.as_ref()?.get(i)).map(|c| c.id)
            } else {
                at(&self.hot.side_rows).and_then(|i| self.side.get(i)).map(|c| c.id)
            };
            let Some(id) = id else { return };
            rows.push(row("Open", "", Do::Open(id), true));
            rows.push(row("Copy Conversation", "", Do::CopyChat(id), true));
            rows.push(line(row("Delete", "", Do::Delete(id), true)));
        } else if self.in_chat(x, y) {
            let Some((id, _, dy)) = self.placed.iter().copied().filter(|p| p.2 <= y + 12.0).last() else { return };
            let i = id as usize / 2;
            let Some(t) = self.turns.get(i) else { return };
            if y > dy + self.doc(id).map_or(0.0, |d| d.h) + 40.0 {
                return;
            }
            if self.sel.is_some_and(|(a, b)| a != b) {
                rows.push(row("Copy", "Ctrl+C", Do::Copy, true));
            }
            let first = rows.is_empty();
            if id % 2 == 1 {
                rows.push(row("Copy Answer", "", Do::CopyAnswer(i), !t.a.is_empty()));
            } else {
                rows.push(row("Copy Question", "", Do::CopyAsked(i), true));
            }
            if !first {
                rows[1].line = true;
            }
            rows.push(row("Ask Again", "", Do::AskAgain(i), self.pending.is_none() && t.files == 0));
            rows.push(line(row("Select All", "Ctrl+A", Do::AllWords, true)));
        } else {
            return;
        }
        self.menu = Some(Menu::new(rows, x, y, self.w, self.h));
        self.quick();
    }

    /// Does what a row of the menu says.
    fn act(&mut self, what: Do) {
        let finding = self.finding();
        let hwnd = self.hwnd;
        match what {
            Do::Undo => {
                if !(if finding { &mut self.find } else { &mut self.ask }).ed.undo() {
                    self.bring_back();
                }
                self.typed(finding);
            }
            Do::Cut | Do::Copy | Do::Paste => {
                if let Some(t) = self.marked().filter(|_| what == Do::Copy) {
                    clip::set_text(hwnd, &t);
                    return;
                }
                let f = if finding { &mut self.find } else { &mut self.ask };
                if what == Do::Paste {
                    if let Some(t) = clip::get_text(hwnd) {
                        f.ed.insert(&t);
                    }
                } else if clip::set_text(hwnd, f.ed.selected()) && what == Do::Cut {
                    f.ed.insert("");
                }
                if what != Do::Copy {
                    self.typed(finding);
                }
            }
            Do::All => {
                let f = if finding { &mut self.find } else { &mut self.ask };
                f.ed.select_all();
            }
            Do::AllWords => self.mark_all(),
            Do::CopyAnswer(i) => self.copy_answer(i),
            Do::CopyAsked(i) => {
                if let Some(t) = self.turns.get(i) {
                    clip::set_text(hwnd, &t.q);
                }
            }
            Do::AskAgain(i) => self.again(i),
            Do::Open(id) => {
                if let Some(i) = self.list.as_ref().and_then(|l| l.iter().position(|c| c.id == id)) {
                    self.load_chat(i);
                } else if let Some(i) = self.side.iter().position(|c| c.id == id) {
                    self.load_side(i);
                }
            }
            Do::CopyChat(id) => {
                let list = self.list.as_ref().unwrap_or(&self.side);
                if let Some(c) = list.iter().find(|c| c.id == id) {
                    let all: Vec<String> =
                        c.turns.iter().map(|(q, a)| format!("{}\n\n{}", q.trim(), super::plain(a).trim())).collect();
                    clip::set_text(hwnd, &all.join("\n\n"));
                }
            }
            Do::Delete(id) => self.start_dying(id),
        }
    }

    /// Asks the question of turn `i` again (a failed or stopped last one is taken away first).
    fn again(&mut self, i: usize) {
        if self.pending.is_some() {
            return;
        }
        let Some(t) = self.turns.get(i) else { return };
        let q = t.q.clone();
        if (t.err || t.stop) && i + 1 == self.turns.len() {
            self.turns.pop();
        }
        self.sel = None;
        self.put(q, Vec::new());
    }

    /// The answer on its way is given up (and a command that waits for a yes with it).
    fn drop_pending(&mut self) -> bool {
        self.pending.take().is_some()
    }

    /// What Siri waits to be allowed to do for this window's question.
    fn asked(&self) -> Option<Arc<super::siri_ask::Card>> {
        super::ASKS.pending(&self.pending.as_ref()?.cancel)
    }

    /// Which of the card's two answers is at this point: Allow (true), Don't Allow (false).
    fn ask_at_pt(&self, x: f32, y: f32) -> Option<bool> {
        let at = |r: &Option<Rect>| r.is_some_and(|r| r.contains(x, y));
        if at(&self.hot.ask_no) {
            Some(false)
        } else {
            // (never by a click Siri makes itself)
            (at(&self.hot.ask_yes) && !super::siri_driving()).then_some(true)
        }
    }

    /// Stops the answer on its way: its question stays, with a word that it was stopped and a way to ask it again.
    fn stop(&mut self) {
        if self.drop_pending() {
            if let Some(t) = self.turns.last_mut() {
                t.stop = true;
            }
        }
    }

    /// The conversation is another one now.
    fn show_turns(&mut self, turns: Vec<(String, String)>, id: u64) {
        self.drop_pending();
        let turns = turns.into_iter().map(|(q, a)| Turn::new(q, a)).collect();
        let was = std::mem::replace(&mut self.turns, turns);
        (self.old, self.put_at) = (None, None);
        self.swap_at = None;
        // (an empty chat in place of an empty one: nothing changes)
        if !calm() && !(was.is_empty() && self.turns.is_empty()) {
            let now = Instant::now();
            self.swap_at = Some(now);
            // (what is being shown: not a chat left while the list of chats lies over it)
            if self.list.is_none() && !was.is_empty() {
                self.old = Some((was, std::mem::take(&mut self.placed), self.lay(), now));
            }
        }
        self.quick();
        self.chat_id = id;
        self.screen_chat = false;
        self.list = None;
        self.search = false;
        self.sel = None;
        self.reveal = None;
        self.stick = true;
        self.land = true;
        if self.pin {
            self.pin = false;
            self.peek_on = false;
        }
    }

    /// p612: the chat was scrolled by hand: it does not follow the newest question any more, but at its end it stays there.
    fn scrolled(&mut self) {
        if self.sc.max <= 1.0 {
            // (all of it shows: there was nothing to scroll)
            return;
        }
        self.stick = false;
        self.tail = self.sc.to() >= self.sc.max - 1.0;
    }

    /// Something moves and needs frames as they come.
    fn moving(&self) -> bool {
        self.reveal.is_some_and(|(_, t)| t.elapsed().as_secs_f32() < 2.8)
            || self.pop.as_ref().is_some_and(|q| q.moving())
            || self.big.as_ref().is_some_and(|b| b.moving())
            || self.from.is_some()
            || self.voice.is_some()
            || self.shut.is_some()
            || self.old.is_some()
            || self.swap_at.is_some_and(|t| t.elapsed().as_secs_f32() < SWAP_S + 0.03)
            || self.put_at.is_some_and(|t| t.elapsed().as_secs_f32() < PUT_S + 0.03)
            || super::btn_moving()
            || self.side_moving()
            || self.sc.moving()
            || self.ss.moving()
            || self.ask_sc.moving()
            || self.drag == Some(Drag::Words)
            || self.menu.as_ref().is_some_and(|m| m.moving())
            // p567: and the hover lights easing, or the tick of a copy popping in and going
            || S_HOV.with(|h| h.borrow().moving())
            || self.copied.is_some_and(|(_, at)| at.elapsed().as_secs_f32() < COPIED_S + COPY_TURN_S + 0.1)
            || !self.dying.is_empty()
            || self.foot_h != self.foot_to()
    }

    /// Something is awaited: an answer (its dots turn, and it may ask to be allowed something), or a picture.
    fn busy(&self) -> bool {
        self.pending.is_some()
            || self.turns.last().is_some_and(|t| super::pic_tags(&t.a).iter().any(|g| super::pic_loading(g)))
    }

    fn pt(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    /// How tall the bottom will be once everything in it has settled: the box, and the chips over it when there are
    /// files.
    fn foot_to(&self) -> f32 {
        self.foot_want
    }

    /// Frames come as fast as something needs them, from now (they stop again by themselves).
    fn quick(&mut self) {
        if !self.live {
            // (a pause before this is not part of the motion that starts now)
            self.last = Some(crate::pacer::now());
            self.beat(None);
        }
    }

    /// p612: the frames from now on: with every refresh of the screen (`None`), or by the timer every so many
    /// milliseconds (0: none come, until something happens).
    fn beat(&mut self, ms: Option<u32>) {
        unsafe {
            match ms {
                None => {
                    if !self.live {
                        let _ = KillTimer(Some(self.hwnd), T_BEAT);
                        self.rate = 0;
                        self.live = true;
                    }
                    crate::pacer::beat(self.hwnd);
                }
                Some(ms) => {
                    if std::mem::take(&mut self.live) {
                        crate::pacer::rest(self.hwnd);
                    }
                    if ms != self.rate {
                        self.rate = ms;
                        if ms == 0 {
                            let _ = KillTimer(Some(self.hwnd), T_BEAT);
                        } else {
                            SetTimer(Some(self.hwnd), T_BEAT, ms, None);
                        }
                    }
                }
            }
        }
    }

    /// One frame: what is due, the picture, and when the next one is wanted. True once the window has faded away.
    fn frame(&mut self, gfx: &Gfx) -> bool {
        // (closing: it has faded)
        if self.shut.is_some_and(|t| t.elapsed().as_secs_f32() >= SHUT_S) {
            return true;
        }
        if self.from.is_some() && self.grow_at.elapsed().as_secs_f32() >= GROW_S {
            self.from = None;
        }
        self.drag_on();
        if self.edge.is_some() {
            self.edge_drag(gfx);
        }
        // (the caret only pulses in the window being typed in: nothing to show while it is in the background)
        let front = unsafe { GetForegroundWindow() } == self.hwnd;
        // p566: nothing to draw while the window is put away in the taskbar (it drew 30 times a second while an
        // answer was awaited); it draws again as it comes back
        let down = unsafe { IsIconic(self.hwnd) }.as_bool();
        if !down && (front || self.live || self.moving() || self.busy()) {
            self.draw(gfx);
        }
        // the next frame: with the next refresh while something moves, calmly while an answer is awaited, and otherwise
        // when the caret next fades (p569)
        let next = if down {
            // (it looks once a second whether it is back, and only while there is something to come back to)
            Some(if self.busy() || self.active { 1000 } else { 0 })
        } else if self.moving() {
            None
        } else if self.busy() {
            Some(EASY)
        } else if front {
            let t = crate::ui::caret_clock(2, self.typing()).min(self.born.elapsed().as_secs_f32());
            Some(crate::ui::caret_wait_ms(t))
        } else {
            // (p612: behind other windows it sleeps: `WM_ACTIVATE` wakes it)
            Some(if self.active { 1000 } else { 0 })
        };
        self.beat(next);
        false
    }

    /// The window is too narrow for the chat and the side list beside each other.
    fn tight(&self) -> bool {
        self.w < SIDE_MIN + CHAT_MIN
    }

    /// The side list is not beside the chat (put away, or no room for it).
    fn hid(&self) -> bool {
        self.side_hide || self.tight()
    }

    /// The side list as wide as it was given, as far as the window has room (it gets it back as the window grows).
    fn fit_side(&mut self) {
        self.side_w = self.side_want.min(self.w - CHAT_MIN).clamp(SIDE_MIN, SIDE_MAX);
        if !self.tight() && self.pin {
            self.pin = false;
            self.peek_on = false;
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
        self.fit_side();
        self.lights_on = false;
        self.quick();
        crate::pacer::turn(self.hwnd);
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

    /// p576: the window follows the pointer while an edge or corner is dragged (never smaller than it can be drawn).
    fn edge_drag(&mut self, gfx: &Gfx) {
        let Some((e, (l0, t0, r0, b0), (px, py))) = self.edge else { return };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let (dx, dy) = (pt.x - px, pt.y - py);
        let sc = self.scale;
        // (with too little room for both, the side list steps aside, and comes back as there is room again)
        let min_w = (MIN_W * sc).round() as i32;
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
        let was = self.hid();
        self.fit_side();
        if was != self.hid() {
            self.quick();
        }
        // (its buffers are new and empty: drawn right away)
        crate::pacer::turn(self.hwnd);
        self.draw(gfx);
    }

    /// p563: how far the chat is pushed right by the side list (its width while it is shown, less while it slides).
    fn lay(&self) -> f32 {
        if self.split {
            self.side_w * self.side_open.x
        } else {
            0.0
        }
    }

    /// How far the side list reaches into the window as it shows now (shown, or peeking in over the chat).
    fn side_x(&self) -> f32 {
        if self.split {
            self.side_w * self.side_open.x.max(self.peek.x)
        } else {
            0.0
        }
    }

    /// The pointer is on the side list's edge (where it is dragged to size it).
    fn near_div(&self, x: f32, y: f32) -> bool {
        self.split && !self.hid() && self.side_open.x >= 0.999 && y > HEAD && (x - self.side_w).abs() < 5.0
    }

    /// The side list is still sliding in or out (or peeking).
    fn side_moving(&self) -> bool {
        let open_to = if self.hid() { 0.0 } else { 1.0 };
        let peek_to = if self.peek_on && self.hid() { 1.0 } else { 0.0 };
        self.side_open.x != open_to || self.peek.x != peek_to
    }

    /// Moves the side list's slides on by the time since the last frame.
    fn step_side(&mut self, dt: f32) {
        let hid = self.hid();
        if calm() {
            self.side_open = crate::quick::Glide::at(!hid as u8 as f32);
            self.peek = crate::quick::Glide::at((self.peek_on && hid) as u8 as f32);
            return;
        }
        let peek = self.peek_on && hid;
        self.side_open.step(!hid as u8 as f32, dt, if hid { SIDE_OUT } else { SIDE_IN }, 0.001);
        self.peek.step(peek as u8 as f32, dt, if peek { SIDE_IN } else { SIDE_OUT }, 0.001);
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
        self.show_turns(Vec::new(), 0);
        self.set_search(false);
        crate::ui::caret_restart(2);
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
        // p561: the side list shows it at once (as it is now: the file is written a moment later)
        if self.split {
            let c =
                super::SavedChat { id: self.chat_id, at: super::chat_now(), title: super::chat_title(&turns), turns };
            self.side.retain(|o| o.id != c.id);
            self.side.insert(0, c);
        }
    }

    /// Show the list of saved chats (read from the file now; the newest first).
    fn show_list(&mut self) {
        // p561: the side list already shows them
        if self.split {
            self.side = super::chats_load();
            self.ss.jump(0.0);
            return;
        }
        self.list = Some(super::chats_load());
        self.search = false;
        self.sc.jump(0.0);
        self.stick = false;
    }

    /// Go on with a saved chat from the list.
    fn load_chat(&mut self, i: usize) {
        if let Some(c) = self.list.as_ref().and_then(|l| l.get(i)).cloned() {
            self.show_turns(c.turns, c.id);
        }
    }

    /// p561: the side list: go on with one of its chats.
    fn load_side(&mut self, i: usize) {
        let Some(c) = self.side.get(i).cloned() else { return };
        // (a chat was chosen: what is typed next goes to it)
        self.focus(false);
        if c.id == self.chat_id && !self.turns.is_empty() {
            // (it is open already: what is on its way stays)
            self.pin = false;
            self.peek_on &= !self.tight();
            return;
        }
        self.show_turns(c.turns, c.id);
    }

    /// p588: the side list's search on or off (its box at the top right grows open and folds back).
    fn set_search(&mut self, on: bool) {
        self.focus(on);
        let now = if self.split { self.side_search } else { self.search };
        if now == on {
            return;
        }
        if self.split {
            self.side_search = on;
            self.ss.jump(0.0);
            // (what is found shows in the side list: put away, it comes back; in a narrow window it lies over the chat)
            if on && self.hid() {
                if self.tight() {
                    self.pin = true;
                    self.peek_on = true;
                } else {
                    self.toggle_side();
                }
            } else if !on && self.pin {
                self.pin = false;
                self.peek_on = false;
            }
        } else {
            self.search = on;
            self.sc.jump(0.0);
        }
        self.side_pick = 0;
        self.find.ed.set("");
        crate::ui::caret_restart(2);
        self.quick();
    }

    /// p588: a chat is deleted: it is gone from the disk at once, and fades and folds away in the lists before it
    /// leaves them (see `reap`).
    fn start_dying(&mut self, id: u64) {
        if self.dying.iter().any(|d| d.0 == id) {
            return;
        }
        let c = self.list.as_ref().unwrap_or(&self.side).iter().find(|c| c.id == id).cloned();
        super::chat_delete(id);
        let open = id == self.chat_id && !self.turns.is_empty();
        if open {
            self.drop_pending();
            self.turns.clear();
            self.chat_id = 0;
            self.sel = None;
        }
        // (for a moment it can be brought back)
        self.bin = c.map(|c| (c, Instant::now(), open));
        unsafe {
            SetTimer(Some(self.hwnd), T_BIN, (BIN_S * 1000.0) as u32, None);
        }
        KEPT.with(|k| {
            let mut k = k.borrow_mut();
            if k.0 == id {
                *k = (0, Vec::new());
            }
        });
        self.dying.push((id, Instant::now()));
        self.quick();
    }

    /// The chat deleted last comes back: on the disk, in the lists, and open if it was the open one.
    fn bring_back(&mut self) {
        let Some((c, _, open)) = self.bin.take() else { return };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_BIN);
        }
        super::chat_put(c.clone());
        self.dying.retain(|d| d.0 != c.id);
        for l in [Some(&mut self.side).filter(|_| self.split), self.list.as_mut()].into_iter().flatten() {
            l.retain(|o| o.id != c.id);
            let at = l.iter().position(|o| o.at < c.at).unwrap_or(l.len());
            l.insert(at, c.clone());
        }
        if open && self.turns.is_empty() {
            let list = self.list.take();
            self.show_turns(c.turns, c.id);
            self.list = list;
        }
        self.quick();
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
        let q = self.find.ed.text.trim().to_lowercase();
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
        let mut q = self.ask.ed.text.trim().to_string();
        if (q.is_empty() && self.atts.is_empty()) || self.pending.is_some() || self.list.is_some() {
            return;
        }
        if q.is_empty() {
            q = "What is this? Describe it and point out anything that matters.".into();
        }
        self.ask.ed.set("");
        self.typed(false);
        let atts = std::mem::take(&mut self.atts);
        self.put(q, atts);
    }

    /// p635: the microphone: it starts listening; pressed again, what was said so far is written down.
    fn listen(&mut self) {
        if let Some(v) = self.voice.as_mut() {
            if !v.finish() {
                self.voice = None;
            }
            return;
        }
        self.note.clear();
        match super::voice_begin(&self.cfg, self.hwnd, &self.ask.ed.text) {
            Ok(v) => self.voice = Some(v),
            Err(e) => self.note = e.into(),
        }
    }

    /// Words (or trouble) from the microphone.
    fn heard(&mut self) {
        let Some(v) = self.voice.as_mut() else { return };
        let (words, all, gone, note) = v.news();
        if let Some(n) = note {
            self.note = n;
        }
        if let Some(t) = words {
            self.ask.ed.set(&t.chars().take(BOX_MOST).collect::<String>());
            self.typed(false);
        }
        if gone || all {
            self.voice = None;
        }
        if all {
            self.send();
        }
    }

    /// Puts a question to Siri.
    fn put(&mut self, q: String, atts: Vec<super::Att>) {
        crate::haptic::tick();
        if self.chat_id == 0 {
            self.chat_id = super::chat_now();
        }
        self.note.clear();
        let history: Vec<(String, String)> =
            self.turns.iter().filter(|t| !t.err && !t.a.is_empty()).map(|t| (t.q.clone(), t.a.clone())).collect();
        self.turns.push(Turn { files: atts.len(), stop: false, ..Turn::new(q.clone(), String::new()) });
        self.stick = true;
        self.put_at = (!calm()).then(Instant::now);
        // p602: the Siri settings as they are now (switched on while the window was open: they count at once)
        if let crate::config::LoadResult::Ok(c) = crate::config::load() {
            self.cfg = c.gemini;
        }
        let provs = super::ai_providers(&self.cfg);
        if provs.is_empty() {
            if let Some(t) = self.turns.last_mut() {
                t.a = super::NO_KEY.into();
                t.err = true;
            }
            return;
        }
        self.seq += 1;
        let shared = Arc::new(Mutex::new(AiShared {
            seq: self.seq,
            text: String::new(),
            done: false,
            err: None,
            screen: false,
        }));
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
            self.screen_chat,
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
        let (text, done, err, saw) = {
            let Ok(sh) = shared.lock() else { return };
            if sh.seq != seq {
                return;
            }
            (sh.text.clone(), sh.done, sh.err.clone(), sh.screen)
        };
        // p602: once Siri has seen the screen in this chat, it goes with every question after
        if done && saw {
            self.screen_chat = true;
        }
        let mut revealed = false;
        if let Some(t) = self.turns.last_mut() {
            match err {
                Some(e) => {
                    t.a = e;
                    t.ad = None;
                    t.err = true;
                    self.pending = None;
                }
                None => {
                    // (p612: wiped in from its first words on: they showed at once, and were wiped in again from the
                    // top when the answer was done)
                    revealed = t.a.is_empty() && !text.is_empty();
                    if t.a != text {
                        t.a = text;
                        t.ad = None;
                    }
                    if done {
                        self.pending = None;
                    }
                }
            }
        }
        if revealed && !calm() {
            self.reveal = Some((self.turns.len().saturating_sub(1), Instant::now()));
        }
        if self.pending.is_none() {
            self.keep();
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        // p617: one picture a refresh, however many steps of a wheel or a pointer there were
        if crate::pacer::later(self.hwnd) {
            self.quick();
            return;
        }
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
        let now = Instant::now();
        // (p612: the time from one refresh to the next, so that every step is even)
        let beat = crate::pacer::now();
        let dt = self.last.map_or(0.0, |l| beat.duration_since(l).as_secs_f32()).min(0.05);
        self.last = Some(beat);
        for s in [&mut self.sc, &mut self.ss, &mut self.ask_sc] {
            s.step(dt, calm());
        }
        if self.menu.as_ref().is_some_and(|m| m.over(calm())) {
            self.menu = None;
        }
        self.pop = self.pop.take().filter(|q| !q.over(calm()));
        self.big = self.big.take().filter(|b| !b.over(calm()));
        // p588: deleted chats whose going has played out leave the lists
        self.reap();
        // (p612: and the chat left before this one, once it has faded, whatever shows now)
        if self.old.as_ref().is_some_and(|o| o.3.elapsed().as_secs_f32() >= OLD_S) {
            self.old = None;
        }
        let die = self.dying_k();
        // p563: the side list's slides, and where it is
        self.step_side(dt);
        let (lay, side_w, open_k) = (self.lay(), self.side_w, self.side_open.x);
        let hid = self.hid();
        let peek_k = if hid { self.peek.x } else { 0.0 };
        let t = self.born.elapsed().as_secs_f32();
        // p569: the text cursor fades out and in as Apple's does (lit 0.6 s, out over 0.1 s, off 0.17 s, in over 0.13 s)
        // (behind other windows there is none)
        let pulse =
            if self.active { crate::ui::caret_level(crate::ui::caret_clock(2, self.typing()).min(t)) } else { 0.0 };
        let finding = self.finding();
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
        // iOS 27: the window grows out of the launcher's card
        let gt = match self.from {
            Some(_) => (self.grow_at.elapsed().as_secs_f32() / GROW_S).min(1.0),
            None => 1.0,
        };
        let body = match self.from {
            Some(f) if gt < 1.0 => {
                // p608: one glide that slows to its place (it swung past and came back)
                let q = 7.6 * gt;
                let j = (1.0 - (1.0 + q) * (-q).exp()) / 0.9957;
                let l = |a: f32, b: f32| a + (b - a) * j;
                let (x0, y0) = (l(f.x, 0.0).max(0.0), l(f.y, 0.0).max(0.0));
                let (x1, y1) = (l(f.right(), w).min(w), l(f.bottom(), h).min(h));
                Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
            }
            _ => Rect::new(0.0, 0.0, w, h),
        };
        let body_r = RADIUS;
        // p565: the Siri window is a real window: solid (dark grey, or white in light mode); its round buttons bend the window's own
        // picture (see `glass_btn`). p635: its list of chats is glass, as asked and as Apple's: what is behind the window, blurred, glows
        // through it
        S_LENS.with(|l| l.borrow_mut().clear());
        let _ = s_lens_step(false);
        // (p635: the list goes from edge to edge, as Apple's: a panel of its own inside the window before)
        // (closing: all of it fades)
        let fade = self.shut.map_or(1.0, |t| 1.0 - side_ease(t.elapsed().as_secs_f32() / SHUT_S));
        // (the blur behind the list, its round corners at the right hidden behind the chat; p621: the clear foot belongs to Siri's panel in
        // the launcher only)
        let sc = self.scale;
        let cut = if self.split && open_k > 0.001 { (lay * sc).round() / sc } else { 0.0 };
        SIDE_TO.with(|c| c.set(cut));
        if cut > body.x + 1.0 {
            let r = Rect::new(body.x, body.y, (cut - body.x + body_r + 2.0).min(body.w), body.h);
            self.host.set_glass(&[(Rect::new(r.x * sc, r.y * sc, r.w * sc, r.h * sc), body_r * sc, fade)]);
        } else {
            self.host.set_glass(&[]);
        }
        // the contents come in once the glass has mostly grown
        // (p608: over more of the way, so they arrive with the window and not after it)
        let ca = ((gt - 0.20) / 0.70).clamp(0.0, 1.0);
        let ca = ca * ca * (3.0 - 2.0 * ca);
        let mut hot = Hot::default();
        let shown = self.shown();
        let side_shown = self.side_shown();
        // (what glides: told where to at every frame, whatever shows, so nothing is ever left half way)
        let ready = !self.ask.ed.text.trim().is_empty() || !self.atts.is_empty() || waiting;
        let more = self.list.is_none() && !self.turns.is_empty() && self.sc.max - self.sc.to() > 120.0;
        let glide = |key: u8, on: bool, dur: f32| {
            let v = S_HOV.with(|h| h.borrow_mut().ease(key, on as u8 as f32, dur));
            if calm() {
                on as u8 as f32
            } else {
                v
            }
        };
        let ready_k = glide(1, ready, 0.16);
        let search_k = glide(2, self.search, 0.2);
        let stop_k = glide(20, waiting, 0.18);
        let more_k = glide(21, more, 0.18);
        let bin_k = glide(22, self.bin.is_some(), 0.2);
        self.placed.clear();
        // p591: a command waits for a yes: since when
        let asked = self.asked();
        if self.ask_gate.show(asked.as_ref().map_or(0, |c| c.id), false, now) {
            // (another one: it comes in by itself, is read from its top, and a press on the one before says nothing)
            self.ask_at = asked.is_some().then_some(now);
            self.ask_sc.jump(0.0);
            if asked.is_some() {
                self.let_go();
            }
        }
        let ask_age = self.ask_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
        for t in self.turns.iter().rev().take(6) {
            for g in super::pic_tags(&t.a) {
                super::pic_request(&g, self.hwnd);
            }
        }
        // (each answer's pictures that have come, with their picture lines)
        let pics = self
            .turns
            .iter()
            .map(|t| super::pic_tags(&t.a).into_iter().filter_map(|g| super::pic_ready(&g).map(|i| (g, i))).unzip())
            .collect::<Vec<(Vec<String>, Vec<_>)>>();
        {
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            p.smooth = true;
            // p592: corners half as smoothed as the rest of the app (they looked too soft at full smoothing)
            p.smoothing = super::SIRI_SMOOTHING;
            p.clear();
            p.alpha = fade;
            // -- how wide the conversation is, and how tall its box: worked out before anything is drawn
            // (while the side list slides in, the words are laid out once, for the room there will be)
            let to = if self.split && !hid { side_w } else { 0.0 };
            // (p635: the words 30.5 in from both sides; the box all but 26 of the width, with its two round buttons)
            let col_w = COLUMN.min(w - lay.max(to) - 61.0).max(120.0);
            let box_w = (col_w + 27.5).min(w - lay - 32.0).max(120.0);
            let field_w = (box_w - 2.0 * (BOX_H + FIELD_GAP)).max(60.0);
            let text_w = (field_w - 29.0 - if self.cfg.see_screen { 28.0 } else { 0.0 }).max(40.0);
            let ist = TextStyle::new(13.0, Color::white(0.96));
            let cmd_st = TextStyle::new(12.0, Color::white(0.88)).mono().top().wrap();
            let (tall, box_one) = self.ask.tall(&mut p, &ist, text_w);
            let box_to = BOX_H + tall.min(box_one * BOX_LINES) - box_one;
            let ask_th = asked.as_ref().map_or(0.0, |c| p.measure_wrapped(&c.text, &cmd_st, box_w - 56.0));
            let ask_box = (ask_th + 16.0).clamp(54.0, (h * 0.35).max(54.0));
            self.foot_want = box_to
                + BOX_PAD
                + if self.atts.is_empty() { 0.0 } else { CHIPS }
                + if asked.is_some() { ASK_REST + ask_box + 12.0 } else { 0.0 };
            if self.foot_h <= 0.0 || calm() {
                self.foot_h = self.foot_want;
                self.box_h = box_to;
            } else {
                self.foot_h = super::super::logic::follow(self.foot_h, self.foot_want, dt, 20.0, 0.3);
                self.box_h = super::super::logic::follow(self.box_h, box_to, dt, 20.0, 0.3);
            }
            if self.list.is_none() {
                for (t, (tags, v)) in self.turns.iter_mut().zip(&pics) {
                    // (a question's bubble takes three quarters of the width at most)
                    let bw = col_w * 0.78 - 26.0;
                    if !t.qd.as_ref().is_some_and(|d| d.fits(bw, &[])) {
                        t.qd = Some(Doc::plain(gfx, &t.q, bw));
                    }
                    let sizes: Vec<(u32, u32)> = v.iter().map(|i| (i.width, i.height)).collect();
                    if !t.a.is_empty() && !t.ad.as_ref().is_some_and(|d| d.fits(col_w, &sizes)) {
                        let name = tags.first().map_or(String::new(), |t| more::pic_about(t).0);
                        t.ad = Some(Doc::answer(gfx, &t.a, col_w, &sizes, &name));
                    }
                }
                // (the newest answer's pictures make room for themselves softly as they come)
                let has = pics.last().is_some_and(|v| !v.1.is_empty());
                let k = S_HOV.with(|h| {
                    let mut h = h.borrow_mut();
                    if !has {
                        h.vals.retain(|v| v.0 != 41);
                    }
                    h.ease(41, if has { 1.0 } else { 0.0 }, if calm() { 0.01 } else { 0.45 })
                });
                if let Some(d) = self.turns.last_mut().and_then(|t| t.ad.as_mut()) {
                    d.open(k * k * (3.0 - 2.0 * k));
                }
            }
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
            }) {
                // p565: solid, as Windows' apps are set (dark grey, or white), and a hairline edge
                let solid = if light { Color::rgba(1.0, 1.0, 1.0, 1.0) } else { Color::rgba(DB, DB, DB, 1.0) };
                if cut > body.x + 1.0 {
                    // p635: the list's glass: Apple's own greys over the blur (light 223 to 235 of 255 over four desktops; dark 43, over nine
                    // pictures of Notes), thinner toward the window's edge, where what is beside the window glows in as in Apple's (its
                    // colour is twice as strong there as 130 further in)
                    let t = if light { 0.920 } else { 0.140 };
                    let c = |a: f32| Color::rgba(t, t * 0.997, t * 1.004, a);
                    let stops = [
                        (0.0, c(0.74)),
                        (0.03, c(0.79)),
                        (0.09, c(0.845)),
                        (0.20, c(0.88)),
                        (0.36, c(0.90)),
                        (1.0, c(0.915)),
                    ];
                    p.push_clip(Rect::new(body.x, body.y, cut - body.x, body.h));
                    p.fill_geometry_hgrad(&g, body.x, body.x + side_w.max(1.0), &stops);
                    p.pop_clip();
                    p.push_clip(Rect::new(cut, body.y, (body.right() - cut).max(0.0), body.h));
                    p.fill_geometry(&g, solid);
                    p.pop_clip();
                } else {
                    p.fill_geometry(&g, solid);
                }
            }
            // p602: no rim round the window
            // (in light mode everything drawn on it from here on has its greys turned round: black words on white)
            crate::gfx::set_grey_flip(light);
            // the newest answer coming in: its words set aside, to be drawn out of a soft blur (before anything is clipped)
            let coming = self.reveal.and_then(|(i, t0)| {
                let d = self.turns.get(i).filter(|t| !t.err)?.ad.as_ref()?;
                let shown = super::wipe_px(t0.elapsed().as_secs_f32());
                if shown >= d.h + super::REVEAL_EDGE - 0.5 || self.list.is_some() {
                    return None;
                }
                let list = d.front(&mut p, shown, super::REVEAL_EDGE);
                Some((i, shown, list?))
            });
            if coming.is_none() {
                self.reveal = None;
            }
            // the side list: a panel of its own
            if self.split && open_k > 0.001 {
                p.push_clip(body);
                let rc = p.push_round_clip(body, body_r);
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
                p.alpha = ca * fade;
                p.push_clip(body);
                // (and round: nothing inside, like the list's fade at the bottom, squares off the corners)
                let mut rounded = p.push_round_clip(body, body_r);
                let listing = self.list.is_some();
                let white = Color::white(0.96);
                let look = SideLook {
                    q: !self.find.ed.text.trim().is_empty(),
                    pick: (finding && !self.find.ed.is_empty()).then_some(self.side_pick),
                    front: S_HOV.with(|h| h.borrow_mut().ease(3, if self.active { 1.0 } else { 0.0 }, 0.2)),
                };
                // p561: the side list (p563: it slides out and in as it is put away and brought back)
                if self.split && open_k > 0.001 {
                    let off = lay - side_w;
                    p.set_local(1.0, 0.0, 0.0, off, 0.0);
                    let side_max = side_panel(
                        &mut p,
                        &self.side,
                        &side_shown,
                        if self.turns.is_empty() { 0 } else { self.chat_id },
                        &look,
                        &self.ss,
                        h,
                        side_w,
                        self.hwnd,
                        &mut hot,
                        &die,
                    );
                    self.ss.fit(side_max);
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
                    self.sc.fit(total - area.h);
                    p.push_scroll_clip(area, self.sc.shown(), self.sc.max - self.sc.shown());
                    let y0 = area.y - self.sc.shown();
                    p.text(
                        if self.search { "Search" } else { "Conversations" },
                        Rect::new(area.x + 4.0, y0 + 4.0, area.w - 8.0, 42.0),
                        &TextStyle::new(30.0, Color::white(0.97)).weight(700),
                    );
                    let prev_st = TextStyle::new(12.5, Color::white(0.58)).top().wrap();
                    let when_st = TextStyle::new(11.5, Color::white(0.56)).semibold();
                    let sec_st = TextStyle::new(13.0, Color::white(0.56)).semibold();
                    if shown.is_empty() {
                        let (big, small) = if self.search && look.q {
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
                            &TextStyle::new(12.5, Color::white(0.56)).center(),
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
                                // (p612: and it gives as it is pressed)
                                let (rk, press) = (shov(&p, r), held(&p, r));
                                let small = (1.0 - 0.18 * dk) * crate::motion::press_scale(r.w.max(r.h), press);
                                let shrink = p.push_scale(small, r.cx(), r.cy());
                                let open = c.id == self.chat_id && !self.turns.is_empty();
                                p.fill_rounded(r, 26.0, Color::rgba(0.17, 0.17, 0.17, 0.97));
                                // p567: a little lighter while the pointer is on it
                                if rk > 0.001 {
                                    p.fill_rounded(r, 26.0, Color::white(0.04 * rk + 0.03 * press));
                                }
                                // p608: the rim again (the open chat has its blue outline)
                                if !open {
                                    chat_rim(&p, r, 26.0);
                                }
                                if open {
                                    p.stroke_rounded(r.inset(0.5), 25.5, 1.0, Color::rgba(0.26, 0.53, 1.0, 1.0));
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
                                p.text_fit(&c.title, Rect::new(inner.x, inner.y, inner.w, th + 1.0), &title_st);
                                let pv = c.turns.first().map(|(_, a)| preview(a)).unwrap_or_default();
                                if !pv.is_empty() {
                                    let y = inner.y + th + 8.0;
                                    p.text_fit(&pv, Rect::new(inner.x, y, inner.w, inner.bottom() - y), &prev_st);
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
                    magnifier(&mut p, sb.cx(), sb.cy(), super::btn_press(sa), white);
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
                    let sk = search_k;
                    let a_srch = p.alpha;
                    if sk > 0.001 {
                        p.alpha = a_srch * sk.min(1.0);
                        let full = nb.x - 10.0 - (sb.right() + 10.0);
                        let fr = Rect::new(sb.right() + 10.0, sb.y, full * (0.55 + 0.45 * super::glide(sk)), 48.0);
                        p.fill_rounded(fr, 24.0, Color::rgba(0.20, 0.20, 0.22, 0.80));
                        // p608: the chats' search bar has the rim again
                        chat_rim(&p, fr, 24.0);
                        let ir = Rect::new(fr.x + 18.0, fr.y, fr.w - 36.0, fr.h);
                        let st = TextStyle::new(15.0, Color::white(0.96));
                        let one = p.measure("Ag", &st).1;
                        let ir = Rect::new(ir.x, ir.cy() - one * 0.5, ir.w, one);
                        self.find.paint(&mut p, ir, &st, "Search", pulse * sk, self.active && self.search);
                        p.alpha = a_srch;
                    }
                } else {
                    // -- the chat: what was asked in grey bubbles at the right, the answers as plain text ---------
                    // p561: beside the side list, the chat is the window's right-hand part
                    let w = w - lay;
                    if self.split {
                        p.set_local(1.0, 0.0, 0.0, lay, 0.0);
                    }
                    let foot = self.foot_h;
                    let area = Rect::new((w - col_w) * 0.5, HEAD, col_w, (h - HEAD - foot).max(10.0));
                    // p612: another chat was chosen: the one before fades out where it was, this one fades in over it,
                    // coming up the last few dips
                    let chat_a = p.alpha;
                    if let Some((turns, at, was_lay, t)) = &self.old {
                        p.alpha = chat_a * (1.0 - side_ease(t.elapsed().as_secs_f32() / OLD_S));
                        // (p614: with the soft edges it had)
                        let above = at.first().map_or(0.0, |a| area.y - a.2);
                        p.push_scroll_clip(area.inset_xy(-24.0, 0.0), above, 0.0);
                        for &(id, x, y) in at {
                            let Some(t) = turns.get(id as usize / 2) else { continue };
                            let (dx, top, bot) = (x - was_lay, area.y - y, area.bottom() - y);
                            let none = Color::white(0.0);
                            if id % 2 == 1 {
                                if let Some(d) = &t.ad {
                                    d.paint(&p, dx, y, None, top, bot, None, none);
                                }
                            } else if let Some(d) = &t.qd {
                                let b = Rect::new(dx - 13.0, y - 6.9, (d.widest() + 26.0).max(38.0), d.h + 13.8);
                                super::bubble(&mut p, b, 16.0, Color::rgba(0.17, 0.17, 0.18, 1.0));
                                d.paint(&p, dx, y, None, top, bot, None, none);
                            }
                        }
                        p.pop_clip();
                    }
                    let swap_k = self.swap_at.map_or(1.0, |t| side_ease(t.elapsed().as_secs_f32() / SWAP_S));
                    let put_k = self.put_at.map_or(1.0, |t| {
                        let k = (t.elapsed().as_secs_f32() / PUT_S).min(1.0);
                        1.0 - (1.0 - k) * (1.0 - k) * (1.0 - k)
                    });
                    p.alpha = chat_a * swap_k;
                    let rise = 8.0 * (1.0 - swap_k);
                    if self.turns.is_empty() {
                        // an empty chat: what it is for, and a few things to begin with
                        let ideas: [&'static str; 3] = [
                            "What can you do on this PC?",
                            "Find the last PDF I downloaded",
                            if self.cfg.see_screen { "What is on my screen?" } else { "Write a short thank-you note" },
                        ];
                        let top = area.y + ((area.h - 190.0) * 0.42).max(0.0) + rise;
                        p.push_clip(area);
                        p.text(
                            "Ask Siri anything",
                            Rect::new(area.x, top, area.w, 30.0),
                            &TextStyle::new(22.0, Color::white(0.94)).weight(700).center(),
                        );
                        p.text(
                            "Your whole conversation is kept here.",
                            Rect::new(area.x, top + 32.0, area.w, 20.0),
                            &TextStyle::new(13.0, Color::white(0.56)).center(),
                        );
                        let ist = TextStyle::new(13.0, Color::white(0.88)).center();
                        for (i, words) in ideas.into_iter().enumerate() {
                            let iw = (p.measure(words, &ist).0 + 32.0).min(area.w);
                            let r = Rect::new((w - iw) * 0.5, top + 74.0 + i as f32 * 40.0, iw, 32.0);
                            let hk = shov(&p, r);
                            let dk = held(&p, r);
                            let dip = p.push_scale(crate::motion::press_scale(r.w, dk), r.cx(), r.cy());
                            p.fill_rounded(r, 16.0, Color::white(0.07 + 0.05 * hk + 0.07 * dk));
                            p.text(words, r, &ist);
                            p.pop_local(dip);
                            if r.bottom() < area.bottom() {
                                hot.ideas.push((r, words));
                            }
                        }
                        p.pop_clip();
                        self.sc.fit(0.0);
                    } else {
                        // (how tall each turn is: its bubble, the files, the pictures, the answer and its buttons)
                        let ah_of = |t: &Turn| match (&t.ad, t.a.is_empty()) {
                            (Some(d), false) => d.h,
                            // (p574: room for the bigger thinking dots and their glow)
                            _ if t.stop => 20.0,
                            _ => 48.0,
                        };
                        let tall = |t: &Turn| {
                            t.qd.as_ref().map_or(0.0, |d| d.h)
                                + 13.8
                                + ANSWER_GAP
                                + if t.files > 0 { 18.0 } else { 0.0 }
                                + ah_of(t)
                                + if t.a.is_empty() && !t.stop { 0.0 } else { 42.0 }
                                + 22.0
                        };
                        let (mut total, mut newest) = (0.0, 0.0);
                        for t in &self.turns {
                            newest = total;
                            total += tall(t);
                        }
                        self.sc.fit(total - area.h);
                        if self.stick {
                            // it follows the newest question up to the top, and stops there: a long answer is read from
                            // its start
                            let to = self.sc.max.min(newest);
                            if self.land || calm() {
                                self.sc.jump(to);
                            } else {
                                self.sc.go(to);
                            }
                        } else if self.tail {
                            let to = self.sc.max;
                            self.sc.go(to);
                        }
                        self.land = false;
                        let off = self.sc.shown();
                        let (above, below) = self.sc.fades(30.0);
                        // (room at the sides for the thinking dots' glow and a bubble's tail)
                        // (p635: and up to the window's top edge, under the buttons there, as Apple's)
                        let view = Rect::new(area.x - 24.0, 0.0, area.w + 48.0, area.bottom());
                        let faded = (above > 0.5 || below > 0.5) && p.push_fade_clip(view, above, below);
                        if !faded {
                            p.push_clip(view);
                        }
                        let sel = self.sel.filter(|(a, b)| a != b).map(|(a, b)| (a.min(b), a.max(b)));
                        let part = |id: u32| {
                            sel.filter(|(a, b)| a.0 <= id && b.0 >= id).map(|(a, b)| {
                                (if a.0 == id { a.1 } else { (0, 0) }, if b.0 == id { b.1 } else { (u32::MAX, 0) })
                            })
                        };
                        let mark = if self.active { crate::gfx::accent().alpha(0.50) } else { Color::white(0.16) };
                        let mut y = area.y - off + rise;
                        let turn_a = p.alpha;
                        for (i, (t, pv)) in self.turns.iter().zip(&pics).enumerate() {
                            let th = tall(t);
                            // only what shows is drawn (a long conversation stays cheap)
                            if y > area.bottom() || y + th < area.y {
                                y += th;
                                continue;
                            }
                            let after = y + th;
                            // (p612: the question just sent comes up out of the box as it fades in)
                            let up = if i + 1 == self.turns.len() { 1.0 - put_k } else { 0.0 };
                            p.alpha = turn_a * (1.0 - up);
                            if let Some(d) = &t.qd {
                                // (p635: 13 points of room beside the words, a line of them 30 tall, as Apple's)
                                let bw = (d.widest() + 26.0).max(38.0);
                                let b = Rect::new(area.right() - bw, y + 22.0 * up, bw, d.h + 13.8);
                                super::bubble(&mut p, b, 16.0, Color::rgba(0.17, 0.17, 0.18, 1.0));
                                let (dx, dy) = (b.x + 13.0, b.y + 6.9);
                                d.paint(&p, dx, dy, None, area.y - dy, area.bottom() - dy, part(i as u32 * 2), mark);
                                self.placed.push((i as u32 * 2, dx + lay, dy));
                                y += b.h + ANSWER_GAP;
                            }
                            if t.files > 0 {
                                let word = if t.files == 1 {
                                    "1 file attached".to_string()
                                } else {
                                    format!("{} files attached", t.files)
                                };
                                p.text(
                                    &word,
                                    Rect::new(area.x, y - 12.0, area.w - 5.0, 16.0),
                                    &TextStyle::new(11.0, Color::white(0.56)).right(),
                                );
                                y += 18.0;
                            }
                            let ah = ah_of(t);
                            if t.a.is_empty() {
                                if t.stop {
                                    let st = TextStyle::new(13.0, Color::white(0.56));
                                    p.text("Stopped", Rect::new(area.x, y, area.w, ah), &st);
                                } else if waiting && i + 1 == self.turns.len() {
                                    // the dots and the grey words of what Siri is doing (as in macOS 27)
                                    super::think_line(
                                        &mut p,
                                        // p574: bigger dots and words, with room for the glow (the animation is the same)
                                        area.x,
                                        y + 24.0,
                                        12.0,
                                        wait_t,
                                        &TextStyle::new(17.0, Color::white(1.0)),
                                    );
                                }
                            } else if let Some(d) = &t.ad {
                                // (dark red on a light window: the pale one could hardly be read there)
                                let red = if light {
                                    Color::rgba(0.70, 0.149, 0.118, 1.0)
                                } else {
                                    Color::rgba(1.0, 0.62, 0.58, 0.95)
                                };
                                let col = t.err.then_some(red);
                                match coming.as_ref().filter(|c| c.0 == i) {
                                    Some((_, shown, list)) => {
                                        d.paint_front(&mut p, list, area.x, y, area.w, *shown, super::REVEAL_EDGE);
                                    }
                                    None => {
                                        let id = i as u32 * 2 + 1;
                                        d.paint(&p, area.x, y, col, area.y - y, area.bottom() - y, part(id), mark);
                                        self.placed.push((id, area.x + lay, y));
                                        // p635: its links, and the capsule with its sites
                                        let put = |r: &Rect| r.translate(area.x, y);
                                        let seen = |r: &Rect| r.bottom() > area.y && r.y < area.bottom();
                                        let links = d.links.iter().map(|l| (put(&l.0), l.1.clone()));
                                        hot.links.extend(links.filter(|l| seen(&l.0)));
                                        if let Some(r) = d.cap.map(|c| put(&c.0)).filter(seen) {
                                            let (lit, down) = (shov(&p, r), held(&p, r));
                                            p.fill_rounded(r, r.h * 0.5, Color::white(0.05 * lit + 0.06 * down));
                                            hot.caps.push((r.expand(3.0), i));
                                        }
                                        // each code box has its own copy button
                                        for &(cr, n) in &d.codes {
                                            let r = Rect::new(area.x + cr.right() - 38.0, y + cr.y + 6.0, 30.0, 28.0);
                                            copy_btn(&mut p, r, 0.0, self.copied, code_tag(i, n));
                                            hot.codes.push((r, i, n));
                                        }
                                    }
                                }
                            }
                            // p635: its pictures, in their place among the words
                            if let Some((d, at)) = t.ad.as_ref().and_then(|d| Some((d, d.pics.as_ref()?))) {
                                if !d.is_empty() && !t.a.is_empty() {
                                    let drawn = more::pictures(&mut p, at, &pv.1, area.x, y);
                                    hot.pics.extend(drawn.into_iter().zip(&pv.0).map(|(r, g)| (r, i, g.clone())));
                                }
                            }
                            y += ah;
                            if !t.a.is_empty() || t.stop {
                                let mut x = area.x;
                                if !t.a.is_empty() && !t.err {
                                    // p635: good, bad, copy and more, while the pointer is over this answer, as on macOS 27
                                    let whole = Rect::new(area.x - 20.0, after - th, area.w + 40.0, th);
                                    let top = whole.y.max(area.y);
                                    let whole =
                                        Rect::new(whole.x, top, whole.w, (after.min(area.bottom()) - top).max(0.0));
                                    shov(&p, whole);
                                    let here = p.placed(whole);
                                    let on = crate::gfx::pointer().is_some_and(|(x, y)| here.contains(x, y));
                                    let was = self.row_of.filter(|r| r.0 == i).map_or(0.0, |r| r.1);
                                    let k = if on { was + dt / 0.15 } else { was - dt / 0.20 }.clamp(0.0, 1.0);
                                    if on || was > 0.0 {
                                        self.row_of = Some((i, k));
                                    }
                                    let age =
                                        self.copied.filter(|c| c.0 == i).map_or(99.0, |c| c.1.elapsed().as_secs_f32());
                                    let feel = |p: &Painter, r: Rect| (shov(p, r), held(p, r));
                                    let mid = y - 4.0 + more::ROW_AT;
                                    let [up, down, copy, rest] =
                                        more::row(&mut p, area.x, mid, k, more::rated(&t.a), age, feel);
                                    if k > 0.3 {
                                        hot.thumbs.extend([(up, i, true), (down, i, false)]);
                                        hot.copies.push((copy, i));
                                        hot.mores.push((rest, i));
                                    }
                                }
                                if t.err {
                                    // (what went wrong can be copied too)
                                    let cap = Rect::new(x, y + 8.0, 42.0, 30.0);
                                    copy_btn(&mut p, cap, 0.07, self.copied, i);
                                    hot.copies.push((cap.expand(1.0), i));
                                    x = cap.right() + 8.0;
                                }
                                if (t.err || t.stop) && t.files == 0 && !waiting && i + 1 == self.turns.len() {
                                    let r = Rect::new(x, y + 8.0, 88.0, 30.0);
                                    let (hk, dk) = (shov(&p, r), held(&p, r));
                                    let dip = p.push_scale(crate::motion::glass_press(r.h, dk), r.cx(), r.cy());
                                    glass_pill(&mut p, r, 0.07, hk, dk);
                                    p.text("Try Again", r, &TextStyle::new(13.0, Color::white(0.92)).medium().center());
                                    p.pop_local(dip);
                                    hot.again.push((r.expand(1.0), i));
                                }
                            }
                            y = after;
                        }
                        p.alpha = turn_a;
                        if faded {
                            p.pop_round_clip();
                        } else {
                            p.pop_clip();
                        }
                        self.sc.bar(&mut p, w - 3.0, area.y + 4.0, area.h - 8.0);
                    }
                    p.alpha = chat_a;

                    // -- the box at the bottom: a capsule of glass, + at the left, send at the right -----------------
                    // (it grows with its lines; its buttons stay at its last one)
                    // p635: as Apple's: a round +, the field, and a round button (the microphone; what sends, once there is something to send)
                    let whole = Rect::new((w - box_w) * 0.5, h - 10.0 - self.box_h, box_w, self.box_h);
                    let inp = Rect::new(whole.x + BOX_H + FIELD_GAP, whole.y, field_w, whole.h);
                    let by = inp.bottom() - BOX_H * 0.5;
                    glass_bar(&mut p, inp, BOX_H * 0.5);
                    let plus = Rect::centered(whole.x + BOX_H * 0.5, by, BOX_H, BOX_H);
                    glass_btn(&mut p, plus, false);
                    p.icon(Icon::Plus, plus.inset(9.0), Color::white(0.94));
                    hot.plus = Some(plus.expand(4.0));
                    // the files that go with the next question
                    let mut cx0 = inp.x + 6.0;
                    for a in &self.atts {
                        let tw = p.measure(&a.name, &TextStyle::new(12.0, Color::white(0.9))).0.min(122.0);
                        let chip = Rect::new(cx0, inp.y - CHIPS + 6.0, (tw + 66.0).min(inp.right() - cx0), 30.0);
                        if chip.w < 60.0 {
                            break;
                        }
                        glass_pill(&mut p, chip, 0.12, 0.0, 0.0);
                        p.icon(
                            if a.mime.starts_with("image/") { Icon::Image } else { Icon::File },
                            Rect::centered(chip.x + 17.0, chip.cy(), 14.0, 14.0),
                            Color::white(0.82),
                        );
                        p.text(
                            &a.name,
                            Rect::new(chip.x + 32.0, chip.y, chip.w - 32.0 - 26.0, chip.h),
                            &TextStyle::new(12.0, Color::white(0.9)),
                        );
                        let xr = Rect::centered(chip.right() - 15.0, chip.cy(), 16.0, 16.0);
                        p.fill_circle(xr.cx(), xr.cy(), 8.0, Color::white(0.16 + 0.14 * shov(&p, xr)));
                        p.icon(Icon::Close, xr.inset(4.5), Color::white(0.82));
                        hot.chips.push(xr.expand(4.0));
                        cx0 += chip.w + 8.0;
                    }
                    let hint = if !self.note.is_empty() {
                        self.note.as_str()
                    } else if !self.atts.is_empty() {
                        "Ask about the files"
                    } else if let Some(v) = &self.voice {
                        if v.busy {
                            "Writing it down\u{2026}"
                        } else {
                            "Listening\u{2026}"
                        }
                    } else if waiting {
                        "Ask something else next"
                    } else {
                        "Ask Siri"
                    };
                    let pad = (BOX_H - box_one) * 0.5;
                    let ir = Rect::new(inp.x + 14.5, inp.y + pad, text_w, (inp.h - 2.0 * pad).max(1.0));
                    let typing = self.active && !finding;
                    self.ask.paint(&mut p, ir, &ist, hint, pulse, typing);
                    // the send button: a white circle with a dark arrow once there is something to send; while an answer is
                    // on its way it stops it
                    let sbr = Rect::centered(whole.right() - BOX_H * 0.5, by, BOX_H, BOX_H);
                    // p567: the white circle grows in (a small spring) as there is something to send, and goes again; the arrow turns dark with
                    // it. p635: with nothing to send it is the microphone, as Apple's; while it listens a light round it moves with the voice
                    let (rk, sk) = (ready_k.clamp(0.0, 1.0), stop_k);
                    let dip = p.push_scale(1.0 - 0.06 * held(&p, sbr) * rk, sbr.cx(), sbr.cy());
                    let (ax, ay) = (sbr.cx(), sbr.cy());
                    if let Some(v) = self.voice.as_ref().filter(|v| v.ready && !v.busy) {
                        let l = f32::from_bits(v.lvl.load(std::sync::atomic::Ordering::Relaxed));
                        let l = if l.is_finite() { l.clamp(0.0, 1.0) } else { 0.0 };
                        p.fill_circle(ax, ay, 17.0 + 5.0 * l, crate::gfx::accent().alpha(0.25 + 0.25 * l));
                    }
                    if rk < 0.999 {
                        let a0 = p.alpha;
                        p.alpha = a0 * (1.0 - rk);
                        glass_btn(&mut p, sbr, false);
                        let on = self.voice.is_some();
                        super::sf_mic(&mut p, ax, ay, 15.5, if on { crate::gfx::accent() } else { Color::white(0.94) });
                        p.alpha = a0;
                    }
                    if rk > 0.001 {
                        p.fill_circle(
                            ax,
                            ay,
                            BOX_H * 0.5 * (0.55 + 0.45 * super::pop(ready_k)),
                            Color::white((0.90 + 0.06 * shov(&p, sbr)) * rk),
                        );
                    }
                    let ink = |a: f32| {
                        let l = 1.0 - rk;
                        Color::rgba(l, l, l, 0.95 * rk * a)
                    };
                    // (the arrow lifts away as the square of "stop" grows in its place, and comes back)
                    if sk < 0.99 && rk > 0.01 {
                        let (c, ay) = (ink(1.0 - sk), ay - 5.0 * side_ease(sk));
                        p.line(ax, ay + 6.5, ax, ay - 6.0, 2.2, c);
                        p.line(ax, ay - 6.5, ax - 5.5, ay - 1.0, 2.2, c);
                        p.line(ax, ay - 6.5, ax + 5.5, ay - 1.0, 2.2, c);
                    }
                    if sk > 0.01 {
                        let s = 10.0 * (0.4 + 0.6 * side_ease(sk));
                        p.fill_rounded_live(Rect::centered(ax, ay, s, s), 2.5, ink(sk));
                    }
                    p.pop_local(dip);
                    hot.send = Some(sbr.expand(4.0));
                    // the screen button: pressed, the picture of the screen goes with the next question for sure
                    S_SCREEN_BTN.with(|b| b.set(None));
                    if self.cfg.see_screen {
                        let bx = inp.right() - 19.0;
                        super::screen_btn_draw_bare(
                            &mut p,
                            bx,
                            by,
                            super::SCREEN_ONCE.load(std::sync::atomic::Ordering::Relaxed),
                        );
                        S_SCREEN_BTN.with(|b| b.set(Some(Rect::centered(bx, by, 32.0, 32.0))));
                    }
                    // there is a good deal more below: a button that goes there
                    let jk = more_k;
                    if jk > 0.01 {
                        let base = p.alpha;
                        p.alpha = base * jk;
                        let r = Rect::centered(w * 0.5, h - foot - 24.0 + 8.0 * (1.0 - side_ease(jk)), 32.0, 32.0);
                        glass_btn(&mut p, r, true);
                        let c = Color::white(0.92);
                        p.line(r.cx() - 5.0, r.cy() - 2.0, r.cx(), r.cy() + 3.0, 2.0, c);
                        p.line(r.cx(), r.cy() + 3.0, r.cx() + 5.0, r.cy() - 2.0, 2.0, c);
                        p.alpha = base;
                        if more {
                            hot.down = Some(r.expand(2.0));
                        }
                    }
                    // p561: back to the window's own place (and the chat's buttons with it)
                    if self.split {
                        p.reset_local();
                        let sh = |r: Rect| Rect::new(r.x + lay, r.y, r.w, r.h);
                        let one = [&mut hot.send, &mut hot.plus, &mut hot.down];
                        one.into_iter().flatten().for_each(|r| *r = sh(*r));
                        hot.chips.iter_mut().for_each(|r| *r = sh(*r));
                        hot.copies.iter_mut().chain(hot.again.iter_mut()).for_each(|c| c.0 = sh(c.0));
                        hot.codes.iter_mut().for_each(|c| c.0 = sh(c.0));
                        hot.links.iter_mut().for_each(|c| c.0 = sh(c.0));
                        hot.pics.iter_mut().for_each(|c| c.0 = sh(c.0));
                        hot.thumbs.iter_mut().for_each(|c| c.0 = sh(c.0));
                        hot.caps.iter_mut().chain(hot.mores.iter_mut()).for_each(|c| c.0 = sh(c.0));
                        hot.ideas.iter_mut().for_each(|c| c.0 = sh(c.0));
                        S_SCREEN_BTN.with(|b| b.set(b.get().map(sh)));
                    }
                }

                // a deleted chat can be brought back for a moment
                let bk = bin_k;
                if bk > 0.01 {
                    let base = p.alpha;
                    let e = side_ease(bk);
                    p.alpha = base * e;
                    let low = if listing { 84.0 } else { self.foot_h };
                    let r = Rect::centered(lay + (w - lay) * 0.5, h - low - 26.0 + 10.0 * (1.0 - e), 178.0, 36.0);
                    p.shadow(r, 18.0, 0.35);
                    let flip = crate::gfx::grey_flip();
                    crate::gfx::set_grey_flip(false);
                    let ground =
                        if flip { Color::rgba(0.96, 0.96, 0.97, 1.0) } else { Color::rgba(0.21, 0.21, 0.22, 1.0) };
                    p.fill_rounded(r, 18.0, ground);
                    crate::gfx::set_grey_flip(flip);
                    let st = TextStyle::new(13.0, Color::white(0.88));
                    p.text("Chat deleted", Rect::new(r.x + 18.0, r.y, 90.0, r.h), &st);
                    let u = Rect::new(r.right() - 64.0, r.y + 4.0, 60.0, 28.0);
                    let (hk, dk) = (shov(&p, u), held(&p, u));
                    let dip = p.push_scale(crate::motion::glass_press(u.h, dk), u.cx(), u.cy());
                    glass_pill(&mut p, u, 0.08, hk, dk);
                    p.text("Undo", u, &TextStyle::new(13.0, Color::white(0.96)).semibold().center());
                    p.pop_local(dip);
                    p.alpha = base;
                    if self.bin.is_some() {
                        hot.undo = Some(u.expand(2.0));
                        hot.down = None;
                    }
                }

                // -- the top: back at the left (to the conversations, or back to the chat), close at the right --
                if listing {
                    // the small title once the big one has scrolled away
                    let k = ((self.sc.shown() - 24.0) / 22.0).clamp(0.0, 1.0);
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
                    let nx = lay + TOP_Y + (LIGHTS_X + 78.0 + 46.0 - TOP_Y) * (1.0 - open_k);
                    let nb = Rect::centered(nx, TOP_Y, TOP_BTN, TOP_BTN);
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
                        let side_max = side_panel(
                            &mut p,
                            &self.side,
                            &side_shown,
                            if self.turns.is_empty() { 0 } else { self.chat_id },
                            &look,
                            &self.ss,
                            h,
                            side_w,
                            self.hwnd,
                            &mut ph,
                            &die,
                        );
                        self.ss.fit(side_max);
                        p.reset_local();
                        shift_side(&mut ph, off);
                        hot.side_rows = ph.side_rows;
                        hot.side_dels = ph.side_dels;
                        hot.side_search = ph.side_search;
                    }
                    // p563: the side list's button: puts it away, or brings it back
                    // p566: at the side list's top right while it shows (where Apple's Siri app has its round button),
                    // sliding to just right of the window lights as the list goes
                    let tb_x = LIGHTS_X + 78.0 + (side_w - TOP_Y - LIGHTS_X - 78.0) * open_k;
                    let tb = Rect::centered(tb_x, TOP_Y, TOP_BTN, TOP_BTN);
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
                        let mb = Rect::centered(tb.cx() - 44.0, TOP_Y, TOP_BTN, TOP_BTN);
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
                    let back = Rect::centered(LIGHTS_X + 78.0, TOP_Y, TOP_BTN, TOP_BTN);
                    glass_btn(&mut p, back, false);
                    chevron_left(&mut p, back.cx(), back.cy(), white);
                    hot.back = Some(back.expand(4.0));
                    if !listing && !self.turns.is_empty() {
                        let x = back.right() + 14.0;
                        let room = Rect::new(x, TOP_Y - 18.0, (w - 2.0 * x).max(20.0), 36.0);
                        let st = TextStyle::new(13.0, Color::white(0.50 + 0.40 * look.front)).semibold().center();
                        p.text(&one_row(&self.turns[0].q), room, &st);
                    }
                }
                // p566: the search at the top right of the chat, as Apple's Siri app (it was at the side list's top)
                // p588: a box of glass with "Search" in it, as Apple's; clicked, it grows open toward the left with a little
                // spring and takes what is typed (and folds back when the search ends)
                if self.split {
                    let sk = S_HOV.with(|h| h.borrow_mut().ease(5, if self.side_search { 1.0 } else { 0.0 }, 0.30));
                    let sp = if self.side_search { super::pop(sk) } else { sk * sk * (3.0 - 2.0 * sk) };
                    // p635: a round button, as Apple's, until it is pressed
                    let left = lay + TOP_Y + (LIGHTS_X + 78.0 + 46.0 - TOP_Y) * (1.0 - open_k) + 18.0 + 14.0;
                    let edge = w - TOP_Y + TOP_BTN * 0.5;
                    let open_w = 300.0f32.min(edge - left).max(96.0);
                    let bw = (TOP_BTN + (open_w - TOP_BTN) * sp).max(TOP_BTN);
                    let sb = Rect::new(edge - bw, TOP_Y - TOP_BTN * 0.5, bw, TOP_BTN);
                    let sa = super::btn_age("s-search");
                    let mk = super::btn_press(sa);
                    if sk < 0.01 {
                        glass_btn(&mut p, sb, false);
                    } else {
                        glass_bar(&mut p, sb, TOP_BTN * 0.5);
                        p.fill_rounded(sb, TOP_BTN * 0.5, Color::white(0.05 * sk));
                    }
                    super::sf_search(&mut p, sb.x + TOP_BTN * 0.5, sb.cy(), (17.0 - 3.0 * sk) * mk, Color::white(0.90));
                    if sk > 0.01 {
                        let base = p.alpha;
                        p.alpha = base * sk.min(1.0);
                        let tr = Rect::new(sb.x + 34.0, sb.y, (sb.w - 46.0).max(1.0), sb.h);
                        let st = TextStyle::new(13.0, Color::white(0.96));
                        let one = p.measure("Ag", &st).1;
                        let tr = Rect::new(tr.x, tr.cy() - one * 0.5, tr.w, one);
                        self.find.paint(&mut p, tr, &st, "Search", pulse, self.active && finding);
                        p.alpha = base;
                    }
                    hot.side_search = Some(sb.expand(3.0));
                }
                // p566: close, minimise and zoom: the three window lights at the top left, as macOS (no x at the right)
                let flip = crate::gfx::grey_flip();
                crate::gfx::set_grey_flip(false);
                // p567: the signs fade in and out with the pointer; the colour comes and goes softly
                let lhk = shov(&p, lights_area());
                let lak = look.front;
                traffic_lights(&mut p, LIGHTS_X, TOP_Y, lhk, lak, apps_light());
                crate::gfx::set_grey_flip(flip);
                hot.close = Some(Rect::centered(LIGHTS_X, TOP_Y, LIGHTS_GAP - 1.0, 24.0));
                hot.min = Some(Rect::centered(LIGHTS_X + LIGHTS_GAP, TOP_Y, LIGHTS_GAP - 1.0, 24.0));
                hot.zoom = Some(Rect::centered(LIGHTS_X + 2.0 * LIGHTS_GAP, TOP_Y, LIGHTS_GAP - 1.0, 24.0));
                // p591: what Siri wants to be allowed to do, as in the launcher: all of it to read, Don't Allow and Allow. It
                // lies over the box, the list of chats and the side list, whatever shows
                if let Some(c) = &asked {
                    let kk = if calm() { 1.0 } else { side_ease(ask_age / 0.22) };
                    let base = p.alpha;
                    p.alpha = base * kk;
                    let tall = ASK_REST + ask_box;
                    // (over the list: above its round buttons)
                    let y = if listing { h - 84.0 - tall } else { h - self.foot_h + 4.0 };
                    let card = Rect::new(lay + (w - lay - box_w) * 0.5, y + 10.0 * (1.0 - kk), box_w, tall);
                    let (yes, no) = ask_card(&mut p, card, c, &mut self.ask_sc, ask_th, &cmd_st);
                    p.alpha = base;
                    hot.ask_card = Some(card);
                    let there = listing || (self.foot_h - self.foot_want).abs() < 1.0;
                    if kk >= 1.0 && there && ca >= 0.999 && self.shut.is_none() {
                        // (from now on it can be read: clicks count a moment later)
                        self.ask_gate.show(c.id, true, now);
                        hot.ask_yes = Some(yes);
                        hot.ask_no = Some(no);
                    }
                }
                if let Some(m) = &self.menu {
                    m.paint(&mut p);
                }
                // p635: the sites of an answer, and a picture shown large
                let feel = |p: &Painter, r: Rect| (shov(p, r), held(p, r));
                if let Some(q) = &mut self.pop {
                    q.paint(&mut p, Rect::new(lay, HEAD, w - lay, h - HEAD - 8.0), feel, calm());
                }
                if let Some(b) = &mut self.big {
                    crate::gfx::set_grey_flip(false);
                    b.paint(&mut p, body, sc, feel, calm());
                    crate::gfx::set_grey_flip(light);
                }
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
    }

    /// The conversations that show: all of them, or those that match what is typed while searching (the title and
    /// the start of the first answer are looked at).
    fn shown(&self) -> Vec<usize> {
        let Some(list) = &self.list else { return Vec::new() };
        let q = self.find.ed.text.trim().to_lowercase();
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

/// How the side list looks now: whether something is searched for, which of the chats found is chosen with the keys, and
/// how much the window is the one in front (0 - 1).
struct SideLook {
    q: bool,
    pick: Option<usize>,
    front: f32,
}

thread_local! {
    /// Where each chat of the side list lies in it (top, height), so the keys can bring one into view.
    static SIDE_AT: RefCell<Vec<(f32, f32)>> = const { RefCell::new(Vec::new()) };
}

/// p561: the side list of the Siri window (as Apple's): the conversations as cards in two columns, each with when it
/// was, its title in bold, and its first picture (or the start of its answer); the open one ringed in blue; the list's
/// title and its search at the top. Returns how far it can scroll.
#[allow(clippy::too_many_arguments)]
fn side_panel(
    p: &mut Painter,
    side: &[super::SavedChat],
    shown: &[usize],
    open_id: u64,
    look: &SideLook,
    ss: &Scroll,
    h: f32,
    sw: f32,
    hwnd: HWND,
    hot: &mut Hot,
    die: &[(u64, f32)],
) -> f32 {
    // p589: the squircle cards when they are chosen (the button beside the side list's)
    if SIDE_CARDS.with(|c| c.get()) {
        return side_cards(p, side, shown, open_id, look, ss, h, sw, hwnd, hot, die);
    }
    // p588: as Apple's Siri app: the chats as rows under "Today", "Yesterday" and so on (a bold title, then two lines
    // of the answer in grey, a hairline between them), the open one on a soft lighter rounded strip; a deleted one fades,
    // slides a little to the left and folds away, the rows under it sliding up. Its search is the box at the top right.
    // p635: measured on Apple's: a row is 80 tall from 10 to 326 of 336, its corners 6, the words 8 in, the first picture of the chat 48 large at
    // its right; a day's name stands 21.5 into its 33. No lines between the rows, no rim round the open one.
    const SEC: f32 = 33.0;
    const ROW: f32 = 80.0;
    const PIC: f32 = 48.0;
    let top = HEAD - 13.0;
    let area = Rect::new(10.0, top, (sw - 20.0).max(10.0), (h - top).max(10.0));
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
    let total = y + 10.0;
    let max = (total - area.h).max(0.0);
    let scroll = ss.shown().min(max);
    if shown.is_empty() {
        let (big, small) = if look.q {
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
        p.text(small, Rect::new(area.x, cy + 2.0, area.w, 20.0), &TextStyle::new(12.0, Color::white(0.56)).center());
    }
    let sec_st = TextStyle::new(13.0, Color::white(0.58)).semibold();
    let title_st = TextStyle::new(13.0, Color::white(1.0)).weight(700);
    let prev_st = TextStyle::new(12.0, Color::white(0.62)).top().wrap().lead(13.0);
    // (the rows fade out where there are more above or below)
    let soft = p.push_fade_clip(area, scroll.clamp(0.0, 22.0), (max - scroll).clamp(0.0, 26.0));
    if !soft {
        p.push_clip(area);
    }
    SIDE_AT.with(|s| {
        let mut s = s.borrow_mut();
        s.clear();
        s.extend(lay.iter().filter(|l| l.2.is_err()).map(|l| (l.0, l.1)));
    });
    let picked = look.pick.and_then(|n| shown.get(n)).map(|&i| side[i].id);
    for (ly, rh, what, k) in lay.iter() {
        let r = Rect::new(area.x, area.y + ly - scroll, area.w, *rh);
        if *rh < 0.5 || r.y > area.bottom() || r.bottom() < area.y {
            continue;
        }
        match what {
            Ok(sec) => p.text(sec, Rect::new(r.x + 5.0, r.y + 12.5, r.w - 20.0, 18.0), &sec_st),
            Err(i) => {
                let c = &side[*i];
                let e = side_ease(*k);
                let base = p.alpha;
                p.alpha = base * (1.0 - (*k * 1.6).min(1.0));
                p.push_clip(r);
                // (the row is drawn whole and cut to what is left of its height as it folds)
                let rr = Rect::new(r.x - 18.0 * e, r.y, r.w, ROW);
                let sel = c.id == open_id;
                // (p612: brighter while it is pressed)
                let (hk, dk) = if *k > 0.0 { (0.0, 0.0) } else { (shov(p, r), held(p, r)) };
                if picked == Some(c.id) {
                    p.fill_rounded(rr, 6.0, crate::gfx::accent().alpha(0.55));
                } else if sel {
                    // (fainter behind other windows)
                    p.fill_rounded(rr, 6.0, Color::white(0.06 + 0.045 * look.front + 0.02 * hk + 0.05 * dk));
                } else if hk > 0.001 || dk > 0.001 {
                    p.fill_rounded(rr, 6.0, Color::white(0.045 * hk + 0.05 * dk));
                }
                // (the first picture of the chat)
                let tag = c.turns.iter().find_map(|(_, a)| super::pic_tags(a).into_iter().next());
                let img = tag.and_then(|g| super::thumb(&g, hwnd));
                let mut right = rr.right() - 8.0;
                if let Some(img) = img {
                    let b = Rect::new(right - PIC, rr.y + 16.0, PIC, PIC);
                    let (iw, ih) = (img.width.max(1) as f32, img.height.max(1) as f32);
                    let k = (PIC / iw).max(PIC / ih);
                    let whole = Rect::new(b.cx() - iw * k * 0.5, b.y - (ih * k - PIC) * 0.33, iw * k, ih * k);
                    p.image_window(&img, whole, b, 8.0, 1.0);
                    right = b.x - 8.0;
                }
                let trash = if hk > 0.02 { 22.0 } else { 0.0 };
                let tr = Rect::new(rr.x + 8.0, rr.y + 17.0, (right - trash - rr.x - 8.0).max(1.0), 19.0);
                p.text(&one_row(&c.title), tr, &title_st);
                if let Some((_, a)) = c.turns.first() {
                    // (two lines, 13 apart as Apple's; the second one fades out where there is more)
                    let pr = Rect::new(rr.x + 8.0, rr.y + 36.0, (right - rr.x - 8.0).max(1.0), 30.0);
                    p.text_fit(&preview(a), pr, &prev_st);
                }
                // the bin shows while the pointer is on the row
                let del = Rect::centered(right - 9.0, rr.y + 26.5, 22.0, 22.0);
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
    if soft {
        p.pop_round_clip();
    } else {
        p.pop_clip();
    }
    ss.bar(p, area.right() + 5.0, area.y + 2.0, area.h - 4.0);
    max
}

/// p614: the beginning of a question on one line (where there is no room for all of it, it fades out).
fn one_row(s: &str) -> String {
    crate::util::one_line(&s.chars().take(240).collect::<String>())
}

#[allow(clippy::too_many_arguments)]
fn side_cards(
    p: &mut Painter,
    side: &[super::SavedChat],
    shown: &[usize],
    open_id: u64,
    look: &SideLook,
    ss: &Scroll,
    h: f32,
    sw: f32,
    hwnd: HWND,
    hot: &mut Hot,
    die: &[(u64, f32)],
) -> f32 {
    // p635: Apple's cards, read off two pictures: every one 144 by 192, 16 apart, in two columns of which the second begins 50 lower (see
    // `more::CARD`); in a narrower or wider list they keep that shape. (Before: as tall as their words, with a rim that stood out.)
    const PAD: f32 = 16.0;
    let area = Rect::new(PAD, HEAD, (sw - PAD * 2.0).max(10.0), (h - HEAD).max(10.0));
    let two = area.w >= 210.0;
    let cw = if two { (area.w - more::CARD_GAP) * 0.5 } else { area.w.min(200.0) };
    let (k, ch) = (cw / more::CARD.0, cw / more::CARD.0 * more::CARD.1);
    // (the words keep their size but where the cards are much smaller or larger)
    let f = k.clamp(0.78, 1.15);
    let edge = more::CARD_IN * k;
    let tw = cw - 2.0 * edge + 2.0;
    let title_st = TextStyle::new(18.0 * f, Color::white(1.0)).weight(700).top().wrap().lead(18.15 * f);
    let mut lay: Vec<(Rect, usize, Option<String>)> = Vec::with_capacity(shown.len());
    let mut col_y = [0.0f32, if two && shown.len() > 1 { more::CARD_LOWER } else { 0.0 }];
    for &i in shown {
        let tag = side[i].turns.iter().find_map(|(_, a)| super::pic_tags(a).into_iter().next());
        let n = if two && col_y[1] < col_y[0] { 1 } else { 0 };
        lay.push((Rect::new(n as f32 * (cw + more::CARD_GAP), col_y[n], cw, ch), i, tag));
        col_y[n] += ch + more::CARD_GAP;
    }
    let total = col_y[0].max(col_y[1]) + 28.0;
    let max = (total - area.h).max(0.0);
    let scroll = ss.shown().min(max);
    if shown.is_empty() {
        let (big, small) = if look.q {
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
        p.text(small, Rect::new(area.x, cy + 2.0, area.w, 20.0), &TextStyle::new(12.0, Color::white(0.56)).center());
    }
    let prev_st = TextStyle::new(11.0 * f, Color::white(0.52)).top().wrap().lead(11.7 * f);
    let when_st = TextStyle::new(11.0 * f, Color::white(0.52)).semibold();
    let (light, rad) = (crate::gfx::grey_flip(), more::CARD_R * k);
    // (the rows fade out where there are more above or below)
    let soft = p.push_fade_clip(area, scroll.clamp(0.0, 22.0), (max - scroll).clamp(0.0, 26.0));
    if !soft {
        p.push_clip(area);
    }
    SIDE_AT.with(|s| {
        let mut s = s.borrow_mut();
        s.clear();
        s.extend(lay.iter().map(|l| (l.0.y, l.0.h)));
    });
    let picked = look.pick.and_then(|n| shown.get(n)).map(|&i| side[i].id);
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
        // (p612: and it gives as it is pressed)
        let (hk, press) = (shov(p, r), held(p, r));
        let small = (1.0 - 0.18 * dk) * crate::motion::press_scale(r.w.max(r.h), press);
        let shrink = p.push_scale(small, r.cx(), r.cy());
        // p567: a little lighter while the pointer is on it
        // (p635: nearly white glass in a light window, as Apple's; in a dark one the light of its dark buttons)
        crate::gfx::set_grey_flip(false);
        let fill = if light { 0.76 + 0.14 * hk } else { 0.095 + 0.035 * hk + 0.03 * press };
        p.fill_rounded(r, rad, Color::white(fill));
        if light && press > 0.001 {
            p.fill_rounded(r, rad, Color::black(0.04 * press));
        }
        crate::gfx::set_grey_flip(light);
        if picked == Some(c.id) {
            p.fill_rounded(r, rad, crate::gfx::accent().alpha(0.30));
        }
        p.text(&card_when(c.at), Rect::new(r.x + edge, r.y + 30.3 * k - 7.5, tw - 16.0, 15.0), &when_st);
        // (the title's lines are 18 apart, the first one's foot 55.6 down; what comes after it begins 11 under the last one's)
        let th = title_h(p, &c.title, &title_st, tw, 3.0);
        let foot = 55.6 * k + th - 18.15 * f;
        let inner = Rect::new(r.x + edge, r.y + 55.6 * k - 15.7 * f, tw, th + 1.0);
        p.text_fit(&c.title, inner, &title_st);
        match tag.as_ref().and_then(|g| super::thumb(g, hwnd)) {
            // (the picture goes down to the card's foot, and the card's glass bends it round its corners)
            Some(img) => more::card_pic(p, &img, r, foot + 11.0 * k, p.scale, k),
            None => {
                if let Some((_, a)) = c.turns.first() {
                    let y = r.y + foot + 10.0 * f;
                    let lines = ((r.bottom() - 22.0 * k - y) / (11.7 * f)).floor().clamp(0.0, 6.0);
                    if lines >= 1.0 {
                        p.text_fit(&preview(a), Rect::new(r.x + edge, y, tw, lines * 11.7 * f), &prev_st);
                    }
                }
            }
        }
        // (over the picture: the card's hairline, and the open one's ring, in the chosen accent colour)
        crate::gfx::set_grey_flip(false);
        if c.id == open_id {
            p.stroke_rounded(r, rad, 2.0, crate::gfx::accent().alpha(0.45 + 0.55 * look.front));
        } else {
            tool_rim(p, r, rad, light);
        }
        crate::gfx::set_grey_flip(light);
        let del = Rect::centered(r.right() - edge - 4.0, r.y + 30.3 * k, 22.0, 22.0);
        if hk > 0.01 {
            p.icon(Icon::Trash, del.inset(5.5), Color::white((0.34 + 0.5 * shov(p, del)) * hk));
        }
        p.pop_local(shrink);
        p.alpha = a_card;
        if dk <= 0.0 {
            hot.side_dels.push((del.expand(2.0), *i));
            hot.side_rows.push((r, *i));
        }
    }
    if soft {
        p.pop_round_clip();
    } else {
        p.pop_clip();
    }
    ss.bar(p, area.right() + 12.0, area.y + 2.0, area.h - 6.0);
    max
}

/// What of the card that asks "allow this?" is not the box with what would run.
const ASK_REST: f32 = 62.0 + 12.0 + 34.0 + 14.0;

/// The card that asks before something runs, `th` the height of its words: the same words and the same two equal buttons
/// as the launcher's. Gives where Allow and Don't Allow are.
fn ask_card(
    p: &mut Painter,
    card: Rect,
    c: &super::siri_ask::Card,
    sc: &mut Scroll,
    th: f32,
    st: &TextStyle,
) -> (Rect, Rect) {
    p.shadow(card, 26.0, 0.30);
    // (solid: what lies under it does not show through what is to be read)
    p.fill_rounded(card, 26.0, Color::rgba(WIN_DB, WIN_DB, WIN_DB, 1.0));
    glass_bar(p, card, 26.0);
    let inner = Rect::new(card.x + 18.0, card.y, card.w - 36.0, card.h);
    p.text(
        &c.title,
        Rect::new(inner.x, card.y + 13.0, inner.w, 22.0),
        &TextStyle::new(15.0, Color::white(0.95)).semibold(),
    );
    let cb = Rect::new(card.x + 14.0, card.y + 62.0, card.w - 28.0, card.h - ASK_REST);
    sc.fit(th + 16.0 - cb.h);
    let more = sc.max > 1.0;
    p.text(
        if more { super::ASK_NOTE_MORE } else { super::ASK_NOTE },
        Rect::new(inner.x, card.y + 36.0, inner.w, 16.0),
        &TextStyle::new(12.0, Color::white(0.66)),
    );
    p.fill_rounded(cb, 12.0, Color::white(0.07));
    let (above, below) = sc.fades(14.0);
    let soft = p.push_fade_clip(cb, above, below);
    if !soft {
        p.push_clip(cb);
    }
    p.text(&c.text, Rect::new(cb.x + 10.0, cb.y + 8.0 - sc.shown(), cb.w - 28.0, th + 2.0), st);
    if soft {
        p.pop_round_clip();
    } else {
        p.pop_clip();
    }
    // (its scroll bar stays while there is more to read)
    sc.bar_at(p, cb.right(), cb.y + 6.0, cb.h - 12.0, 1.0);
    // (both look the same: nothing leans toward the answer that lets something run)
    let bw = (card.w - 28.0 - 10.0) * 0.5;
    let no = Rect::new(card.x + 14.0, card.bottom() - 14.0 - 34.0, bw, 34.0);
    let yes = Rect::new(no.right() + 10.0, no.y, bw, 34.0);
    for (r, label) in [(no, "Don\u{2019}t Allow"), (yes, "Allow")] {
        p.fill_rounded(r, 17.0, Color::white(0.12 + 0.08 * shov(p, r) + 0.08 * held(p, r)));
        p.text(label, r, &TextStyle::new(13.0, Color::white(0.96)).semibold().center());
    }
    (yes, no)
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
    // (days as the calendar has them: last night's chat is "Yesterday" from midnight on)
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let today = ((t.wHour as u64 * 60 + t.wMinute as u64) * 60 + t.wSecond as u64) * 1000 + t.wMilliseconds as u64;
    match days_ago(super::chat_now().saturating_sub(at), today) {
        0 => "Today",
        1 => "Yesterday",
        2..=7 => "Previous 7 Days",
        8..=30 => "Previous 30 Days",
        _ => "Older",
    }
}

/// p635: when a card's chat was, as Apple's cards say it: the clock's time for one of today ("1:39 PM"), else how long ago.
fn card_when(at: u64) -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let today = ((t.wHour as u64 * 60 + t.wMinute as u64) * 60 + t.wSecond as u64) * 1000 + t.wMilliseconds as u64;
    let ago = super::chat_now().saturating_sub(at);
    if days_ago(ago, today) > 0 {
        return super::chat_when(at);
    }
    clock_words((today - ago) / 60_000)
}

thread_local! {
    /// Whether Windows' clock goes to 24 (asked once for each time the window opens).
    static H24: RefCell<Option<bool>> = const { RefCell::new(None) };
}

/// The minutes since midnight as the clock says them.
fn clock_words(mins: u64) -> String {
    let (h, m) = (mins / 60 % 24, mins % 60);
    if H24.with(|c| *c.borrow_mut().get_or_insert_with(crate::winnative::clock_24h)) {
        return format!("{h}:{m:02}");
    }
    format!("{}:{m:02} {}", (h + 11) % 12 + 1, if h < 12 { "AM" } else { "PM" })
}

/// How many midnights ago something was: `ago` ms before now, `today` ms since the last midnight.
fn days_ago(ago: u64, today: u64) -> u64 {
    if ago <= today {
        0
    } else {
        (ago - today - 1) / 86_400_000 + 1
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

thread_local! {
    /// The first words of the answers the lists show (by a hash of the answer): the whole answer was gone through for
    /// every row at every frame.
    static PREVIEW: RefCell<std::collections::HashMap<u64, String>> = RefCell::new(Default::default());
}

/// The first words of an answer, on one line, for the list (worked out once).
fn preview(a: &str) -> String {
    let key = super::hash_of(&a);
    if let Some(v) = PREVIEW.with(|m| m.borrow().get(&key).cloned()) {
        return v;
    }
    let flat = super::plain(a).split_whitespace().take(80).collect::<Vec<_>>().join(" ");
    // (p614: more than any row or card has room for: the last line shown fades out)
    let out = flat.chars().take(320).collect::<String>();
    PREVIEW.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() >= 200 {
            m.clear();
        }
        m.insert(key, out.clone());
    });
    out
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
        let now = crate::pacer::now();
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

thread_local! {
    /// p635: how far the window's list of chats goes, in dips (0: it is away): up to there the window is glass.
    static SIDE_TO: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// p635: the rim of the window's buttons and boxes: Apple's, half a point of light that hardly shows (see `Edge::Tool`). It was the Control
/// Center's, which is made for glass over a picture: on a plain window it stood out.
fn tool_rim(p: &Painter, r: Rect, rad: f32, light: bool) {
    p.panel_rim(r, rad, if light { crate::gfx::Edge::ToolLight } else { crate::gfx::Edge::Tool });
}

/// A box of the window's glass (the "Ask Siri" box): the dark smoky glass of its buttons, a soft shadow under it, a
/// touch of light across its top half and the glass rim; lighter than the buttons, so the window still shows faintly
/// through it.
fn glass_bar(p: &mut Painter, r: Rect, rad: f32) {
    // p566: flat, as Apple's "Ask Siri" box is (a little lighter than a dark window, a breath of grey in a light one),
    // with the buttons' fine edge (brightest at the top and the bottom) and no gloss
    let light = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    p.fill_rounded(r, rad, if light { Color::black(0.035) } else { Color::white(0.10) });
    // p617: the window's boxes are glass too, with a rim (p602: they had none; p627: the Control Center's; p635: Apple's window's)
    tool_rim(p, r, rad, light);
    crate::gfx::set_grey_flip(light);
}

/// p608: the app's rim (the Control Center's) round Siri's chats and their search: softer in a light window, whose white
/// cards would get a hard black line down their sides.
fn chat_rim(p: &Painter, r: Rect, rad: f32) {
    let light = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    tool_rim(p, r, rad, light);
    crate::gfx::set_grey_flip(light);
}

/// p617: a small button of the window's glass that is not round (Try Again, Copy, a file, Undo): a flat breath of light over
/// what is under it, lit a little under the pointer and while it is pressed, and the fine rim.
fn glass_pill(p: &mut Painter, r: Rect, rest: f32, hk: f32, dk: f32) {
    p.fill_rounded(r, r.h * 0.5, Color::white(rest + 0.06 * hk + 0.07 * dk));
    chat_rim(p, r, r.h * 0.5);
}

/// A round button of glass (lit while its mode is on).
fn glass_btn(p: &mut Painter, r: Rect, lit: bool) {
    // (p632: pressed, it swells and lights up, as Apple's glass; it shrank)
    let hk = shov(p, r);
    let dk = held(p, r);
    let rad = r.w.min(r.h) * 0.5 * crate::motion::glass_press(r.w.min(r.h), dk);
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
    // (p635: on the list's glass there is nothing to bend: a light one is nearly white there, as Apple's)
    let on_glass = p.placed(r).cx() < SIDE_TO.with(|c| c.get());
    if on_glass {
        if light {
            p.fill_circle(cx, cy, rad, Color::white(0.66));
        }
    } else if !p.lens_under(cx, cy, rad, 1.0) {
        let db = WIN_DB;
        let plain = if light { Color::rgba(1.0, 1.0, 1.0, 1.0) } else { Color::rgba(db, db, db, 1.0) };
        p.fill_circle(cx, cy, rad, plain);
    }
    let tint = match (light, lit) {
        (true, false) => Color::black(if on_glass { 0.0 } else { 0.035 }),
        (true, true) => Color::black(0.085),
        (false, false) => Color::white(0.13),
        (false, true) => Color::white(0.22),
    };
    p.fill_circle(cx, cy, rad, tint);
    // p567: lit a little while the pointer is on it (eased in and out)
    if hk > 0.001 {
        p.fill_circle(cx, cy, rad, if light { Color::black(0.045 * hk) } else { Color::white(0.075 * hk) });
    }
    // (and a little more while it is pressed)
    if dk > 0.001 {
        p.fill_circle(cx, cy, rad, if light { Color::black(0.07 * dk) } else { Color::white(0.10 * dk) });
    }
    // p617: a rim again (p602: none; p627: the Control Center's; p635: Apple's window's, and its fainter shadow)
    tool_rim(p, Rect::centered(cx, cy, rad * 2.0, rad * 2.0), rad, light);
    super::glass_shadow(p, cx, cy, rad, if light { 0.04 } else { 0.08 });
    crate::gfx::set_grey_flip(light);
}

thread_local! {
    /// p567: the Siri window's hover lights (see `Hov`).
    static S_HOV: RefCell<super::Hov> = RefCell::new(super::Hov::default());
}

/// Is `r` pressed: the mouse went down on it and is still on it (1, or 0).
fn held(p: &Painter, r: Rect) -> f32 {
    // (p612: pressed at once, let go softly)
    S_HOV.with(|h| h.borrow_mut().hold(p, r, S_PRESS.with(|c| c.get())))
}

/// Windows' animation effects are off: things go where they belong at once.
fn calm() -> bool {
    CALM.with(|c| c.get())
}

fn read_calm() {
    let mut on = windows::core::BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    CALM.with(|c| c.set(ok.is_ok() && !on.as_bool()));
}

/// The number by which a code box's copy button knows its tick (an answer's own button goes by its turn).
fn code_tag(turn: usize, item: usize) -> usize {
    (turn + 1) * 100_000 + item
}

/// p629: how long the tick stays, and how long the copy sign takes to turn into it (seconds).
const COPIED_S: f32 = 1.4;
const COPY_TURN_S: f32 = 0.26;

/// A copy button in a faint capsule (`rest`: how faint): lit while the pointer is on it, and a tick that pops in for a
/// moment once it has copied.
fn copy_btn(p: &mut Painter, r: Rect, rest: f32, copied: Option<(usize, Instant)>, tag: usize) {
    let ck = shov(p, r);
    let dk = held(p, r);
    let dip = p.push_scale(crate::motion::glass_press(r.w.min(r.h), dk), r.cx(), r.cy());
    if rest > 0.0 {
        glass_pill(p, r, rest, ck, dk);
    } else {
        p.fill_rounded(r, r.h * 0.5, Color::white(0.06 * ck + 0.07 * dk));
    }
    let age = copied.filter(|(c, _)| *c == tag).map_or(9.0, |(_, at)| at.elapsed().as_secs_f32());
    // (p629: one turns into the other, and back again: the copy sign was gone and back from one picture to the next)
    let done = age < COPIED_S;
    let (was, ic) = if done { (Icon::Copy, Icon::Check) } else { (Icon::Check, Icon::Copy) };
    let t = if calm() { 1.0 } else { ((age - if done { 0.0 } else { COPIED_S }) / COPY_TURN_S).min(1.0) };
    let ia = if done { 0.85 } else { 0.62 + 0.3 * ck };
    p.icon_to(Some(was), ic, t * t * (3.0 - 2.0 * t), Rect::centered(r.cx(), r.cy(), 18.0, 18.0), Color::white(ia));
    p.pop_local(dip);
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
        let v = crate::alerts::light_mode();
        c.set((v, Some(Instant::now())));
        v
    })
}

/// "<": the back arrow.
fn chevron_left(p: &mut Painter, cx: f32, cy: f32, c: Color) {
    p.line(cx + 3.0, cy - 7.0, cx - 3.5, cy, 2.4, c);
    p.line(cx - 3.5, cy, cx + 3.0, cy + 7.0, 2.4, c);
}

/// A magnifying glass, `k` times its usual size.
/// p566: where the first of the three window lights sits (its middle): as far in from the side as the header's buttons
/// are from the top, as in Apple's Siri app.
const LIGHTS_X: f32 = 26.0;

/// p566: the window's three lights as macOS draws them: close, minimise and zoom. Their signs show while the pointer is
/// over them; behind other windows they turn grey.
/// p567: a touch bigger (14 across, 23 apart, as in macOS 27), each lit from above as Apple's are (measured on the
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
        // (pressed, it darkens)
        if held(p, Rect::centered(cx, cy, LIGHTS_GAP - 1.0, 24.0)) > 0.0 {
            p.fill_circle(cx, cy, LIGHTS_R, Color::black(0.24));
        }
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
const LIGHTS_GAP: f32 = 23.0;

/// p567: where the pointer shows the lights' signs (all three, as macOS).
fn lights_area() -> Rect {
    Rect::new(
        LIGHTS_X - LIGHTS_R - 3.0,
        TOP_Y - LIGHTS_R - 5.0,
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

impl Drop for Win {
    fn drop(&mut self) {
        self.drop_pending();
        unsafe {
            crate::pacer::rest(self.hwnd);
            let _ = KillTimer(Some(self.hwnd), T_BEAT);
            let _ = KillTimer(Some(self.hwnd), T_BIN);
            let _ = DestroyWindow(self.hwnd);
        }
        THERE.store(false, std::sync::atomic::Ordering::Relaxed);
        super::pics_free();
        super::thumbs_free();
        more::bent_free();
        H24.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cards_time_is_the_clocks() {
        H24.with(|c| *c.borrow_mut() = Some(false));
        let say = |h: u64, m: u64| clock_words(h * 60 + m);
        assert_eq!(
            (say(0, 5), say(12, 0), say(13, 39), say(23, 59)),
            ("12:05 AM".into(), "12:00 PM".into(), "1:39 PM".into(), "11:59 PM".into())
        );
        H24.with(|c| *c.borrow_mut() = Some(true));
        assert_eq!((say(0, 5), say(13, 39)), ("0:05".to_string(), "13:39".to_string()));
        H24.take();
    }
}
