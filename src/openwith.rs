//! p580: Windows' box is recognised by its program or its name, whatever its size when it appears, and what was seen
//! is noted in notch.log.
//!
//! p579: an Apple-style "Open with" picker in place of Windows' "How do you want to open this file?" box.
//!
//! When Explorer's "Open with" box (Windows' own OpenWith program) appears, it is hidden at once, and the file it is
//! for is found: the one file selected in the Explorer window (or on the desktop) the box was opened from. The apps
//! that can open that kind of file are asked of Windows (the recommended ones first, then the others), and a card
//! drawn as macOS draws its "Open With" chooser takes the box's place: the file's picture, "Choose an app to open
//! ...", the list of apps with their icons (the first one picked), and Other..., Cancel and Open. Open (or a double
//! click) opens the file in the picked app through Windows, Cancel closes the Windows box, and Other... brings the
//! Windows box back as it was (for "always use this app", which only Windows' own box may set).
//!
//! If the file cannot be told for sure (several files selected, the box opened by another app, a box naming another
//! kind of file than the one selected), the Windows box simply shows again. Finding the file and the apps runs on a
//! thread of its own, only when such a box opens; nothing runs at all otherwise.

use std::cell::RefCell;
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{Interface, HSTRING, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::gfx::{Gfx, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::util::{Color, Rect};

const T_ANIM: usize = 1;
const T_WATCH: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// The card (dips): its width, the room round it for its shadow, its corners, its inner edge.
const CARD_W: f32 = 340.0;
const MARGIN: f32 = 28.0;
const CARD_R: f32 = 24.0;
const PAD: f32 = 18.0;
const FILE_ICON: f32 = 48.0;
/// The list: a row's height, how many rows show at once, an app icon's size.
const ROW_H: f32 = 32.0;
const ROWS_SHOWN: usize = 7;
const APP_ICON: f32 = 22.0;
const BTN_H: f32 = 30.0;
const BTN_GAP: f32 = 8.0;
const IN_S: f32 = 0.22;
const OUT_S: f32 = 0.14;
/// At most this many apps are listed.
const MAX_APPS: usize = 40;

/// One app that can open the file: Windows' name for it (to open with it), its display name, recommended, its icon.
struct App {
    id: String,
    name: String,
    rec: bool,
    icon: Option<ImageData>,
}

/// What the finder found for a box: the file, its kind (".png"), the apps; or why it cannot stand in.
type Found = Result<(String, String, Vec<App>, Option<ImageData>), String>;

/// Where the box was opened from (worked out the moment it appears).
#[derive(Clone, Copy)]
enum From {
    Explorer(isize),
    Desktop,
    Other,
}

/// Answers of the finder thread, waiting for the app.
static FOUND: Mutex<Vec<(isize, Found)>> = Mutex::new(Vec::new());
/// Windows boxes hidden by this (shown again if the app goes down).
static HIDDEN: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// A row of the list: a heading, or an app (its place in `apps`).
#[derive(Clone, Copy, PartialEq)]
enum Row {
    Head(bool),
    App(usize),
}

struct Picker {
    hwnd: HWND,
    host: Host,
    res: Res,
    /// the Windows box this stands for
    orig: isize,
    file: String,
    ext: String,
    apps: Vec<App>,
    rows: Vec<Row>,
    file_icon: Option<ImageData>,
    scale: f32,
    w: f32,
    h: f32,
    /// the app picked (its place in `apps`)
    sel: usize,
    /// how far the list is scrolled (dips)
    scroll: f32,
    hot: Option<Hit>,
    down: Option<Hit>,
    tracking: bool,
    born: Instant,
    leaving: Option<Instant>,
    dark: bool,
    hits: Vec<(Rect, Hit)>,
    list_r: Rect,
    /// the last click on a row (for a double click)
    last_click: Option<(Instant, usize)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    App(usize),
    Other,
    Cancel,
    Open,
}

thread_local! {
    static PICKERS: RefCell<Vec<Picker>> = const { RefCell::new(Vec::new()) };
    /// boxes already looked at (each is looked at once; one shown again for Other... is left alone)
    static SEEN: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// boxes waiting for the finder, and since when
    static WAITING: RefCell<Vec<(isize, Instant)>> = const { RefCell::new(Vec::new()) };
    /// the programs' names (by process id; the last few asked)
    static PIDS: RefCell<Vec<(u32, String)>> = const { RefCell::new(Vec::new()) };
    /// p580: kinds of window already noted in the log
    static NOTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Whether window `h` is the top window of Windows' "Open with" box: a window of Windows' OpenWith program, or one
/// called "Open With" or titled like that box (p580: whatever its size when it appears, as long as it is not
/// minimised: OpenWith first makes a minimised stand-in window). A program's name is asked once.
pub fn is_open_with(h: HWND) -> bool {
    unsafe {
        if GetAncestor(h, GA_ROOT) != h || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return false;
        }
        let class = {
            let mut buf = [0u16; 96];
            let n = GetClassNameW(h, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        };
        // (menus, tooltips and the stand-in window are never the box)
        if class.starts_with("#3276") || class.contains("Dummy") || class.contains("tooltips") {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let exe = match PIDS.with(|p| p.borrow().iter().find(|(x, _)| *x == pid).map(|(_, e)| e.clone())) {
            Some(e) => e,
            None => {
                let e = crate::alerts::exe_name(h).to_lowercase();
                PIDS.with(|p| {
                    let mut p = p.borrow_mut();
                    if p.len() >= 12 {
                        p.remove(0);
                    }
                    p.push((pid, e.clone()));
                });
                e
            }
        };
        let title = {
            let n = GetWindowTextLengthW(h).max(0) as usize;
            let mut buf = vec![0u16; n + 1];
            let got = GetWindowTextW(h, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..got])
        };
        let t = title.to_lowercase();
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let (w, hh) = (r.right - r.left, r.bottom - r.top);
        let opener = exe == "openwith.exe";
        let named = class.eq_ignore_ascii_case("Open With")
            || t.starts_with("open with")
            || t.contains("how do you want to open")
            || t.contains("select an app to open")
            || t.contains("choose an app to open");
        // p580: notes for notch.log, so a box that still slips past can be put right: each kind of window from the
        // programs that can show the box is noted once (at most 25 in a run)
        let watch =
            opener || named || exe == "applicationframehost.exe" || (exe == "explorer.exe" && w >= 200 && hh >= 120);
        if watch {
            let key = format!("{exe}|{class}|{}", opener || named);
            let first = NOTED.with(|n| {
                let mut n = n.borrow_mut();
                if n.len() >= 25 || n.contains(&key) {
                    return false;
                }
                n.push(key);
                true
            });
            if first {
                crate::log!(
                    "open with: a window appeared from {exe}: kind '{class}', title '{title}', {w} x {hh}{}",
                    if opener || named { " (taken for the Open with box)" } else { "" }
                );
            }
        }
        (opener || named) && w >= 120 && hh >= 80
    }
}

/// Windows' "Open with" box `h` appeared: it is hidden now, and the file and the apps are looked for.
pub fn seen(h: HWND) {
    let k = h.0 as isize;
    let first = SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if s.contains(&k) {
            return false;
        }
        s.retain(|x| unsafe { IsWindow(Some(HWND(*x as _))) }.as_bool());
        s.push(k);
        true
    });
    if !first {
        return;
    }
    let from = opened_from(h);
    crate::log!(
        "open with: Windows' Open with box appeared (opened from {}): it is hidden while the file and its apps are found",
        match from {
            From::Explorer(_) => "an Explorer window",
            From::Desktop => "the desktop",
            From::Other => "another app",
        }
    );
    unsafe {
        let _ = ShowWindowAsync(h, SW_HIDE);
    }
    HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).push(k);
    WAITING.with(|w| w.borrow_mut().push((k, Instant::now())));
    let started = std::thread::Builder::new().name("open with finder".into()).spawn(move || {
        let out = find(k, from);
        FOUND.lock().unwrap_or_else(|p| p.into_inner()).push((k, out));
    });
    if started.is_err() {
        show_again(k);
        WAITING.with(|w| w.borrow_mut().retain(|(x, _)| *x != k));
        return;
    }
    unsafe {
        SetTimer(None, 0, 30, Some(poll));
    }
}

/// The finder's answers: each box's picker opens (through the app, which has the drawing tools).
unsafe extern "system" fn poll(_h: HWND, _m: u32, id: usize, _t: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let ready: Vec<isize> = FOUND.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|(h, _)| *h).collect();
    for h in ready {
        if crate::window::with_app(|a| a.alert_open(h)).is_some() {
            WAITING.with(|w| w.borrow_mut().retain(|(x, _)| *x != h));
        }
    }
    // (a finder that takes too long: the Windows box shows again, and its answer is not waited for)
    let late: Vec<isize> = WAITING.with(|w| {
        let mut w = w.borrow_mut();
        let late = w.iter().filter(|(_, t)| t.elapsed().as_secs_f32() > 4.0).map(|(h, _)| *h).collect();
        w.retain(|(_, t)| t.elapsed().as_secs_f32() <= 4.0);
        late
    });
    for h in late {
        crate::log!("open with: the file or its apps took too long to find: Windows' box shows again");
        FOUND.lock().unwrap_or_else(|p| p.into_inner()).retain(|(x, _)| *x != h);
        show_again(h);
    }
    if WAITING.with(|w| !w.borrow().is_empty()) {
        unsafe {
            SetTimer(None, 0, 30, Some(poll));
        }
    }
}

/// Whether box `h` has an answer from the finder waiting (the app then calls `open`).
pub fn wants(h: isize) -> bool {
    FOUND.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|(x, _)| *x == h)
}

/// The Windows box `h` shows again as it was (and is left alone from now on).
fn show_again(h: isize) {
    HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).retain(|x| *x != h);
    let hw = HWND(h as _);
    unsafe {
        if IsWindow(Some(hw)).as_bool() {
            let _ = ShowWindowAsync(hw, SW_SHOW);
            let _ = SetForegroundWindow(hw);
        }
    }
}

/// Every Windows box this hid shows again (the app is going down).
pub fn show_hidden() {
    let all: Vec<isize> = std::mem::take(&mut *HIDDEN.lock().unwrap_or_else(|p| p.into_inner()));
    for h in all {
        unsafe {
            let hw = HWND(h as _);
            if IsWindow(Some(hw)).as_bool() {
                let _ = ShowWindowAsync(hw, SW_SHOW);
            }
        }
    }
}

/// Where the box was opened from: the window under it (Explorer, the desktop, or another app).
fn opened_from(ow: HWND) -> From {
    let class = |h: HWND| {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    };
    let kind = |h: HWND| match class(h).as_str() {
        "CabinetWClass" | "ExploreWClass" => Some(From::Explorer(h.0 as isize)),
        "Progman" | "WorkerW" => Some(From::Desktop),
        _ => None,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if let Some(f) = kind(GetAncestor(fg, GA_ROOT)) {
            return f;
        }
        let mut opid = 0u32;
        GetWindowThreadProcessId(ow, Some(&mut opid));
        let me = windows::Win32::System::Threading::GetCurrentProcessId();
        // (else the first ordinary window under it, from the top)
        let mut h = GetTopWindow(None).unwrap_or_default();
        for _ in 0..400 {
            if h.is_invalid() {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let skip = !IsWindowVisible(h).as_bool()
                || pid == opid
                || pid == me
                || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize != 0
                || r.right - r.left < 50
                || r.bottom - r.top < 50
                || cloaked(h);
            if !skip {
                return kind(h).unwrap_or(From::Other);
            }
            h = GetWindow(h, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    From::Other
}

fn cloaked(h: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    let mut c = 0u32;
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut u32 as _, 4) }.is_ok() && c != 0
}

/// A shell string (freed after it is read).
fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let s = p.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// On the finder's own thread: the file the box is for, its kind and the apps that can open it.
fn find(ow: isize, from: From) -> Found {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    unsafe {
        let inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let out = (|| {
            let file = match from {
                From::Other => return Err("it was opened by another app, not Explorer".to_string()),
                _ => selected_file(from)?,
            };
            let ext = std::path::Path::new(&file)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .ok_or_else(|| "the selected file has no kind (no ending)".to_string())?;
            // (the box's own words name the kind of file it is for on Windows 11: it must be the selected one's)
            let named = box_kinds(ow);
            if !named.is_empty() && !named.iter().any(|k| *k == ext) {
                return Err(format!("the box is for a {} file, the selected file is a {ext}", named.join("/")));
            }
            let apps = apps_for(&ext)?;
            if apps.is_empty() {
                return Err(format!("Windows knows no app for {ext} files"));
            }
            let icon = crate::sys::dragdrop::thumbnail(&file, 128);
            Ok((file, ext, apps, icon))
        })();
        if inited {
            CoUninitialize();
        }
        out
    }
}

/// The one file selected in the Explorer window (or on the desktop) the box was opened from.
fn selected_file(from: From) -> Result<String, String> {
    use windows::Win32::System::Com::{CoCreateInstance, IDispatch, IServiceProvider, CLSCTX_ALL};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        IFolderView, IShellBrowser, IShellItemArray, IShellWindows, SID_STopLevelBrowser, ShellWindows,
        SIGDN_FILESYSPATH, SVGIO_SELECTION, SWC_DESKTOP, SWFO_NEEDDISPATCH,
    };
    let e = |what: &str, x: windows::core::Error| format!("could not {what} ({:#x})", x.code().0);
    unsafe {
        let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).map_err(|x| e("ask Explorer", x))?;
        let browser_of = |d: &IDispatch| -> Option<IShellBrowser> {
            let sp: IServiceProvider = d.cast().ok()?;
            sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser).ok()
        };
        let browser = match from {
            From::Desktop => {
                let mut hw = 0i32;
                let d = sw
                    .FindWindowSW(&VARIANT::from(0i32), &VARIANT::default(), SWC_DESKTOP, &mut hw, SWFO_NEEDDISPATCH)
                    .map_err(|x| e("find the desktop", x))?;
                browser_of(&d).ok_or("the desktop did not answer")?
            }
            From::Explorer(cab) => {
                // (with tabs, every tab is a window of its own: the shown tab is the first one in the window)
                let tab = FindWindowExW(Some(HWND(cab as _)), None, windows::core::w!("ShellTabWindowClass"), None)
                    .unwrap_or_default();
                let n = sw.Count().unwrap_or(0);
                let (mut exact, mut same) = (None, Vec::new());
                for i in 0..n {
                    let Ok(d) = sw.Item(&VARIANT::from(i)) else { continue };
                    let Some(b) = browser_of(&d) else { continue };
                    let Ok(w) = b.GetWindow() else { continue };
                    if w.0 as isize == cab || (!tab.is_invalid() && w == tab) {
                        exact = Some(b);
                        break;
                    }
                    if GetAncestor(w, GA_ROOT).0 as isize == cab {
                        same.push(b);
                    }
                }
                match exact {
                    Some(b) => b,
                    None if same.len() == 1 => same.remove(0),
                    None => return Err("the Explorer window it came from could not be told".into()),
                }
            }
            From::Other => return Err("not opened from Explorer".into()),
        };
        let view = browser.QueryActiveShellView().map_err(|x| e("see the folder", x))?;
        let fv: IFolderView = view.cast().map_err(|x| e("see the folder", x))?;
        let sel: IShellItemArray = fv.Items(SVGIO_SELECTION).map_err(|x| e("see what is selected", x))?;
        let n = sel.GetCount().unwrap_or(0);
        if n != 1 {
            return Err(format!("{n} things are selected, not one file"));
        }
        let item = sel.GetItemAt(0).map_err(|x| e("see what is selected", x))?;
        let path = take(item.GetDisplayName(SIGDN_FILESYSPATH).map_err(|x| e("find the file on disk", x))?);
        if path.is_empty() || std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(true) {
            return Err("the selected thing is not a file on disk".into());
        }
        Ok(path)
    }
}

/// The kinds of file (".png") the box's own words name, read with Windows' accessibility reader.
fn box_kinds(ow: isize) -> Vec<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Accessibility::{
        AutomationElementMode_None, CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_NamePropertyId,
    };
    let mut out: Vec<String> = Vec::new();
    unsafe {
        let Ok(ua) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) else {
            return out;
        };
        let Ok(root) = ua.ElementFromHandle(HWND(ow as _)) else { return out };
        let Ok(req) = ua.CreateCacheRequest() else { return out };
        let _ = req.AddProperty(UIA_NamePropertyId);
        let _ = req.SetAutomationElementMode(AutomationElementMode_None);
        let Ok(cond) = ua.CreateTrueCondition() else { return out };
        let Ok(all) = root.FindAllBuildCache(TreeScope_Descendants, &cond, &req) else { return out };
        let n = all.Length().unwrap_or(0).min(300);
        for i in 0..n {
            let Ok(el) = all.GetElement(i) else { continue };
            let name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
            // (only a sentence: an app's name such as "Paint.NET" is not a kind of file)
            if name.split_whitespace().count() < 3 {
                continue;
            }
            for word in name.split_whitespace() {
                let w = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '.');
                if let Some(rest) = w.strip_prefix('.') {
                    if !rest.is_empty() && rest.len() <= 12 && rest.chars().all(|c| c.is_ascii_alphanumeric()) {
                        let k = format!(".{}", rest.to_lowercase());
                        if !out.contains(&k) {
                            out.push(k);
                        }
                    }
                }
            }
        }
    }
    out
}

/// The apps Windows offers for kind `ext`: the recommended ones first (as Windows orders them), then the others
/// by name.
fn apps_for(ext: &str) -> Result<Vec<App>, String> {
    use windows::Win32::UI::Shell::{IAssocHandler, SHAssocEnumHandlers, ASSOC_FILTER_NONE};
    let mut apps: Vec<App> = Vec::new();
    unsafe {
        let en = SHAssocEnumHandlers(&HSTRING::from(ext), ASSOC_FILTER_NONE)
            .map_err(|x| format!("Windows would not list the apps ({:#x})", x.code().0))?;
        loop {
            let mut one: [Option<IAssocHandler>; 1] = [None];
            let mut got = 0u32;
            if en.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(h) = one[0].take() else { break };
            let id = h.GetName().map(take).unwrap_or_default();
            if id.is_empty() || apps.iter().any(|a| a.id.eq_ignore_ascii_case(&id)) {
                continue;
            }
            let name = h.GetUIName().map(take).unwrap_or_default();
            let name = if name.is_empty() {
                std::path::Path::new(&id).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(id.clone())
            } else {
                name
            };
            let rec = h.IsRecommended().0 == 0;
            apps.push(App { id, name, rec, icon: None });
            if apps.len() >= MAX_APPS {
                break;
            }
        }
    }
    // (recommended first, as Windows put them; the others by name)
    let (mut rec, mut rest): (Vec<App>, Vec<App>) = apps.into_iter().partition(|a| a.rec);
    rest.sort_by_key(|a| a.name.to_lowercase());
    rec.extend(rest);
    for a in rec.iter_mut() {
        let path = if a.id.contains('\\') || a.id.contains('/') {
            a.id.clone()
        } else if a.id.contains('!') {
            format!(r"shell:AppsFolder\{}", a.id)
        } else {
            String::new()
        };
        if !path.is_empty() {
            a.icon = crate::dock::icon_for_path(&path, &a.name);
        }
    }
    Ok(rec)
}

/// Open `file` with the app Windows calls `id` (on a thread of its own; Windows starts the app).
fn launch(file: String, ext: String, id: String) {
    let _ = std::thread::Builder::new().name("open with".into()).spawn(move || {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{
            BHID_DataObject, IAssocHandler, IShellItem, SHAssocEnumHandlers, SHCreateItemFromParsingName,
            ASSOC_FILTER_NONE,
        };
        unsafe {
            let inited = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let r = (|| -> windows::core::Result<()> {
                let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file.as_str()), None)?;
                let data: IDataObject = item.BindToHandler(None, &BHID_DataObject)?;
                let en = SHAssocEnumHandlers(&HSTRING::from(ext.as_str()), ASSOC_FILTER_NONE)?;
                loop {
                    let mut one: [Option<IAssocHandler>; 1] = [None];
                    let mut got = 0u32;
                    if en.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
                        break;
                    }
                    let Some(h) = one[0].take() else { break };
                    if h.GetName().map(take).unwrap_or_default().eq_ignore_ascii_case(&id) {
                        return h.Invoke(&data);
                    }
                }
                Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
            })();
            if let Err(x) = r {
                crate::log!("open with: Windows could not open the file with the app picked ({:#x})", x.code().0);
            }
            if inited {
                CoUninitialize();
            }
        }
    });
}

/// The finder's answer for box `orig` is in: its picker opens (or the Windows box shows again). Called by the app.
pub fn open(gfx: &Gfx, comp: Compositor, orig: isize) {
    let got = {
        let mut f = FOUND.lock().unwrap_or_else(|p| p.into_inner());
        f.iter().position(|(h, _)| *h == orig).map(|i| f.remove(i).1)
    };
    let Some(got) = got else { return };
    let oh = HWND(orig as _);
    if !unsafe { IsWindow(Some(oh)) }.as_bool() {
        HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).retain(|x| *x != orig);
        return;
    }
    let (file, ext, apps, file_icon) = match got {
        Ok(v) => v,
        Err(why) => {
            crate::log!("open with: left Windows' box as it is: {why}");
            show_again(orig);
            return;
        }
    };
    let scale = unsafe {
        let mon = MonitorFromWindow(oh, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (dx as f32 / 96.0).max(0.5)
    };
    let (w, h) = (CARD_W + 2.0 * MARGIN, 420.0 + 2.0 * MARGIN);
    let made = crate::alerts::create_window().and_then(|hwnd| {
        let host = Host::new_shared(hwnd, gfx, (w * scale).ceil() as i32, (h * scale).ceil() as i32, comp)?;
        let res = Res::new(gfx)?;
        Ok((hwnd, host, res))
    });
    let Ok((hwnd, host, res)) = made else {
        crate::log!("open with: the picker's own window could not be made");
        show_again(orig);
        return;
    };
    // (it takes the keyboard: arrows, Enter and Esc)
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
    }
    let mut rows = Vec::new();
    let n_rec = apps.iter().filter(|a| a.rec).count();
    if n_rec > 0 && n_rec < apps.len() {
        rows.push(Row::Head(true));
    }
    for i in 0..n_rec {
        rows.push(Row::App(i));
    }
    if n_rec > 0 && n_rec < apps.len() {
        rows.push(Row::Head(false));
    }
    for i in n_rec..apps.len() {
        rows.push(Row::App(i));
    }
    crate::log!("open with: a macOS picker stands in for Windows' box ({} apps for {ext} files)", apps.len());
    let mut pk = Picker {
        hwnd,
        host,
        res,
        orig,
        file,
        ext,
        apps,
        rows,
        file_icon,
        scale,
        w,
        h,
        sel: 0,
        scroll: 0.0,
        hot: None,
        down: None,
        tracking: false,
        born: Instant::now(),
        leaving: None,
        dark: !crate::alerts::light_mode(),
        hits: Vec::new(),
        list_r: Rect::default(),
        last_click: None,
    };
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(oh, &mut wr);
    }
    let centre = ((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
    pk.draw(gfx);
    pk.place(centre);
    pk.draw(gfx);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        SetTimer(Some(hwnd), T_ANIM, 15, None);
        SetTimer(Some(hwnd), T_WATCH, 250, None);
    }
    PICKERS.with(|p| p.borrow_mut().push(pk));
}

impl Picker {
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

    /// How tall the list's whole content is, and how far it can scroll.
    fn list_room(&self) -> (f32, f32) {
        let content = self.rows.len() as f32 * ROW_H;
        let shown = self.rows.len().min(ROWS_SHOWN) as f32 * ROW_H;
        (shown, (content - shown).max(0.0))
    }

    fn draw(&mut self, gfx: &Gfx) {
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(_) => return,
        };
        let (k, _) = self.k();
        let dark = self.dark;
        let ink = if dark { Color::white(0.94) } else { Color::rgba(0.0, 0.0, 0.0, 0.86) };
        let grey = if dark { Color::white(0.55) } else { Color::rgba(0.0, 0.0, 0.0, 0.50) };
        let inner = CARD_W - 2.0 * PAD;
        let (list_h, max_scroll) = self.list_room();
        self.scroll = self.scroll.clamp(0.0, max_scroll);
        let name =
            std::path::Path::new(&self.file).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let title = format!("Choose an app to open the document \u{201C}{name}\u{201D}.");
        let title_st = TextStyle::new(13.0, ink).semibold().center().wrap().top();
        let mut hits = Vec::new();
        let card_h;
        let list_r;
        {
            let scale = self.scale;
            let Self { res, apps, rows, file_icon, hot, down, sel, scroll, w, .. } = &mut *self;
            let mut p = Painter::new(dc, gfx, res, scale, 0.0, 0.0);
            p.clear();
            let th = p.measure_wrapped(&title, &title_st, inner).ceil();
            let icon_h = if file_icon.is_some() { FILE_ICON + 10.0 } else { 0.0 };
            card_h = 20.0 + icon_h + th + 14.0 + list_h + 8.0 + 18.0 + BTN_H + PAD;
            let card = Rect::new(MARGIN, MARGIN, CARD_W, card_h);
            let (cx, cy) = (*w * 0.5, MARGIN + card_h * 0.5);
            p.set_local(1.0 + 0.06 * (1.0 - k), cx, cy, 0.0, 0.0);
            p.alpha = k;
            p.shadow(card, CARD_R, if dark { 0.55 } else { 0.30 });
            p.fill_rounded(
                card,
                CARD_R,
                if dark { Color::rgba(0.12, 0.12, 0.13, 0.56) } else { Color::rgba(0.98, 0.98, 0.99, 0.58) },
            );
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
            if let Some(img) = file_icon.as_ref() {
                p.image(img, Rect::new(cx - FILE_ICON * 0.5, y, FILE_ICON, FILE_ICON), 6.0, 1.0);
                y += FILE_ICON + 10.0;
            }
            p.text(&title, Rect::new(card.x + PAD, y, inner, th + 2.0), &title_st);
            y += th + 14.0;
            // the list: an inset well, the picked app blue as macOS picks
            list_r = Rect::new(card.x + PAD, y, inner, list_h + 8.0);
            p.fill_rounded(list_r, 10.0, if dark { Color::white(0.06) } else { Color::rgba(0.0, 0.0, 0.0, 0.045) });
            if dark {
                crate::menubar::cc_rim(&p, list_r, 10.0);
            } else {
                p.stroke_rounded(list_r.inset(0.5), 9.5, 1.0, Color::rgba(0.0, 0.0, 0.0, 0.06));
            }
            let rows_box = Rect::new(list_r.x + 4.0, list_r.y + 4.0, list_r.w - 8.0, list_h);
            p.push_clip(rows_box);
            for (i, row) in rows.iter().enumerate() {
                let ry = rows_box.y + i as f32 * ROW_H - *scroll;
                if ry + ROW_H < rows_box.y || ry > rows_box.bottom() {
                    continue;
                }
                let r = Rect::new(rows_box.x, ry, rows_box.w, ROW_H);
                match *row {
                    Row::Head(rec) => {
                        let st = TextStyle::new(11.0, grey).semibold();
                        let label = if rec { "Recommended Applications" } else { "Other Applications" };
                        p.text(label, Rect::new(r.x + 8.0, r.y + 8.0, r.w - 16.0, r.h - 8.0), &st);
                    }
                    Row::App(ai) => {
                        let a = &apps[ai];
                        let picked = ai == *sel;
                        let lit = *hot == Some(Hit::App(ai));
                        if picked {
                            let blue = if *down == Some(Hit::App(ai)) {
                                Color::rgba(0.0, 0.40, 0.90, 1.0)
                            } else {
                                Color::rgba(0.0, 0.47, 1.0, 1.0)
                            };
                            p.fill_rounded(r.inset(1.0), 7.0, blue);
                        } else if lit {
                            p.fill_rounded(
                                r.inset(1.0),
                                7.0,
                                if dark { Color::white(0.08) } else { Color::rgba(0.0, 0.0, 0.0, 0.05) },
                            );
                        }
                        let iy = r.y + (ROW_H - APP_ICON) * 0.5;
                        match a.icon.as_ref() {
                            Some(img) => p.image(img, Rect::new(r.x + 8.0, iy, APP_ICON, APP_ICON), 0.0, 1.0),
                            None => p.fill_rounded(
                                Rect::new(r.x + 8.0, iy, APP_ICON, APP_ICON),
                                5.5,
                                if dark { Color::white(0.18) } else { Color::rgba(0.0, 0.0, 0.0, 0.12) },
                            ),
                        }
                        let tc = if picked { Color::white(1.0) } else { ink };
                        let st = TextStyle::new(13.0, tc);
                        let tx = r.x + 8.0 + APP_ICON + 9.0;
                        let tr = Rect::new(tx, r.y, r.right() - tx - 8.0, r.h);
                        p.push_clip(tr);
                        p.text(&a.name, tr, &st);
                        p.pop_clip();
                        if ry >= rows_box.y - ROW_H * 0.5 && ry + ROW_H <= rows_box.bottom() + ROW_H * 0.5 {
                            hits.push((r, Hit::App(ai)));
                        }
                    }
                }
            }
            p.pop_clip();
            // (a thin scroll bar while there is more than fits)
            if max_scroll > 0.5 {
                let total = list_h + max_scroll;
                let bh = (list_h * list_h / total).max(24.0);
                let by = rows_box.y + (list_h - bh) * (*scroll / max_scroll);
                p.fill_rounded(
                    Rect::new(list_r.right() - 7.0, by, 3.5, bh),
                    1.75,
                    if dark { Color::white(0.28) } else { Color::rgba(0.0, 0.0, 0.0, 0.25) },
                );
            }
            y = list_r.bottom() + 18.0;
            // the buttons: Other... on the left, Cancel and Open (blue) on the right, as macOS lays them out
            let bw = 86.0;
            let btns = [
                (Rect::new(card.x + PAD, y, bw, BTN_H), Hit::Other, "Other\u{2026}", false),
                (Rect::new(card.right() - PAD - 2.0 * bw - BTN_GAP, y, bw, BTN_H), Hit::Cancel, "Cancel", false),
                (Rect::new(card.right() - PAD - bw, y, bw, BTN_H), Hit::Open, "Open", true),
            ];
            for (r, hit, label, primary) in btns {
                let lit = *hot == Some(hit);
                let pressed = lit && *down == Some(hit);
                let (fill, txt) = if primary {
                    let f = if pressed {
                        Color::rgba(0.0, 0.38, 0.86, 1.0)
                    } else if lit {
                        Color::rgba(0.12, 0.54, 1.0, 1.0)
                    } else {
                        Color::rgba(0.0, 0.47, 1.0, 1.0)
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
                } else if primary {
                    p.stroke_rounded(r.inset(0.5), BTN_H * 0.5 - 0.5, 1.0, Color::white(0.18));
                }
                p.text(label, r, &TextStyle::new(13.0, txt).medium().center());
                hits.push((r, hit));
            }
            p.set_local(1.0, 0.0, 0.0, 0.0, 0.0);
            p.alpha = 1.0;
        }
        let _ = self.host.end_draw();
        self.hits = hits;
        self.list_r = list_r;
        let sc = self.scale;
        let s = 1.0 + 0.06 * (1.0 - k);
        let (cw, ch) = (CARD_W * s, card_h * s);
        let (cx, cy) = (self.w * 0.5, MARGIN + card_h * 0.5);
        let card_px = Rect::new((cx - cw * 0.5) * sc, (cy - ch * 0.5) * sc, cw * sc, ch * sc);
        self.host.set_backdrop_rounded(card_px, CARD_R * s * sc, k);
        let need_h = (card_h + 2.0 * MARGIN).ceil();
        if (need_h - self.h).abs() > 0.5 {
            self.h = need_h;
        }
    }

    fn at(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    /// Keep the picked app in view.
    fn reveal(&mut self) {
        let Some(i) = self.rows.iter().position(|r| *r == Row::App(self.sel)) else { return };
        let (shown, max) = self.list_room();
        let top = i as f32 * ROW_H;
        // (a heading just above the first app shows with it)
        let top = if i == 1 { 0.0 } else { top };
        if top < self.scroll {
            self.scroll = top;
        } else if (i + 1) as f32 * ROW_H > self.scroll + shown {
            self.scroll = (i + 1) as f32 * ROW_H - shown;
        }
        self.scroll = self.scroll.clamp(0.0, max);
    }

    /// The answer: open with the picked app, cancel, or bring Windows' own box back.
    fn answer(&mut self, hit: Hit) {
        if self.leaving.is_some() {
            return;
        }
        let oh = HWND(self.orig as _);
        match hit {
            Hit::Open | Hit::App(_) => {
                if let Some(a) = self.apps.get(self.sel) {
                    crate::log!("open with: opening a {} file with {}", self.ext, a.name);
                    launch(self.file.clone(), self.ext.clone(), a.id.clone());
                }
                HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).retain(|x| *x != self.orig);
                unsafe {
                    let _ = PostMessageW(Some(oh), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            Hit::Cancel => {
                HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).retain(|x| *x != self.orig);
                unsafe {
                    let _ = PostMessageW(Some(oh), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            Hit::Other => show_again(self.orig),
        }
        self.leaving = Some(Instant::now());
        unsafe {
            SetTimer(Some(self.hwnd), T_ANIM, 15, None);
        }
    }

    /// Returns true when the picker is done and its window can go.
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
            WM_TIMER if wp.0 == T_WATCH => {
                // (the Windows box went away by itself: the picker goes too)
                let alive = unsafe { IsWindow(Some(HWND(self.orig as _))) }.as_bool();
                if !alive && self.leaving.is_none() {
                    HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).retain(|x| *x != self.orig);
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
                    if self.leaving.is_some() {
                        return (Some(LRESULT(0)), true);
                    }
                }
                (Some(LRESULT(0)), false)
            }
            WM_KEYDOWN => {
                let n = self.apps.len();
                match wp.0 as u16 {
                    k if k == VK_DOWN.0 && n > 0 => {
                        self.sel = (self.sel + 1).min(n - 1);
                        self.reveal();
                        self.draw(gfx);
                    }
                    k if k == VK_UP.0 => {
                        self.sel = self.sel.saturating_sub(1);
                        self.reveal();
                        self.draw(gfx);
                    }
                    k if k == VK_RETURN.0 => self.answer(Hit::Open),
                    k if k == VK_ESCAPE.0 => self.answer(Hit::Cancel),
                    _ => {}
                }
                (Some(LRESULT(0)), false)
            }
            WM_MOUSEWHEEL => {
                let d = (wp.0 >> 16) as u16 as i16 as f32;
                self.scroll -= d / 120.0 * ROW_H * 2.0;
                let (_, max) = self.list_room();
                self.scroll = self.scroll.clamp(0.0, max);
                self.draw(gfx);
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
                if let Some(Hit::App(i)) = self.down {
                    self.sel = i;
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            WM_LBUTTONUP => {
                let (x, y) = self.at(lp);
                let h = self.hit(x, y);
                let d = self.down.take();
                match (h, d) {
                    (Some(Hit::App(i)), Some(Hit::App(j))) if i == j => {
                        // (a second click on the same app soon after: open with it)
                        let dbl = unsafe { GetDoubleClickTime() } as u128;
                        let again = self.last_click.is_some_and(|(t, k)| k == i && t.elapsed().as_millis() <= dbl);
                        if again {
                            self.answer(Hit::App(i));
                        } else {
                            self.last_click = Some((Instant::now(), i));
                        }
                    }
                    (Some(a), Some(b)) if a == b => self.answer(a),
                    _ => {}
                }
                self.draw(gfx);
                (Some(LRESULT(0)), false)
            }
            _ => (None, false),
        }
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        // (the Windows box, if it is still there and was not answered, shows again)
        if HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).contains(&self.orig) {
            show_again(self.orig);
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// A message for a picker's window (outer None: not a picker's).
pub fn handle(gfx: &Gfx, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Option<LRESULT>> {
    PICKERS.with(|p| {
        let mut list = p.try_borrow_mut().ok()?;
        let i = list.iter().position(|pk| pk.hwnd == hwnd)?;
        let (out, done) = list[i].message(gfx, msg, wp, lp);
        if done {
            let pk = list.remove(i);
            drop(list);
            drop(pk);
        }
        Some(out)
    })
}

/// Every picker goes and its Windows box shows again (the app is closing, or the alerts were turned off).
pub fn close_all() {
    let all: Vec<Picker> =
        PICKERS.with(|p| p.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default());
    drop(all);
    show_hidden();
}

/// After Windows lost the graphics device: each picker draws with the new one.
pub fn recover(gfx: &Gfx) {
    PICKERS.with(|p| {
        if let Ok(mut list) = p.try_borrow_mut() {
            for pk in list.iter_mut() {
                let _ = pk.host.set_rendering_device(gfx);
                if let Ok(r) = Res::new(gfx) {
                    pk.res = r;
                }
                pk.draw(gfx);
            }
        }
    });
}
