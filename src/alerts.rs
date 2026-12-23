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

use windows::core::{w, BOOL, PCWSTR, PWSTR};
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

use crate::gfx::{Gfx, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::util::{Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.Alert");
/// A dialog box opened, or closed (Windows' own numbers).
const DLG_START: u32 = 0x0010;
const DLG_END: u32 = 0x0011;
/// p577: a window appeared (Windows' own number)
const SHOWN: u32 = 0x8002;
const T_ANIM: usize = 1;
const T_WATCH: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// The card's width, the room round it for its shadow, its corners (dips).
const CARD_W: f32 = 260.0;
const MARGIN: f32 = 28.0;
const CARD_R: f32 = 24.0;
const PAD: f32 = 18.0;
const ICON: f32 = 58.0;
const BTN_H: f32 = 30.0;
const BTN_GAP: f32 = 8.0;
/// How long it takes to come in and to go (seconds).
const IN_S: f32 = 0.20;
const OUT_S: f32 = 0.14;

/// Settings -> `[general] mac_alerts`: on unless turned off.
static ON: AtomicBool = AtomicBool::new(false);
static HOOK: std::sync::Mutex<isize> = std::sync::Mutex::new(0);
/// p577: the second watch (a window appeared)
static HOOK2: std::sync::Mutex<isize> = std::sync::Mutex::new(0);

/// p578: what Windows' accessibility reader found in a task dialog: its lines of words and its buttons' names
type TaskRead = Result<(Vec<String>, Vec<String>), String>;

/// p578: task dialogs read (the reader works on its own thread; its answers wait here for the app)
static TASK_READS: std::sync::Mutex<Vec<(isize, TaskRead)>> = std::sync::Mutex::new(Vec::new());

/// p578: what `read_box` found
struct Read {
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
    primary: bool,
    cancel: bool,
}

struct Alert {
    hwnd: HWND,
    host: Host,
    res: Res,
    /// the Windows box this stands for, and its own extended style (given back if it has to show again)
    orig: isize,
    orig_ex: isize,
    title: String,
    body: String,
    btns: Vec<Btn>,
    icon: Option<ImageData>,
    scale: f32,
    /// the window's size (dips)
    w: f32,
    h: f32,
    hot: Option<usize>,
    down: Option<usize>,
    tracking: bool,
    born: Instant,
    /// set once a button was pressed (or the box went away): it fades out
    leaving: Option<Instant>,
    shown: bool,
    dark: bool,
    /// where the buttons are (dips, in the window)
    hits: Vec<Rect>,
    /// p578: a task dialog (pressed with its own message)
    task: bool,
    /// p578: when a button of a task dialog was pressed (the alert waits to see the box close), and whether the
    /// button itself was pressed too
    pressed: Option<(Instant, usize, bool)>,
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
            for al in a.iter_mut().filter(|al| al.orig == orig && al.leaving.is_none()) {
                al.leaving = Some(Instant::now());
                unsafe {
                    SetTimer(Some(al.hwnd), T_ANIM, 15, None);
                }
            }
        }
    });
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A control's text, asked of its own app (so it works across apps; nothing if the app does not answer quickly).
fn text_of(h: HWND) -> String {
    let mut buf = vec![0u16; 2048];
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
        return String::new();
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0).min(buf.len());
    String::from_utf16_lossy(&buf[..n])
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
    let mut kids: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(collect), LPARAM(&mut kids as *mut _ as isize));
    }
    let mut btns = Vec::new();
    let mut texts: Vec<(i32, String)> = Vec::new();
    // p578: a task dialog's drawn panel (its words are read another way)
    let mut task: Option<isize> = None;
    for k in kids {
        if !unsafe { IsWindowVisible(k) }.as_bool() {
            continue;
        }
        let class = class_of(k).to_ascii_lowercase();
        let style = unsafe { GetWindowLongW(k, GWL_STYLE) } as u32;
        let id = unsafe { GetDlgCtrlID(k) };
        match class.as_str() {
            "button" => {
                // push buttons only (a tick box or a choice means it is more than a message: left alone)
                let kind = style & 0x0F;
                if kind > 1 {
                    return Err(format!("it has a tick box or a choice in it (button kind {kind})"));
                }
                let label = plain(&text_of(k));
                if label.is_empty() {
                    return Err(format!("a button with no words (id {id}), or its app did not answer"));
                }
                btns.push(Btn { id, hwnd: k.0 as isize, label, primary: kind == 1, cancel: false });
            }
            "static" => {
                // (a picture: the box's icon)
                if style & 0x1F == 3 || style & 0x1F == 0x0E {
                    continue;
                }
                let t = text_of(k);
                if !t.trim().is_empty() {
                    texts.push((id, t));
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
                let mut kr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(k, &mut kr);
                }
                if kr.right - kr.left <= 2 || kr.bottom - kr.top <= 2 {
                    continue;
                }
                return Err(format!("it has a '{}' in it, not only words and buttons", class_of(k)));
            }
        }
    }
    if btns.is_empty() || btns.len() > 4 || (texts.is_empty() && task.is_none()) {
        return Err(format!("{} buttons and {} lines of words", btns.len(), texts.len()));
    }
    // the message: Windows' message boxes keep it in the control numbered 0xFFFF, else the longest text
    let msg = texts
        .iter()
        .find(|(id, _)| *id == 0xFFFF)
        .or_else(|| texts.iter().max_by_key(|(_, t)| t.len()))
        .map(|(_, t)| t.clone())
        .unwrap_or_default();
    // the main button: the box's default one, else the usual answers
    if !btns.iter().any(|b| b.primary) {
        if let Some(b) = btns.iter_mut().find(|b| matches!(b.id, 1 | 6 | 4 | 10 | 11)) {
            b.primary = true;
        } else if let Some(b) = btns.first_mut() {
            b.primary = true;
        }
    }
    for b in btns.iter_mut() {
        b.cancel = !b.primary && matches!(b.id, 2 | 7 | 3);
    }
    // macOS's order: side by side the main button on the right; stacked, the main one on top, Cancel last
    if btns.len() <= 2 {
        btns.sort_by_key(|b| b.primary);
    } else {
        btns.sort_by_key(|b| (!b.primary, b.cancel));
    }
    let caption = {
        let n = unsafe { GetWindowTextLengthW(h) }.max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    };
    // as macOS: the first part of the message in bold, the rest under it in grey
    let msg = msg.replace("\r\n", "\n");
    let (title, body) = match msg.split_once("\n\n") {
        Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
        None => (msg.trim().to_string(), String::new()),
    };
    let title = if title.is_empty() { caption } else { title };
    Ok(Read { title, body, btns, task })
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
fn invoke_button(dlg: isize, label: &str) -> Result<(), String> {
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
            for i in 0..n {
                let Ok(el) = all.GetElement(i) else { continue };
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                if !plain(&name).eq_ignore_ascii_case(&want) {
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
    let mut body = body.join("\n");
    if body.chars().count() > 1200 {
        body = body.chars().take(1200).collect::<String>() + "…";
    }
    Ok((title, body))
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

pub(crate) fn light_mode() -> bool {
    let (mut d, mut sz) = (1u32, 4u32);
    let ok = unsafe {
        windows::Win32::System::Registry::RegGetValueW(
            windows::Win32::System::Registry::HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            windows::Win32::System::Registry::RRF_RT_REG_DWORD,
            None,
            Some(&mut d as *mut u32 as *mut _),
            Some(&mut sz),
        )
        .is_ok()
    };
    ok && d == 1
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
    let Read { mut title, mut body, btns, task } = match read_box(oh) {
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
                    title = t;
                    body = b;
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
    let scale = unsafe {
        let mon = MonitorFromWindow(oh, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (dx as f32 / 96.0).max(0.5)
    };
    // (p579: most boxes were already made invisible as they appeared)
    let early = EARLY.with(|e| {
        let mut e = e.borrow_mut();
        e.iter().position(|(x, _)| *x == orig).map(|i| e.remove(i).1)
    });
    let Some(orig_ex) = early.or_else(|| hide_box(oh)) else {
        note_skip(orig, "Windows would not let it be hidden (an app running as administrator?)");
        return;
    };
    let (w, h) = (CARD_W + 2.0 * MARGIN, 220.0 + 2.0 * MARGIN);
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
    let mut al = Alert {
        hwnd,
        host,
        res,
        orig,
        orig_ex,
        title,
        body,
        btns,
        icon: app_icon(oh),
        scale,
        w,
        h,
        hot: None,
        down: None,
        tracking: false,
        born: Instant::now(),
        leaving: None,
        shown: false,
        dark: !light_mode(),
        hits: Vec::new(),
        task: task.is_some(),
        pressed: None,
    };
    // where the Windows box was (its middle), kept on its screen
    let centre = ((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
    al.place(centre);
    // (the first drawing measures the words; the window takes the size they need, then shows)
    al.draw(gfx);
    al.place(centre);
    al.draw(gfx);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), T_ANIM, 15, None);
        SetTimer(Some(hwnd), T_WATCH, 250, None);
    }
    al.shown = true;
    ALERTS.with(|a| a.borrow_mut().push(al));
}

impl Alert {
    fn place(&mut self, centre: (i32, i32)) {
        let (pw, ph) = ((self.w * self.scale).ceil() as i32, (self.h * self.scale).ceil() as i32);
        let (mut x, mut y) = (centre.0 - pw / 2, centre.1 - ph / 2);
        unsafe {
            let mon = MonitorFromWindow(HWND(self.orig as _), MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let r = mi.rcWork;
                x = x.clamp(r.left, (r.right - pw).max(r.left));
                y = y.clamp(r.top, (r.bottom - ph).max(r.top));
            }
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, pw, ph, SWP_NOACTIVATE);
        }
        let _ = self.host.resize(pw, ph);
    }

    /// How far it has come in (0 - 1) and gone (1 - 0) together, and whether it still moves.
    fn k(&self) -> (f32, bool) {
        let tin = (self.born.elapsed().as_secs_f32() / IN_S).min(1.0);
        let ein = 1.0 - (1.0 - tin) * (1.0 - tin) * (1.0 - tin);
        match self.leaving {
            Some(at) => {
                let t = (at.elapsed().as_secs_f32() / OUT_S).min(1.0);
                (ein * (1.0 - t * t), t < 1.0)
            }
            None => (ein, tin < 1.0),
        }
    }

    fn draw(&mut self, gfx: &Gfx) {
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(_) => return,
        };
        let (k, _) = self.k();
        let dark = self.dark;
        let ink = if dark { Color::white(0.94) } else { Color::rgba(0.0, 0.0, 0.0, 0.86) };
        let grey = if dark { Color::white(0.60) } else { Color::rgba(0.0, 0.0, 0.0, 0.55) };
        let title_st = TextStyle::new(13.5, ink).semibold().center().wrap().top();
        let body_st = TextStyle::new(11.5, grey).center().wrap().top();
        let inner = CARD_W - 2.0 * PAD;
        let mut need_h;
        let card_hh;
        let mut hits = Vec::new();
        {
            let scale = self.scale;
            let Self { res, title, body, btns, icon, hot, down, w, .. } = &mut *self;
            let mut p = Painter::new(dc, gfx, res, scale, 0.0, 0.0);
            p.clear();
            // the layout, from the top
            let th = p.measure_wrapped(title, &title_st, inner).ceil();
            let bh = if body.is_empty() { 0.0 } else { p.measure_wrapped(body, &body_st, inner).ceil() };
            let stacked = btns.len() > 2;
            let rows = if stacked { btns.len() } else { 1 };
            let bt_h = rows as f32 * BTN_H + (rows as f32 - 1.0) * BTN_GAP;
            let icon_h = if icon.is_some() { ICON + 12.0 } else { 0.0 };
            let card_h = 20.0 + icon_h + th + if bh > 0.0 { 6.0 + bh } else { 0.0 } + 18.0 + bt_h + PAD;
            need_h = card_h + 2.0 * MARGIN;
            card_hh = card_h;
            let card = Rect::new(MARGIN, MARGIN, CARD_W, card_h);
            let (cx, cy) = (*w * 0.5, MARGIN + card_h * 0.5);
            // macOS's alert: in from a touch bigger, fading in
            p.set_local(1.0 + 0.06 * (1.0 - k), cx, cy, 0.0, 0.0);
            p.alpha = k;
            p.shadow(card, CARD_R, if dark { 0.55 } else { 0.30 });
            p.fill_rounded(
                card,
                CARD_R,
                // (see-through enough that the live blur behind it shows, as macOS's frosted alerts; the words still read)
                if dark { Color::rgba(0.12, 0.12, 0.13, 0.56) } else { Color::rgba(0.98, 0.98, 0.99, 0.58) },
            );
            // a breath of light at the top of the glass, and a fine edge
            if let Some(g) = p.path(|b| b.smooth_rounded_rect(card, CARD_R)) {
                p.fill_geometry_vgrad(
                    &g,
                    card.y,
                    card.bottom(),
                    &[
                        (0.0, Color::white(if dark { 0.06 } else { 0.25 })),
                        (0.35, Color::white(0.0)),
                        (1.0, Color::white(0.0)),
                    ],
                );
            }
            // p595: dark, the Control Center's rim (its light would not show on a light card)
            if dark {
                crate::menubar::cc_rim(&p, card, CARD_R);
            } else {
                p.stroke_rounded(card.inset(0.5), CARD_R - 0.5, 1.0, Color::rgba(0.0, 0.0, 0.0, 0.10));
            }
            let mut y = card.y + 20.0;
            if let Some(img) = icon.as_ref() {
                p.image(img, Rect::new(cx - ICON * 0.5, y, ICON, ICON), 0.0, 1.0);
                y += ICON + 12.0;
            }
            p.text(title, Rect::new(card.x + PAD, y, inner, th + 2.0), &title_st);
            y += th;
            if bh > 0.0 {
                y += 6.0;
                p.text(body, Rect::new(card.x + PAD, y, inner, bh + 2.0), &body_st);
                y += bh;
            }
            y += 18.0;
            // the buttons: capsules, the main one blue
            let n = btns.len();
            for (i, b) in btns.iter().enumerate() {
                let r = if stacked {
                    Rect::new(card.x + PAD, y + i as f32 * (BTN_H + BTN_GAP), inner, BTN_H)
                } else {
                    let bw = (inner - BTN_GAP * (n as f32 - 1.0)) / n as f32;
                    Rect::new(card.x + PAD + i as f32 * (bw + BTN_GAP), y, bw, BTN_H)
                };
                let lit = *hot == Some(i);
                let pressed = lit && *down == Some(i);
                let (fill, txt) = if b.primary {
                    let base = Color::rgba(0.0, 0.47, 1.0, 1.0);
                    let f = if pressed {
                        Color::rgba(0.0, 0.38, 0.86, 1.0)
                    } else if lit {
                        Color::rgba(0.12, 0.54, 1.0, 1.0)
                    } else {
                        base
                    };
                    (f, Color::white(1.0))
                } else if dark {
                    (
                        Color::white(if pressed {
                            0.24
                        } else if lit {
                            0.19
                        } else {
                            0.14
                        }),
                        Color::white(0.92),
                    )
                } else {
                    (
                        Color::rgba(
                            0.0,
                            0.0,
                            0.0,
                            if pressed {
                                0.16
                            } else if lit {
                                0.11
                            } else {
                                0.07
                            },
                        ),
                        Color::rgba(0.0, 0.0, 0.0, 0.85),
                    )
                };
                p.fill_rounded(r, BTN_H * 0.5, fill);
                if dark {
                    // p595: the Control Center's rim on every button
                    crate::menubar::cc_rim(&p, r, BTN_H * 0.5);
                } else if b.primary {
                    // (the glass's own light along the top of the blue)
                    p.stroke_rounded(r.inset(0.5), BTN_H * 0.5 - 0.5, 1.0, Color::white(0.18));
                }
                let st = TextStyle::new(13.0, txt).medium().center();
                p.text(&b.label, r, &st);
                hits.push(r);
            }
            p.set_local(1.0, 0.0, 0.0, 0.0, 0.0);
            p.alpha = 1.0;
        }
        let _ = self.host.end_draw();
        need_h = need_h.ceil();
        self.hits = hits;
        // the live blur behind the card (Windows' own, as the menus have), grown and shrunk with the card as it comes and goes
        let sc = self.scale;
        let s = 1.0 + 0.06 * (1.0 - k);
        // (exactly the card drawn above, not the window rounded up to a whole dip)
        let (cw, ch) = (CARD_W * s, card_hh * s);
        let (cx, cy) = (self.w * 0.5, MARGIN + card_hh * 0.5);
        let card_px = Rect::new((cx - cw * 0.5) * sc, (cy - ch * 0.5) * sc, cw * sc, ch * sc);
        self.host.set_backdrop_rounded(card_px, CARD_R * s * sc, k);
        if (need_h - self.h).abs() > 0.5 {
            self.h = need_h;
        }
    }

    fn at(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.hits.iter().position(|r| r.contains(x, y))
    }

    /// Press button `i` in the hidden Windows box (the app gets the same answer as a click there).
    fn press(&mut self, i: usize) {
        let Some(b) = self.btns.get(i) else { return };
        unsafe {
            if self.task {
                // p580: a newer-style box's button is pressed as a screen reader presses it (Windows' accessibility
                // reader, by the button's name), on a thread of its own. Not with the task dialog's own "press this
                // button" message any more: Explorer's rename warning only looks like a task dialog, and in its own
                // box that message means something else (the rename went back after Yes). If the reader cannot, the
                // button itself is clicked. The alert waits to see the box close.
                let (dlg, bh, label, id) = (self.orig, b.hwnd, b.label.clone(), b.id);
                let started = std::thread::Builder::new().name("alert press".into()).spawn(move || {
                    let how = match invoke_button(dlg, &label) {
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
                self.pressed = Some((Instant::now(), i, false));
            } else {
                let _ =
                    PostMessageW(Some(HWND(self.orig as _)), WM_COMMAND, WPARAM(b.id as u16 as usize), LPARAM(b.hwnd));
            }
            SetTimer(Some(self.hwnd), T_ANIM, 15, None);
        }
        self.leaving = Some(Instant::now());
    }

    /// Returns true when the alert is done and its window can go.
    fn message(&mut self, gfx: &Gfx, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, bool) {
        match msg {
            WM_ERASEBKGND => (Some(LRESULT(1)), false),
            WM_PAINT => {
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(self.hwnd), None);
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            // never takes the focus from the Windows box (so the keyboard still answers it)
            WM_MOUSEACTIVATE => (Some(LRESULT(MA_NOACTIVATE as isize)), false),
            WM_TIMER if wp.0 == T_WATCH => {
                // the Windows box went away by itself (the app closed it, or the keyboard answered it)
                let oh = HWND(self.orig as _);
                let alive = unsafe { IsWindow(Some(oh)).as_bool() && IsWindowVisible(oh).as_bool() };
                // p578: a task dialog was pressed: done once it closes; if it has not, its button itself is
                // pressed; if even that does not close it, the Windows box shows again (nobody is left stuck)
                if let Some((t, i, again)) = self.pressed {
                    if !alive {
                        return (Some(LRESULT(0)), !self.k().1);
                    }
                    let ms = t.elapsed().as_millis();
                    // (p580: still open: the button itself is clicked, the same button, never another way)
                    if ms > 700 && !again {
                        if let Some(b) = self.btns.get(i) {
                            unsafe {
                                let _ = PostMessageW(Some(HWND(b.hwnd as _)), BM_CLICK, WPARAM(0), LPARAM(0));
                            }
                        }
                        self.pressed = Some((t, i, true));
                    } else if ms > 1800 {
                        crate::log!(
                            "alerts: a press did not reach the box from {}: it shows again as Windows draws it",
                            exe_name(oh)
                        );
                        return (Some(LRESULT(0)), true);
                    }
                    return (Some(LRESULT(0)), false);
                }
                if !alive && self.leaving.is_none() {
                    self.leaving = Some(Instant::now());
                    unsafe {
                        SetTimer(Some(self.hwnd), T_ANIM, 15, None);
                    }
                }
                (Some(LRESULT(0)), false)
            }
            WM_TIMER if wp.0 == T_ANIM => {
                let (_, moving) = self.k();
                self.draw(gfx);
                if !moving {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_ANIM);
                    }
                    // p578: (a pressed task dialog: the watch says when it is done)
                    if self.leaving.is_some() && self.pressed.is_none() {
                        return (Some(LRESULT(0)), true);
                    }
                }
                (Some(LRESULT(0)), false)
            }
            WM_MOUSEMOVE => {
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
                let h = self.hit(x, y);
                if h != self.hot {
                    self.hot = h;
                    self.draw(gfx);
                }
                (Some(LRESULT(0)), false)
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                if self.hot.take().is_some() {
                    self.draw(gfx);
                }
                (Some(LRESULT(0)), false)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = self.at(lp);
                self.down = self.hit(x, y);
                self.hot = self.down;
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_LBUTTONUP => {
                let (x, y) = self.at(lp);
                let h = self.hit(x, y);
                let d = self.down.take();
                if h.is_some() && h == d && self.leaving.is_none() {
                    self.press(h.unwrap_or(0));
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            _ => (None, false),
        }
    }
}

impl Drop for Alert {
    fn drop(&mut self) {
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
        }
        out
    })
}

/// Every alert goes and its Windows box shows again (the app is closing, or the alerts were turned off).
pub fn close_all() {
    let all: Vec<Alert> = ALERTS.with(|a| a.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default());
    drop(all);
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
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
