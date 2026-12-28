//! Quitting programs the way the X of their windows does it: every window is asked to close, so a program can offer to
//! save what is not saved. Only one that was asked for by name (Quit App and Restart App in the tray's menu) is ended when
//! it stays, and never while it shows a window that may be asking something.

use std::time::Duration;

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId,
    IsHungAppWindow, IsWindowVisible, PostMessageW, GWL_EXSTYLE, GW_OWNER, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

/// How long a program gets to close by itself before it is ended (seconds), and how long one that asks something is
/// waited for before Restart App gives up.
const GRACE: f32 = 4.0;
const PATIENCE: f32 = 60.0;

/// Programs of Windows' own shell: ending one takes the desktop or the taskbar along.
const NEVER: [&str; 4] = ["explorer.exe", "applicationframehost.exe", "shellexperiencehost.exe", "dwm.exe"];

fn file_of(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase()
}

/// `b` is the program at `a`: that very file, or another version of it beside it (some programs move to a new folder with
/// every update, "app-1.2" and "app-1.3").
fn same_program(a: &str, b: &str) -> bool {
    let home = |p: &str| p.rsplitn(3, '\\').nth(2).unwrap_or("").to_ascii_lowercase();
    let version = |p: &str| p.rsplit('\\').nth(1).is_some_and(|d| d.contains(|c: char| c.is_ascii_digit()));
    a.eq_ignore_ascii_case(b)
        || (file_of(a) == file_of(b) && version(a) && version(b) && !home(a).is_empty() && home(a) == home(b))
}

/// The windows at the top of the screen's tree, with the process each belongs to.
fn windows() -> Vec<(HWND, u32)> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(HWND, u32)>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        out.push((h, pid));
        true.into()
    }
    let mut v: Vec<(HWND, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// The desktop or the taskbar: closing it asks to shut the computer down.
unsafe fn is_shell(h: HWND) -> bool {
    let mut cls = [0u16; 64];
    let n = GetClassNameW(h, &mut cls).max(0) as usize;
    let class = String::from_utf16_lossy(&cls[..n.min(64)]);
    matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// A window people see as one of a program's own (one on another desktop too).
unsafe fn is_main(h: HWND) -> bool {
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
    GetWindow(h, GW_OWNER).map_or(true, |o| o.is_invalid())
        && (ex & WS_EX_TOOLWINDOW.0 == 0 || ex & WS_EX_APPWINDOW.0 != 0)
        && GetWindowTextLengthW(h) > 0
        && !is_shell(h)
}

fn ask(h: HWND) {
    unsafe {
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// Close Window: the front window is asked to close (never the desktop).
pub fn close_front(target: isize) {
    let h = HWND(target as *mut _);
    if !unsafe { is_shell(h) } {
        ask(h);
    }
}

/// The web app a browser's window belongs to (empty: it is the browser's own, or no browser's at all).
fn web_app(h: HWND) -> String {
    app_id(h).filter(|s| s.contains("_crx_")).unwrap_or_default()
}

/// The name Windows knows a window's app by (a Store app's: "Package!App"), when it has one.
pub fn app_id(h: HWND) -> Option<String> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
    // (PKEY_AppUserModel_ID)
    const ID: PROPERTYKEY =
        PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
    unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(h).and_then(|s| s.GetValue(&ID)).map(|v| v.to_string()) }
        .ok()
        .filter(|s| !s.is_empty())
}

/// Quit in the app menu: all windows of the program the front window `target` belongs to are asked to close (a web app's
/// only its own, not the browser's). A program that keeps one open stays: nothing is ended.
pub fn quit_front(target: isize) {
    let _ = std::thread::Builder::new().name("bar-quit".into()).spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let front = HWND(target as *mut _);
        if unsafe { is_shell(front) } {
            return;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(front, Some(&mut pid));
        }
        let path = crate::dock::exe_of(pid);
        // (Store apps share one program for their frames, and the desktop is File Explorer's: there only windows like
        // the one in front, or that one alone)
        let file = file_of(&path);
        if path.is_empty() || (file != "explorer.exe" && NEVER.contains(&file.as_str())) {
            ask(front);
            return;
        }
        let app = web_app(front);
        for (h, p) in windows() {
            let mine = p == pid || crate::dock::exe_of(p).eq_ignore_ascii_case(&path);
            if mine && unsafe { IsWindowVisible(h).as_bool() && is_main(h) } && web_app(h) == app {
                ask(h);
            }
        }
    });
}

/// The processes running this program (not another one whose file has the same name), and where each one's file is.
fn running(path: &str) -> Vec<(u32, String)> {
    let want = file_of(path);
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(&want) {
                let exe = crate::dock::exe_of(e.th32ProcessID);
                if same_program(path, &exe) {
                    out.push((e.th32ProcessID, exe));
                }
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// It shows a window that answers: it may be asking whether to save, so it is left alone.
fn asking(of: &[(u32, String)]) -> bool {
    windows().iter().any(|&(h, p)| {
        of.iter().any(|q| q.0 == p) && unsafe { IsWindowVisible(h).as_bool() && !IsHungAppWindow(h).as_bool() }
    })
}

/// Ends one process, if it still is this program.
fn end(pid: u32, path: &str) {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let same = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok()
            && String::from_utf16_lossy(&buf[..len as usize]).eq_ignore_ascii_case(path);
        if same {
            let _ = TerminateProcess(h, 1);
        }
        let _ = CloseHandle(h);
    }
}

/// Quit App and Restart App of a tray icon (`again`: it is started afresh). Its windows are asked to close; if it is still
/// there after a few seconds (most tray programs only hide) it is ended, unless it shows a window that may be asking
/// something: then the answer is the person's.
pub fn stop_program(path: &str, again: bool) {
    let path = path.replace('/', "\\");
    let _ = std::thread::Builder::new().name("bar-stop".into()).spawn(move || {
        let file = file_of(&path);
        let me = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&path));
        if !file.ends_with(".exe") || NEVER.contains(&file.as_str()) || me {
            return;
        }
        let first = running(&path);
        // (the version that runs is the one started again)
        let start = first.first().map_or_else(|| path.clone(), |p| p.1.clone());
        for (h, p) in windows() {
            if first.iter().any(|q| q.0 == p) && unsafe { is_main(h) } {
                ask(h);
            }
        }
        const STEP: f32 = 0.25;
        let (mut t, mut left) = (0.0, first);
        while !left.is_empty() && t < PATIENCE {
            std::thread::sleep(Duration::from_secs_f32(STEP));
            t += STEP;
            left = running(&path);
            if t < GRACE || left.is_empty() {
                continue;
            }
            if !asking(&left) {
                left.iter().for_each(|(p, exe)| end(*p, exe));
            } else if !again {
                return;
            }
        }
        if again && left.is_empty() {
            std::thread::sleep(Duration::from_millis(400));
            crate::sys::shell_open(&start);
        }
    });
}
