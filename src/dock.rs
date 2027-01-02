//! The dock: a glass bar at the bottom of the screen with your pinned apps and the apps that are
//! open right now. Icons grow under the pointer; a click launches or brings the app forward.
//!
//! Icons: a .png in `%APPDATA%\DynamicNotch\dock-icons\` named after the item (`Chrome.png`) or
//! after its exe (`chrome.png`) replaces the app's own icon. Items are set in `[dock] items`.
//!
//! Cost: nothing runs while the pointer is away except one light scan of the open windows every
//! few seconds; frames are drawn only while the icons are moving.

use std::collections::HashMap;
use std::mem::size_of;
use std::path::{Path, PathBuf};

use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::time::Instant;
use windows::core::{w, Interface, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CLOAKED, DWMWA_EXCLUDED_FROM_PEEK,
    DWMWA_USE_HOSTBACKDROPBRUSH, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, GetMonitorInfoW, SetWindowRgn, HMONITOR, MONITORINFO};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_NEXT, VK_PRIOR, VK_RBUTTON,
    VK_RETURN, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellLinkW, ShellLink, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Compositor;

use crate::anim::Spring;
use crate::config::DockCfg;
use crate::desk::menu::{self as look, PAD as MENU_PAD, ROW as MENU_ROW};
use crate::gfx::image::decode;
use crate::gfx::{Gfx, ImageData, Painter, Res, TextStyle};
use crate::host::Host;
use crate::motion::{self, Pace};
use crate::sys::{self, dragdrop};
use crate::util::{app_dir, Color, Rect};

const CLASS: PCWSTR = w!("DynamicNotch.Dock");
const MOUSELEAVE: u32 = 0x02A3;
const T_SCAN: usize = 2;
const T_HIDE: usize = 3;
/// The bending glass edge looks at the screen again.
const T_GLASS: usize = 4;
/// Posted by the thread that made a new glass edge.
const WM_DOCK_GLASS: u32 = WM_APP + 8;
/// p561: the glass right-click menu: a row was chosen (it is done outside the app's borrow).
const WM_DOCK_CMD: u32 = WM_APP + 9;
/// While the menu or the list of apps is open (and only then): was something outside the dock's window pressed?
const T_WATCH: usize = 5;
/// An icon held down this long (ms) opens its menu, as a right-click does.
const T_HOLD: usize = 6;
const HOLD_MS: u32 = 500;
/// p628: the name over an icon comes once the pointer has been on that icon for so long (ms), as asked: going along the row, name after
/// name flew by.
const T_NAME: usize = 7;
const NAME_MS: u32 = 500;
/// The menu's rows from here on are the app's open windows; at most so many are listed.
const CMD_WIN: u8 = 20;
const MENU_WINS: usize = 5;
/// p561: the menu's width; its rows, its corners and its timing are the widgets' menu's (see `look`).
const MENU_W: f32 = 250.0;
/// p612: the dock's own menu: hiding on and off, magnification on and off, the settings; the size from which on icons
/// count as growing, and the one they were given last (for turning it on again).
const CMD_HIDE_ON: u8 = 14;
const CMD_HIDE_OFF: u8 = 15;
const CMD_BIG_ON: u8 = 16;
const CMD_BIG_OFF: u8 = 17;
const CMD_SETTINGS: u8 = 18;
/// p621: this app's own Settings are opened.
const CMD_OWN_SETTINGS: u8 = 19;
const BIGGER: f32 = 1.02;
static BIG_WAS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// p612: after another window came to the front the open apps are looked at again this soon (ms).
const SCAN_SOON: u32 = 250;
/// The command that ends a program without asking it, and what its row says once it was clicked.
const CMD_FORCE: u8 = 11;
const FORCE_AGAIN: &str = "Click Again to Force Quit";
/// The list of apps, by the one name it has everywhere.
const LIST_NAME: &str = "Add or Remove Apps";

/// p561: what the right-click menu is for: (label, path, pinned, exe, a window of it or 0).
type MenuTarget = (String, String, bool, String, isize);

/// p561: the dock's glass right-click menu: what it is for, where it hangs (the icon's middle, counted from the middle of
/// the window), its rows in groups (command, icon, words, red), the new list of hidden apps for "Don't Show in Dock", the
/// open windows it lists, whether it is fading out, the row that is pointed at or was gone to with the keys, the last one
/// that was and how lit it is, and since when "Force Quit" waits for its second click.
struct DockMenu {
    target: Option<MenuTarget>,
    x: f32,
    groups: Vec<Vec<(u8, char, String, bool)>>,
    hide_list: String,
    wins: Vec<isize>,
    closing: bool,
    sel: Option<u8>,
    lit: u8,
    glow: Spring,
    armed: Option<Instant>,
}

impl DockMenu {
    /// Go to a row (None: to none). From row to row the light is there at once, leaving them it fades. "Force Quit" that
    /// was clicked once forgets it.
    fn select(&mut self, to: Option<u8>) {
        if to == self.sel {
            return;
        }
        (self.sel, self.armed) = (to, None);
        match to {
            Some(c) => {
                self.lit = c;
                self.glow.snap(1.0);
            }
            None => self.glow.set_target(0.0),
        }
    }

    /// The row the keys go to: the next one (`by` 1) or the one before (-1), round the ends.
    fn beside(&self, by: isize) -> Option<u8> {
        let all: Vec<u8> = self.groups.iter().flatten().map(|r| r.0).collect();
        let n = all.len() as isize;
        let at = match self.sel.and_then(|c| all.iter().position(|a| *a == c)) {
            Some(i) => (i as isize + by).rem_euclid(n.max(1)),
            None if by > 0 => 0,
            None => n - 1,
        };
        all.get(at as usize).copied()
    }
}

/// The list of apps ("Add or Remove Apps"): what is in it, how far it is scrolled, the thing under the pointer or gone to
/// with the keys, the thing held down, and whether it is fading out.
/// p612: the last thing that was lit and how much of its light is left, the last one that was pressed and how deep, whether
/// the wheel moved it last (the row under a pointer lying still is then lit as it comes), and whether icons are still to be
/// loaded.
struct AppList {
    rows: Vec<ListRow>,
    scroll: motion::Scroll,
    hot: Option<Spot>,
    held: Option<Spot>,
    lit: Option<Spot>,
    glow: Spring,
    down: Option<Spot>,
    press: Spring,
    wheeled: bool,
    more: bool,
    closing: bool,
}

impl AppList {
    fn new(rows: Vec<ListRow>) -> Self {
        Self {
            rows,
            scroll: motion::Scroll::new(),
            hot: None,
            held: None,
            lit: None,
            glow: Spring::unit(0.0, motion::QUICK.0, motion::QUICK.1),
            down: None,
            press: Spring::unit(0.0, motion::QUICK.0, motion::QUICK.1),
            wheeled: false,
            more: false,
            closing: false,
        }
    }

    /// p612: go to `at`: its light is there at once, one that is left fades. True when that changed something to be seen.
    fn point(&mut self, at: Option<Spot>) -> bool {
        let (was, bar) = (self.hot, |s: Option<Spot>| matches!(s, Some(Spot::Bar(_))));
        self.hot = at;
        if was == at || (bar(was) && bar(at)) {
            return false;
        }
        match at {
            Some(Spot::Row(_) | Spot::Done) => {
                self.lit = at;
                self.glow.snap(1.0);
            }
            _ => self.glow.set_target(0.0),
        }
        // (what is held gives as long as the pointer is on it)
        if self.held.is_some() {
            self.press.set_target(if self.held == at { 1.0 } else { 0.0 });
        }
        true
    }

    /// p612: pressed: it answers as the button goes down.
    fn hold(&mut self, at: Option<Spot>) {
        self.point(at);
        self.held = at;
        self.down = at;
        self.press.value = 0.6;
        self.press.set_target(1.0);
    }

    /// p612: how deep `at` is pressed, and how lit it is (0 - 1).
    fn deep(&self, at: Spot) -> f32 {
        if self.down == Some(at) {
            self.press.value.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn light(&self, at: Spot) -> f32 {
        if self.lit == Some(at) {
            self.glow.value.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// A row of the list: a heading, an app the dock leaves out (its program's name, as in the settings), or an app.
enum ListRow {
    Head(&'static str),
    Hidden(String, Item),
    App(Item),
}

impl ListRow {
    fn height(&self) -> f32 {
        match self {
            ListRow::Head(_) => LIST_HEAD,
            _ => PICK_ROW,
        }
    }
}

/// What can be pressed in the list: "Done", a row, or the scroll bar (with where on it it was taken).
#[derive(Clone, Copy, PartialEq)]
enum Spot {
    Done,
    Row(usize),
    Bar(f32),
}

thread_local! {
    /// p561: the row chosen in the menu, done once the app is free: (command, what for, the hidden apps' new list)
    static MENU_JOB: std::cell::RefCell<Option<(u8, Option<MenuTarget>, String)>> = const { std::cell::RefCell::new(None) };
}

/// p561: windows Dynamic Notch hid ("Hide" in the dock's menu); they come back when their app is clicked, when Dynamic
/// Notch ends, or at its next start (kept in a file, in case it ends without a word).
static HIDDEN_WINS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

fn hidden_file() -> PathBuf {
    app_dir().join("dock-hidden.txt")
}

fn is_hidden(h: isize) -> bool {
    HIDDEN_WINS.lock().map(|v| v.contains(&h)).unwrap_or(false)
}

fn save_hidden(v: &[isize]) {
    if v.is_empty() {
        let _ = std::fs::remove_file(hidden_file());
    } else {
        let s: Vec<String> = v.iter().map(|h| h.to_string()).collect();
        let _ = std::fs::write(hidden_file(), s.join("\n"));
    }
}

/// p561: shows again every window Dynamic Notch hid (the ones in the file too, from a run that ended without a word).
fn unhide_all() {
    let mut v = HIDDEN_WINS.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default();
    if let Ok(s) = std::fs::read_to_string(hidden_file()) {
        v.extend(s.lines().filter_map(|l| l.trim().parse::<isize>().ok()));
    }
    for h in v {
        unsafe {
            if IsWindow(Some(HWND(h as *mut _))).as_bool() {
                let _ = ShowWindow(HWND(h as *mut _), SW_SHOWNA);
            }
        }
    }
    let _ = std::fs::remove_file(hidden_file());
}

/// p621: this app's own windows that are apps of their own in the dock, by their window class: what the dock opens for them, and
/// their name.
const OWN_APPS: [(&str, &str, &str); 2] =
    [("DynamicNotch.SiriChat", "siri:", "Siri"), ("DynamicNotch.Settings", OWN_SETTINGS, "Notch Settings")];
const OWN_SETTINGS: &str = "notch-settings:";

/// p621: the app one of this app's own windows is (none: only a part of this app).
pub(crate) fn own_app(h: HWND) -> Option<&'static str> {
    let mut cls = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut cls) }.max(0) as usize;
    let class = String::from_utf16_lossy(&cls[..n.min(64)]);
    OWN_APPS.iter().find(|o| o.0 == class).map(|o| o.1)
}

/// p621: the name Windows gave a program from the Store (none: it is not from there).
fn store_id(pid: u32) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetApplicationUserModelId(process: *mut std::ffi::c_void, len: *mut u32, id: *mut u16) -> i32;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = GetApplicationUserModelId(h.0, &mut len, buf.as_mut_ptr()) == 0;
        let _ = CloseHandle(h);
        (ok && len > 1 && len as usize <= buf.len()).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
    }
}

/// p621: what an open window's app is: its program's file, or what opens it when it has none of its own (`path`; "" when nothing
/// can be told yet), and the Store's name for it.
#[derive(Clone, Default, PartialEq, Debug)]
struct Who {
    path: String,
    store: String,
}

/// The windows of all Store apps belong to one program of Windows': the frame round them.
const FRAMES: &str = "applicationframehost.exe";

fn file_of(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase()
}

thread_local! {
    /// The apps of the windows seen last, so nothing is asked twice.
    static WHO: std::cell::RefCell<HashMap<(isize, u32), Who>> = std::cell::RefCell::new(HashMap::new());
}

/// p621: which app window `h` of process `pid` belongs to. (Settings, the Store and other apps from it have no program of their own
/// that a window tells of; they had no dot in the dock and went to no icon when they were minimized.)
fn who_is(h: isize, pid: u32) -> Who {
    if let Some(w) = WHO.with(|c| c.borrow().get(&(h, pid)).cloned()) {
        return w;
    }
    let hwnd = HWND(h as *mut _);
    let shell = |id: &str| format!(r"shell:AppsFolder\{id}");
    let who = if pid == std::process::id() {
        Who { path: own_app(hwnd).unwrap_or("").to_string(), store: String::new() }
    } else {
        let exe = EXE_CACHE.with(|c| c.borrow_mut().entry(pid).or_insert_with(|| exe_of(pid)).clone());
        if file_of(&exe) == FRAMES {
            let id = crate::closing::app_id(hwnd).unwrap_or_default();
            Who { path: if id.is_empty() { String::new() } else { shell(&id) }, store: id }
        } else {
            let store = if exe.to_ascii_lowercase().contains(r"\windowsapps\") { store_id(pid) } else { None };
            Who { path: exe, store: store.unwrap_or_default() }
        }
    };
    if !who.path.is_empty() {
        WHO.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() > 400 {
                c.clear();
            }
            c.insert((h, pid), who.clone());
        });
    }
    who
}

/// p621: what a pinned icon opens is that app.
fn opens(path: &str, exe: &str, who: &Who) -> bool {
    if (!exe.is_empty() && who.path.eq_ignore_ascii_case(exe)) || who.path.eq_ignore_ascii_case(path) {
        return true;
    }
    if who.store.is_empty() {
        return false;
    }
    let (low, id) = (path.to_ascii_lowercase(), who.store.to_ascii_lowercase());
    match low.strip_prefix(r"shell:appsfolder\") {
        Some(p) => p == id,
        // (the two that are often pinned by the address that opens them)
        None if low.starts_with("ms-settings:") => id.contains("immersivecontrolpanel"),
        None if low.starts_with("ms-windows-store:") => id.starts_with("microsoft.windowsstore_"),
        None => false,
    }
}

/// p621: the name of the app `path` opens: the Store's own for it, or its file's.
fn app_title(path: &str) -> String {
    if let Some(o) = OWN_APPS.iter().find(|o| o.1.eq_ignore_ascii_case(path)) {
        return o.2.to_string();
    }
    if !path.to_ascii_lowercase().starts_with("shell:") {
        return nice_name(path);
    }
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    let name = unsafe {
        let wp = wstr(path);
        SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wp.as_ptr()), None)
            .and_then(|i| i.GetDisplayName(SIGDN_NORMALDISPLAY))
            .ok()
            .and_then(|n| {
                let s = n.to_string().ok();
                CoTaskMemFree(Some(n.0 as *const _));
                s
            })
    };
    name.filter(|n| !n.is_empty()).unwrap_or_else(|| nice_name(path))
}

/// p561: the app windows of the program that owns window `hwnd` (with the ones Dynamic Notch hid).
fn app_windows_of(hwnd: isize) -> Vec<isize> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
    }
    if pid == 0 {
        return Vec::new();
    }
    let mine = who_is(hwnd, pid);
    if pid == std::process::id() && mine.path.is_empty() {
        return Vec::new();
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let st = &mut *(lp.0 as *mut (u32, Vec<isize>));
        let mut p = 0u32;
        GetWindowThreadProcessId(h, Some(&mut p));
        if p == st.0 && (is_app_window(h) || is_hidden(h.0 as isize)) {
            st.1.push(h.0 as isize);
        }
        true.into()
    }
    let mut st: (u32, Vec<isize>) = (pid, Vec::new());
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut st as *mut _ as isize));
    }
    // (p621: the frames of other Store apps are not its, nor are this app's other windows)
    st.1.retain(|h| *h == hwnd || who_is(*h, pid) == mine);
    st.1
}

/// A window's title.
fn title_of(h: isize) -> String {
    let mut buf = [0u16; 160];
    let n = unsafe { GetWindowTextW(HWND(h as *mut _), &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())]).trim().to_string()
}

/// p561: shows again the windows of this app that Dynamic Notch hid. True when there were some.
fn unhide_app(hwnd: isize) -> bool {
    let wins = app_windows_of(hwnd);
    let mut g = match HIDDEN_WINS.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    let back: Vec<isize> = g.iter().copied().filter(|h| wins.contains(h)).collect();
    if back.is_empty() {
        return false;
    }
    g.retain(|h| !back.contains(h));
    save_hidden(&g);
    drop(g);
    for h in &back {
        unsafe {
            let _ = ShowWindow(HWND(*h as *mut _), SW_SHOW);
        }
    }
    if let Some(h) = back.first() {
        sys::activate_window(*h);
    }
    true
}

/// p561: does the row chosen in the glass menu (outside the app's borrow: the settings are written and reloaded).
fn menu_command(hwnd: HWND, cmd: u8, target: Option<MenuTarget>, hide_list: String) {
    let wins = target.as_ref().map(|t| if t.4 != 0 { app_windows_of(t.4) } else { Vec::new() }).unwrap_or_default();
    match (cmd, target) {
        (1, Some((_, path, pinned, _, _))) => {
            let mut items = crate::window::with_app(|a| a.dock_items()).unwrap_or_default();
            if pinned {
                items.retain(|s| !same_path(s, &path));
            } else if !items.iter().any(|s| same_path(s, &path)) {
                items.push(format!("{}|{}", nice_name(&path), path));
            }
            save_items(&items);
        }
        (2, _) => {
            crate::window::with_app(|a| a.dock_open_picker());
        }
        (12, _) => {
            crate::window::with_app(|a| a.open_siri_window());
        }
        (CMD_OWN_SETTINGS, _) => {
            crate::window::with_app(|a| a.on_menu(crate::tray::CMD_SETTINGS));
        }
        (CMD_HIDE_ON | CMD_HIDE_OFF, _) => {
            crate::config::set_value("dock", "auto_hide", if cmd == CMD_HIDE_ON { "true" } else { "false" });
            crate::window::with_app(|a| a.on_menu(crate::tray::CMD_RELOAD));
        }
        (CMD_BIG_ON | CMD_BIG_OFF, _) => {
            let was = f32::from_bits(BIG_WAS.load(Ordering::Relaxed));
            let big = match cmd {
                CMD_BIG_OFF => 1.0,
                _ if was > BIGGER => was,
                _ => DockCfg::default().magnify,
            };
            crate::config::set_value("dock", "magnify", &format!("{big:.2}"));
            crate::window::with_app(|a| a.on_menu(crate::tray::CMD_RELOAD));
        }
        (CMD_SETTINGS, _) => {
            crate::window::with_app(|a| {
                // (at its own page: the ninth)
                a.on_ipc(vec!["settings_page".into(), "8".into()]);
                a.on_menu(crate::tray::CMD_SETTINGS);
            });
        }
        (3, Some((label, ..))) => {
            if let Some(src) = pick_image(hwnd) {
                let _ = std::fs::create_dir_all(icons_dir());
                if std::fs::copy(&src, icons_dir().join(format!("{label}.png"))).is_ok() {
                    crate::window::with_app(|a| a.dock_reload_icons());
                }
            }
        }
        (4, Some((label, ..))) => {
            let _ = std::fs::remove_file(icons_dir().join(format!("{label}.png")));
            let _ = std::fs::remove_file(icons_dir().join(format!("{}.png", label.to_ascii_lowercase())));
            crate::window::with_app(|a| a.dock_reload_icons());
        }
        (13, Some((_, _, _, _, w))) => {
            // one of its open windows: out of the dock when it is minimized, else to the front
            unhide_app(w);
            if !crate::genie::restore(w) {
                sys::activate_window(w);
            }
        }
        (5, Some(_)) => {
            // Don't Show in Dock: its program goes on the list of apps the dock leaves out
            crate::config::set_value("dock", "hide_apps", &hide_list);
            crate::window::with_app(|a| a.on_menu(crate::tray::CMD_RELOAD));
        }
        (6, Some((_, path, ..))) => {
            let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
        }
        (7, Some(_)) => {
            // Hide: its windows go away (not minimized) until its icon is clicked again
            if let Ok(mut g) = HIDDEN_WINS.lock() {
                for h in &wins {
                    unsafe {
                        if IsWindowVisible(HWND(*h as *mut _)).as_bool() {
                            let _ = ShowWindow(HWND(*h as *mut _), SW_HIDE);
                            if !g.contains(h) {
                                g.push(*h);
                            }
                        }
                    }
                }
                save_hidden(&g);
            }
        }
        (8, Some(_)) => {
            // (p619: their pictures first: nothing has moved then)
            wins.iter().for_each(|h| crate::genie::look(*h));
            for h in &wins {
                unsafe {
                    let _ = ShowWindow(HWND(*h as *mut _), SW_MINIMIZE);
                }
            }
        }
        (10, Some((_, _, _, _, w))) => {
            // Quit: each window is asked to close (the app may ask to save first)
            unhide_app(w);
            for h in &wins {
                unsafe {
                    let _ = PostMessageW(Some(HWND(*h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        (CMD_FORCE, Some((_, _, _, _, w))) => {
            // Force Quit (clicked twice): the program is ended without being asked
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(HWND(w as *mut _), Some(&mut pid));
            }
            if pid != 0 && pid != std::process::id() {
                unhide_app(w);
                unsafe {
                    if let Ok(h) = OpenProcess(windows::Win32::System::Threading::PROCESS_TERMINATE, false, pid) {
                        let _ = windows::Win32::System::Threading::TerminateProcess(h, 1);
                        let _ = CloseHandle(h);
                    }
                }
            }
        }
        _ => {}
    }
}
/// A finished glass edge: the rim (None = could not be made), the bar it was made for (logical), where the bar
/// was in the window (pixels) and its size (pixels).
type GlassOut = (Option<crate::refract::BarRim>, Rect, i32, i32, (i32, i32));
/// Posted when another window came to the front: put the dock back on top.
const WM_RAISE: u32 = WM_APP + 7;
static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);

/// p617: the dock's window (none: an empty one).
pub(crate) fn window() -> HWND {
    HWND(DOCK_HWND.load(Ordering::Relaxed) as *mut _)
}

unsafe extern "system" fn on_foreground(_h: HWINEVENTHOOK, _e: u32, _w: HWND, _o: i32, _c: i32, _t: u32, _ms: u32) {
    let h = DOCK_HWND.load(Ordering::Relaxed);
    if h != 0 {
        crate::genie::after(HWND(h as *mut _), WM_RAISE, 0);
    }
}
/// Windows that are not apps in the dock's sense.
const SKIP_EXE: [&str; 8] = [
    "applicationframehost.exe",
    "textinputhost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "lockapp.exe",
    "widgets.exe",
    "systemsettings.exe",
];
/// Space under the bar for its shadow, in dips.
const FOOT: f32 = 10.0;
/// Up to this gap (dips) between the dock and the screen's edge, the gap belongs to the dock too: a pointer thrown at the
/// edge of the screen lands on an icon (a target at the edge is the easiest one to hit).
const EDGE: f32 = 12.0;
/// The list of apps (dips): its width, the most it is high, a row and a heading, and the part above its rows.
const LIST_HEAD: f32 = 30.0;
const LIST_TOP: f32 = 54.0;
const PICK_W: f32 = 340.0;
const PICK_H: f32 = 400.0;
const PICK_ROW: f32 = 38.0;

#[derive(Clone)]
struct Item {
    label: String,
    /// What a click opens (an exe, a shortcut, a folder).
    path: String,
    /// The exe that tells whether the app is running ("" when the path is not an exe).
    exe: String,
    /// An explicit icon file (relative to the dock-icons folder, or absolute).
    png: Option<String>,
    pinned: bool,
    /// A window of the app while it runs (0 = not running).
    hwnd: isize,
    /// Cache key of its icon (built once, not on every frame).
    key: String,
}

/// An icon on its way to its place: how far off it still is (dips), and how much of it is there (0 - 1).
struct Glide {
    x: Spring,
    y: Spring,
    s: Spring,
}

impl Glide {
    /// To its place from `x`, `y` off it, `s` of it there.
    fn new(x: f32, y: f32, s: f32) -> Self {
        Self::at(x, y, s, motion::SMOOTH, motion::SMOOTH)
    }

    fn at(x: f32, y: f32, s: f32, way: Pace, size: Pace) -> Self {
        let mut g = Self {
            x: Spring::new(x, way.0, way.1),
            y: Spring::new(y, way.0, way.1),
            s: Spring::unit(s, size.0, size.1),
        };
        g.x.set_target(0.0);
        g.y.set_target(0.0);
        g.s.set_target(1.0);
        g
    }

    /// p612: let go of by hand there, with the speed (dips a second) the hand had.
    fn dropped(x: f32, y: f32, s: f32, v: (f32, f32)) -> Self {
        let mut g = Self::at(x, y, s, motion::SNAPPY, motion::SMOOTH);
        g.x.velocity = thrown(x, v.0);
        g.y.velocity = thrown(y, v.1);
        g
    }

    /// p612: leaving: it shrinks away and drifts `x` along, as far as the gap it leaves closes.
    fn leaving(x: f32) -> Self {
        let mut g = Self::at(0.0, 0.0, 1.0, motion::SMOOTH, motion::LEAVE);
        g.x.set_target(x);
        g.s.set_target(0.0);
        g
    }

    /// One tick; true while it still moves.
    fn step(&mut self, dt: f32) -> bool {
        let (x, y, s) = (self.x.step(dt), self.y.step(dt), self.s.step(dt));
        x || y || s
    }

    /// So close to its place that nobody sees the rest.
    fn near(&self) -> bool {
        (self.x.value - self.x.target).abs() < 1.5
            && self.y.value.abs() < 1.5
            && (self.s.value - self.s.target).abs() < 0.06
    }

    /// How solid it is: soon all of it.
    fn seen(&self) -> f32 {
        (self.s.value * 2.0).clamp(0.0, 1.0)
    }
}

/// p612: the speed an icon let go of `off` its place keeps of the hand's `v`: toward its place no more than it can stop
/// from, away from it no more than a short way.
fn thrown(off: f32, v: f32) -> f32 {
    let toward = -v * off.signum();
    let toward = if toward > 0.0 { toward.min(16.0 * off.abs()) } else { toward.max(-250.0) };
    -toward * off.signum()
}

/// Where every icon of the row was: its key, its middle counted from the middle of the window, the item; and half the
/// width of the bar.
type Marks = (Vec<(String, f32, Item)>, f32);

/// How much larger an icon in the hand is.
const LIFTED: f32 = 1.08;

/// The divider between the pinned and the open apps, as a thing of the row that glides, comes and goes like the icons.
const LINE: &str = "|line";

fn line_item() -> Item {
    Item {
        label: String::new(),
        path: String::new(),
        exe: String::new(),
        png: None,
        pinned: false,
        hwnd: 0,
        key: LINE.to_string(),
    }
}

/// The icons growing under the pointer as it comes (they sink back as whatever leaves does), and the dock sliding away and
/// coming back.
const LENS_IN: Pace = (0.26, 1.0);
const SLIDE: Pace = motion::SMOOTH;

/// Windows' "Show animations" (Settings, Accessibility): off, things are in their new place at once.
/// (p612: as the app knows it, Windows is not asked each time)
fn motion_on() -> bool {
    !crate::anim::still()
}

pub struct Dock {
    hwnd: HWND,
    host: Host,
    res: Res,
    cfg: DockCfg,
    pinned: Vec<Item>,
    items: Vec<Item>,
    /// Row of the bar: an item index, or None for the divider between pinned and open apps.
    cells: Vec<Option<usize>>,
    icons: HashMap<String, Option<ImageData>>,
    run_order: Vec<String>,
    anim_on: bool,
    /// Frames in step with the screen while something moves (its thread sleeps otherwise; made at the first move).
    pacer: Option<crate::pacer::Pacer>,
    /// Windows' "Show animations" as it was when the last movement began.
    motion: bool,
    /// The icons on their way to a new place, by their key; the icons that left the dock (item, where its middle was,
    /// counted from the middle of the window) shrinking away; and half the width the bar keeps until they are done.
    glides: HashMap<String, Glide>,
    gone: Vec<(Item, f32, Glide)>,
    hold: f32,
    /// p612: how much wider (dips, to each side) the bar still is than its icons at rest need: it grows and draws in
    /// together with them. And the dots of apps that have just been opened or closed, by their icon's key.
    wide: Spring,
    dots: HashMap<String, Spring>,
    /// Where the icons were before the row last changed (see `marks`), until `glide` has used it.
    before: Marks,
    last_tick: Instant,
    /// p617: the clock runs on for a moment after the pointer stopped, with nothing drawn (`pacer::TAIL`), and when the
    /// pointer last moved over the icons.
    quiet: bool,
    ptr_at: Instant,
    hook: Option<HWINEVENTHOOK>,
    /// The list of apps, while it is there, how much of it is (0 - 1), and its height (less on a low screen).
    list: Option<AppList>,
    list_s: Spring,
    list_h: f32,
    /// The window that had the keyboard before the menu or the list took it.
    back: Option<isize>,
    /// The pointer as it last moved (screen pixels): one lying still does not take the choice from the keys.
    last_ptr: (i32, i32),
    /// p561: the glass right-click menu, while it is open.
    dmenu: Option<DockMenu>,
    /// How much of the menu is there (0 - 1), and where the button that opened it went down, while it is still held (let
    /// go over a row further on, it chooses that row).
    menu_s: Spring,
    menu_from: Option<(f32, f32)>,
    /// The icon that is pressed (or whose menu is open) darkens, and by how much; the name over an icon, and how much of
    /// it is there.
    press_key: String,
    press_s: Spring,
    tip_key: String,
    tip_s: Spring,
    /// p612: where the name was drawn last, and where from it still comes (dips from the middle of its icon) and how wide
    /// its pill is now, as it moves along to the next icon; other words in its place (the window the wheel went to).
    tip_cx: f32,
    tip_from: Option<f32>,
    tip_x: Spring,
    tip_w: Spring,
    tip_words: Option<String>,
    /// p628: the icon the pointer is on, and whether it has been there long enough for its name (see `NAME_MS`).
    tip_wait: (String, bool),
    /// p612: the wheel over an icon: how far it was turned (notches), when, and when it last went to another window.
    wheel: (f32, Option<Instant>, Option<Instant>),
    mon: HMONITOR,
    ui_scale: f32,
    scale: f32,
    win_w: f32,
    win_h: f32,
    win_px: (i32, i32, i32, i32),
    region_full: Option<u8>,
    /// Auto-hide: 0 = shown, 1 = slid away; `hide_to` is where it is heading.
    hide_t: f32,
    hide_to: f32,
    hide_s: Spring,
    mx: f32,
    /// Where the pointer is in the window (`mx_to` holds still once it has left the row, so the icons sink in place).
    px: f32,
    my: f32,
    mx_to: f32,
    /// The largest icon with which the whole row still fits the screen (`icon_size` is the most it gets).
    fit: f32,
    engage: f32,
    engage_to: f32,
    engage_s: Spring,
    /// p612: how far the grown icons are still behind the pointer (only just after it came back somewhere else while they
    /// were sinking; else they follow it exactly).
    lag: Spring,
    tracking: bool,
    pressed: Option<usize>,
    /// Dragging a pinned icon to a new place: its index, where the press began and where the pointer is.
    drag: Option<usize>,
    press_x: f32,
    press_y: f32,
    /// Where on the icon it was taken (from its middle, in shares of its size), its size then, how far it is lifted (0 - 1), whether it is far enough off the
    /// dock to be let go of there, the pinned items as they were, and whether the window has the extra room above.
    grab: (f32, f32),
    grab_w: f32,
    lift: Spring,
    out: bool,
    drag_was: Vec<String>,
    roomy: bool,
    /// p612: the key of the icon that is or was last in the hand (it lies over the others until it has landed), how much of
    /// the word "Remove" over it is there, and how fast the hand moves (dips a second) since when.
    hand_key: String,
    out_s: Spring,
    hand_v: (f32, f32),
    hand_at: Option<(Instant, f32, f32)>,
    shown: bool,
    /// p612: it is put away while an app fills the screen.
    fs: bool,
    /// The bending glass edge: the Settings -> Glass look, the latest rim picture with the bar it was made for,
    /// the fingerprint of the screen it was made from, and the thread that makes the next one.
    tune: crate::refract::Tune,
    glass: Option<(crate::gfx::RimPic, Rect)>,
    glass_sum: u64,
    glass_key: Option<(i32, i32)>,
    glass_busy: bool,
    glass_tx: Sender<GlassOut>,
    glass_rx: Receiver<GlassOut>,
    /// The dock is hidden from screen copies (needed so the copies show what is behind it).
    excl: bool,
}

impl Dock {
    pub fn new(gfx: &Gfx, compositor: Compositor) -> windows::core::Result<Self> {
        let hwnd = create_window()?;
        // p561: windows hidden from the dock's menu by a run that ended without a word come back
        unhide_all();
        let host = Host::new_shared(hwnd, gfx, 64, 64, compositor)?;
        let res = Res::new(gfx)?;
        let _ = std::fs::create_dir_all(icons_dir());
        // ask Windows for the Store apps in the background so the list of apps opens instantly
        std::thread::spawn(|| {
            uwp_apps();
        });
        DOCK_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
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
        let (glass_tx, glass_rx) = channel();
        Ok(Self {
            hwnd,
            host,
            res,
            cfg: DockCfg::default(),
            pinned: Vec::new(),
            items: Vec::new(),
            cells: Vec::new(),
            icons: HashMap::new(),
            run_order: Vec::new(),
            anim_on: false,
            pacer: None,
            motion: true,
            glides: HashMap::new(),
            gone: Vec::new(),
            hold: 0.0,
            wide: Spring::new(0.0, motion::SMOOTH.0, motion::SMOOTH.1),
            dots: HashMap::new(),
            before: Marks::default(),
            last_tick: Instant::now(),
            quiet: false,
            ptr_at: Instant::now(),
            hook: Some(hook),
            list: None,
            list_s: Spring::unit(0.0, look::COME, 1.0),
            list_h: PICK_H,
            back: None,
            last_ptr: (0, 0),
            dmenu: None,
            menu_s: Spring::unit(0.0, look::COME, 1.0),
            menu_from: None,
            press_key: String::new(),
            press_s: Spring::unit(0.0, motion::QUICK.0, motion::QUICK.1),
            tip_key: String::new(),
            tip_s: Spring::unit(0.0, motion::QUICK.0, motion::QUICK.1),
            tip_cx: 0.0,
            tip_from: None,
            tip_x: Spring::new(0.0, motion::QUICK.0, motion::QUICK.1),
            tip_w: Spring::new(0.0, motion::QUICK.0, motion::QUICK.1),
            tip_words: None,
            tip_wait: (String::new(), false),
            wheel: (0.0, None, None),
            mon: HMONITOR::default(),
            ui_scale: 1.0,
            scale: 1.0,
            win_w: 0.0,
            win_h: 0.0,
            win_px: (0, 0, 0, 0),
            region_full: None,
            hide_t: 0.0,
            hide_to: 0.0,
            hide_s: Spring::unit(0.0, SLIDE.0, SLIDE.1),
            mx: 0.0,
            px: 0.0,
            my: 0.0,
            mx_to: 0.0,
            fit: f32::INFINITY,
            engage: 0.0,
            engage_to: 0.0,
            engage_s: Spring::unit(0.0, LENS_IN.0, LENS_IN.1),
            lag: Spring::new(0.0, motion::QUICK.0, motion::QUICK.1),
            tracking: false,
            pressed: None,
            drag: None,
            press_x: 0.0,
            press_y: 0.0,
            grab: (0.0, 0.0),
            grab_w: 0.0,
            lift: Spring::unit(0.0, 0.26, 1.0),
            out: false,
            drag_was: Vec::new(),
            roomy: false,
            hand_key: String::new(),
            out_s: Spring::unit(0.0, motion::QUICK.0, motion::QUICK.1),
            hand_v: (0.0, 0.0),
            hand_at: None,
            shown: false,
            fs: false,
            tune: crate::refract::Tune::from(&crate::config::GlassCfg::default()),
            glass: None,
            glass_sum: 0,
            glass_key: None,
            glass_busy: false,
            glass_tx,
            glass_rx,
            excl: false,
        })
    }

    /// New settings (or a first start): re-read the items and icons, then lay the bar out.
    pub fn configure(
        &mut self,
        gfx: &Gfx,
        cfg: &DockCfg,
        glass: &crate::config::GlassCfg,
        mon: HMONITOR,
        ui_scale: f32,
    ) {
        // Settings reload on every change (a slider drag sends many): only redo what actually changed.
        let old = std::mem::replace(&mut self.cfg, cfg.clone());
        if cfg.magnify > BIGGER {
            BIG_WAS.store(cfg.magnify.to_bits(), Ordering::Relaxed);
        }
        self.cfg.items.retain(|s| !s.trim().is_empty());
        // the bending glass edge: a new look in Settings -> Glass (or switching it off) makes the rim again
        let tune = crate::refract::Tune::from(glass);
        // the old edge made from screen copies is off: the graphics card bends the glass now (see `draw`)
        let bend = false;
        if tune != self.tune || !bend {
            self.tune = tune;
            self.glass = None;
            self.glass_key = None;
            self.glass_sum = 0;
        }
        self.set_excl(bend);
        unsafe {
            if bend && self.glass.is_none() {
                SetTimer(Some(self.hwnd), T_GLASS, 300, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), T_GLASS);
            }
        }
        if old.auto_hide != cfg.auto_hide {
            self.region_full = None;
            if cfg.auto_hide && self.tracking && self.over(self.px, self.my) {
                // p612: (switched on from its own menu: it goes once the pointer has left it)
                unsafe {
                    SetTimer(Some(self.hwnd), T_HIDE, 700, None);
                }
            } else if cfg.auto_hide {
                self.hide_to = 1.0;
                self.start_anim();
            } else {
                // (switched off while it was away: it slides back in)
                self.hide_to = 0.0;
                self.start_anim();
            }
        }
        if old.melt != cfg.melt {
            self.region_full = None;
        }
        if old.hide_taskbar != cfg.hide_taskbar {
            if cfg.hide_taskbar {
                crate::taskbar::hide_taskbar();
            } else {
                crate::taskbar::recover_taskbar();
            }
        }
        let items_changed =
            old.items != cfg.items || old.show_running != cfg.show_running || old.hide_apps != cfg.hide_apps;
        if items_changed || self.items.is_empty() {
            self.pinned = cfg.items.iter().filter(|s| !s.trim().is_empty()).map(|s| parse_item(s)).collect();
            share_pins(&self.pinned);
        }
        self.mon = mon;
        self.ui_scale = ui_scale;
        if items_changed || self.items.is_empty() {
            self.refresh_items();
            crate::log!("dock: {} items, monitor ok: {}", self.items.len(), !mon.is_invalid());
            self.glide(gfx);
        }
        self.place(gfx);
        unsafe {
            SetTimer(Some(self.hwnd), T_SCAN, 2500, None);
        }
        self.draw(gfx);
    }

    /// The screen changed (or the notch moved to another monitor).
    pub fn relocate(&mut self, gfx: &Gfx, mon: HMONITOR, ui_scale: f32) {
        self.mon = mon;
        self.ui_scale = ui_scale;
        self.place(gfx);
        self.draw(gfx);
    }

    /// After a graphics device loss.
    pub fn recover(&mut self, gfx: &Gfx) {
        let _ = self.host.set_rendering_device(gfx);
        if let Ok(r) = Res::new(gfx) {
            self.res = r;
        }
        self.draw(gfx);
    }

    // -- geometry ---------------------------------------------------------------------------------

    fn sizes(&self) -> (f32, f32, f32, f32) {
        let base = self.cfg.icon_size.min(self.fit);
        // (p606: the room between and round the icons as in Apple's dock)
        (base, self.cfg.magnify, (base * GAP).round(), (base * PAD).round())
    }

    /// The window reaches down to the edge of the screen (with auto-hide, and whenever the gap there is small).
    fn to_edge(&self) -> bool {
        !self.cfg.melt && (self.cfg.auto_hide || self.cfg.bottom_margin <= EDGE)
    }

    /// Room under the bar: the shadow, plus the gap to the screen edge when the window touches the
    /// edge to catch the pointer there.
    fn foot(&self) -> f32 {
        if self.cfg.melt {
            0.0
        } else if self.to_edge() {
            FOOT + self.cfg.bottom_margin
        } else {
            FOOT
        }
    }

    fn place(&mut self, gfx: &Gfx) {
        if self.mon.is_invalid() {
            crate::log!("dock: no monitor");
            return;
        }
        unsafe {
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(self.mon, &mut mi).as_bool() {
                return;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(self.mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let scale = dx as f32 / 96.0 * self.ui_scale;
            let work = mi.rcWork;
            // (a pinned icon held away from the dock counts: the window keeps its size under the hand)
            let away = self.out && self.drag.is_some_and(|i| i < self.pinned.len());
            let n = (self.cells.len() + usize::from(away)) as f32;
            // more apps than fit at the size that was set: every icon gets a little smaller, so none is cut off
            let wide = (work.right - work.left) as f32 / scale - 8.0;
            let units = n + (n - 1.0).max(0.0) * GAP + 2.0 * END + 0.16 + (self.cfg.magnify - 1.0);
            let fit = ((wide - 24.0) / units).floor().max(20.0);
            if fit.min(self.cfg.icon_size) != self.fit.min(self.cfg.icon_size) {
                self.region_full = None;
            }
            self.fit = fit;
            let (base, mag, gap, pad) = self.sizes();
            let rest = n * base + (n - 1.0).max(0.0) * gap + base * 0.5;
            let room = wide;
            // (p633: and room for the bar to get wider in)
            let win_w = (rest + 2.0 * pad + 2.0 * wave(base, mag, gap).0 + 24.0).min(room).max(120.0);
            let win_w = if self.list.is_some() { win_w.max(PICK_W + 16.0).min(room.max(PICK_W + 16.0)) } else { win_w };
            let win_w =
                if self.dmenu.is_some() { win_w.max(MENU_W + 24.0).min(room.max(MENU_W + 24.0)) } else { win_w };
            // (icons still closing up stay inside the window until they are done)
            let win_w = win_w.max((2.0 * self.hold + 16.0).min(room));
            // p612: (an icon in the hand can be taken a good way to the sides too)
            let win_w = if self.roomy { win_w.max((rest + 7.0 * base).min(room)) } else { win_w };
            // (above the grown icons: the name, or the hop of an icon whose app is starting)
            // (on a low screen the list of apps is as high as there is room for)
            let high = (work.bottom - work.top) as f32 / scale;
            self.list_h = (high - base * mag - 2.0 * pad - 70.0 - self.cfg.bottom_margin.max(0.0)).clamp(180.0, PICK_H);
            let win_h = base * mag + 2.0 * pad + (base * 0.55 + 12.0).max(44.0) + self.foot().max(FOOT) - FOOT
                + if self.list.is_some() { self.list_h + 12.0 } else { 0.0 }
                + if self.roomy { base * 2.5 } else { 0.0 }
                + self.menu_size().map_or(0.0, |h| h + 14.0);
            let (wpx, hpx) = ((win_w * scale).ceil() as i32, (win_h * scale).ceil() as i32);
            let x = (work.left + work.right) / 2 - wpx / 2;
            let lift = if self.to_edge() || self.cfg.melt { 0 } else { (self.cfg.bottom_margin * scale) as i32 };
            let y = work.bottom - hpx - lift;
            let geom = (x, y, wpx, hpx);
            if geom != self.win_px || (scale - self.scale).abs() > 0.001 {
                // the pointer stays where it is on the screen while the window grows or shrinks round it
                let old = self.win_px;
                if old.2 != 0 {
                    let (dx, dy) = ((old.0 - x) as f32 / scale, (old.1 - y) as f32 / scale);
                    self.px += dx;
                    self.my += dy;
                    self.mx += dx;
                    self.mx_to += dx;
                    self.press_x += dx;
                    self.press_y += dy;
                    if let Some(h) = self.hand_at.as_mut() {
                        (h.1, h.2) = (h.1 + dx, h.2 + dy);
                    }
                }
                self.scale = scale;
                self.win_w = win_w;
                self.win_h = win_h;
                self.win_px = geom;
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, wpx, hpx, SWP_NOACTIVATE);
                let _ = self.host.resize(wpx, hpx);
                crate::log!("dock: window {wpx}x{hpx} at {x},{y} scale {scale:.2}");
                self.region_full = None;
            }
        }
        // p612: (not while an app fills the screen: with the taskbar hidden the dock flashed up over it at every look, and
        // stayed there for a while when an app was opened)
        if !self.shown && !self.fs {
            self.appear(gfx);
        }
        self.set_region(self.engage_to > 0.0);
    }

    /// p612: the dock comes on the screen (at the start, and after an app has filled the screen): it slides up from the
    /// edge, unless it is one that hides by itself.
    fn appear(&mut self, gfx: &Gfx) {
        self.shown = true;
        if !self.cfg.auto_hide && motion_on() {
            self.hide_t = 1.0;
            self.hide_s.snap(1.0);
            self.hide_to = 0.0;
            self.start_anim();
        }
        // (its picture is right before the window is seen: things may have opened and closed meanwhile)
        self.draw(gfx);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// p617: its window, and where its bar begins (pixels from the top), while it is seen.
    pub(crate) fn stands(&self) -> Option<(HWND, i32)> {
        let seen = self.shown && !self.hidden() && unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        seen.then(|| (self.hwnd, self.win_px.1 + (self.bar_rest().y * self.scale) as i32))
    }

    /// Back to the front of the always-on-top windows, without taking focus.
    fn raise(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    fn hidden(&self) -> bool {
        self.cfg.auto_hide && self.hide_t >= 0.999
    }

    /// Clicks only land on the bar while the pointer is away, and on the whole window (room for the
    /// grown icons and the label) while it is over the dock.
    fn set_region(&mut self, full: bool) {
        // (and while icons are still grown, hop or are dragged out of the bar: they would be cut off)
        let full = full || self.engage > 0.0 || starting_any() || self.roomy;
        let mode = if self.list.is_some() || self.dmenu.is_some() {
            1u8
        } else if self.hidden() && !full {
            2u8
        } else if full {
            1
        } else {
            0
        };
        if self.region_full == Some(mode) || self.win_px.2 == 0 {
            return;
        }
        self.region_full = Some(mode);
        let (_, _, wpx, hpx) = self.win_px;
        let s = self.scale;
        let e = self.ear();
        let (l, t, r, b) = if mode == 1 {
            (0, 0, wpx, hpx)
        } else if mode == 2 {
            // only a thin strip on the screen edge wakes the dock
            let bar = self.bar_room();
            (
                ((bar.x - e) * s).floor() as i32,
                hpx - (4.0 * s).ceil() as i32,
                ((bar.right() + e) * s).ceil() as i32,
                hpx,
            )
        } else {
            let bar = self.bar_room();
            (((bar.x - e) * s).floor() as i32, (bar.y * s).floor() as i32, ((bar.right() + e) * s).ceil() as i32, hpx)
        };
        unsafe {
            let rgn = CreateRectRgn(l.max(0), t.max(0), r.min(wpx), b.min(hpx));
            SetWindowRgn(self.hwnd, Some(rgn), false);
        }
    }

    fn divider_flags(&self) -> (Vec<bool>, usize) {
        (self.cells.iter().map(|c| c.is_none()).collect(), self.cells.len())
    }

    /// How far the curved feet of the melted dock reach out to each side (0 when it is off).
    fn ear(&self) -> f32 {
        if !self.cfg.melt {
            return 0.0;
        }
        let (base, _, _, pad) = self.sizes();
        ((base + 2.0 * pad) * 0.26).clamp(10.0, 26.0)
    }

    // -- the list of items --------------------------------------------------------------------------

    /// Pinned apps first, then the other open apps in the order they appeared. True when the set of
    /// shown apps changed (the bar then needs a new size).
    fn refresh_items(&mut self) -> bool {
        let run = if self.cfg.show_running { running_apps(&self.cfg.hide_apps) } else { Vec::new() };
        let mut used = vec![false; run.len()];
        let mut items: Vec<Item> = Vec::new();
        for p in &self.pinned {
            let mut it = p.clone();
            // (p621: known by what they open too: Settings, the Store's apps, Siri)
            if let Some(k) = run.iter().position(|r| opens(&it.path, &it.exe, &r.0)) {
                it.hwnd = run[k].1;
                used[k] = true;
            }
            items.push(it);
        }
        let np = items.len();
        let mut order: Vec<String> = Vec::new();
        for o in &self.run_order {
            if run.iter().enumerate().any(|(k, r)| !used[k] && r.0.path.eq_ignore_ascii_case(o)) {
                order.push(o.clone());
            }
        }
        for (k, r) in run.iter().enumerate() {
            if !used[k] && !order.iter().any(|o| o.eq_ignore_ascii_case(&r.0.path)) {
                order.push(r.0.path.clone());
            }
        }
        for o in &order {
            if let Some(r) = run.iter().find(|r| r.0.path.eq_ignore_ascii_case(o)) {
                let path = r.0.path.clone();
                let was = self.items.iter().find(|i| !i.pinned && i.path == path);
                items.push(with_key(Item {
                    label: was.map_or_else(|| app_title(&path), |i| i.label.clone()),
                    exe: if path.to_ascii_lowercase().ends_with(".exe") { path.clone() } else { String::new() },
                    path,
                    png: None,
                    pinned: false,
                    hwnd: r.1,
                    key: String::new(),
                }));
            }
        }
        self.run_order = order;
        let changed = items.len() != self.items.len()
            || items
                .iter()
                .zip(&self.items)
                .any(|(a, b)| a.path != b.path || (a.hwnd != 0) != (b.hwnd != 0) || a.pinned != b.pinned);
        if changed {
            self.before = self.marks();
            // p612: the dot under an icon that stays where it is comes and goes softly (a new icon brings its own)
            for it in &items {
                let Some(was) = self.items.iter().find(|w| w.key == it.key) else { continue };
                if (was.hwnd != 0) != (it.hwnd != 0) && motion_on() {
                    let (on, off) = (f32::from(it.hwnd != 0), f32::from(was.hwnd != 0));
                    let dot = self.dots.entry(it.key.clone()).or_insert_with(|| Spring::unit(off, 0.0, 1.0));
                    let pace = if on > 0.5 { motion::SMOOTH } else { motion::LEAVE };
                    dot.set_params(pace.0, pace.1);
                    dot.set_target(on);
                }
            }
        }
        self.items = items;
        self.cells = self.row(np);
        if changed {
            SPOTS.with(|m| m.borrow_mut().retain(|k, _| self.items.iter().any(|i| i.key == *k)));
        }
        changed
    }

    /// The row of the bar: every item, with a divider after the `np` pinned ones. p612: a pinned icon that is held away from
    /// the dock leaves no gap (the others close up, and make room again when it comes back).
    fn row(&self, np: usize) -> Vec<Option<usize>> {
        let away = self.drag.filter(|i| self.out && *i < np);
        let mut row = Vec::with_capacity(self.items.len() + 1);
        for i in 0..self.items.len() {
            if i == np && !row.is_empty() {
                row.push(None);
            }
            if away != Some(i) {
                row.push(Some(i));
            }
        }
        row
    }

    fn load_icons(&mut self) {
        let dir = icons_dir();
        for it in &self.items {
            if !self.icons.contains_key(&it.key) {
                let img = load_icon(it, &dir);
                // p612: (its glass tile is made here too, before anything starts to move, not in the first frame of it)
                if let Some(img) = img.as_ref().filter(|_| self.cfg.glass_icons) {
                    let img = if self.cfg.clear_icons { clear_icon(img) } else { img.clone() };
                    glass_icon(&img, self.cfg.tinted_icons);
                }
                self.icons.insert(it.key.clone(), img);
            }
        }
    }

    // -- drawing -----------------------------------------------------------------------------------

    fn draw(&mut self, gfx: &Gfx) {
        if !self.shown || self.win_px.2 == 0 {
            return;
        }
        self.load_icons();
        self.load_list_icons();
        if self.list.as_ref().is_some_and(|l| l.more) {
            self.start_anim();
        }
        let (base, mag, gap, pad) = self.sizes();
        let (divider, _) = self.divider_flags();
        let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, self.engage);
        // (p633: the bar gets wider with its icons, as Apple's; it stood still before and they reached past its ends)
        let bar = self.bar_now(&lay);
        let radius = bar.h * ROUND;
        let sc = self.scale;
        let dy = self.hide_t * (bar.h + self.foot() + 6.0);
        let op = self.cfg.opacity;
        // (the clear look: the dock is live liquid glass like the Control Center's, its edge bending what is behind it)
        let clear = crate::menubar::clear_glass() && self.cfg.glass;
        let dock_glass = (
            Rect::new(
                bar.x * sc,
                (bar.y + dy) * sc,
                bar.w * sc,
                (bar.h + if self.cfg.melt { radius } else { 0.0 }) * sc,
            ),
            radius * sc,
            if self.hide_t > 0.98 || !self.cfg.glass {
                0.0
            } else if clear {
                1.0
            } else {
                self.cfg.blur
            },
        );
        // the bar is a piece of glass like the menus': Windows' live blur, bent at its edge by the graphics card
        self.host.set_backdrop_rounded(Rect::new(0.0, 0.0, 0.0, 0.0), 0.0, 0.0);
        // p561: the right-click menu is a piece of the same glass
        let menu_a = self.menu_s.value.clamp(0.0, 1.0);
        // (as the widgets' menu: it grows the last of the way out of the icon it is for)
        let small = |r: Rect, k: f32, at: (f32, f32)| {
            let g = look::SMALL + (1.0 - look::SMALL) * k;
            (Rect::new(at.0 + (r.x - at.0) * g, at.1 + (r.y - at.1) * g, r.w * g, r.h * g), g)
        };
        let menu_r = self.menu_rect();
        let menu_at = (self.win_w * 0.5 + self.dmenu.as_ref().map_or(0.0, |m| m.x), bar.y);
        // the list of apps is a piece of that glass too
        let list_a = self.list_s.value.clamp(0.0, 1.0);
        let list_r = self.list.as_ref().map(|_| self.panel_rect());
        let list_at = (self.win_w * 0.5, bar.y);
        let n = if list_r.is_some() { 3 } else { 1 + menu_r.is_some() as usize };
        // (p633: its menu and its list of apps are menus: Apple's blur for those)
        self.host.set_glass_styles(if clear { &[8u8, 9, 9][..n] } else { &[][..] });
        crate::glasscap::set_dock_blur(self.sizes().0 * sc);
        self.host.set_glass_bend(if clear || crate::host::dock_bend() { crate::host::bend_level() } else { 0.0 });
        let piece = |r: Option<Rect>, rad: f32, k: f32, at: (f32, f32)| {
            let (r, g) = small(r.unwrap_or_default(), k, at);
            let op = if self.cfg.glass { dock_glass.2.max(0.6) * k } else { 0.0 };
            (Rect::new(r.x * sc, r.y * sc, r.w * sc, r.h * sc), rad * g * sc, op)
        };
        // (p609: on whole pixels, under its one-pixel rim)
        let dock_glass = {
            let g = dock_glass.0;
            let (x0, y0, x1, y1) = (g.x.round(), g.y.round(), g.right().round(), g.bottom().round());
            (Rect::new(x0, y0, x1 - x0, y1 - y0), dock_glass.1, dock_glass.2)
        };
        let menu = piece(menu_r, look::RAD, menu_a, menu_at);
        let pieces = [dock_glass, menu, piece(list_r, look::LIST_RAD, list_a, list_at)];
        self.host.set_glass(&pieces[..n]);
        let hover = if self.engage_to > 0.5
            && self.hide_t < 0.3
            && self.drag.is_none()
            && !self.menu_open()
            && !self.list_open()
        {
            // (p612: the name stays while its icon is pressed)
            hit(&lay, &self.cells, bar, base, self.px, self.my).filter(|i| self.pressed.is_none_or(|p| p == *i))
        } else {
            None
        };
        // the name over the icon under the pointer, once that has rested there for a moment (p628: it was there at once, and slid along
        // from icon to icon with the pointer); it fades out as soon as the pointer goes on
        let fresh = self.tip_s.value < 0.3;
        let on = hover.and_then(|i| self.items.get(i)).filter(|it| !starting(&it.key));
        let key = on.map_or("", |it| it.key.as_str());
        if self.tip_wait.0 != key {
            self.tip_wait = (key.to_string(), false);
            unsafe {
                if key.is_empty() {
                    let _ = KillTimer(Some(self.hwnd), T_NAME);
                } else {
                    SetTimer(Some(self.hwnd), T_NAME, NAME_MS, None);
                }
            }
        }
        match on.filter(|_| self.tip_wait.1) {
            Some(it) => {
                if self.tip_key != it.key {
                    self.tip_from = (!fresh && self.motion).then_some(self.tip_cx);
                    self.tip_key.clone_from(&it.key);
                    self.tip_words = None;
                } else if fresh {
                    self.tip_words = None;
                }
                if self.tip_s.target != 1.0 {
                    self.tip_s.set_params(motion::QUICK.0, motion::QUICK.1);
                    self.tip_s.value = self.tip_s.value.max(0.6);
                    self.tip_s.set_target(1.0);
                }
            }
            None if self.tip_s.target != 0.0 => {
                self.tip_s.set_params(motion::LEAVE.0, motion::LEAVE.1);
                self.tip_s.set_target(0.0);
            }
            None => {}
        }
        if !self.motion {
            self.tip_s.snap(self.tip_s.target);
        }
        let (dc, _) = match self.host.begin_draw() {
            Ok(v) => v,
            Err(e) => {
                crate::log!("dock: begin_draw failed: {e}");
                return;
            }
        };
        {
            let (hand, hand_s) = (self.drag_mid(), self.hand_size());
            let ear = self.ear();
            let mut p = Painter::new(dc, gfx, &mut self.res, sc, 0.0, 0.0);
            p.clear();
            p.set_local(1.0, 0.0, 0.0, 0.0, dy);
            if !self.cfg.glass {
                // liquid glass off: a plain solid bar
                p.fill_rounded(bar, radius, Color::rgba(0.06, 0.06, 0.08, 0.94));
            }
            // p609: over something light its lines, dots and words are dark
            // (p628: also with its grey tint, which is a light one of its own)
            crate::menubar::dock_here(self.hwnd.0 as isize);
            crate::gfx::set_ink(crate::glasscap::ink(self.hwnd.0 as isize));
            if clear {
                // (the clear look: the live glass shows through, lifted a touch, with a hairline edge)
                // (p616: with the Control Center's dark sides)
                // (p633: and Apple's own rim for a dock)
                crate::gfx::with_edge(crate::gfx::Edge::Dock, || {
                    crate::gfx::dark_sides(|| crate::menubar::glass_skin(&p, bar, radius));
                });
            } else if self.cfg.glass {
                // cheap liquid glass: Windows' own blur behind, a black wash (the slider), a soft light along the
                // top and a thin highlight just inside the edge (no screen copy, so it costs next to nothing)
                let wash = ((op - 0.1) / 0.9).clamp(0.0, 1.0) * 0.9;
                if wash > 0.004 {
                    p.fill_rounded(bar, radius, Color::rgba(0.02, 0.02, 0.03, wash));
                }
                if let (true, Some((pic, made))) = (self.cfg.refract, &self.glass) {
                    // the bending edge: the screen behind, pulled in along the rim (a picture made for an earlier
                    // width of the bar is stretched to the width it has now)
                    let (sx, sy) = (bar.w / made.w.max(1.0), bar.h / made.h.max(1.0));
                    let dst = Rect::new(
                        bar.x + (pic.rect.x - made.x) * sx,
                        bar.y + (pic.rect.y - made.y) * sy,
                        pic.rect.w * sx,
                        pic.rect.h * sy,
                    );
                    p.draw_rim_to(pic, dst, 1.0);
                }
            }
            // (Settings -> "Glass: rim glow": a faint glow from the rim into the glass)
            if self.cfg.glass {
                p.glass_glow(bar, radius);
            }
            // the white rim: thickness and brightness come from the settings
            // (p564: the dock's rim a lot thinner)
            let rw = crate::gfx::rim_w(self.cfg.rim_width);
            if self.cfg.glass && !clear && rw > 0.05 && self.cfg.rim_bright > 0.005 {
                if self.cfg.melt {
                    if let Some(g) = melt_ring(&p, bar, radius, ear, rw) {
                        p.fill_geometry(&g, Color::white(self.cfg.rim_bright));
                    }
                } else {
                    // p595: the Control Center's rim
                    crate::gfx::with_edge(crate::gfx::Edge::Dock, || crate::menubar::cc_rim(&p, bar, radius));
                }
            }
            let icon_bottom = bar.bottom() - pad;
            let line = |p: &Painter, x: f32, seen: f32| {
                // (p631: as Apple's: 73 of 100 of the dock's height, in its middle, and as dark)
                let seen = seen.clamp(0.0, 1.0);
                let c = crate::gfx::either(Color::white(0.34 * seen), Color::black(0.35 * seen));
                p.fill_rect(Rect::new(x + 0.5, bar.y + bar.h * 0.135, 1.0, bar.h * 0.73), c);
            };
            let dot = |p: &Painter, x: f32, k: f32, seen: f32| {
                // (p631: Apple's dot: 4 points across under an icon of 44, all but solid)
                let r = (base * 0.046).clamp(1.8, 3.6) * (0.4 + 0.6 * k);
                let c = crate::gfx::either(Color::white(0.72 * k * seen), Color::black(0.90 * k * seen));
                p.fill_circle(x, bar.bottom() - pad * 0.48, r * seen, c);
            };
            let mut label: Option<(f32, f32, &str, f32)> = None;
            // (p612: the one that was just let go of flies over the others: it is drawn last)
            let top = self.cells.iter().position(|c| {
                c.and_then(|i| self.items.get(i))
                    .is_some_and(|it| it.key == self.hand_key && self.glides.contains_key(&it.key))
            });
            for k in (0..lay.len()).filter(|k| Some(*k) != top).chain(top) {
                let (x, wd) = lay[k];
                let Some(i) = self.cells[k] else {
                    let g = self.glides.get(LINE).map_or((0.0, 1.0), |g| (g.x.value, g.s.value));
                    line(&p, x + g.0, g.1);
                    continue;
                };
                let Some(it) = self.items.get(i) else { continue };
                if self.drag == Some(i) {
                    // (it is in the hand: drawn last, over everything; its place stays free)
                    continue;
                }
                let mut r = Rect::new(x, icon_bottom - wd, wd, wd);
                // (on its way to its place; a new one grows in)
                let g = self.glides.get(&it.key).map_or((0.0, 0.0, 1.0), |g| (g.x.value, g.y.value, g.s.value));
                r = grown(r.translate(g.0, g.1), g.2);
                let mut seen = (g.2 * 2.0).clamp(0.0, 1.0);
                if top == Some(k) {
                    // (as see-through as it was in the hand, and solid again as it lands)
                    seen *= 1.0 - IN_HAND * self.lift.value.clamp(0.0, 1.0);
                }
                r.y -= start_lift(&it.key) * base * HOP_UP;
                SPOTS.with(|m| {
                    let mut m = m.borrow_mut();
                    let at = (r.cx() * sc, r.cy() * sc, r.w * sc);
                    match m.get_mut(&it.key) {
                        Some(v) => *v = at,
                        None => {
                            m.insert(it.key.clone(), at);
                        }
                    }
                });
                draw_icon(&mut p, &self.cfg, self.icons.get(&it.key).and_then(|o| o.as_ref()), &it.label, r, seen);
                if self.press_s.value > 0.01 && it.key == self.press_key {
                    // a pressed icon darkens (it keeps its size and place)
                    let img = self.icons.get(&it.key).and_then(|o| o.as_ref());
                    draw_shade(&mut p, &self.cfg, img, r, PRESSED * self.press_s.value * seen);
                }
                let on = self.dots.get(&it.key).map_or(f32::from(it.hwnd != 0), |d| d.value.clamp(0.0, 1.0));
                if on > 0.01 {
                    dot(&p, r.cx(), on, seen);
                }
                if self.tip_s.value > 0.01 && it.key == self.tip_key {
                    if let Some(from) = self.tip_from.take() {
                        self.tip_x.snap(from - r.cx());
                        self.tip_x.set_target(0.0);
                    } else if fresh {
                        self.tip_x.snap(0.0);
                    }
                    self.tip_cx = r.cx() + self.tip_x.value;
                    label = Some((
                        self.tip_cx,
                        r.y,
                        self.tip_words.as_deref().unwrap_or(&it.label),
                        self.tip_s.value.clamp(0.0, 1.0),
                    ));
                }
            }
            if self.press_s.value <= 0.01 {
                drop_shade(&mut p);
            }
            for (it, at, g) in &self.gone {
                // icons that left: shrinking away where they were
                let mid = self.win_w * 0.5 + at + g.x.value;
                if it.key == LINE {
                    line(&p, mid - 1.0, g.s.value);
                    continue;
                }
                let r = grown(Rect::new(mid - base * 0.5, icon_bottom - base + g.y.value, base, base), g.s.value);
                draw_icon(&mut p, &self.cfg, self.icons.get(&it.key).and_then(|o| o.as_ref()), &it.label, r, g.seen());
                if it.hwnd != 0 && g.y.value == 0.0 {
                    dot(&p, mid, g.s.value.clamp(0.0, 1.0), 1.0);
                }
            }
            if let Some(it) = self.drag.and_then(|i| self.items.get(i)) {
                // the icon in the hand: a little larger, a touch see-through (so what is under it shows), and the word
                // for what letting go there does
                let (x, y) = hand;
                let r = Rect::centered(x, y, hand_s, hand_s);
                let seen = 1.0 - IN_HAND * self.lift.value;
                let img = self.icons.get(&it.key).and_then(|o| o.as_ref());
                draw_icon(&mut p, &self.cfg, img, &it.label, r, seen);
                if self.press_s.value > 0.01 && it.key == self.press_key {
                    // (p612: it was pressed to be taken: that fades as it lifts off)
                    draw_shade(&mut p, &self.cfg, img, r, PRESSED * self.press_s.value * seen);
                }
                if self.out_s.value > 0.01 {
                    let w = name_w(&mut p, "Remove");
                    draw_name(&mut p, self.win_w, (r.cx(), r.y), (w, w), "Remove", self.out_s.value.clamp(0.0, 1.0));
                }
            }
            if let Some((cx, top, text, seen)) = label {
                // (a window's title can be longer than a narrow dock is wide)
                // (p614: it fades out at the end of its pill then)
                let w = name_w(&mut p, text).min((self.win_w - 40.0).clamp(110.0, 380.0));
                if fresh || !self.motion {
                    self.tip_w.snap(w);
                } else if self.tip_w.target != w {
                    self.tip_w.set_target(w);
                }
                draw_name(&mut p, self.win_w, (cx, top), (w, self.tip_w.value), text, seen);
            }
            if let (Some(mr), Some(m)) = (menu_r, self.dmenu.as_ref()) {
                // p631: the glass right-click menu, as Apple's: one sheet of glass, a fine line between two groups of rows
                p.set_local(1.0, 0.0, 0.0, 0.0, 0.0);
                p.alpha = menu_a;
                let was = p.push_scale(look::SMALL + (1.0 - look::SMALL) * menu_a, menu_at.0, menu_at.1);
                look::glass(&p, mr, look::RAD, clear, !self.cfg.glass);
                let glow = m.glow.value.clamp(0.0, 1.0);
                let mut y = mr.y + MENU_PAD;
                for (n, g) in m.groups.iter().enumerate() {
                    if n > 0 {
                        look::line(&p, mr, y);
                        y += look::SEP;
                    }
                    for (cmd, ic, words, red) in g {
                        let row = Rect::new(mr.x + MENU_PAD, y, mr.w - 2.0 * MENU_PAD, MENU_ROW);
                        y += MENU_ROW;
                        if m.lit == *cmd && glow > 0.0 {
                            look::lit(&p, row, glow, *red);
                        }
                        let st = look::words_on(m.lit == *cmd && glow > 0.5);
                        let words = if *red && m.armed.is_some() { FORCE_AGAIN } else { words };
                        p.glyph(*ic, look::sign(row), 14.5, st.color);
                        p.text(words, Rect::new(row.x + look::WORDS, row.y, row.w - look::WORDS - 4.0, row.h), &st);
                    }
                }
                p.pop_local(was);
                p.alpha = 1.0;
            }
            if let (Some(pw), Some(l)) = (list_r, self.list.as_ref()) {
                p.set_local(1.0, 0.0, 0.0, 0.0, 0.0);
                p.alpha = list_a;
                let was = p.push_scale(look::SMALL + (1.0 - look::SMALL) * list_a, list_at.0, list_at.1);
                look::glass(&p, pw, look::LIST_RAD, clear, !self.cfg.glass);
                draw_list(&mut p, pw, l, &self.icons, &self.pinned);
                p.pop_local(was);
                p.alpha = 1.0;
            }
        }
        if let Err(e) = self.host.end_draw() {
            crate::log!("dock: end_draw failed: {e}");
        }
        self.res.end_frame();
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
            crate::log!("dock: drew a frame ({} cells, bar {:.0}x{:.0})", self.cells.len(), bar.w, bar.h);
        }
    }

    // -- input and timers -----------------------------------------------------------------------------

    pub fn handle(&mut self, gfx: &Gfx, fs_hidden: bool, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_RAISE => {
                if self.shown {
                    self.raise();
                }
                // (another window came to the front: the menu and the list are done with; not when it was the dock's
                // own, taking the keyboard for them)
                if unsafe { GetForegroundWindow() } != self.hwnd {
                    self.close_menu(false);
                    self.close_list(false);
                    if start_seen() {
                        self.start_anim();
                    }
                }
                // p612: an app that was just opened or closed shows at once, not up to 2.5 s later
                if self.drag.is_none() {
                    unsafe {
                        SetTimer(Some(self.hwnd), T_SCAN, SCAN_SOON, None);
                    }
                }
                Some(LRESULT(0))
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => {
                self.close_menu(false);
                self.close_list(false);
                None
            }
            // (the dock has the keyboard only while one of the two is open)
            WM_KEYDOWN if self.menu_open() => {
                self.menu_key(wp.0 as u16, lp.0 & (1 << 30) != 0);
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.list_open() => {
                self.list_key(gfx, wp.0 as u16, lp.0 & (1 << 30) != 0);
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_WATCH => {
                self.watch();
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.list_open() => {
                // (every part of a turn counts, as from a touchpad)
                let d = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
                self.scroll_by(-d / 120.0 * 2.0 * PICK_ROW, d % 120.0 != 0.0);
                Some(LRESULT(0))
            }
            // p612: the wheel over an open app's icon goes through its windows
            WM_MOUSEWHEEL if !self.menu_open() && self.drag.is_none() && self.pressed.is_none() => {
                let d = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / 120.0;
                if let Some(i) = self.item_at(self.px, self.my).filter(|_| self.tracking) {
                    self.wheel_windows(i, d);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.list_open() => {
                let (x, y) = self.point(lp);
                if !self.panel_rect().contains(x, y) {
                    self.close_list(true);
                    return Some(LRESULT(0));
                }
                let at = self.list_spot(x, y);
                if let (Some(l), true) = (self.list.as_mut(), at.is_some()) {
                    l.hold(at);
                }
                if at.is_some() {
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    // (beside the scroll bar's thumb: it goes there at once)
                    self.list_point(x, y);
                }
                self.start_anim();
                Some(LRESULT(0))
            }
            // p561: a click on a row of the glass menu does it; anywhere else closes the menu
            WM_LBUTTONDOWN if self.menu_open() => Some(LRESULT(0)),
            WM_LBUTTONUP | WM_RBUTTONUP if self.menu_open() => {
                let (x, y) = self.point(lp);
                // (the button that opened it is let go: it stays open, unless a row was gone to with the button down)
                if let Some(at) = self.menu_from.take() {
                    if (x - at.0).abs().max((y - at.1).abs()) < 8.0 || self.menu_hit(x, y).is_none() {
                        return Some(LRESULT(0));
                    }
                }
                match self.menu_hit(x, y) {
                    Some(cmd) => self.menu_do(cmd),
                    None => self.close_menu(true),
                }
                Some(LRESULT(0))
            }
            // an icon held down: its menu, as a right-click
            WM_TIMER if wp.0 == T_HOLD => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_HOLD);
                }
                if let (Some(i), None, false) = (self.pressed, self.drag, self.menu_open() || self.list_open()) {
                    if self.item_at(self.px, self.my) == Some(i) {
                        self.open_menu(gfx, Some(i), self.px);
                    }
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.list_open() => {
                let (x, y) = self.point(lp);
                let at = self.list_spot(x, y);
                let held = self.list.as_mut().and_then(|l| {
                    l.press.set_target(0.0);
                    l.held.take()
                });
                unsafe {
                    let _ = ReleaseCapture();
                }
                // (let go somewhere else than it was pressed: nothing)
                if held.is_some() && held == at {
                    self.list_do(gfx, held);
                }
                self.start_anim();
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED if self.list_open() => {
                if let Some(l) = self.list.as_mut() {
                    l.held = None;
                    l.press.set_target(0.0);
                }
                self.start_anim();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.point(lp);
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
                self.my = y;
                self.px = x;
                // (only a pointer that really moved: one lying still must not take the choice from the keys)
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                // (p612: only what changes something to be seen is drawn: a pointer moving along inside one row of the menu
                // had everything drawn again at every step)
                let mut new = false;
                if (pt.x, pt.y) != self.last_ptr {
                    self.last_ptr = (pt.x, pt.y);
                    let at = self.menu_hit(x, y);
                    if let Some(m) = self.dmenu.as_mut().filter(|m| !m.closing) {
                        new |= m.sel != at;
                        m.select(at);
                    }
                    new |= self.list_point(x, y);
                }
                // the icons answer to a pointer on the row, not to one in the clear room above it
                // (while its menu or the list of apps is open the dock lies still)
                let on = !self.menu_open() && !self.list_open() && self.over(x, y);
                if on && self.engage_to < 0.5 && self.drag.is_none() {
                    // start right under the pointer instead of sweeping in from the side (icons that are still
                    // sinking are picked up where they are, and catch up with the pointer at once)
                    self.lag.snap(if self.engage < 0.05 || !self.motion { 0.0 } else { self.mx - x });
                    self.lag.set_target(0.0);
                    self.mx_to = x;
                    self.mx = x + self.lag.value;
                    self.engage_to = 1.0;
                    self.set_region(true);
                    new = true;
                }
                if on && self.mx_to != x {
                    self.mx_to = x;
                    self.ptr_at = Instant::now();
                    new = true;
                }
                if let (Some(i), None) = (self.pressed, self.drag) {
                    if (x - self.press_x).abs().max((y - self.press_y).abs()) > 4.0 {
                        self.begin_drag(gfx, i);
                    }
                }
                if self.drag.is_some() {
                    self.drag_on(gfx);
                    self.start_anim();
                    return Some(LRESULT(0));
                }
                if let Some(i) = self.pressed {
                    // (off the icon with the button down: letting go does nothing now, and it looks so)
                    let k = if self.item_at(x, y) == Some(i) { 1.0 } else { 0.0 };
                    new |= self.press_s.target != k;
                    self.press_s.set_target(k);
                }
                if self.cfg.auto_hide && on {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), T_HIDE);
                    }
                    if self.hide_to != 0.0 {
                        self.hide_to = 0.0;
                        new = true;
                    }
                }
                if !on && self.engage_to > 0.5 {
                    // off the row: the icons sink back where they are, and the room above the dock is let go
                    self.engage_to = 0.0;
                    new = true;
                    if self.cfg.auto_hide {
                        unsafe {
                            SetTimer(Some(self.hwnd), T_HIDE, 700, None);
                        }
                    }
                }
                if new {
                    self.start_anim();
                }
                Some(LRESULT(0))
            }
            MOUSELEAVE => {
                self.tracking = false;
                if self.drag.is_some() {
                    return Some(LRESULT(0));
                }
                // (the menu and the list stay: a click elsewhere, Esc or another window closes them)
                if let Some(m) = self.dmenu.as_mut().filter(|m| !m.closing) {
                    m.select(None);
                } else {
                    self.press_s.set_target(0.0);
                }
                if let Some(l) = self.list.as_mut() {
                    l.point(None);
                }
                self.pressed = None;
                self.engage_to = 0.0;
                if self.cfg.auto_hide {
                    unsafe {
                        SetTimer(Some(self.hwnd), T_HIDE, 700, None);
                    }
                }
                self.start_anim();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_NAME => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_NAME);
                }
                self.tip_wait.1 = !self.tip_wait.0.is_empty();
                self.start_anim();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_HIDE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_HIDE);
                }
                if self.cfg.auto_hide
                    && self.engage_to == 0.0
                    && self.list.is_none()
                    && self.dmenu.is_none()
                    && self.drag.is_none()
                    && !(self.tracking && self.over(self.px, self.my))
                {
                    self.hide_to = 1.0;
                    self.start_anim();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = self.point(lp);
                self.pressed = self.item_at(x, y);
                (self.press_x, self.press_y) = (x, y);
                (self.px, self.my) = (x, y);
                if let Some(it) = self.pressed.and_then(|i| self.items.get(i)) {
                    self.press_key.clone_from(&it.key);
                    self.press_s.set_params(motion::QUICK.0, motion::QUICK.1);
                    // (most of it at once, so the quickest click is seen)
                    self.press_s.value = self.press_s.value.max(0.6);
                    self.press_s.set_target(1.0);
                    unsafe {
                        SetTimer(Some(self.hwnd), T_HOLD, HOLD_MS, None);
                    }
                    self.start_anim();
                }
                self.draw(gfx);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = self.point(lp);
                let was = self.pressed.take();
                self.menu_from = None;
                self.press_s.set_params(motion::SMOOTH.0, motion::SMOOTH.1);
                self.press_s.set_target(0.0);
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), T_HOLD);
                }
                self.start_anim();
                if self.drag.is_some() {
                    self.end_drag(gfx, true);
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                if let (Some(a), Some(b)) = (was, self.item_at(x, y)) {
                    if a == b {
                        self.activate(gfx, a);
                    }
                }
                Some(LRESULT(0))
            }
            // the drag was taken away (another window, Alt+Tab): everything goes back where it was
            WM_CAPTURECHANGED if self.drag.is_some() && lp.0 != self.hwnd.0 as isize => {
                self.end_drag(gfx, false);
                Some(LRESULT(0))
            }
            // p561: the glass right-click menu opens (or closes, when it is open)
            // (as the button goes down, as on a Mac: held, it can be let go on a row)
            // (on one of its own rows it chooses it as the button comes up)
            WM_RBUTTONDOWN if !self.list_open() && self.drag.is_none() => {
                let (x, y) = self.point(lp);
                let at = self.item_at(x, y);
                // p612: (on another icon while one's menu is open: that one's menu, with no second click)
                let other = at.and_then(|i| self.items.get(i)).is_some_and(|it| it.key != self.press_key);
                if self.menu_hit(x, y).is_some() {
                    // (nothing yet)
                } else if self.menu_open() && !other {
                    self.close_menu(true);
                } else {
                    (self.px, self.my) = (x, y);
                    self.open_menu(gfx, at, x);
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP | WM_RBUTTONDOWN => Some(LRESULT(0)),
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            crate::glasscap::WM_INK => {
                self.draw(gfx);
                Some(LRESULT(0))
            }
            crate::window::WM_APP_FRAME => {
                if let Some(p) = &self.pacer {
                    p.frame_consumed();
                }
                if self.anim_on {
                    self.step(gfx);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_GLASS => {
                self.glass_tick();
                if self.glass.is_none() {
                    unsafe {
                        SetTimer(Some(self.hwnd), T_GLASS, 300, None);
                    }
                }
                Some(LRESULT(0))
            }
            WM_DOCK_GLASS => {
                self.glass_take(gfx);
                Some(LRESULT(0))
            }
            // (nothing changes places while an icon is being dragged)
            WM_TIMER if wp.0 == T_SCAN && self.drag.is_some() => Some(LRESULT(0)),
            // p619: (a window pours into the dock just now: that goes first)
            WM_TIMER if wp.0 == T_SCAN && crate::genie::pouring() => {
                unsafe {
                    SetTimer(Some(self.hwnd), T_SCAN, SCAN_SOON, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == T_SCAN => {
                // p569: a picture was chosen in the launcher: the dock shows it too
                let files = ICON_FILES.load(Ordering::Relaxed);
                if ICON_FILES_SEEN.swap(files, Ordering::Relaxed) != files {
                    self.reload_icons(gfx);
                }
                let changed = self.refresh_items();
                if self.shown {
                    self.raise();
                }
                if self.cfg.hide_taskbar {
                    crate::taskbar::hide_taskbar();
                    self.place(gfx);
                }
                if fs_hidden == self.shown {
                    self.close_menu(true);
                    self.close_list(true);
                    self.fs = fs_hidden;
                    if fs_hidden {
                        self.shown = false;
                        unsafe {
                            let _ = ShowWindow(self.hwnd, SW_HIDE);
                        }
                    } else {
                        // (p612: drawn anew: what was opened and closed meanwhile was missing until the next change)
                        self.appear(gfx);
                    }
                }
                if changed {
                    self.glide(gfx);
                    self.draw(gfx);
                }
                if starting_any() {
                    // (a frame to look whether the app is there: then its icon comes down)
                    self.start_anim();
                }
                unsafe {
                    // (sooner while an app is starting: its icon comes down as soon as its window is there)
                    SetTimer(Some(self.hwnd), T_SCAN, if starting_any() { 600 } else { 2500 }, None);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn point(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as u16 as i16 as f32 / self.scale;
        let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / self.scale;
        (x, y)
    }

    /// The right-click menu is open (not fading out).
    fn menu_open(&self) -> bool {
        self.dmenu.as_ref().is_some_and(|m| !m.closing)
    }

    /// p561: the menu's height (dips), while it is open.
    fn menu_size(&self) -> Option<f32> {
        let m = self.dmenu.as_ref()?;
        Some(look::tall(m.groups.iter().map(|g| g.len()).sum(), m.groups.len()))
    }

    /// p561: where the menu is (window dips): above the dock, over the icon it is for.
    fn menu_rect(&self) -> Option<Rect> {
        let h = self.menu_size()?;
        let m = self.dmenu.as_ref()?;
        let bar = self.bar_rest();
        let x = (self.win_w * 0.5 + m.x - MENU_W * 0.5).clamp(8.0, (self.win_w - MENU_W - 8.0).max(8.0));
        Some(Rect::new(x, bar.y - 10.0 - h, MENU_W, h))
    }

    /// p561: the menu's row at (x, y) (window dips): its command.
    fn menu_hit(&self, x: f32, y: f32) -> Option<u8> {
        let m = self.dmenu.as_ref().filter(|m| !m.closing)?;
        let mr = self.menu_rect()?;
        let mut gy = mr.y + MENU_PAD;
        for g in &m.groups {
            for row in g {
                if Rect::new(mr.x + MENU_PAD, gy, mr.w - 2.0 * MENU_PAD, MENU_ROW).contains(x, y) {
                    return Some(row.0);
                }
                gy += MENU_ROW;
            }
            gy += look::SEP;
        }
        None
    }

    /// p561: opens the glass menu for item `at` (None: the dock itself), hanging over `x`.
    fn open_menu(&mut self, gfx: &Gfx, at: Option<usize>, x: f32) {
        let target = at
            .and_then(|i| self.items.get(i))
            .map(|it| (it.label.clone(), it.path.clone(), it.pinned, it.exe.clone(), it.hwnd));
        let x = match at {
            Some(i) => {
                let (base, mag, gap, _) = self.sizes();
                let (divider, _) = self.divider_flags();
                let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, 0.0);
                self.cells.iter().position(|c| *c == Some(i)).and_then(|k| lay.get(k)).map_or(x, |l| l.0 + l.1 * 0.5)
            }
            None => x,
        };
        let mut groups: Vec<Vec<(u8, char, String, bool)>> = Vec::new();
        let mut hide_list = String::new();
        let mut wins: Vec<isize> = Vec::new();
        let row = |cmd: u8, ic: char, words: &str| (cmd, ic, words.to_string(), false);
        if let Some((label, path, pinned, exe, w)) = &target {
            let running = *w != 0;
            let all = if running { app_windows_of(*w) } else { Vec::new() };
            // its open windows first, to go straight to one: the one in front has a tick, a minimized one a line
            let front = unsafe { GetForegroundWindow() }.0 as isize;
            let iconic = |h: isize| unsafe { IsIconic(HWND(h as *mut _)) }.as_bool();
            let mut list = Vec::new();
            for h in &all {
                let title = title_of(*h);
                if !title.is_empty() && wins.len() < MENU_WINS {
                    let ic = match *h {
                        h if h == front => '\u{E73E}',
                        h if iconic(h) => '\u{E921}',
                        _ => '\u{E7C4}',
                    };
                    list.push(row(CMD_WIN + wins.len() as u8, ic, &title));
                    wins.push(*h);
                }
            }
            if !list.is_empty() {
                groups.push(list);
            }
            // the icon itself
            let mut g =
                vec![if *pinned { row(1, '\u{E738}', "Remove from Dock") } else { row(1, '\u{ECC8}', "Keep in Dock") }];
            let file = Path::new(if exe.is_empty() { path } else { exe })
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            if running && !*pinned && !file.is_empty() {
                let mut list = self.cfg.hide_apps.clone();
                list.push(file.clone());
                hide_list = items_value(&list);
                g.push(row(5, '\u{E711}', "Don't Show in Dock"));
            }
            if Path::new(path).exists() {
                g.push(row(6, '\u{E8B7}', "Show in File Explorer"));
            }
            g.push(row(3, '\u{E8B9}', "Change Icon…"));
            if has_own_icon(path, label) {
                g.push(row(4, '\u{E7A7}', "Use Default Icon"));
            }
            g.push(row(2, '\u{E71D}', &format!("{LIST_NAME}…")));
            groups.push(g);
            // the app (only what can be done with it now)
            if running {
                let mut g = Vec::new();
                if all.iter().any(|h| !is_hidden(*h)) {
                    g.push(row(7, '\u{ED1A}', "Hide"));
                }
                if all.iter().any(|h| !is_hidden(*h) && !iconic(*h)) {
                    g.push(row(8, '\u{E896}', "Minimize All"));
                }
                g.push(row(10, '\u{E7E8}', "Quit"));
                // (p621: nor one whose window is only a frame Windows lends it, or this app itself)
                if !file.eq_ignore_ascii_case("explorer.exe") && ends_alone(*w) {
                    g.push((CMD_FORCE, '\u{E783}', "Force Quit".to_string(), true));
                }
                groups.push(g);
            }
        } else {
            // p612: the dock's own menu, as on a Mac: how it behaves, right where it is
            groups.push(vec![
                match self.cfg.auto_hide {
                    true => row(CMD_HIDE_OFF, '\u{E890}', "Turn Hiding Off"),
                    false => row(CMD_HIDE_ON, '\u{ED1A}', "Turn Hiding On"),
                },
                match self.cfg.magnify > BIGGER {
                    true => row(CMD_BIG_OFF, '\u{E71F}', "Turn Magnification Off"),
                    false => row(CMD_BIG_ON, '\u{E8A3}', "Turn Magnification On"),
                },
            ]);
            groups.push(vec![
                row(2, '\u{E71D}', &format!("{LIST_NAME}…")),
                row(CMD_SETTINGS, '\u{E713}', "Dock Settings…"),
            ]);
        }
        // (the icon it is for stays dark while it is open, the others settle to their resting size)
        self.pressed = None;
        self.press_s.set_target(0.0);
        if let Some(it) = at.and_then(|i| self.items.get(i)) {
            self.press_key.clone_from(&it.key);
            self.press_s.set_target(1.0);
        }
        self.engage_to = 0.0;
        let x = x - self.win_w * 0.5;
        // p612: (asked for again while it fades out: it comes back from where it is)
        let again = self.dmenu.as_ref().is_some_and(|m| m.closing && (m.x - x).abs() < 1.0);
        self.dmenu = Some(DockMenu {
            target,
            x,
            groups,
            hide_list,
            wins,
            closing: false,
            sel: None,
            lit: 0,
            glow: Spring::unit(0.0, look::GLOW, 1.0),
            armed: None,
        });
        self.take_keys();
        if !again {
            self.menu_s.snap(0.0);
        }
        self.menu_s.set_params(look::COME, 1.0);
        self.menu_s.set_target(1.0);
        self.place(gfx);
        self.region_full = None;
        self.set_region(true);
        self.menu_from = Some((self.px, self.my));
        self.start_anim();
        self.draw(gfx);
    }

    /// p561: closes the glass menu: it fades out (the row that was chosen stays lit). `back`: the keyboard goes back to
    /// the window it was taken from.
    fn close_menu(&mut self, back: bool) {
        let Some(m) = self.dmenu.as_mut().filter(|m| !m.closing) else { return };
        m.closing = true;
        self.menu_from = None;
        self.menu_s.set_params(look::GO, 1.0);
        self.menu_s.set_target(0.0);
        self.press_s.set_params(motion::SMOOTH.0, motion::SMOOTH.1);
        self.press_s.set_target(0.0);
        self.give_keys(back);
        self.start_anim();
    }

    /// A row of the menu was clicked, or gone to and entered: does it, and the menu closes. "Force Quit" first asks for a
    /// second click (one that is not the other half of a double click).
    fn menu_do(&mut self, cmd: u8) {
        let Some(m) = self.dmenu.as_mut() else { return };
        m.select(Some(cmd));
        if cmd == CMD_FORCE {
            let twice = unsafe { GetDoubleClickTime() }.max(500) as u128 + 100;
            match m.armed {
                None => m.armed = Some(Instant::now()),
                Some(t) if t.elapsed().as_millis() < twice => {}
                Some(_) => m.armed = None,
            }
            // (it was the first one, or came too soon after it)
            if m.armed.is_some() {
                self.start_anim();
                return;
            }
        }
        let mut target = m.target.clone();
        let mut what = cmd;
        if let Some(w) = cmd.checked_sub(CMD_WIN).and_then(|k| m.wins.get(k as usize)) {
            what = 13;
            if let Some(t) = target.as_mut() {
                t.4 = *w;
            }
        }
        MENU_JOB.with(|j| *j.borrow_mut() = Some((what, target, m.hide_list.clone())));
        // (the list of apps takes the keyboard over from the menu)
        self.close_menu(what != 2);
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_DOCK_CMD, WPARAM(0), LPARAM(0));
        }
    }

    /// A key while the menu is open (`again`: held down).
    fn menu_key(&mut self, k: u16, again: bool) {
        let Some(m) = self.dmenu.as_mut() else { return };
        let to = match VIRTUAL_KEY(k) {
            VK_DOWN => m.beside(1),
            VK_UP => m.beside(-1),
            VK_HOME => m.groups.first().and_then(|g| g.first()).map(|r| r.0),
            VK_END => m.groups.last().and_then(|g| g.last()).map(|r| r.0),
            VK_ESCAPE => return self.close_menu(true),
            VK_RETURN | VK_SPACE if !again => match m.sel {
                Some(cmd) => return self.menu_do(cmd),
                None => return,
            },
            _ => return,
        };
        m.select(to);
        self.start_anim();
    }

    /// The keyboard goes to the dock while its menu or its list of apps is open, as with any menu.
    fn take_keys(&mut self) {
        unsafe {
            let front = GetForegroundWindow();
            if front != self.hwnd {
                self.back = Some(front.0 as isize);
            }
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
            if SetForegroundWindow(self.hwnd).as_bool() {
                let _ = SetFocus(Some(self.hwnd));
            }
            SetTimer(Some(self.hwnd), T_WATCH, 50, None);
        }
    }

    /// The menu or the list is closed: the keyboard goes back where it was (`back`; not when another window has it by now),
    /// and the dock never takes it again by itself.
    fn give_keys(&mut self, back: bool) {
        unsafe {
            if self.menu_open() || self.list_open() {
                return;
            }
            let _ = KillTimer(Some(self.hwnd), T_WATCH);
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
            let to = HWND(self.back.unwrap_or(0) as *mut _);
            if back {
                self.back = None;
                if GetForegroundWindow() == self.hwnd && IsWindowVisible(to).as_bool() {
                    let _ = SetForegroundWindow(to);
                }
            }
        }
    }

    /// Every 50 ms while the menu or the list is open: a press outside the dock's window closes it (one on another
    /// window does so anyway, but the desktop's own pieces, such as the menu bar, take no keyboard and say nothing).
    fn watch(&mut self) {
        let (mut pt, mut r) = (POINT::default(), RECT::default());
        let down = |k: u16| unsafe { GetAsyncKeyState(k as i32) as u16 & 0x8000 != 0 };
        unsafe {
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.hwnd, &mut r).is_err() {
                return;
            }
        }
        let over = pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        if !over && self.list.as_ref().is_none_or(|l| l.held.is_none()) && (down(VK_LBUTTON.0) || down(VK_RBUTTON.0)) {
            self.close_menu(true);
            self.close_list(true);
        }
    }

    /// What a right-click at `lp` landed on: (label, path, pinned).
    pub fn menu_target(&self, lp: LPARAM) -> Option<(String, String, bool)> {
        let (x, y) = self.point(lp);
        let it = self.items.get(self.item_at(x, y)?)?;
        Some((it.label.clone(), it.path.clone(), it.pinned))
    }

    // -- dragging pinned icons --------------------------------------------------------------------

    /// Icon `i` is taken: it lifts off and follows the pointer, held where it was grabbed; the others settle to their
    /// resting size.
    fn begin_drag(&mut self, gfx: &Gfx, i: usize) {
        let (base, mag, gap, _) = self.sizes();
        let (divider, _) = self.divider_flags();
        let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, self.engage);
        let Some(&(x, w)) = self.cells.iter().position(|c| *c == Some(i)).and_then(|k| lay.get(k)) else { return };
        let mid = self.bar_rest().cy() + base * 0.5 - w * 0.5;
        // (taken at the size it had: the same spot of it stays under the pointer as it comes back to its own size)
        let k = 1.0 / w.max(1.0);
        self.grab = ((self.press_x - x - w * 0.5) * k, (self.press_y - mid) * k);
        self.grab_w = w;
        self.lift.snap(0.0);
        self.pressed = None;
        self.press_s.set_params(motion::SMOOTH.0, motion::SMOOTH.1);
        self.press_s.set_target(0.0);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_HOLD);
        }
        self.drag = Some(i);
        self.hand_key = self.items.get(i).map(|it| it.key.clone()).unwrap_or_default();
        (self.hand_v, self.hand_at) = ((0.0, 0.0), None);
        self.out = false;
        self.out_s.snap(0.0);
        self.drag_was = self.cfg.items.clone();
        self.lift.set_target(1.0);
        self.engage_to = 0.0;
        self.roomy = true;
        self.region_full = None;
        self.place(gfx);
        unsafe {
            let _ = SetCapture(self.hwnd);
        }
    }

    /// The size of the dragged icon: from the one it was taken at to a little over its own.
    fn hand_size(&self) -> f32 {
        crate::anim::lerp(self.grab_w, self.sizes().0 * LIFTED, self.lift.value)
    }

    /// The middle of the dragged icon (window dips), kept inside the window with room for its label.
    fn drag_mid(&self) -> (f32, f32) {
        let s = self.hand_size();
        let h = s * 0.5;
        let x = (self.px - self.grab.0 * s).clamp(h, (self.win_w - h).max(h));
        (x, (self.my - self.grab.1 * s).clamp(h + 36.0, (self.win_h - h).max(h + 36.0)))
    }

    /// The dragged icon moved: the others make room where it would land; an open app dragged in among the pinned ones
    /// is kept there.
    fn drag_on(&mut self, gfx: &Gfx) {
        let Some(i) = self.drag else { return };
        // (how fast the hand goes: what is let go of keeps some of it)
        let now = Instant::now();
        match self.hand_at {
            Some((t, x0, y0)) => {
                let dt = now.duration_since(t).as_secs_f32();
                if dt > 0.004 {
                    let mix = |v: f32, d: f32| v + (d / dt - v) * 0.5;
                    self.hand_v = (mix(self.hand_v.0, self.px - x0), mix(self.hand_v.1, self.my - y0));
                    self.hand_at = Some((now, self.px, self.my));
                }
            }
            None => self.hand_at = Some((now, self.px, self.my)),
        }
        let (base, mag, gap, _) = self.sizes();
        let bar = self.bar_rest();
        let (x, y) = self.drag_mid();
        let Some(key) = self.items.get(i).map(|it| it.key.clone()) else { return };
        let was = self.out;
        // (a little further to leave than to come back, so it does not flicker between the two)
        self.out = y < bar.cy() - base * if self.out { 0.9 } else { 1.15 };
        if self.out != was && i < self.pinned.len() {
            // p612: held away from the dock: the others close up; back over it: they make room again
            self.out_s.set_target(if self.out { 1.0 } else { 0.0 });
            self.before = self.marks();
            self.cells = self.row(self.pinned.len());
            self.glide(gfx);
            self.glides.remove(&key);
        }
        if self.out {
            return;
        }
        if i < self.pinned.len() {
            let to = self.drop_slot(i, x);
            if to == i {
                return;
            }
            self.before = self.marks();
            self.move_pinned(i, to);
        } else {
            let (divider, _) = self.divider_flags();
            let lay = layout(&divider, self.win_w, base, mag, gap, 0.0, 0.0);
            match self.cells.iter().position(|c| c.is_none()) {
                Some(k) if x < lay[k].0 => {}
                _ => return,
            }
            let to = self.drop_slot(i, x).min(self.cfg.items.len());
            let it = &self.items[i];
            self.cfg.items.insert(to, format!("{}|{}", it.label, it.path));
            self.repin();
        }
        self.drag = self.items.iter().position(|it| it.key == key);
        self.glide(gfx);
        // (the one in the hand is not on its way anywhere)
        self.glides.remove(&key);
        if self.drag.is_none() {
            self.end_drag(gfx, false);
        }
    }

    /// The pinned icons again from the list, with the open apps.
    fn repin(&mut self) {
        self.pinned = self.cfg.items.iter().filter(|s| !s.trim().is_empty()).map(|s| parse_item(s)).collect();
        self.refresh_items();
    }

    /// The dragged icon is let go: into its place in the row, or, away from the dock, out of it (a pinned one; an open
    /// app stays while it is open). `keep` false: everything back as it was.
    fn end_drag(&mut self, gfx: &Gfx, keep: bool) {
        let (mx, my) = self.drag_mid();
        let from = mx - self.win_w * 0.5;
        let size = self.hand_size();
        // (a hand that held still before it let go throws nothing)
        let moving = self.hand_at.take().is_some_and(|h| h.0.elapsed().as_millis() < 60);
        let v = if moving { self.hand_v } else { (0.0, 0.0) };
        let i = self.drag.take();
        let out = std::mem::take(&mut self.out);
        self.out_s.snap(0.0);
        let held = i.and_then(|i| self.items.get(i)).cloned();
        let key = i.and_then(|i| self.items.get(i)).map(|it| it.key.clone()).unwrap_or_default();
        let was = std::mem::take(&mut self.drag_was);
        match i {
            Some(i) if keep && out && i < self.cfg.items.len() && i < self.pinned.len() => {
                self.cfg.items.remove(i);
                self.repin();
                self.glide(gfx);
            }
            _ if !keep && self.cfg.items != was => {
                self.cfg.items = was.clone();
                self.repin();
                self.glide(gfx);
            }
            _ if out => {
                // (let go away from the dock, and it stays: its gap opens again)
                self.before = self.marks();
                self.cells = self.row(self.pinned.len());
                self.glide(gfx);
            }
            _ => {}
        }
        self.lift.set_target(0.0);
        if self.cfg.items != was {
            crate::config::set_value("dock", "items", &items_value(&self.cfg.items));
            share_pins(&self.pinned);
        }
        // from the hand to its place (or gone, right where it was let go)
        let (base, mag, gap, _) = self.sizes();
        let up = my - self.bar_rest().cy();
        if let Some(i) = self.items.iter().position(|it| it.key == key) {
            let (divider, _) = self.divider_flags();
            let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, self.engage);
            if let Some(l) = self.cells.iter().position(|c| *c == Some(i)).and_then(|k| lay.get(k)) {
                let x = from + self.win_w * 0.5 - l.0 - l.1 * 0.5;
                // (a grown icon's middle lies higher)
                let up = up + (l.1 - base) * 0.5;
                self.glides.insert(key, Glide::dropped(x, up, size / l.1.max(1.0), v));
            }
        } else if let Some(it) = held.filter(|_| motion_on()) {
            // (taken off the dock: it shrinks away where it was let go)
            let mut g = Glide::leaving(0.0);
            g.y.snap(up);
            g.s.value = size / base.max(1.0);
            self.gone.retain(|g| g.0.key != it.key);
            self.gone.push((it, from, g));
        }
        if self.cfg.auto_hide {
            unsafe {
                SetTimer(Some(self.hwnd), T_HIDE, 700, None);
            }
        }
        unsafe {
            // (what opened or closed meanwhile)
            SetTimer(Some(self.hwnd), T_SCAN, 800, None);
        }
        self.start_anim();
        self.draw(gfx);
    }

    /// Where the dragged pinned icon `i` belongs for a pointer at `x`: its place among the pinned
    /// icons, counted by how many of the others lie to its left (read from the resting layout).
    fn drop_slot(&self, i: usize, x: f32) -> usize {
        let (base, mag, gap, _) = self.sizes();
        let (divider, _) = self.divider_flags();
        let lay = layout(&divider, self.win_w, base, mag, gap, 0.0, 0.0);
        let np = self.pinned.len();
        let mut to = 0;
        for (k, c) in self.cells.iter().enumerate() {
            if let Some(j) = *c {
                if j < np && j != i && lay[k].0 + lay[k].1 * 0.5 < x {
                    to += 1;
                }
            }
        }
        to
    }

    /// Move pinned icon `from` to place `to`, in the shown list and in the saved list.
    fn move_pinned(&mut self, from: usize, to: usize) {
        let n = self.pinned.len();
        if from >= n || to >= n || self.cfg.items.len() != n || self.items.len() < n {
            return;
        }
        let it = self.pinned.remove(from);
        self.pinned.insert(to, it);
        let raw = self.cfg.items.remove(from);
        self.cfg.items.insert(to, raw);
        let shown = self.items.remove(from);
        self.items.insert(to, shown);
    }

    // -- the list of apps ---------------------------------------------------------------------------

    /// Where the list is (window dips): above the dock, as the menu.
    fn panel_rect(&self) -> Rect {
        let w = PICK_W.min(self.win_w - 16.0);
        Rect::new((self.win_w - w) * 0.5, self.bar_rest().y - 10.0 - self.list_h, w, self.list_h)
    }

    /// The list is open (not fading out).
    fn list_open(&self) -> bool {
        self.list.as_ref().is_some_and(|l| !l.closing)
    }

    /// Opens it: the apps the dock leaves out (to show them again), then every installed app.
    pub fn open_picker(&mut self, gfx: &Gfx) {
        let mut apps = scan_start_menu();
        // p561: Siri in the dock: Siri can be pinned like any app (its window opens from the dock)
        apps.insert(
            0,
            with_key(Item {
                label: "Siri".into(),
                path: "siri:".into(),
                exe: String::new(),
                png: None,
                pinned: false,
                hwnd: 0,
                key: String::new(),
            }),
        );
        let mut rows = Vec::with_capacity(apps.len() + 4);
        for exe in self.cfg.hide_apps.iter().filter(|e| !e.trim().is_empty()) {
            // (the app's own name and icon, when an installed one has the program's name)
            let name = nice_name(exe);
            let its =
                |a: &&Item| a.label.eq_ignore_ascii_case(&name) || file_of(&a.path).eq_ignore_ascii_case(exe.trim());
            let (label, path) = match apps.iter().find(its) {
                Some(a) => (a.label.clone(), a.path.clone()),
                None => (name, exe.clone()),
            };
            let it = Item { label, path, exe: exe.clone(), png: None, pinned: false, hwnd: 0, key: String::new() };
            rows.push(ListRow::Hidden(exe.clone(), with_key(it)));
        }
        if !rows.is_empty() {
            rows.insert(0, ListRow::Head("Not Shown in the Dock"));
        }
        rows.push(ListRow::Head("Apps"));
        rows.extend(apps.into_iter().map(ListRow::App));
        self.list = Some(AppList::new(rows));
        self.take_keys();
        self.list_s.set_params(look::COME, 1.0);
        self.list_s.set_target(1.0);
        self.engage_to = 0.0;
        self.hide_to = 0.0;
        self.start_anim();
        self.region_full = None;
        self.place(gfx);
        self.draw(gfx);
    }

    /// Closes it: it fades out. `back`: the keyboard goes back to the window it was taken from.
    fn close_list(&mut self, back: bool) {
        let Some(l) = self.list.as_mut().filter(|l| !l.closing) else { return };
        (l.closing, l.held) = (true, None);
        self.list_s.set_params(look::GO, 1.0);
        self.list_s.set_target(0.0);
        self.give_keys(back);
        self.start_anim();
    }

    /// It has faded out: its icons go, and the window is as small as before.
    fn drop_list(&mut self, gfx: &Gfx) {
        self.list = None;
        let items = &self.items;
        self.icons.retain(|k, _| items.iter().any(|i| &i.key == k));
        self.region_full = None;
        self.place(gfx);
        if self.cfg.auto_hide {
            unsafe {
                SetTimer(Some(self.hwnd), T_HIDE, 700, None);
            }
        }
    }

    /// The icons of the rows that can be seen now. (p612: a few a frame: Windows takes a while for each, and the list stood
    /// still until all of them were there, as it opened and at every turn of the wheel.)
    fn load_list_icons(&mut self) {
        let high = self.list_h - LIST_TOP;
        let Some(l) = self.list.as_mut() else { return };
        l.more = false;
        let (dir, t0) = (icons_dir(), Instant::now());
        let mut y = -l.scroll.at(high);
        for row in &l.rows {
            if let ListRow::Hidden(_, it) | ListRow::App(it) = row {
                if y + PICK_ROW > 0.0 && y < high && !self.icons.contains_key(&it.key) {
                    if t0.elapsed().as_millis() >= 6 {
                        l.more = true;
                        break;
                    }
                    self.icons.insert(it.key.clone(), load_icon(it, &dir));
                }
            }
            y += row.height();
        }
    }

    /// How far it can be scrolled.
    fn scroll_most(&self) -> f32 {
        let all: f32 = self.list.as_ref().map_or(0.0, |l| l.rows.iter().map(|r| r.height()).sum());
        (all + LIST_END - (self.list_h - LIST_TOP)).max(0.0)
    }

    /// The wheel turned it by `d` (dips; `fine`: in the small steps of a touchpad).
    fn scroll_by(&mut self, d: f32, fine: bool) {
        let most = self.scroll_most();
        if let Some(l) = self.list.as_mut() {
            l.wheeled = true;
            l.scroll.turn(d, fine, most);
        }
        self.start_anim();
    }

    /// What is at (x, y) (window dips) in the list.
    fn list_spot(&self, x: f32, y: f32) -> Option<Spot> {
        let l = self.list.as_ref().filter(|l| !l.closing)?;
        let pw = self.panel_rect();
        if list_done(pw).contains(x, y) {
            return Some(Spot::Done);
        }
        if let Some(b) = list_bar(pw, l) {
            if x >= pw.right() - 14.0 && x <= pw.right() && y >= pw.y + LIST_TOP && y <= pw.bottom() {
                // (beside the thumb: it jumps under the pointer)
                return Some(Spot::Bar(if y >= b.y && y <= b.bottom() { y - b.y } else { b.h * 0.5 }));
            }
        }
        if y < pw.y + LIST_TOP || y > pw.bottom() || x < pw.x + 8.0 || x > pw.right() - 14.0 {
            return None;
        }
        let mut at = pw.y + LIST_TOP - l.scroll.at(pw.h - LIST_TOP);
        for (i, row) in l.rows.iter().enumerate() {
            let h = row.height();
            if y >= at && y < at + h {
                return (!matches!(row, ListRow::Head(_))).then_some(Spot::Row(i));
            }
            at += h;
        }
        None
    }

    /// The pointer moved over it (or drags its scroll bar). True when that changed something to be seen.
    fn list_point(&mut self, x: f32, y: f32) -> bool {
        if self.list.is_none() {
            return false;
        }
        let (at, most, pw) = (self.list_spot(x, y), self.scroll_most(), self.panel_rect());
        let Some(l) = self.list.as_mut().filter(|l| !l.closing) else { return false };
        if let (Some(Spot::Bar(grab)), Some(b)) = (l.held, list_bar(pw, l)) {
            let (top, way) = (pw.y + LIST_TOP, pw.bottom() - LIST_END - (pw.y + LIST_TOP) - b.h);
            l.scroll.jump(((y - grab - top) / way.max(1.0) * most).clamp(0.0, most));
            return true;
        }
        l.point(at)
    }

    /// Does what `at` is for: "Done", or a row (an app into the dock or out of it, a hidden one shown again).
    fn list_do(&mut self, gfx: &Gfx, at: Option<Spot>) {
        match at {
            Some(Spot::Done) => self.close_list(true),
            Some(Spot::Row(i)) => {
                let Some(l) = self.list.as_mut() else { return };
                match l.rows.get(i) {
                    Some(ListRow::App(it)) => {
                        let (name, path) = (it.label.clone(), it.path.clone());
                        self.toggle_pin(gfx, name, path);
                    }
                    Some(ListRow::Hidden(exe, _)) => {
                        let exe = exe.clone();
                        l.rows.remove(i);
                        // (the last one: its heading goes too)
                        if matches!((l.rows.first(), l.rows.get(1)), (Some(ListRow::Head(_)), Some(ListRow::Head(_)))) {
                            l.rows.remove(0);
                        }
                        (l.hot, l.lit, l.down) = (None, None, None);
                        self.cfg.hide_apps.retain(|e| !e.eq_ignore_ascii_case(&exe));
                        crate::config::set_value("dock", "hide_apps", &items_value(&self.cfg.hide_apps));
                        let most = self.scroll_most();
                        if let Some(l) = self.list.as_mut() {
                            l.scroll.fit(most);
                        }
                        self.start_anim();
                        if self.refresh_items() {
                            self.glide(gfx);
                        }
                        self.draw(gfx);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A key while the list is open (`again`: held down).
    fn list_key(&mut self, gfx: &Gfx, k: u16, again: bool) {
        let page = self.list_h - LIST_TOP - PICK_ROW;
        let Some(l) = self.list.as_ref() else { return };
        let rows: Vec<usize> =
            l.rows.iter().enumerate().filter(|(_, r)| !matches!(r, ListRow::Head(_))).map(|(i, _)| i).collect();
        let Some(last) = rows.len().checked_sub(1) else { return };
        let at = match l.hot {
            Some(Spot::Row(i)) => rows.iter().position(|r| *r == i),
            _ => None,
        };
        let many = (page / PICK_ROW) as usize;
        let to = match VIRTUAL_KEY(k) {
            VK_DOWN => at.map_or(0, |i| (i + 1).min(last)),
            VK_UP => at.map_or(last, |i| i.saturating_sub(1)),
            VK_NEXT => at.map_or(0, |i| (i + many).min(last)),
            VK_PRIOR => at.map_or(0, |i| i.saturating_sub(many)),
            VK_HOME => 0,
            VK_END => last,
            VK_ESCAPE => return self.close_list(true),
            VK_RETURN | VK_SPACE if !again => return self.list_do(gfx, l.hot),
            _ => return,
        };
        // (the row it goes to is scrolled into sight; to the first one, its heading too)
        let row = rows[to];
        let y: f32 = if to == 0 { 0.0 } else { l.rows[..row].iter().map(|r| r.height()).sum() };
        let end: f32 = l.rows[..=row].iter().map(|r| r.height()).sum::<f32>() + LIST_END;
        let (now, high) = (l.scroll.to(), self.list_h - LIST_TOP);
        let want = if y < now { y } else { now.max(end - high) };
        let most = self.scroll_most();
        if let Some(l) = self.list.as_mut() {
            l.wheeled = false;
            l.point(Some(Spot::Row(row)));
            l.scroll.go(want, most);
        }
        self.start_anim();
    }

    fn toggle_pin(&mut self, gfx: &Gfx, name: String, path: String) {
        let mut items = self.cfg.items.clone();
        let before = items.len();
        items.retain(|s| {
            let p = parse_item(s);
            !(p.label.eq_ignore_ascii_case(&name) || p.path.eq_ignore_ascii_case(&path))
        });
        if items.len() == before {
            let target = resolve_lnk(&path).filter(|t| t.to_ascii_lowercase().ends_with(".exe")).unwrap_or(path);
            items.push(format!("{name}|{target}"));
        }
        self.cfg.items = items;
        crate::config::set_value("dock", "items", &items_value(&self.cfg.items));
        self.pinned = self.cfg.items.iter().filter(|s| !s.trim().is_empty()).map(|s| parse_item(s)).collect();
        self.refresh_items();
        self.glide(gfx);
        self.draw(gfx);
    }

    /// A new icon file was chosen (or removed): load every icon again.
    pub fn reload_icons(&mut self, gfx: &Gfx) {
        self.icons.clear();
        ICON_GEN.fetch_add(1, Ordering::Relaxed);
        self.draw(gfx);
    }

    /// The pinned list as the dock currently has it.
    pub fn items_cfg(&self) -> Vec<String> {
        self.cfg.items.clone()
    }

    fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        if self.hide_t > 0.3 {
            return None;
        }
        let (base, mag, gap, _) = self.sizes();
        let (divider, _) = self.divider_flags();
        let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, self.engage);
        hit(&lay, &self.cells, self.bar_rest(), base, x, y)
    }

    /// The bar as it is at rest (it keeps this size and place while the icons grow).
    fn bar_rest(&self) -> Rect {
        let (base, _, gap, pad) = self.sizes();
        let icons = self.cells.iter().filter(|c| c.is_some()).count();
        let w = row_w(icons, self.cells.len(), base, gap) + 2.0 * end_pad(base);
        let h = base + 2.0 * pad;
        Rect::new((self.win_w - w) * 0.5, self.win_h - self.foot() - h, w, h)
    }

    /// The bar in its place, `half` wide to each side.
    fn bar_of(&self, half: f32) -> Rect {
        let bar = self.bar_rest();
        Rect::new(self.win_w * 0.5 - half, bar.y, 2.0 * half, bar.h)
    }

    /// The widest the bar is until the row has settled: where a click still belongs to the dock.
    fn bar_room(&self) -> Rect {
        self.bar_of(self.hold.max(self.bar_rest().w * 0.5))
    }

    /// The bar as it is drawn: p612: it grows and draws in together with its icons (it changed its size in one step).
    /// p633: and with them as they grow under the pointer: its ends stay as far from the first and the last one.
    fn bar_now(&self, lay: &[(f32, f32)]) -> Rect {
        let bar = self.bar_of((self.bar_rest().w * 0.5 + self.wide.value).max(1.0));
        let (Some(a), Some(b)) = (lay.first(), lay.last()) else { return bar };
        let rest = self.bar_rest();
        let end = end_pad(self.sizes().0);
        let (l, r) = (a.0 - end - rest.x, b.0 + b.1 + end - rest.right());
        Rect::new(bar.x + l, bar.y, (bar.w - l + r).max(1.0), bar.h)
    }

    /// The pointer at (x, y) is on the dock: on its bar (down to the edge of the screen) or on an icon grown out of it.
    fn over(&self, x: f32, y: f32) -> bool {
        let bar = self.bar_rest();
        (y >= bar.y - 2.0 && x >= bar.x - 4.0 && x <= bar.right() + 4.0) || self.item_at(x, y).is_some()
    }

    /// Hide the dock from screen copies (or show it again): the glass edge copies the screen behind it, and the
    /// copy must not show the dock itself. Needs Windows 10 version 2004 or newer; when that fails the edge is off.
    fn set_excl(&mut self, on: bool) {
        if self.excl == on {
            return;
        }
        let how = if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        crate::glasscap::diag(format_args!(
            "the dock put itself {} screen copies",
            if on { "out of" } else { "back into" }
        ));
        match unsafe { SetWindowDisplayAffinity(self.hwnd, how) } {
            Ok(()) => self.excl = on,
            Err(e) => {
                if on {
                    crate::log!("dock: cannot hide the dock from screen copies here ({e}); the bending edge stays off");
                }
            }
        }
    }

    /// Look at the screen behind the bar again (a few times a second, and soon after the bar changed size) and
    /// make a new glass edge from it, on a thread of its own; nothing is done while the screen looks the same.
    fn glass_tick(&mut self) {
        if self.glass_busy
            || self.glass.is_some()
            || self.anim_on
            || !self.excl
            || !self.shown
            || self.hide_t > 0.02
            || self.win_px.2 == 0
        {
            return;
        }
        // the glass edge is made for the resting bar (it never changes size now)
        let bar = self.bar_rest();
        let sc = self.scale;
        let (wx, wy) = ((bar.x * sc).round() as i32, (bar.y * sc).round() as i32);
        let (bw, bh) = ((bar.w * sc).round() as i32, (bar.h * sc).round() as i32);
        let prev = if self.glass.is_some() && self.glass_key == Some((bw, bh)) { self.glass_sum } else { 0 };
        let (sx, sy) = (self.win_px.0 + wx, self.win_px.1 + wy);
        let (radius, tune) = (bar.h * ROUND * sc, self.tune);
        let (tx, hwnd) = (self.glass_tx.clone(), self.hwnd.0 as isize);
        self.glass_busy = true;
        std::thread::spawn(move || {
            let out = crate::refract::bar_rim(sx, sy, bw, bh, radius, sc, tune, prev);
            let _ = tx.send((out, bar, wx, wy, (bw, bh)));
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DOCK_GLASS, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// A new glass edge is ready: upload it and draw.
    fn glass_take(&mut self, gfx: &Gfx) {
        self.glass_busy = false;
        let mut redraw = false;
        while let Ok((out, bar, wx, wy, key)) = self.glass_rx.try_recv() {
            let Some(out) = out else { continue };
            self.glass_key = Some(key);
            if let Some(rim) = out.rim {
                let pic = self.res.rim_pic(wx + rim.x0, wy + rim.y0, rim.w, rim.h, rim.step, &rim.px, self.scale);
                if let Some(pic) = pic {
                    self.glass = Some((pic, bar));
                    self.glass_sum = out.sum;
                    redraw = true;
                }
            }
        }
        if redraw {
            // the one picture is made: no more looking at the screen
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_GLASS);
            }
            self.draw(gfx);
        }
    }

    /// p617: where the pointer is over the icons at this very frame (its messages come later, and later still while the app is
    /// busy: the magnification lagged behind it). True when it has moved.
    fn follow_pointer(&mut self) -> bool {
        if !self.tracking || self.engage_to < 0.5 || self.drag.is_some() || self.menu_open() || self.list_open() {
            return false;
        }
        let mut pt = POINT::default();
        let ok = unsafe { GetCursorPos(&mut pt) }.is_ok();
        let (x, y) = ((pt.x - self.win_px.0) as f32 / self.scale, (pt.y - self.win_px.1) as f32 / self.scale);
        // (off the row: its own message says so, and the icons sink)
        if !ok || !self.over(x, y) || (self.mx_to == x && self.my == y) {
            return false;
        }
        let along = self.mx_to != x;
        (self.mx_to, self.px, self.my) = (x, x, y);
        if along {
            self.ptr_at = Instant::now();
        }
        along
    }

    /// Nothing moves any more: no more frames.
    fn settle(&mut self) {
        self.quiet = false;
        self.anim_on = false;
        if let Some(p) = &self.pacer {
            p.stop();
        }
        unsafe {
            // the bar has its resting size: make the glass edge for it soon
            if self.excl && self.glass.is_none() {
                SetTimer(Some(self.hwnd), T_GLASS, 60, None);
            }
        }
        if self.engage_to == 0.0 {
            self.set_region(false);
        }
    }

    fn start_anim(&mut self) {
        self.quiet = false;
        if !self.anim_on {
            self.anim_on = true;
            self.last_tick = Instant::now();
            self.motion = motion_on();
            // in step with the screen's own frames (a window timer comes unevenly, and seldom 60 times a second)
            let hwnd = crate::util::SendHwnd::new(self.hwnd);
            self.pacer.get_or_insert_with(|| crate::pacer::Pacer::new(hwnd)).start();
        }
    }

    /// Where every icon is now, before the row changes: its key, its middle counted from the middle of the window
    /// (on its way or not), and the item. Then half the width of the bar.
    fn marks(&self) -> Marks {
        if self.win_px.2 == 0 || !self.shown || self.hide_t > 0.5 || !motion_on() {
            return (Vec::new(), 0.0);
        }
        // (p612: as large as they are drawn now, and the divider too: nothing jumps when an app opens under the pointer)
        let (base, mag, gap, _) = self.sizes();
        let (divider, _) = self.divider_flags();
        let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, self.engage);
        let at = self
            .cells
            .iter()
            .zip(&lay)
            .filter_map(|(c, l)| {
                let it = match c {
                    Some(i) => self.items.get(*i)?.clone(),
                    None => line_item(),
                };
                let off = self.glides.get(&it.key).map_or(0.0, |g| g.x.value);
                Some((it.key.clone(), l.0 + l.1 * 0.5 - self.win_w * 0.5 + off, it))
            })
            .collect();
        (at, (self.bar_rest().w * 0.5 + self.wide.value).max(1.0))
    }

    /// The row changed (an app opened or closed, an icon was moved, added or taken away): every icon glides from where it
    /// was (`before`, from `marks`) to its new place, a new one grows in, one that left shrinks away, and the bar grows or
    /// draws in with them. The window is wide enough for both from the start, and only gets narrower once the icons have
    /// closed up, so nothing is ever cut off.
    fn glide(&mut self, gfx: &Gfx) {
        let (old, half) = std::mem::take(&mut self.before);
        self.region_full = None;
        if old.is_empty() {
            self.hold = 0.0;
            self.wide.snap(0.0);
            self.place(gfx);
            self.glides.clear();
            self.gone.clear();
            self.dots.clear();
            return;
        }
        self.load_icons();
        self.hold = self.hold.max(half);
        self.place(gfx);
        let (base, mag, gap, _) = self.sizes();
        let (divider, _) = self.divider_flags();
        let lay = layout(&divider, self.win_w, base, mag, gap, self.mx, self.engage);
        // (every place of the new row: its key, where its middle is now, and half its width)
        let now: Vec<(String, f32, f32)> = self
            .cells
            .iter()
            .zip(&lay)
            .filter_map(|(c, l)| {
                let key = match c {
                    Some(i) => self.items.get(*i)?.key.clone(),
                    None => LINE.to_string(),
                };
                Some((key, l.0 + l.1 * 0.5 - self.win_w * 0.5, l.1 * 0.5))
            })
            .collect();
        let was = |key: &str| old.iter().find(|o| o.0 == key).map(|o| o.1);
        for (k, (key, at, _)) in now.iter().enumerate() {
            match was(key) {
                // (one still on its way keeps its speed and turns toward the new place)
                Some(o) if (o - at).abs() > 0.5 || self.glides.contains_key(key) => {
                    self.glides.entry(key.clone()).or_insert_with(|| Glide::new(0.0, 0.0, 1.0)).x.value = o - at;
                }
                Some(_) => {}
                None => {
                    // (p612: a new one comes out of the gap that opens for it, beside its neighbour)
                    let from = beside(now[..k].iter().rev().find_map(|n| Some((was(&n.0)?, n.2))), 1.0, gap)
                        .or_else(|| beside(now[k + 1..].iter().find_map(|n| Some((was(&n.0)?, n.2))), -1.0, gap));
                    self.glides.insert(key.clone(), Glide::new(from.unwrap_or(*at) - at, 0.0, 0.0));
                }
            }
        }
        for (i, (key, at, it)) in old.iter().enumerate() {
            let there = match key == LINE {
                true => now.iter().any(|n| n.0 == LINE),
                false => self.items.iter().any(|i| i.key == *key),
            };
            if !there {
                self.glides.remove(key);
                // (and one that left goes into the gap that closes)
                let place = |o: &(String, f32, Item)| now.iter().find(|n| n.0 == o.0).map(|n| (n.1, n.2));
                let to = beside(old[..i].iter().rev().find_map(place), 1.0, gap)
                    .or_else(|| beside(old[i + 1..].iter().find_map(place), -1.0, gap));
                self.gone.push((it.clone(), *at, Glide::leaving(to.unwrap_or(*at) - at)));
            }
        }
        let rest = self.bar_rest().w * 0.5;
        self.wide.value = half - rest;
        self.wide.set_target(0.0);
        if self.hold <= rest + 0.5 {
            self.hold = 0.0;
        }
        self.start_anim();
    }

    /// One animation frame: the pointer and the grow factor ease toward where they should be, the icons that move
    /// glide on.
    fn step(&mut self, gfx: &Gfx) {
        // ease by elapsed time so the speed is the same whatever the screen's rhythm
        let now = crate::pacer::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.066);
        self.last_tick = now;
        let moved = self.follow_pointer();
        if self.quiet && !moved {
            if self.ptr_at.elapsed() >= crate::pacer::TAIL {
                self.settle();
            }
            return;
        }
        self.quiet = false;
        // the icons grow and sink on a spring; once the pointer is on the row they follow it exactly
        // (p612: they ran after it, always a little behind)
        if self.engage_s.target != self.engage_to {
            let pace = if self.engage_to > 0.5 { LENS_IN } else { motion::LEAVE };
            self.engage_s.set_params(pace.0, pace.1);
            self.engage_s.set_target(self.engage_to);
        }
        // (animations off in Windows: everything is in its place at once)
        if !self.motion {
            for s in [
                &mut self.engage_s,
                &mut self.lag,
                &mut self.wide,
                &mut self.lift,
                &mut self.out_s,
                &mut self.press_s,
                &mut self.tip_s,
                &mut self.tip_x,
                &mut self.tip_w,
                &mut self.menu_s,
                &mut self.list_s,
            ] {
                s.finish();
            }
            self.hide_s.snap(self.hide_to);
            self.glides.clear();
            self.gone.clear();
            self.dots.clear();
            if let Some(m) = self.dmenu.as_mut() {
                m.glow.finish();
            }
            if let Some(l) = self.list.as_mut() {
                l.glow.finish();
                l.press.finish();
            }
        }
        for s in [
            &mut self.engage_s,
            &mut self.lag,
            &mut self.wide,
            &mut self.lift,
            &mut self.out_s,
            &mut self.press_s,
            &mut self.tip_s,
            &mut self.tip_x,
            &mut self.tip_w,
            &mut self.menu_s,
            &mut self.list_s,
        ] {
            s.step(dt);
        }
        self.engage = self.engage_s.value.clamp(0.0, 1.0);
        self.mx = self.mx_to + self.lag.value;
        if self.hide_t != self.hide_to || self.hide_s.velocity != 0.0 {
            // a spring that never overshoots: it starts gently, and turned round on its way it slows down first
            if self.hide_s.target != self.hide_to {
                self.hide_s.set_target(self.hide_to);
            }
            self.hide_s.step(dt);
            self.hide_t = self.hide_s.value;
            if self.hide_t == self.hide_to {
                self.region_full = None;
                self.set_region(self.engage_to > 0.0);
            }
        }
        if let Some(m) = self.dmenu.as_mut() {
            m.glow.step(dt);
        }
        // (the list glides to where it was scrolled; the row that comes under a pointer lying still is lit)
        let mut turned = false;
        if let Some(l) = self.list.as_mut() {
            l.glow.step(dt);
            l.press.step(dt);
            turned = l.scroll.step(dt) && l.wheeled && l.held.is_none();
        }
        if turned {
            let at = self.list_spot(self.px, self.my);
            if let Some(l) = self.list.as_mut() {
                l.point(at);
            }
        }
        if self.menu_s.value < 0.01 && self.dmenu.as_ref().is_some_and(|m| m.closing) {
            // faded out: the window is as small as before
            self.dmenu = None;
            self.menu_s.snap(0.0);
            self.region_full = None;
            self.place(gfx);
            if self.cfg.auto_hide {
                unsafe {
                    SetTimer(Some(self.hwnd), T_HIDE, 700, None);
                }
            }
        }
        if self.list_s.value < 0.01 && self.list.as_ref().is_some_and(|l| l.closing) {
            self.list_s.snap(0.0);
            self.drop_list(gfx);
        }
        self.glides.retain(|_, g| {
            g.step(dt);
            !(at_rest(&g.x) && at_rest(&g.y) && at_rest(&g.s))
        });
        self.gone.retain_mut(|(_, _, g)| {
            g.step(dt);
            g.s.value > 0.02
        });
        self.dots.retain(|_, d| {
            d.step(dt);
            !at_rest(d)
        });
        let items = &self.items;
        let starts = start_step(dt, |key| items.iter().any(|it| it.key == key && it.hwnd != 0));
        if (self.hold > 0.0 || (self.roomy && self.drag.is_none()))
            && self.wide.value.abs() < 0.5
            && self.gone.iter().all(|g| g.2.near())
            && self.glides.values().all(|g| g.near())
        {
            // everything has closed up: now the window draws in
            self.hold = 0.0;
            self.roomy = self.drag.is_some();
            self.region_full = None;
            self.place(gfx);
        }
        self.draw(gfx);
        // (looked at after drawing: nothing is drawn once more when everything already rests)
        let calm = [
            &self.engage_s,
            &self.lag,
            &self.wide,
            &self.lift,
            &self.out_s,
            &self.press_s,
            &self.tip_s,
            &self.tip_x,
            &self.tip_w,
            &self.menu_s,
            &self.list_s,
        ];
        if calm.into_iter().all(at_rest)
            && self.engage_s.target == self.engage_to
            && self.hide_t == self.hide_to
            && self.glides.is_empty()
            && self.gone.is_empty()
            && self.dots.is_empty()
            && self.dmenu.as_ref().is_none_or(|m| at_rest(&m.glow))
            && self.list.as_ref().is_none_or(|l| {
                l.scroll.rests() && list_bar_rests(l) && at_rest(&l.glow) && at_rest(&l.press) && !l.more
            })
            && !starts
        {
            if self.tracking && self.engage_to > 0.5 && self.ptr_at.elapsed() < crate::pacer::TAIL {
                self.quiet = true;
            } else {
                self.settle();
            }
        }
    }

    /// p612: the wheel turned by `d` notches over icon `i`: that app's next window comes to the front (rolled down), or the
    /// one before (rolled up); the name over the icon says which. An app that is not in front comes there first. Minimized
    /// windows stay where they are, unless the app has no other.
    fn wheel_windows(&mut self, i: usize, d: f32) {
        let now = Instant::now();
        let since = |t: Option<Instant>| t.map_or(u128::MAX, |t| now.duration_since(t).as_millis());
        if since(self.wheel.1) > 400 {
            self.wheel.0 = 0.0;
        }
        self.wheel.0 += d;
        self.wheel.1 = Some(now);
        if self.wheel.0.abs() < 0.99 {
            return;
        }
        // (one window a notch, and a flick of a touchpad does not race through all of them)
        let by = if self.wheel.0 < 0.0 { 1 } else { -1 };
        self.wheel.0 = 0.0;
        if since(self.wheel.2) < 130 {
            return;
        }
        let Some((key, exe, own)) =
            self.items.get(i).filter(|it| it.hwnd != 0).map(|it| (it.key.clone(), it.exe.clone(), it.hwnd))
        else {
            return;
        };
        // (p621: an app without a program's file: the windows that are its)
        let all = if exe.is_empty() { app_windows_of(own) } else { windows_of(&exe) };
        let up: Vec<isize> =
            all.iter().copied().filter(|h| !unsafe { IsIconic(HWND(*h as *mut _)) }.as_bool()).collect();
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        let to = match (next_window(&up, front, by), all.first()) {
            (Some(h), _) => h,
            (None, Some(h)) if up.is_empty() => *h,
            _ => return,
        };
        self.wheel.2 = Some(now);
        if !crate::genie::restore(to) {
            sys::activate_window(to);
        }
        let words = title_of(to);
        // (p628: the wheel wants the name now: it says which window came)
        if self.tip_wait.0 == key {
            self.tip_wait.1 = true;
        }
        if !words.is_empty() {
            self.tip_key.clone_from(&key);
            self.tip_words = Some(words);
        }
        self.start_anim();
    }

    fn activate(&mut self, gfx: &Gfx, i: usize) {
        let Some(mut it) = self.items.get(i).cloned() else { return };
        // p612: (its window was closed since the last look: a click did nothing then)
        if it.hwnd != 0 && !unsafe { IsWindow(Some(HWND(it.hwnd as *mut _))) }.as_bool() {
            if self.refresh_items() {
                self.glide(gfx);
            }
            match self.items.iter().find(|n| n.key == it.key) {
                Some(n) => it = n.clone(),
                None => return,
            }
        }
        // p561: Siri's icon opens the Siri window (outside the app's borrow)
        // (p621: one that is open is brought back out of its icon or to the front, as any app; this app's Settings the same)
        let own = match it.path.to_ascii_lowercase().as_str() {
            "siri:" => Some(12),
            OWN_SETTINGS => Some(CMD_OWN_SETTINGS),
            _ => None,
        };
        if let Some(cmd) = own.filter(|_| it.hwnd == 0) {
            MENU_JOB.with(|j| *j.borrow_mut() = Some((cmd, None, String::new())));
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_DOCK_CMD, WPARAM(0), LPARAM(0));
            }
            return;
        }
        // p561: an app hidden from the menu comes back
        if it.hwnd != 0 && unhide_app(it.hwnd) {
            return;
        }
        if it.hwnd != 0 {
            // a minimized window pours back out of its icon (the genie effect), any other comes to the front
            if !crate::genie::restore(it.hwnd) {
                sys::activate_window(it.hwnd);
            }
        } else {
            sys::shell_open(&it.path);
            // the icon hops until the app's window is there (as on a Mac)
            if motion_on() {
                start_begin(&it.key, it.exe.is_empty());
            }
            // look again soon, the new window should show its dot
            unsafe {
                SetTimer(Some(self.hwnd), T_SCAN, 600, None);
            }
            self.start_anim();
        }
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_SCAN);
            let _ = KillTimer(Some(self.hwnd), T_HIDE);
            let _ = KillTimer(Some(self.hwnd), T_GLASS);
            let _ = KillTimer(Some(self.hwnd), T_WATCH);
            if let Some(h) = self.hook.take() {
                let _ = UnhookWinEvent(h);
            }
            // p561: windows hidden from the menu come back
            unhide_all();
            DOCK_HWND.store(0, Ordering::Relaxed);
            if self.cfg.hide_taskbar {
                crate::taskbar::recover_taskbar();
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// It is where it should be and stands still.
fn at_rest(s: &Spring) -> bool {
    s.value == s.target && s.velocity == 0.0
}

/// p612: where the gap beside a neighbour begins, whose middle is at `n.0` and which is `n.1` wide to each side: on its right
/// (`side` 1) or its left (-1).
fn beside(n: Option<(f32, f32)>, side: f32, gap: f32) -> Option<f32> {
    n.map(|(at, half)| at + side * (half + gap * 0.5))
}

/// p612: the window to go to from the one in front, `by` further (1) or back (-1), round the ends. `up`: the app's windows,
/// the topmost first; when none of them is in front, that one. None: there is no other.
fn next_window(up: &[isize], front: isize, by: isize) -> Option<isize> {
    // (always the same round, whichever of them has just come to the front)
    let mut round = up.to_vec();
    round.sort_unstable();
    let to = match round.iter().position(|h| *h == front) {
        Some(at) => round[(at as isize + by).rem_euclid(round.len() as isize) as usize],
        None => *up.first()?,
    };
    (to != front).then_some(to)
}

/// The room under the last row of the list of apps, so it clears the round corners.
const LIST_END: f32 = 12.0;

/// The list's "Done" button, in the list `pw`.
fn list_done(pw: Rect) -> Rect {
    Rect::new(pw.right() - 80.0, pw.y + 13.0, 64.0, 28.0)
}

/// The thumb of the list's scroll bar (None: all of it is to be seen).
fn list_bar(pw: Rect, l: &AppList) -> Option<Rect> {
    let high = pw.h - LIST_TOP;
    let all: f32 = l.rows.iter().map(|r| r.height()).sum::<f32>() + LIST_END;
    if all <= high {
        return None;
    }
    let way = high - LIST_END;
    let h = (way * high / all).max(28.0);
    let y = pw.y + LIST_TOP + (way - h) * (l.scroll.at(high) / (all - high)).clamp(0.0, 1.0);
    Some(Rect::new(pw.right() - 10.0, y, 5.0, h))
}

/// p635: how much of the list's scroll bar the pointer brings up, and how much its scrolling does (0 - 1), softly.
fn list_bar_k(l: &AppList) -> (f32, f32) {
    let on = matches!(l.held, Some(Spot::Bar(_))) || (l.held.is_none() && matches!(l.hot, Some(Spot::Bar(_))));
    let k = |of, on| motion::soft(motion::Who::Dock, (of, 0), f32::from(u8::from(on)), motion::SNAPPY).clamp(0.0, 1.0);
    (k("list bar", on), k("list runs", !l.scroll.rests()))
}

/// It does not come or go any more.
fn list_bar_rests(l: &AppList) -> bool {
    list_bar_k(l);
    !motion::turning(motion::Who::Dock)
}

/// What is on the glass of the list of apps.
fn draw_list(p: &mut Painter, pw: Rect, l: &AppList, icons: &HashMap<String, Option<ImageData>>, pinned: &[Item]) {
    let white = Color::white(1.0);
    p.text(LIST_NAME, Rect::new(pw.x + 18.0, pw.y + 12.0, pw.w - 110.0, 30.0), &TextStyle::new(15.0, white).semibold());
    // (a button darkens while it is held, as the icons of the dock do, and lights up a little under the pointer)
    let shade = |p: &Painter, r: Rect, rad: f32, at: Spot| {
        let k = l.deep(at);
        if k > 0.01 {
            p.fill_rounded(r, rad, Color::black(0.18 * k));
        }
    };
    let done = list_done(pw);
    // (p612: and gives a little, as every button of the app)
    let was = p.push_scale(motion::press_scale(done.w, l.deep(Spot::Done)), done.cx(), done.cy());
    p.fill_rounded(done, 14.0, Color::white(0.90 + 0.10 * l.light(Spot::Done)));
    shade(p, done, 14.0, Spot::Done);
    p.text("Done", done, &TextStyle::new(13.0, Color::rgba(0.08, 0.08, 0.10, 1.0)).semibold().center());
    p.pop_local(was);
    let view = Rect::new(pw.x, pw.y + LIST_TOP, pw.w, pw.h - LIST_TOP);
    let rad = look::LIST_RAD;
    let round = p.push_round_clip(Rect::new(pw.x, view.y - rad, pw.w, view.h + rad), rad);
    p.push_clip(view);
    let seen = p.alpha;
    let small = TextStyle::new(12.0, white).semibold();
    let mut y = view.y - l.scroll.at(view.h);
    for (i, row) in l.rows.iter().enumerate() {
        let h = row.height();
        let r = Rect::new(pw.x + 8.0, y + 1.0, pw.w - 22.0, h - 2.0);
        y += h;
        if y <= view.y || r.y >= view.bottom() {
            continue;
        }
        // (a row going under the edge fades with the last of it)
        let there = (y.min(view.bottom()) - (y - h).max(view.y)) / h;
        p.alpha = seen * (there * 1.25).min(1.0);
        let (it, word) = match row {
            ListRow::Head(words) => {
                p.text(words, Rect::new(r.x + 10.0, r.y + 4.0, r.w - 20.0, r.h - 4.0), &small);
                continue;
            }
            ListRow::Hidden(_, it) => (it, "Show"),
            ListRow::App(it) => {
                let on = pinned
                    .iter()
                    .any(|q| q.label.eq_ignore_ascii_case(&it.label) || q.path.eq_ignore_ascii_case(&it.path));
                (it, if on { "Remove" } else { "Add" })
            }
        };
        let light = l.light(Spot::Row(i));
        if light > 0.01 {
            p.fill_rounded(r, look::LIST_ROW, Color::white(0.10 * light));
        }
        shade(p, r, look::LIST_ROW, Spot::Row(i));
        let ir = Rect::new(r.x + 8.0, r.y + (r.h - 26.0) * 0.5, 26.0, 26.0);
        match icons.get(&it.key).and_then(|o| o.as_ref()) {
            Some(img) => p.image(img, ir, 0.0, 1.0),
            None => p.fill_rounded(ir, 7.0, Color::white(0.14)),
        }
        p.text(&it.label, Rect::new(r.x + 46.0, r.y, r.w - 46.0 - 84.0, r.h), &look::words());
        let pill = Rect::new(r.right() - 76.0, r.cy() - 12.0, 68.0, 24.0);
        p.fill_rounded(pill, 12.0, Color::black(0.22));
        p.text(word, pill, &small.center());
    }
    p.alpha = seen;
    if l.rows.len() < 3 {
        let r = Rect::new(view.x, view.y + 60.0, view.w, 30.0);
        p.text("No Apps Found", r, &TextStyle::new(13.0, white).center());
    }
    p.pop_clip();
    if round {
        p.pop_round_clip();
    }
    if let Some(b) = list_bar(pw, l) {
        // (p635: not there until the pointer is at it or the list moves, as the launcher's; under the pointer it is as wide as its groove, a
        // breath of white on the list's own glass)
        let (near, runs) = list_bar_k(l);
        let a = near.max(runs);
        if a > 0.004 {
            let w = 5.0 + 3.0 * near;
            let x = b.right() - w + 2.0 * near;
            let whole = Rect::new(b.right() - 6.0, pw.y + LIST_TOP, 8.0, pw.h - LIST_TOP - LIST_END);
            p.fill_rounded(whole, 4.0, Color::white(0.10 * near));
            p.fill_rounded(Rect::new(x, b.y, w, b.h), w * 0.5, Color::white((0.46 + 0.14 * near) * a));
        }
    }
}

/// `r` with `k` (0 - 1) of an icon there, round its own middle (past 1: one just let go of, still larger).
/// (p612: it grows from nothing, as the gap for it opens: from half its size it lay over the icon beside it at first)
fn grown(r: Rect, k: f32) -> Rect {
    let s = r.w * k.clamp(0.0, 3.0);
    Rect::centered(r.cx(), r.cy(), s, s)
}

/// How see-through an icon in the hand is.
const IN_HAND: f32 = 0.14;

/// The words of an icon's name, and how wide its pill is.
fn name_style() -> TextStyle {
    // (p632: Apple's plain weight)
    TextStyle::new(13.0, Color::white(0.96)).center()
}

fn name_w(p: &mut Painter, text: &str) -> f32 {
    // (p632: 13 points on each side, as Apple's)
    p.measure(text, &name_style()).0 + 26.0
}

/// A name over an icon whose top is at `at` (its middle, its top): `wide` is the width its words need and the one its pill
/// has now, `seen` (0 - 1) how much of it is there.
fn draw_name(p: &mut Painter, win_w: f32, at: (f32, f32), wide: (f32, f32), text: &str, seen: f32) {
    let (w, h) = (wide.1.max(26.0), 26.0);
    let was = p.alpha;
    p.alpha = was * seen;
    let x = (at.0 - w * 0.5).clamp(4.0, (win_w - w - 4.0).max(4.0));
    // (p632: with room for its pointer: Apple's name stands 18 points over the icon it can see)
    let pill = Rect::new(x, (at.1 - h - NAME_UP).max(2.0), w, h);
    let tip =
        at.0.clamp(pill.x + h * 0.5 + NAME_TIP, (pill.right() - h * 0.5 - NAME_TIP).max(pill.x + h * 0.5 + NAME_TIP));
    let tip = if w < h + 2.0 * NAME_TIP { pill.cx() } else { tip };
    let words = if name_w(p, text) > wide.0 + 0.5 {
        Rect::centered(pill.cx(), pill.cy(), wide.0 - 26.0, h)
    } else {
        Rect::centered(pill.cx(), pill.cy(), wide.0, h)
    };
    // (dark with white words on any screen)
    crate::gfx::raw(|| {
        // (p627: with the grey tint a grey like the dock's own, always)
        // (p632: one shape, so where the two meet nothing doubles)
        let whole = p.path(|b| {
            b.rounded_rect(pill, h * 0.5, true);
            name_tip(b, tip, pill.bottom(), 3.0);
        });
        if let Some(g) = &whole {
            p.fill_geometry(g, crate::menubar::plate());
        }
        // its rim runs round the pill and round the pointer, not across between them
        let (l, r) = (tip - NAME_TIP, tip + NAME_TIP);
        for part in [
            Rect::new(pill.x - 1.0, pill.y - 1.0, l - pill.x + 1.0, h + 2.0),
            Rect::new(l, pill.y - 1.0, r - l, h),
            Rect::new(r, pill.y - 1.0, pill.right() + 1.0 - r, h + 2.0),
        ] {
            p.push_clip(part);
            crate::menubar::cc_rim(p, pill, h * 0.5);
            p.pop_clip();
        }
        if let Some(g) = p.path(|b| name_edge(b, tip, pill.bottom())) {
            p.fill_geometry(&g, Color::white(0.44));
        }
        // (its pill still on the way to the width of a longer name: what is over its end does not show yet)
        let tight = w < wide.0 - 0.5;
        if tight {
            p.push_clip(pill);
        }
        p.text(text, words, &name_style());
        if tight {
            p.pop_clip();
        }
    });
    p.alpha = was;
}

/// p632: how far a name's pill is over its icon, and half the width of the pointer under it.
const NAME_UP: f32 = 14.0;
const NAME_TIP: f32 = 9.2;

/// p632: the small pointer under a name, as Apple's (measured in its own film of the dock: 18 points wide where it flares out of
/// the pill, 5.6 deep, its tip round), its middle at `x`, out of the edge at `y`; `up`: how far it reaches back into the pill.
fn name_tip(b: &crate::gfx::PathBuilder, x: f32, y: f32, up: f32) {
    b.move_to(x - NAME_TIP, y - up);
    b.line_to(x + NAME_TIP, y - up);
    b.line_to(x + NAME_TIP, y);
    b.quad_to(x + 6.2, y, x + 4.7, y + 1.5);
    b.line_to(x + 1.4, y + 4.8);
    b.quad_to(x, y + 6.2, x - 1.4, y + 4.8);
    b.line_to(x - 4.7, y + 1.5);
    b.quad_to(x - 6.2, y, x - NAME_TIP, y);
    b.close();
}

/// The line of light along that pointer's edge, one point wide, inside it.
fn name_edge(b: &crate::gfx::PathBuilder, x: f32, y: f32) {
    b.move_to(x + NAME_TIP, y);
    b.quad_to(x + 6.2, y, x + 4.7, y + 1.5);
    b.line_to(x + 1.4, y + 4.8);
    b.quad_to(x, y + 6.2, x - 1.4, y + 4.8);
    b.line_to(x - 4.7, y + 1.5);
    b.quad_to(x - 6.2, y, x - NAME_TIP, y);
    b.line_to(x - NAME_TIP, y - 1.0);
    b.quad_to(x - 5.8, y - 1.0, x - 4.0, y + 0.8);
    b.line_to(x - 0.7, y + 4.1);
    b.quad_to(x, y + 4.7, x + 0.7, y + 4.1);
    b.line_to(x + 4.0, y + 0.8);
    b.quad_to(x + 5.8, y - 1.0, x + NAME_TIP, y - 1.0);
    b.close();
}

/// An app's icon in `r`, in the look that is set (glass, clear or its own), `seen` (0 - 1) of it; its first letter when
/// it has none.
fn draw_icon(p: &mut Painter, cfg: &DockCfg, img: Option<&ImageData>, label: &str, r: Rect, seen: f32) {
    // (p609: an app's icon is the same on any glass)
    crate::gfx::raw(|| draw_icon_raw(p, cfg, img, label, r, seen))
}

fn draw_icon_raw(p: &mut Painter, cfg: &DockCfg, img: Option<&ImageData>, label: &str, r: Rect, seen: f32) {
    let was = p.alpha;
    p.alpha = was * seen;
    match img {
        // (glass icons: every icon as a tile of thick glass, the clear ones too)
        Some(img) if cfg.glass_icons && cfg.clear_icons => {
            p.image(&glass_icon(&clear_icon(img), cfg.tinted_icons), r, 0.0, 1.0)
        }
        Some(img) if cfg.glass_icons => p.image(&glass_icon(img, cfg.tinted_icons), r, 0.0, 1.0),
        Some(img) if cfg.clear_icons => p.image(&clear_icon(img), r, 0.0, 1.0),
        Some(img) => p.image(img, r, 0.0, 1.0),
        None => {
            p.fill_rounded(r, r.w * 0.24, Color::white(0.16));
            let initial: String = label.chars().next().map(|c| c.to_string()).unwrap_or_default();
            let st = TextStyle::new(r.w * 0.46, Color::white(0.92)).semibold().center();
            p.text(&initial, r, &st);
        }
    }
    p.alpha = was;
}

/// How much black lies over a pressed icon.
const PRESSED: f32 = 0.42;

thread_local! {
    /// The pressed icon's shape in black (made as it is pressed, let go once it has faded).
    static DARK: std::cell::RefCell<Option<(u64, ImageData)>> = const { std::cell::RefCell::new(None) };
}

/// No icon is pressed any more: the black shape and its copy on the graphics card go.
fn drop_shade(p: &mut Painter) {
    if let Some((_, old)) = DARK.with(|d| d.borrow_mut().take()) {
        p.forget_image(old.id);
    }
}

/// The shape of an app's icon in black over it, `k` (0 - 1) of it: the icon darkens, its see-through parts stay so.
fn draw_shade(p: &mut Painter, cfg: &DockCfg, img: Option<&ImageData>, r: Rect, k: f32) {
    let Some(img) = img else {
        p.fill_rounded(r, r.w * 0.24, Color::black(k));
        return;
    };
    let img = match (cfg.glass_icons, cfg.clear_icons) {
        (true, true) => glass_icon(&clear_icon(img), cfg.tinted_icons),
        (true, false) => glass_icon(img, cfg.tinted_icons),
        (false, true) => clear_icon(img),
        (false, false) => img.clone(),
    };
    let dark = DARK.with(|d| {
        let mut d = d.borrow_mut();
        match &*d {
            Some((id, dark)) if *id == img.id => dark.clone(),
            _ => {
                let mut px = vec![0u8; img.pixels.len()];
                for (o, i) in px.chunks_exact_mut(4).zip(img.pixels.chunks_exact(4)) {
                    o[3] = i[3];
                }
                let dark = ImageData::from_pbgra(img.width, img.height, px);
                if let Some((_, old)) = d.replace((img.id, dark.clone())) {
                    p.forget_image(old.id);
                }
                dark
            }
        }
    });
    p.image(&dark, r, 0.0, k);
}

// -- layout --------------------------------------------------------------------------------------------

/// An icon that hops while its app starts, as on a Mac, until the app is there (p619: back, as asked; from p612 on it rose
/// once and stayed up): its key, for how long it has been hopping (seconds), after which hop it stops (known once the app is
/// there: the hop in the air still lands), and whether nothing tells which window is its app's (a shortcut, a Store app, a
/// folder: it then stops as soon as some window comes to the front).
struct Start {
    key: String,
    t: f32,
    stop: Option<u32>,
    blind: bool,
}

impl Start {
    /// The app is there: this hop is the last one.
    fn land(&mut self) {
        self.stop = self.stop.or(Some((self.t / HOP) as u32 + 1));
    }

    fn done(&self) -> bool {
        self.stop.is_some_and(|n| self.t >= n as f32 * HOP)
    }
}

thread_local! {
    /// The icons whose apps are starting now. (Several at once.)
    static STARTS: std::cell::RefCell<Vec<Start>> = const { std::cell::RefCell::new(Vec::new()) };
}
thread_local! {
    /// Where each app's icon was drawn last (by its key, which begins with its path in lowercase): the middle (window
    /// pixels) and the size, for the genie effect to pour a window into.
    static SPOTS: std::cell::RefCell<HashMap<String, (f32, f32, f32)>> = std::cell::RefCell::new(HashMap::new());
}

/// Where the icon of the app with this exe is on the screen: its middle (pixels) and its size; None when the dock
/// does not show it.
/// (p621: `hwnd` a window of it, `pid` its process: Settings, the Store's apps and Siri are known by their own names)
pub(crate) fn spot_for(hwnd: HWND, pid: u32) -> Option<(f32, f32, f32)> {
    let who = who_is(hwnd.0 as isize, pid);
    if who.path.is_empty() {
        return None;
    }
    let file = file_of(&who.path);
    let (x, y, s) = SPOTS.with(|m| {
        let m = m.borrow();
        let find =
            |same: &dyn Fn(&str) -> bool| m.iter().find(|(k, _)| same(k.split('|').next().unwrap_or(""))).map(|e| *e.1);
        find(&|p| opens(p, "", &who)).or_else(|| find(&|p| file_of(p) == file))
    })?;
    let h = DOCK_HWND.load(Ordering::Relaxed);
    if h == 0 {
        return None;
    }
    let mut wr = windows::Win32::Foundation::RECT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(HWND(h as *mut _), &mut wr) }.ok()?;
    Some((wr.left as f32 + x, wr.top as f32 + y, s))
}

/// One hop (seconds), how high it goes (of the icon's size), and for how long an icon hops at most for an app that never shows
/// a window.
const HOP: f32 = 0.62;
const HOP_UP: f32 = 0.55;
const START_MOST: f32 = 8.0;

fn start_begin(key: &str, blind: bool) {
    STARTS.with(|b| {
        let mut b = b.borrow_mut();
        match b.iter_mut().find(|h| h.key == key) {
            // (clicked once more while it hops: it goes on)
            Some(h) => (h.stop, h.blind) = (None, blind),
            None => b.push(Start { key: key.to_string(), t: 0.0, stop: None, blind }),
        }
    });
}

/// The app of the icon with `key` is starting.
fn starting(key: &str) -> bool {
    STARTS.with(|b| b.borrow().iter().any(|h| h.key == key))
}

/// Some icon hops.
fn starting_any() -> bool {
    STARTS.with(|b| !b.borrow().is_empty())
}

/// p612: a window came to the front: the icons that wait for one they cannot know land. True when there are any.
fn start_seen() -> bool {
    STARTS.with(|b| {
        let mut any = false;
        for h in b.borrow_mut().iter_mut().filter(|h| h.blind) {
            h.land();
            any = true;
        }
        any
    })
}

/// One tick of `dt` seconds for the hopping icons (`has`: the app with this key has a window now). True while one hops.
fn start_step(dt: f32, has: impl Fn(&str) -> bool) -> bool {
    STARTS.with(|b| {
        let mut b = b.borrow_mut();
        for h in b.iter_mut() {
            if h.t > START_MOST || has(&h.key) {
                h.land();
            }
            h.t += dt;
        }
        b.retain(|h| !h.done());
        !b.is_empty()
    })
}

/// How high the icon with `key` is now (0 - 1 of a hop): up quickly, slower and slower to the top, and down the same way, as
/// something thrown does.
fn start_lift(key: &str) -> f32 {
    STARTS.with(|b| {
        b.borrow().iter().find(|h| h.key == key).map_or(0.0, |h| {
            let p = (h.t / HOP).fract();
            4.0 * p * (1.0 - p)
        })
    })
}

/// How wide a row of `cells` cells is, `icons` of them icons of size `base` and the others dividers, `gap` between them.
fn row_w(icons: usize, cells: usize, base: f32, gap: f32) -> f32 {
    icons as f32 * base + (cells - icons) as f32 * 2.0 + gap * cells.saturating_sub(1) as f32
}

/// The room between the first (or last) icon and the end of the bar, for icons of size `base`.
fn end_pad(base: f32) -> f32 {
    (base * END).round()
}

/// p606: Apple's dock, measured, in icon sizes: the gap between two icons, the room over and under them, and the room at
/// each end (each a little less than there: Windows' icons have a thin clear edge of their own, which adds to it).
/// (p633: as high as Apple's again, as asked: 73.5 points round an icon of 44; since p607 the bar was lower)
const GAP: f32 = 0.20;
const PAD: f32 = 0.27;
const END: f32 = 0.27;

/// p631: the corners of the dock, measured on macOS 27's: 22.5 points at a height of 74.
const ROUND: f32 = 0.304;

/// How far the magnification reaches to each side of the pointer, in icons (p633: three, as Apple's; 1.4 before).
const REACH: f32 = 3.0;

/// How strongly the lens over the row pulls (dips: by so much everything outside it moves aside), so that an icon right
/// under the pointer comes out exactly `mag` as large; and how far it reaches (dips).
fn wave(base: f32, mag: f32, gap: f32) -> (f32, f32) {
    let reach = (REACH * (base + gap)).max(1.0);
    let half = std::f32::consts::FRAC_PI_2 * base * 0.5 / reach;
    (((mag - 1.0) * base * 0.5 / half.sin().max(0.01)).max(0.0), reach)
}

/// Where each cell of the dock sits for a pointer at `mx` (x in dips inside the window). `divider[k]` marks a thin
/// separator; `engage` 0..1 fades the effect in and out. Returns (x, width) per cell; at rest the row is centred.
///
/// The magnification is a lens laid over the resting row: it stretches the row under the pointer (most in the middle,
/// nothing at all past `REACH`) and pushes what lies beyond outward by one fixed distance. So however the pointer moves,
/// an icon outside the lens does not move by a hair, next to the divider and at the ends of the dock too.
/// p633: the lens is Apple's, measured on its film: a quarter of a cosine to each side, three icons wide, and the bar gets
/// wider with the row. Only where the screen has no room for that does the row draw its gaps in.
fn layout(divider: &[bool], win_w: f32, base: f32, mag: f32, gap: f32, mx: f32, engage: f32) -> Vec<(f32, f32)> {
    let n = divider.len();
    let rest = |k: usize| if divider[k] { 2.0 } else { base };
    let total: f32 = (0..n).map(rest).sum::<f32>() + gap * n.saturating_sub(1) as f32;
    let (x0, mid, half) = ((win_w - total) * 0.5, win_w * 0.5, total * 0.5);
    let (amp, reach) = wave(base, mag, gap);
    let amp = amp * engage;
    let push = |u: f32| amp * (std::f32::consts::FRAC_PI_2 * u.clamp(-reach, reach) / reach).sin();
    // (no room for all of it on a narrow screen: the grown row draws its gaps in just enough; the icons keep their size)
    let room = mid - end_pad(base) - 8.0;
    let snug = (room / (half + amp).max(1.0)).min(1.0).max((base + 0.3 * gap) / (base + gap));
    // (the place in the resting row that ends up under the pointer)
    let at = mid + (mx - mid) / snug;
    let mut x = x0;
    (0..n)
        .map(|k| {
            let (a, b) = (x + push(x - at), x + rest(k) + push(x + rest(k) - at));
            x += rest(k) + gap;
            let w = if divider[k] { 2.0 } else { b - a };
            (mid + ((a + b) * 0.5 - mid) * snug - w * 0.5, w)
        })
        .collect()
}

/// The item under (x, y): its column with half the gap on each side (so there is no dead strip between two icons),
/// from just above the icon as large as it is now down to the edge of the screen.
fn hit(lay: &[(f32, f32)], cells: &[Option<usize>], bar: Rect, base: f32, x: f32, y: f32) -> Option<usize> {
    if y > bar.bottom() + FOOT + EDGE {
        return None;
    }
    let floor = bar.bottom() - (bar.h - base) * 0.5;
    lay.iter().enumerate().find_map(|(k, &(cx, w))| {
        // (the divider keeps a narrow strip of its own: a right-click there is for the dock itself)
        let line = |j: usize| cells[j].is_none();
        let left = match k {
            0 => cx - 12.0,
            _ if line(k - 1) => lay[k - 1].0 + lay[k - 1].1 + 3.0,
            _ => (lay[k - 1].0 + lay[k - 1].1 + cx) * 0.5,
        };
        let right = match lay.get(k + 1) {
            None => cx + w + 12.0,
            Some(n) if line(k + 1) => n.0 - 3.0,
            Some(n) => (cx + w + n.0) * 0.5,
        };
        let top = (floor - w - 4.0).min(bar.y);
        if x >= left && x < right && y >= top {
            cells[k]
        } else {
            None
        }
    })
}

// -- items and icons ---------------------------------------------------------------------------------

fn icons_dir() -> PathBuf {
    app_dir().join("dock-icons")
}

/// `path`, `Name|path` or `Name|path|icon.png`; `%VARS%` in the path are expanded.
fn parse_item(s: &str) -> Item {
    let parts: Vec<&str> = s.split('|').map(|p| p.trim()).collect();
    let (label, path, png) = match parts.len() {
        1 => ("", parts[0], ""),
        2 => (parts[0], parts[1], ""),
        _ => (parts[0], parts[1], parts[2]),
    };
    let path = expand_env(path);
    let exe = if path.to_ascii_lowercase().ends_with(".exe") { path.clone() } else { String::new() };
    let label = if label.is_empty() { nice_name(&path) } else { label.to_string() };
    with_key(Item {
        label,
        path,
        exe,
        png: (!png.is_empty()).then(|| png.to_string()),
        pinned: true,
        hwnd: 0,
        key: String::new(),
    })
}

/// p561: Siri's icon for the dock, made once (256 px): a dark rounded tile holding a dark glass orb, its lower half
/// lit, a thin bright rim, and a wave of light across it from blue through white to orange and pink.
fn siri_icon() -> ImageData {
    static ICON: std::sync::OnceLock<ImageData> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        const N: usize = 256;
        const STOPS: [(f32, [f32; 3]); 5] = [
            (0.0, [0.35, 0.55, 1.0]),
            (0.3, [0.80, 0.88, 1.0]),
            (0.5, [1.0, 1.0, 1.0]),
            (0.7, [1.0, 0.70, 0.40]),
            (1.0, [1.0, 0.45, 0.55]),
        ];
        let nf = N as f32;
        let mut px = vec![0u8; N * N * 4];
        for y in 0..N {
            for x in 0..N {
                let (u, v) = ((x as f32 + 0.5) / nf, (y as f32 + 0.5) / nf);
                // the tile: a rounded square, a little lighter at the top, with a faint lit edge
                let r0 = 0.225;
                let dx = ((u - 0.5).abs() - (0.5 - r0)).max(0.0);
                let dy = ((v - 0.5).abs() - (0.5 - r0)).max(0.0);
                let d = ((dx * dx + dy * dy).sqrt() - r0) * nf;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let rim = (1.0 - (d + 1.0).abs()).clamp(0.0, 1.0) * (0.10 + 0.12 * (1.0 - v));
                let mut col = [0.13 - 0.07 * v + rim, 0.13 - 0.07 * v + rim, 0.14 - 0.07 * v + rim];
                // the orb
                let (cx, cy, rad) = (0.5f32, 0.5f32, 0.39f32);
                let rr = ((u - cx).powi(2) + (v - cy).powi(2)).sqrt() / rad;
                if rr < 1.0 {
                    let oc = ((1.0 - rr) * nf * rad).clamp(0.0, 1.0);
                    let (xx, yy) = ((u - cx) / rad, (v - cy) / rad);
                    let wave = 0.10 * (xx * 2.6 + 0.4).sin();
                    let g = 0.06 + 0.08 * rr.powi(3);
                    let below = ((yy - wave) / 0.9).clamp(0.0, 1.0);
                    let low = (0.10 + 0.32 * below.powf(0.8) * (1.0 - 0.35 * rr.powi(4)))
                        * ((yy - wave) / 0.08).clamp(0.0, 1.0);
                    let ang = (v - cy).atan2(u - cx);
                    let (c1, c2) = ((ang - 2.3).cos().max(0.0), (ang + 1.6).cos().max(0.0));
                    let ring =
                        (-((1.0 - rr) * nf * rad / 1.6).powi(2)).exp() * (0.35 + 0.55 * c1 * c1 + 0.35 * c2 * c2);
                    let glow = (-((1.0 - rr) * nf * rad / 9.0).powi(2)).exp() * 0.10;
                    let band = (-((yy - wave) / 0.055).powi(2)).exp() * (1.0 - xx.abs().powf(2.2)).clamp(0.0, 1.0);
                    let haze = (-((yy - wave) / 0.16).powi(2)).exp() * (1.0 - xx * xx).clamp(0.0, 1.0) * 0.18;
                    let spec = (-(((u - 0.37) / 0.10).powi(2) + ((v - 0.30) / 0.05).powi(2))).exp() * 0.10;
                    let t = ((xx + 1.0) / 2.0).clamp(0.0, 1.0);
                    let mut bc = STOPS[4].1;
                    for w in STOPS.windows(2) {
                        if t <= w[1].0 {
                            let s = (t - w[0].0) / (w[1].0 - w[0].0);
                            bc = [0, 1, 2].map(|k| w[0].1[k] * (1.0 - s) + w[1].1[k] * s);
                            break;
                        }
                    }
                    let base = [g + low, g + low, g * 1.03 + low * 1.02];
                    for k in 0..3 {
                        let o = base[k] + bc[k] * (band * 0.95 + haze) + ring + glow + spec;
                        col[k] = col[k] * (1.0 - oc) + o * oc;
                    }
                }
                let i = (y * N + x) * 4;
                let ch = |c: f32| ((c.clamp(0.0, 1.0) * cov * 255.0) + 0.5) as u8;
                px[i] = ch(col[2]);
                px[i + 1] = ch(col[1]);
                px[i + 2] = ch(col[0]);
                px[i + 3] = (cov * 255.0 + 0.5) as u8;
            }
        }
        ImageData::from_pbgra(N as u32, N as u32, px)
    })
    .clone()
}

fn with_key(mut it: Item) -> Item {
    it.key = icon_key(&it);
    it
}

pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) => {
                let name = &after[..b];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[b + 1..];
            }
            None => {
                out.push('%');
                rest = after;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn nice_name(path: &str) -> String {
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn icon_key(it: &Item) -> String {
    format!("{}|{}|{}", it.path.to_ascii_lowercase(), it.label.to_ascii_lowercase(), it.png.as_deref().unwrap_or(""))
}

thread_local! {
    /// The clear-glass look of each icon, made once (by the icon's picture).
    static CLEAR: std::cell::RefCell<HashMap<u64, ImageData>> = std::cell::RefCell::new(HashMap::new());
}

/// A dock icon as clear glass (Settings → Dock → "Clear icons"): the picture turned into frosted white, brighter where
/// the icon is light, so its shape and its symbol show through the glass as macOS 26's clear icons do.
pub(crate) fn clear_icon(img: &ImageData) -> ImageData {
    CLEAR.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(i) = c.get(&img.id) {
            return i.clone();
        }
        let mut px = Vec::with_capacity(img.pixels.len());
        for q in img.pixels.chunks_exact(4) {
            let a = q[3] as f32 / 255.0;
            if a <= 0.0 {
                px.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let (b, g, r) = (q[0] as f32 / 255.0 / a, q[1] as f32 / 255.0 / a, q[2] as f32 / 255.0 / a);
            let lum = (0.299 * r + 0.587 * g + 0.114 * b).clamp(0.0, 1.0);
            let v = (a * (0.28 + 0.62 * lum) * 255.0).round().clamp(0.0, 255.0) as u8;
            px.extend_from_slice(&[v, v, v, v]);
        }
        let out = ImageData::from_pbgra(img.width, img.height, px);
        if is_marked(&NO_APP, img.id) {
            mark(&NO_APP, out.id);
        }
        if c.len() > 64 {
            c.clear();
        }
        c.insert(img.id, out.clone());
        out
    })
}

thread_local! {
    /// The glass look of each icon, made once (by the icon's picture).
    static GLASSY: std::cell::RefCell<HashMap<u64, ImageData>> = std::cell::RefCell::new(HashMap::new());
}

/// A dock icon as a tile of thick glass (Settings → "Dock: glass icons"): a dark glass body, the picture bent at the rim like
/// through a lens (stretched into it, a little smeared, with a colour fringe), and flares of light at the top right and the
/// bottom left. Made once per picture. p620: apps only: a folder or a file keeps its own icon, with no tile behind it.
pub(crate) fn glass_icon(img: &ImageData, tinted: bool) -> ImageData {
    if is_marked(&NO_APP, img.id) {
        return img.clone();
    }
    GLASSY.with(|c| {
        let mut c = c.borrow_mut();
        // (each picture, plain or tinted)
        let key = img.id.wrapping_mul(2) + u64::from(tinted);
        if let Some(i) = c.get(&key) {
            return i.clone();
        }
        let out = make_glass_icon(img, tinted);
        if c.len() > 64 {
            c.clear();
        }
        c.insert(key, out.clone());
        out
    })
}

/// A colour of the rainbow (hue 0 - 1), a little pale (`sat`).
fn rainbow(h: f32, sat: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let x = 1.0 - (h % 2.0 - 1.0).abs();
    let (r, g, b) = match h as u32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    [1.0 - sat + sat * r, 1.0 - sat + sat * g, 1.0 - sat + sat * b]
}

fn make_glass_icon(img: &ImageData, tinted: bool) -> ImageData {
    let (sw, sh) = (img.width.max(1) as usize, img.height.max(1) as usize);
    let src = &img.pixels;
    if src.len() < sw * sh * 4 {
        return img.clone();
    }
    let n = sw.max(sh).clamp(128, 256);
    let nf = n as f32;
    // a picture that fills its square keeps its size; a shape on its own sits a little smaller on the glass
    let solid = src.chunks_exact(4).filter(|q| q[3] > 128).count() as f32 / (sw * sh) as f32;
    let fill = if solid > 0.8 { 1.0 } else { 0.84 };
    // the picture at (u, v) (0 - 1 across the tile), premultiplied BGRA 0 - 1, over the dark glass body
    let sample = |u: f32, v: f32| -> [f32; 4] {
        let fu = (u - 0.5) / fill + 0.5;
        let fv = (v - 0.5) / fill + 0.5;
        let mut px = [0.0f32; 4];
        if (0.0..=1.0).contains(&fu) && (0.0..=1.0).contains(&fv) {
            let x = (fu * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let y = (fv * sh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
            let (x0, y0) = (x as usize, y as usize);
            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
            let (tx, ty) = (x - x0 as f32, y - y0 as f32);
            for (k, o) in px.iter_mut().enumerate() {
                let at = |xx: usize, yy: usize| src[(yy * sw + xx) * 4 + k] as f32 / 255.0;
                let a = at(x0, y0) * (1.0 - tx) + at(x1, y0) * tx;
                let b = at(x0, y1) * (1.0 - tx) + at(x1, y1) * tx;
                *o = a * (1.0 - ty) + b * ty;
            }
        }
        // (tinted: the symbol in light grey)
        if tinted {
            let lum = 0.114 * px[0] + 0.587 * px[1] + 0.299 * px[2];
            // (mid tones stay dark grey, only the bright parts turn light grey)
            let lv = ((lum / px[3].max(1e-4) - 0.35) / 0.5).clamp(0.0, 1.0);
            let g = ((0.20 + 0.72 * lv * lv * (3.0 - 2.0 * lv)) * px[3]).min(px[3]);
            px = [g, g, g, px[3]];
        }
        // the body: dark glass (grey when tinted), a little lighter at the top
        let ba = if tinted { 0.86 } else { 0.90 };
        let shade = if tinted { 0.17 } else { 0.05 } + 0.07 * (1.0 - v.clamp(0.0, 1.0));
        let body = [shade * 1.1 * ba, shade * ba, shade * 0.92 * ba, ba];
        let k = 1.0 - px[3];
        [px[0] + body[0] * k, px[1] + body[1] * k, px[2] + body[2] * k, px[3] + body[3] * k]
    };
    let (e, band, fr) = (5.0f32, 0.17f32, 0.12f32);
    let half = 0.5 - 1.5 / nf;
    let l = std::f32::consts::FRAC_1_SQRT_2;
    let mut out = vec![0u8; n * n * 4];
    for j in 0..n {
        for i in 0..n {
            let x = (i as f32 + 0.5) / nf - 0.5;
            let y = (j as f32 + 0.5) / nf - 0.5;
            // a squircle: how far inside its edge, and the way out of it
            let (ax, ay) = (x.abs().max(1e-6), y.abs().max(1e-6));
            let rn = (ax.powf(e) + ay.powf(e)).powf(1.0 / e);
            let d = half - rn;
            let cover = (d * nf + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let (gx, gy) = (x.signum() * ax.powf(e - 1.0), y.signum() * ay.powf(e - 1.0));
            let gl = (gx * gx + gy * gy).sqrt().max(1e-6);
            let (nx, ny) = (gx / gl, gy / gl);
            // the rim bends: what lies further in is drawn out to the edge, red a little less and blue a little more
            let t = (1.0 - d / band).clamp(0.0, 1.0);
            let s = band * 1.25 * t * t;
            let mut c = [0.0f32; 4];
            if t <= 0.0 {
                c = sample(x + 0.5, y + 0.5);
            } else {
                for (ch, k) in [(2usize, 1.0 - fr), (1, 1.0), (0, 1.0 + fr)] {
                    let mut acc = [0.0f32; 4];
                    // (a smear along the bend, as through thick glass)
                    for m in [0.9f32, 1.0, 1.1] {
                        let q = sample(x + 0.5 - nx * s * k * m, y + 0.5 - ny * s * k * m);
                        for (a, b) in acc.iter_mut().zip(q) {
                            *a += b / 3.0;
                        }
                    }
                    c[ch] = acc[ch];
                    if ch == 1 {
                        c[3] = acc[3];
                    }
                }
            }
            // the light: flares at the top right and the bottom left, blue inside turning orange at the edge, white in the
            // middle of the line; and a faint line all round the very edge
            let f = ((nx - ny) * l).max(0.0).powi(3) + ((ny - nx) * l).max(0.0).powi(3) * 0.85;
            let prof = (-((t - 0.76) / 0.20).powi(2)).exp();
            let hue = 0.62 - 0.62 * ((t - 0.5) / 0.5).clamp(0.0, 1.0);
            let col = rainbow(hue, 0.9);
            let white = ((prof - 0.80) / 0.20).clamp(0.0, 1.0);
            // (tinted: softer flares)
            let fa = (f * prof * if tinted { 0.8 } else { 1.7 }).clamp(0.0, 1.0);
            let edge = (1.0 - d * nf / 1.6).clamp(0.0, 1.0) * 0.30 + 0.10 * (-((t - 0.93) / 0.05).powi(2)).exp();
            let a = c[3];
            // (BGRA: blue 0, green 1, red 2)
            for (ch, hc) in [(2usize, col[0]), (1, col[1]), (0, col[2])] {
                let lit = hc * (1.0 - white) + white;
                c[ch] = (c[ch] * (1.0 - fa * 0.5) + (fa * lit + edge) * a).min(a);
            }
            let o = (j * n + i) * 4;
            for k in 0..4 {
                out[o + k] = (c[k] * cover * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    ImageData::from_pbgra(n as u32, n as u32, out)
}

/// A .png from the dock-icons folder if there is one, else the icon the shell shows for the file.
fn load_icon(it: &Item, dir: &Path) -> Option<ImageData> {
    let img = load_icon_named(it, dir, &[]);
    if let Some(i) = img.as_ref().filter(|_| !opens_app(&it.path)) {
        mark(&NO_APP, i.id);
    }
    img
}

/// The same, also looking for a .png named after each of `extra`.
fn load_icon_named(it: &Item, dir: &Path, extra: &[String]) -> Option<ImageData> {
    let stem = Path::new(&it.path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(p) = &it.png {
        let p = Path::new(p);
        cands.push(if p.is_absolute() { p.to_path_buf() } else { dir.join(p) });
    }
    for name in [&it.label, &stem].into_iter().chain(extra) {
        cands.push(dir.join(format!("{name}.png")));
        cands.push(dir.join(format!("{}.png", name.to_ascii_lowercase())));
        // p569: a name with letters a file name can't have is saved with _ in their place
        let safe = file_safe(name);
        if safe != *name {
            cands.push(dir.join(format!("{safe}.png")));
        }
    }
    for c in cands {
        if let Ok(bytes) = std::fs::read(&c) {
            if let Some(img) = decode(&bytes, 256) {
                return Some(img);
            }
        }
    }
    // (p561: Siri's own icon, unless one was chosen for it)
    if it.path.eq_ignore_ascii_case("siri:") {
        return Some(siri_icon());
    }
    // (p621: this app's own icon for its Settings)
    let me = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let path = if it.path.eq_ignore_ascii_case(OWN_SETTINGS) { &me } else { &it.path };
    // (no picture of its own: the shell's icon, remembered as plain, so the launcher can show it as clear glass)
    let img = dragdrop::thumbnail(path, 128);
    if let Some(i) = &img {
        mark(&PLAIN, i.id);
    }
    img
}

/// p569: the clear glass look for apps with only Windows' icon (the dock's "clear icons" setting); off, they show
/// their own icon.
static CLEAR_LOOK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_clear_look(on: bool) {
    CLEAR_LOOK.store(on, Ordering::Relaxed);
}

/// p569: whether an app with only Windows' icon is drawn as clear glass (in the launcher and the volume pop-up).
pub fn clear_look() -> bool {
    CLEAR_LOOK.load(Ordering::Relaxed)
}

/// p569: pictures chosen (or taken away) outside the dock, counted: the dock loads its icons again at its next look.
static ICON_FILES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static ICON_FILES_SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn icons_changed() {
    ICON_FILES.fetch_add(1, Ordering::Relaxed);
    ICON_GEN.fetch_add(1, Ordering::Relaxed);
}

/// p569: a name as a file name: the letters Windows refuses in one become _.
fn file_safe(name: &str) -> String {
    name.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect()
}

/// p569: the launcher's Change Icon: a picture chosen for whatever `path` opens (called `name`), saved in the
/// dock-icons folder under the name the dock looks for first. Err(None): the picker was closed; Err(Some): why not.
pub fn choose_icon(owner: HWND, path: &str, name: &str) -> Result<(), Option<String>> {
    let (names, _) = icon_names(path, name);
    let Some(first) = names.first().map(|n| file_safe(n)) else {
        return Err(Some("This app has no name to keep a picture under.".into()));
    };
    let src = pick_image(owner).ok_or(None)?;
    let bytes = std::fs::read(&src).map_err(|e| Some(format!("Couldn't read that picture ({e}).")))?;
    if decode(&bytes, 64).is_none() {
        return Err(Some("That file isn't a picture Windows can open.".into()));
    }
    let _ = std::fs::create_dir_all(icons_dir());
    // (the old picture under the same name, in any spelling, goes first)
    for f in [first.clone(), first.to_ascii_lowercase()] {
        let _ = std::fs::remove_file(icons_dir().join(format!("{f}.png")));
    }
    std::fs::write(icons_dir().join(format!("{first}.png")), &bytes)
        .map_err(|e| Some(format!("Couldn't keep the picture ({e}).")))?;
    icons_changed();
    Ok(())
}

/// p569: the launcher's Default Icon: every picture chosen for whatever `path` opens is taken away again.
pub fn drop_icon(path: &str, name: &str) {
    let (names, _) = icon_names(path, name);
    for n in &names {
        for f in [n.clone(), n.to_ascii_lowercase(), file_safe(n)] {
            let _ = std::fs::remove_file(icons_dir().join(format!("{f}.png")));
        }
    }
    icons_changed();
}

/// p569: whether a picture of its own was chosen for whatever `path` opens.
pub fn has_own_icon(path: &str, name: &str) -> bool {
    let (names, _) = icon_names(path, name);
    names.iter().any(|n| {
        [n.clone(), n.to_ascii_lowercase(), file_safe(n)].iter().any(|f| icons_dir().join(format!("{f}.png")).is_file())
    })
}

type PicMarks = std::sync::Mutex<Option<std::collections::HashSet<u64>>>;
/// The pictures that are only the shell's icon (no picture of the app's own in the dock-icons folder), by id.
static PLAIN: PicMarks = std::sync::Mutex::new(None);
/// p620: the dock's pictures of what is no app (a folder, a file, a web page): they get no dark tile.
static NO_APP: PicMarks = std::sync::Mutex::new(None);

/// p620: whether `path` opens an app: a program, a shortcut to one, a Store app, or an address that belongs to one.
fn opens_app(path: &str) -> bool {
    let program = |p: &str| {
        let ext = Path::new(p).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        matches!(ext.as_str(), "exe" | "com" | "bat" | "cmd" | "msc" | "cpl" | "appref-ms" | "url")
    };
    let low = path.trim().to_ascii_lowercase();
    if let Some(at) = low.strip_prefix("shell:") {
        return at.starts_with("appsfolder");
    }
    if low.starts_with("http://") || low.starts_with("https://") || low.starts_with("www.") {
        return false;
    }
    let at = Path::new(path.trim());
    if at.is_dir() {
        return false;
    }
    if low.ends_with(".lnk") {
        // (a shortcut with no file behind it is a Store app's, or an installer's)
        return lnk_target(path).filter(|t| !t.is_empty()).is_none_or(|t| program(&t) && !Path::new(&t).is_dir());
    }
    // (a name alone, or an address as "ms-settings:": Windows finds the app)
    program(&low) || !at.is_absolute()
}

/// The picture `id` is only Windows' icon for the app (the launcher shows those as clear glass).
pub fn is_plain_icon(id: u64) -> bool {
    is_marked(&PLAIN, id)
}

fn is_marked(all: &PicMarks, id: u64) -> bool {
    all.lock().ok().and_then(|g| g.as_ref().map(|s| s.contains(&id))).unwrap_or(false)
}

fn mark(all: &PicMarks, id: u64) {
    if let Ok(mut g) = all.lock() {
        let s = g.get_or_insert_with(std::collections::HashSet::new);
        if s.len() > 4000 {
            s.clear();
        }
        s.insert(id);
    }
}

/// The pinned items as (path, label, icon file), lower case paths, for the launcher; and a counter that
/// moves whenever the icons may look different.
static PINS: std::sync::Mutex<Vec<(String, String, Option<String>)>> = std::sync::Mutex::new(Vec::new());
static ICON_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn icon_gen() -> u32 {
    ICON_GEN.load(Ordering::Relaxed)
}

fn share_pins(items: &[Item]) {
    if let Ok(mut v) = PINS.lock() {
        *v = items.iter().map(|i| (i.path.to_ascii_lowercase(), i.label.clone(), i.png.clone())).collect();
    }
    ICON_GEN.fetch_add(1, Ordering::Relaxed);
}

/// p569: the names a picture for whatever `path` opens is looked for under, best first (the pin's, the
/// app's own, its program's), and a pinned item's own icon file.
fn icon_names(path: &str, name: &str) -> (Vec<String>, Option<String>) {
    let low = path.to_ascii_lowercase();
    // Store apps ("shell:AppsFolder, Package!App") have no file name worth comparing
    let store = low.starts_with("shell:");
    let target = if low.ends_with(".lnk") { resolve_lnk(path) } else { None };
    let stem = |p: &str| Path::new(p).file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let own = if store { String::new() } else { stem(&low) };
    let tstem = target.as_deref().map(stem).unwrap_or_default();
    let pin = PINS.lock().ok().and_then(|v| {
        v.iter()
            .find(|p| {
                p.0 == low
                    || (!own.is_empty() && stem(&p.0) == own)
                    || (!tstem.is_empty() && stem(&p.0) == tstem)
                    || (!name.is_empty() && p.1.eq_ignore_ascii_case(name))
            })
            .cloned()
    });
    // the dock saves a chosen picture under the item's name: the pin's, the app's own, its program's
    let mut names: Vec<String> = Vec::new();
    if let Some(p) = &pin {
        names.push(p.1.clone());
    }
    names.push(name.to_string());
    if let Some(t) = &target {
        names.push(nice_name(t));
    }
    if !store {
        names.push(nice_name(path));
    }
    names.retain(|n| !n.is_empty());
    (names, pin.and_then(|p| p.2))
}

/// The picture the dock shows for whatever `path` opens: a pinned item's own icon file, a .png named like
/// it in the dock-icons folder, else the shell's icon (so the launcher matches the dock).
pub fn icon_for_path(path: &str, name: &str) -> Option<ImageData> {
    let (names, png) = icon_names(path, name);
    let it = with_key(Item {
        label: names.first().cloned().unwrap_or_default(),
        path: path.to_string(),
        exe: String::new(),
        png,
        pinned: false,
        hwnd: 0,
        key: String::new(),
    });
    load_icon_named(&it, &icons_dir(), &names)
}

/// The picture the dock shows for an app called `label` that opens `path` (so the radial menu matches).
pub fn icon_for(label: &str, path: &str) -> Option<ImageData> {
    let it = with_key(Item {
        label: label.to_string(),
        path: path.to_string(),
        exe: String::new(),
        png: None,
        pinned: false,
        hwnd: 0,
        key: String::new(),
    });
    load_icon(&it, &icons_dir())
}

/// The white rim of the melted dock as one filled outline: round top corners, straight sides and
/// concave feet that flare out and end flat on the screen edge (the notch's shape, upside down).
/// The outline continues below the window, so no line shows along the screen edge.
fn melt_ring(
    p: &Painter,
    bar: Rect,
    r: f32,
    e: f32,
    w: f32,
) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Geometry> {
    let (x0, x1, t, b) = (bar.x, bar.right(), bar.y, bar.bottom());
    let h = w * 0.5;
    let e = e.min(bar.h * 0.5).max(h + 0.5);
    let r = r.min(bar.w * 0.5).min(bar.h - e).max(h + 0.5);
    // p593: Apple's smooth corners: the top corners reach a little further along the edges and ease in with no sudden
    // start (as the bar's glass is drawn), the feet keep their size and are eased the same way
    let (pr, n) = crate::gfx::smooth_corner_shape(r, (bar.w * 0.5).min(bar.h - e), crate::gfx::SMOOTHING);
    let pr = pr.max(h + 0.5);
    let en = crate::gfx::EAR_SMOOTH_N;
    const ST: usize = 16;
    let se = |n: f32, i: usize| {
        let a = i as f32 / ST as f32 * std::f32::consts::FRAC_PI_2;
        (a.cos().max(0.0).powf(2.0 / n), a.sin().max(0.0).powf(2.0 / n))
    };
    let mut v: Vec<(f32, f32)> = Vec::with_capacity(8 * (ST + 1) + 2);
    // a quarter of a superellipse round (cx, cy), `ax` across: the point (cx + sx ax c, cy + sy ax s), walked one
    // way or the other
    let mut quarter = |cx: f32, cy: f32, ax: f32, sx: f32, sy: f32, rev: bool, n: f32| {
        for k in 0..=ST {
            let (c, s) = se(n, if rev { ST - k } else { k });
            v.push((cx + sx * ax * c, cy + sy * ax * s));
        }
    };
    // the outside of the line: left foot, top corners, right foot
    quarter(x0 - e, b - e, e - h, 1.0, 1.0, true, en);
    quarter(x0 + pr, t + pr, pr + h, -1.0, -1.0, false, n);
    quarter(x1 - pr, t + pr, pr + h, 1.0, -1.0, true, n);
    quarter(x1 + e, b - e, e - h, -1.0, 1.0, false, en);
    // (down below the window) and back along the inside
    quarter(x1 + e, b - e, e + h, -1.0, 1.0, true, en);
    quarter(x1 - pr, t + pr, pr - h, 1.0, -1.0, false, n);
    quarter(x0 + pr, t + pr, pr - h, -1.0, -1.0, true, n);
    quarter(x0 - e, b - e, e + h, 1.0, 1.0, false, en);
    p.path(|g| {
        g.move_to(v[0].0, v[0].1);
        for &(x, y) in &v[1..] {
            g.line_to(x, y);
        }
        g.close();
    })
}

// -- open windows -------------------------------------------------------------------------------------

// The apps with a normal window right now: (exe path, one of its windows), topmost first.
thread_local! {
    /// pid -> exe path, kept between scans so each pass doesn't reopen every process.
    static EXE_CACHE: std::cell::RefCell<HashMap<u32, String>> = std::cell::RefCell::new(HashMap::new());
}

fn running_apps(hide: &[String]) -> Vec<(Who, isize)> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(isize, u32)>);
        // (p561: and the windows hidden from the dock's menu, so their app stays in the dock)
        if is_app_window(h) || is_hidden(h.0 as isize) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            out.push((h.0 as isize, pid));
        }
        true.into()
    }
    let mut wins: Vec<(isize, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut wins as *mut _ as isize));
    }
    EXE_CACHE.with(|c| c.borrow_mut().retain(|pid, p| !p.is_empty() && wins.iter().any(|w| w.1 == *pid)));
    WHO.with(|c| c.borrow_mut().retain(|k, _| wins.contains(k)));
    let mut out: Vec<(Who, isize)> = Vec::new();
    for (h, pid) in wins {
        let who = who_is(h, pid);
        if who.path.is_empty() {
            continue;
        }
        let file = file_of(&who.path);
        if SKIP_EXE.contains(&file.as_str())
            || hide.iter().any(|h| h.trim().eq_ignore_ascii_case(&file))
            || out.iter().any(|o| o.0.path.eq_ignore_ascii_case(&who.path))
        {
            continue;
        }
        out.push((who, h));
    }
    out
}

/// p621: the program of this window is the app's own, and only its: ending it ends nothing else.
fn ends_alone(h: isize) -> bool {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut pid));
    }
    pid != std::process::id() && file_of(&exe_of(pid)) != FRAMES
}

/// p612: every window of the app with this exe (one that runs several times: of all of them), topmost first.
fn windows_of(exe: &str) -> Vec<isize> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        if is_app_window(h) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            (*(lp.0 as *mut Vec<(isize, u32)>)).push((h.0 as isize, pid));
        }
        true.into()
    }
    let mut wins: Vec<(isize, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut wins as *mut _ as isize));
    }
    EXE_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        wins.retain(|w| c.entry(w.1).or_insert_with(|| exe_of(w.1)).eq_ignore_ascii_case(exe));
    });
    wins.into_iter().map(|w| w.0).collect()
}

pub(crate) unsafe fn is_app_window(h: HWND) -> bool {
    if !IsWindowVisible(h).as_bool() {
        return false;
    }
    if !GetWindow(h, GW_OWNER).map_or(true, |o| o.is_invalid()) {
        return false;
    }
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0 {
        return false;
    }
    if GetWindowTextLengthW(h) <= 0 {
        return false;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0 {
        return false;
    }
    let mut cls = [0u16; 64];
    let n = GetClassNameW(h, &mut cls).max(0) as usize;
    let class = String::from_utf16_lossy(&cls[..n.min(64)]);
    !matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

pub(crate) fn exe_of(pid: u32) -> String {
    if pid <= 4 {
        return String::new();
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if ok {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

// -- the window ------------------------------------------------------------------------------------------

fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dock_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("Dynamic Notch Dock"),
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

fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn same_path(entry: &str, path: &str) -> bool {
    parse_item(entry).path.eq_ignore_ascii_case(path)
}

fn save_items(items: &[String]) {
    crate::config::set_value("dock", "items", &items_value(items));
    crate::window::with_app(|a| a.on_menu(crate::tray::CMD_RELOAD));
}

fn items_value(items: &[String]) -> String {
    let arr: Vec<String> = items.iter().map(|s| format!("'{}'", s.replace('\'', ""))).collect();
    format!("[{}]", arr.join(", "))
}

/// Where a shortcut points to (None for Store apps), for the launcher's quit / restart.
pub fn lnk_target(path: &str) -> Option<String> {
    resolve_lnk(path)
}

/// The program a shortcut points to ("" when it has none, as with Store apps).
fn resolve_lnk(path: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let wp = wstr(path);
        pf.Load(PCWSTR(wp.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 520];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
    }
}

/// Store apps (Camera, Settings, Microsoft Store...) have no shortcut file: ask Windows for them.
/// Returns (name, app id); asked only once per run.
fn uwp_apps() -> &'static Vec<(String, String)> {
    static APPS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    APPS.get_or_init(|| {
        let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + '|' + $_.AppID }";
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(0x0800_0000)
            .output();
        let mut v: Vec<(String, String)> = Vec::new();
        if let Ok(o) = out {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if let Some((name, id)) = line.trim().rsplit_once('|') {
                    // Store apps have an id like Package_family!App
                    if id.contains('!') && !name.is_empty() {
                        v.push((name.trim().to_string(), id.trim().to_string()));
                    }
                }
            }
        }
        crate::log!("dock: {} store apps", v.len());
        v
    })
}

/// A file picker for an icon image.
pub(crate) fn pick_image(owner: HWND) -> Option<String> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let spec = [COMDLG_FILTERSPEC { pszName: w!("Images"), pszSpec: w!("*.png;*.jpg;*.jpeg;*.bmp;*.ico") }];
        let _ = dlg.SetFileTypes(&spec);
        let _ = dlg.SetTitle(w!("Choose an icon"));
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let out = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        out
    }
}

/// Every app shortcut in the Start menu, sorted by name.
fn scan_start_menu() -> Vec<Item> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth < 3 {
                    walk(&p, depth + 1, out);
                }
            } else if p.extension().map_or(false, |x| x.eq_ignore_ascii_case("lnk")) {
                let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let l = name.to_ascii_lowercase();
                if ["uninstall", "readme", "documentation", "release notes", "license", " help"]
                    .iter()
                    .any(|w| l.contains(w))
                {
                    continue;
                }
                out.push((name, p.to_string_lossy().to_string()));
            }
        }
    }
    let mut found: Vec<(String, String)> = Vec::new();
    for (var, tail) in [
        ("ProgramData", r"Microsoft\Windows\Start Menu\Programs"),
        ("APPDATA", r"Microsoft\Windows\Start Menu\Programs"),
    ] {
        if let Ok(base) = std::env::var(var) {
            walk(&Path::new(&base).join(tail), 0, &mut found);
        }
    }
    for (name, id) in uwp_apps() {
        found.push((name.clone(), format!(r"shell:AppsFolder\{id}")));
    }
    found.sort_by_key(|f| f.0.to_ascii_lowercase());
    found.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
    found
        .into_iter()
        .map(|(name, path)| {
            with_key(Item {
                label: name,
                path,
                exe: String::new(),
                png: None,
                pinned: false,
                hwnd: 0,
                key: String::new(),
            })
        })
        .collect()
}

/// Name and launch path of every installed app (Start menu shortcuts and Store apps), for the launcher.
pub fn installed_apps() -> Vec<(String, String)> {
    scan_start_menu().into_iter().map(|i| (i.label, i.path)).collect()
}

/// The right-click menu: keep / remove the app under the pointer, or add any app. Runs outside the
/// app borrow because the menu and the picker wait for the user.
// (p561: Windows' plain menu, kept in case it is wanted again; the glass menu took its place)
#[allow(dead_code)]
fn context_menu(hwnd: HWND, lp: LPARAM) {
    let target = crate::window::with_app(|a| a.dock_menu_target(lp)).flatten();
    let cmd = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        if let Some((label, _, pinned)) = &target {
            let t = wstr(&if *pinned {
                format!("Remove {label} from the dock")
            } else {
                format!("Keep {label} in the dock")
            });
            let _ = AppendMenuW(menu, MF_STRING, 1, PCWSTR(t.as_ptr()));
            let ci = wstr("Change icon…");
            let di = wstr("Use the default icon");
            let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(ci.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, 4, PCWSTR(di.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        let add = wstr(&format!("{LIST_NAME}…"));
        let _ = AppendMenuW(menu, MF_STRING, 2, PCWSTR(add.as_ptr()));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let c = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        c.0
    };
    let mut items = crate::window::with_app(|a| a.dock_items()).unwrap_or_default();
    match (cmd, target) {
        (1, Some((_, path, pinned))) => {
            if pinned {
                items.retain(|s| !same_path(s, &path));
            } else if !items.iter().any(|s| same_path(s, &path)) {
                items.push(format!("{}|{}", nice_name(&path), path));
            }
            save_items(&items);
        }
        (3, Some((label, _, _))) => {
            if let Some(src) = pick_image(hwnd) {
                let _ = std::fs::create_dir_all(icons_dir());
                if std::fs::copy(&src, icons_dir().join(format!("{label}.png"))).is_ok() {
                    crate::window::with_app(|a| a.dock_reload_icons());
                }
            }
        }
        (4, Some((label, _, _))) => {
            let _ = std::fs::remove_file(icons_dir().join(format!("{label}.png")));
            let _ = std::fs::remove_file(icons_dir().join(format!("{}.png", label.to_ascii_lowercase())));
            crate::window::with_app(|a| a.dock_reload_icons());
        }
        (2, _) => {
            crate::window::with_app(|a| a.dock_open_picker());
        }
        _ => {}
    }
}

extern "system" fn dock_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // p561: the glass menu's chosen row is done here, outside the app's borrow
    if msg == WM_DOCK_CMD {
        if let Some((cmd, target, hide_list)) = MENU_JOB.with(|j| j.borrow_mut().take()) {
            let _ =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| menu_command(hwnd, cmd, target, hide_list)));
        }
        return LRESULT(0);
    }
    let r = std::panic::catch_unwind(|| crate::window::with_app(|a| a.dock_message(msg, wp, lp)).flatten());
    match r {
        Ok(Some(v)) => v,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// p633: the wave is Apple's, as measured in seven frames of its dock: three icons to each side, the biggest right under the pointer,
    /// the others by a quarter of a cosine; and both ends move out, so the bar gets wider and nothing past the wave moves by itself.
    #[test]
    fn the_wave_is_apples() {
        let row = [false; 15];
        let (base, gap, mag) = (48.0, 9.6, 1.58);
        let rest = layout(&row, 2000.0, base, mag, gap, 0.0, 0.0);
        let at = rest[7].0 + base * 0.5;
        let up = layout(&row, 2000.0, base, mag, gap, at, 1.0);
        let big = |k: usize| up[k].1 / base;
        assert!((big(7) - 1.58).abs() < 0.005, "{}", big(7));
        for (off, there) in [(1usize, 1.50f32), (2, 1.29), (3, 1.03), (4, 1.0)] {
            assert!(
                (big(7 - off) - there).abs() < 0.02 && (big(7 + off) - there).abs() < 0.02,
                "{off}: {}",
                big(7 + off)
            );
        }
        // (wider by the same to both sides; with half of the wave in, by half)
        let out = rest[0].0 - up[0].0;
        assert!(out > base * 0.9 && (up[14].0 - rest[14].0 - out).abs() < 0.01, "{out}");
        let half = layout(&row, 2000.0, base, mag, gap, at, 0.5);
        assert!((rest[0].0 - half[0].0 - out * 0.5).abs() < 0.01);
        // (the pointer a little on: what lies outside the wave stays where it is)
        let on = layout(&row, 2000.0, base, mag, gap, at + 9.0, 1.0);
        assert!((on[0].0 - up[0].0).abs() < 0.01 && (on[14].0 - up[14].0).abs() < 0.01);
    }

    /// p621: Settings, the Store's apps and Siri belong to the icons that open them.
    #[test]
    fn a_window_finds_the_icon_of_its_app() {
        const SET: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
        let frame = |id: &str| Who { path: format!(r"shell:AppsFolder\{id}"), store: id.to_string() };
        let set = frame(SET);
        assert!(opens(&format!(r"Shell:appsFolder\{SET}"), "", &set) && opens("ms-settings:", "", &set));
        assert!(!opens(r"shell:AppsFolder\Microsoft.WindowsStore_8wekyb3d8bbwe!App", "", &set));
        assert!(!opens("ms-windows-store:", "", &set) && !opens(r"C:\a\settings.exe", r"C:\a\settings.exe", &set));
        assert!(opens("ms-windows-store://home", "", &frame("Microsoft.WindowsStore_8wekyb3d8bbwe!App")));
        // (one from the Store with a program of its own: its file, or its name there)
        let own = Who { path: r"C:\Program Files\WindowsApps\N_1\Notepad.exe".into(), store: "N_x!App".into() };
        assert!(opens(r"shell:AppsFolder\N_x!App", "", &own) && opens("x", &own.path.to_uppercase(), &own));
        let plain = Who { path: r"C:\b\b.exe".into(), store: String::new() };
        assert!(opens(r"C:\b\b.exe", r"C:\b\b.exe", &plain) && !opens(r"shell:AppsFolder\", "", &plain));
        let siri = Who { path: "siri:".into(), store: String::new() };
        assert!(opens("siri:", "", &siri) && !opens("siri:", "", &plain) && !opens(r"C:\b\b.exe", "", &siri));
        assert_eq!(app_title("siri:"), "Siri");
        assert_eq!(app_title(r"C:\b\paint.exe"), "Paint");
    }

    /// p620: only an app gets the dark tile.
    #[test]
    fn folders_and_files_are_no_apps() {
        let here = std::env::temp_dir().join(format!("notch-apps-{}", std::process::id()));
        std::fs::create_dir_all(&here).unwrap();
        let file = here.join("Notes.docx");
        std::fs::write(&file, b"x").unwrap();
        let (dir, file) = (here.to_string_lossy().to_string(), file.to_string_lossy().to_string());
        for app in [
            r"C:\Program Files\Browser\browser.exe",
            r"shell:AppsFolder\Some.App_x!App",
            "siri:",
            "ms-settings:display",
            "notepad",
            r"C:\Games\Game.url",
        ] {
            assert!(opens_app(app), "{app}");
        }
        for other in [&dir, &file, "shell:RecycleBinFolder", "shell:Downloads", "https://example.com/a.exe"] {
            assert!(!opens_app(other), "{other}");
        }
        // (and what the tile is made for: an app's picture changes, a folder's stays the very same)
        let pic = || ImageData::from_pbgra(16, 16, vec![200; 16 * 16 * 4]);
        let (app, folder) = (pic(), pic());
        mark(&NO_APP, folder.id);
        assert_ne!(glass_icon(&app, false).id, app.id);
        assert_eq!(glass_icon(&folder, false).id, folder.id);
        let clear = clear_icon(&folder);
        assert_eq!(glass_icon(&clear, false).id, clear.id);
        std::fs::remove_dir_all(&here).unwrap();
    }

    #[test]
    fn the_bar_is_as_wide_as_its_row() {
        for row in [vec![], vec![false], vec![false, false, true, false], vec![false; 9]] {
            let lay = layout(&row, 900.0, 56.0, 1.6, 11.0, 300.0, 0.0);
            let w = row_w(row.iter().filter(|d| !**d).count(), row.len(), 56.0, 11.0);
            let (a, b) = (lay.first().map_or(450.0, |l| l.0), lay.last().map_or(450.0, |l| l.0 + l.1));
            assert!((b - a - w).abs() < 0.01 && (a - (900.0 - w) * 0.5).abs() < 0.01);
        }
    }

    /// p619: it hops again and again, never under its place, and the last hop is not cut short.
    #[test]
    fn a_starting_icon_hops_until_its_app_is_there() {
        const DT: f32 = 1.0 / 60.0;
        start_begin("a|", false);
        let (mut tops, mut last, mut rising) = (0, 0.0f32, true);
        for _ in 0..180 {
            assert!(start_step(DT, |_| false));
            let up = start_lift("a|");
            assert!((0.0..=1.0).contains(&up) && (up - last).abs() < 0.12, "{last} {up}");
            if rising && up < last {
                assert!(last > 0.98);
                tops += 1;
            }
            (rising, last) = (up >= last, up);
        }
        assert!((4..=5).contains(&tops), "{tops}");
        while start_step(DT, |k| k == "a|") {
            last = start_lift("a|");
        }
        assert!(last < 0.12 && start_lift("a|") == 0.0 && !starting_any() && !starting("a|"));
        // (an app that never comes: it gives up in time)
        start_begin("c|", false);
        let mut n = 0;
        while start_step(DT, |_| false) {
            n += 1;
        }
        assert!((n as f32 * DT) < START_MOST + 2.0 * HOP);
        // (one whose app cannot be known lands with the next window)
        start_begin("b|", true);
        assert!(start_seen());
        n = 0;
        while start_step(DT, |_| false) {
            n += 1;
        }
        assert!(!starting_any() && n as f32 * DT <= HOP);
    }

    #[test]
    fn an_icon_let_go_lands_without_running_past() {
        for (off, v) in [(120.0, -5000.0), (-120.0, 5000.0), (80.0, 2500.0), (0.0, 700.0)] {
            let mut g = Glide::dropped(off, 0.0, 1.0, (v, 0.0));
            let (mut past, mut n) = (0.0f32, 0);
            while !at_rest(&g.x) {
                g.step(1.0 / 60.0);
                past = past.max(-g.x.value * off.signum());
                n += 1;
                assert!(n < 120);
            }
            assert!(off == 0.0 || past <= 0.0, "{off} {v}: {past}");
        }
    }

    #[test]
    fn the_wheel_goes_round_the_windows() {
        let up = [30, 10, 20];
        // (from another app: the topmost one first)
        assert_eq!(next_window(&up, 5, 1), Some(30));
        assert_eq!(next_window(&up, 10, 1), Some(20));
        assert_eq!(next_window(&up, 30, 1), Some(10));
        assert_eq!(next_window(&up, 10, -1), Some(30));
        assert_eq!(next_window(&[7], 7, 1), None);
        assert_eq!(next_window(&[], 7, 1), None);
    }
}
