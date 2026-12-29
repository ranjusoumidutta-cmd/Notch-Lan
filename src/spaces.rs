//! p617: Windows' desktops (Task View's), for Mission Control's bar: how many there are, their names, which one is shown and
//! what is open on the others.
//!
//! Only what Windows says openly is used: the list is read where Windows keeps it, a window's desktop is asked of the public
//! interface, and going to another desktop, adding one or closing one is Windows' own shortcut (Windows+Ctrl+arrow, D, F4).
//! Nothing here runs while Mission Control is closed.

use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::*;

const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";

/// One of the desktops.
#[derive(Clone, PartialEq, Debug)]
pub struct Space {
    pub id: [u8; 16],
    pub name: String,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn binary(key: &str, name: PCWSTR) -> Vec<u8> {
    let key = wide(key);
    let mut buf = vec![0u8; 16 * 64];
    let mut n = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            name,
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut n),
        )
    };
    buf.truncate(if r.0 == 0 { n as usize } else { 0 });
    buf
}

fn text(key: &str, name: PCWSTR) -> String {
    let key = wide(key);
    let mut buf = [0u16; 256];
    let mut n = std::mem::size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut n),
        )
    };
    if r.0 != 0 {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// A desktop's number as Windows writes it: "{1B2C...}".
fn braces(id: &[u8; 16]) -> String {
    let b = id;
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// The desktops out of what Windows keeps, and which one is shown. (Always at least one.)
fn sort_out(all: &[u8], now: &[u8], name: impl Fn(&[u8; 16]) -> String) -> (Vec<Space>, usize) {
    let mut out: Vec<Space> = Vec::new();
    for id in all.chunks_exact(16).filter_map(|c| <[u8; 16]>::try_from(c).ok()) {
        let own = name(&id);
        let name = if own.trim().is_empty() { format!("Desktop {}", out.len() + 1) } else { own };
        out.push(Space { id, name });
    }
    if out.len() <= 1 {
        // (one desktop alone is only "Desktop", as on a Mac)
        let own = out.pop().filter(|s| s.name != "Desktop 1");
        out = vec![own.unwrap_or(Space { id: now.try_into().unwrap_or_default(), name: "Desktop".into() })];
    }
    let at = out.iter().position(|s| s.id[..] == *now).unwrap_or(0);
    (out, at)
}

/// The desktops in their order, and which one is shown.
pub fn list() -> (Vec<Space>, usize) {
    let all = binary(KEY, w!("VirtualDesktopIDs"));
    let mut now = binary(KEY, w!("CurrentVirtualDesktop"));
    if now.len() != 16 {
        // (Windows 10 keeps it per sign-in)
        let mut session = 0u32;
        unsafe {
            let _ = windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut session);
        }
        now = binary(
            &format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\SessionInfo\\{session}\\VirtualDesktops"),
            w!("CurrentVirtualDesktop"),
        );
    }
    sort_out(&all, &now, |id| text(&format!("{KEY}\\Desktops\\{}", braces(id)), w!("Name")))
}

fn press(keys: &[VIRTUAL_KEY]) {
    let key = |vk: VIRTUAL_KEY, up: bool| {
        let mut how = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
        if vk == VK_LEFT || vk == VK_RIGHT || vk == VK_LWIN {
            how |= KEYEVENTF_EXTENDEDKEY;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: how, time: 0, dwExtraInfo: 0 } },
        }
    };
    let mut all: Vec<INPUT> = keys.iter().map(|&k| key(k, false)).collect();
    all.extend(keys.iter().rev().map(|&k| key(k, true)));
    unsafe {
        SendInput(&all, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Go so many desktops to the right (or left: negative).
pub fn go(steps: i32) {
    for _ in 0..steps.unsigned_abs().min(40) {
        press(&[VK_LWIN, VK_CONTROL, if steps > 0 { VK_RIGHT } else { VK_LEFT }]);
    }
}

/// Add a desktop after the last one (Windows goes to it).
pub fn add() {
    press(&[VK_LWIN, VK_CONTROL, VK_D]);
}

/// p618: close the desktop that is shown (Windows goes to the one before it, or after the first one, and takes the windows of
/// the closed one there: none of them is closed).
pub fn close() {
    press(&[VK_LWIN, VK_CONTROL, VK_F4]);
}

/// A window on another desktop: which desktop, the window, and where it lies on the screen (its visible frame).
pub struct Far {
    pub space: usize,
    pub hwnd: isize,
    pub at: RECT,
}

/// Where a window lies as it is seen (without the invisible border Windows puts round it).
pub fn frame_of(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        let ok = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, 16).is_ok();
        if !ok || r.right <= r.left || r.bottom <= r.top {
            GetWindowRect(h, &mut r).ok()?;
        }
    }
    // p621: a maximized window reaches past the screen with its invisible border, and Windows counts that in: taken as it is, the
    // window's picture in Mission Control ended a few pixels too large, and jumped as the window itself took over
    if unsafe { IsZoomed(h) }.as_bool() {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
        if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
            r = filled(r, mi.rcWork, mi.rcMonitor);
        }
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// p621: what is seen of a maximized window that Windows puts at `r`, on a screen (`mon`) with this much room (`work`): the room,
/// if it is off by no more than such a border on each side, else what is on the screen of it.
fn filled(r: RECT, work: RECT, mon: RECT) -> RECT {
    let near = |a: i32, b: i32| (a - b).abs() <= 18;
    if near(r.left, work.left) && near(r.top, work.top) && near(r.right, work.right) && near(r.bottom, work.bottom) {
        return work;
    }
    RECT {
        left: r.left.max(mon.left),
        top: r.top.max(mon.top),
        right: r.right.min(mon.right),
        bottom: r.bottom.min(mon.bottom),
    }
}

/// The windows of the desktops that are not shown, the one in front last. (COM must be there on the thread that asks.)
pub fn far(spaces: &[Space], now: usize) -> Vec<Far> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let out = &mut *(lp.0 as *mut Vec<isize>);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        // (2: put away by Windows itself, as it does with the windows of the other desktops)
        if cloaked == 2
            && IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
            && GetWindow(h, GW_OWNER).map_or(true, |o| o.is_invalid())
            && (ex & WS_EX_TOOLWINDOW.0 == 0 || ex & WS_EX_APPWINDOW.0 != 0)
            && GetWindowTextLengthW(h) > 0
        {
            out.push(h.0 as isize);
        }
        true.into()
    }
    let mut found: Vec<isize> = Vec::new();
    let mut out = Vec::new();
    unsafe {
        let Ok(all) = CoCreateInstance::<_, IVirtualDesktopManager>(&VirtualDesktopManager, None, CLSCTX_ALL) else {
            return out;
        };
        let _ = EnumWindows(Some(cb), LPARAM(&mut found as *mut _ as isize));
        for h in found.into_iter().rev() {
            let hwnd = HWND(h as *mut _);
            let Ok(id) = all.GetWindowDesktopId(hwnd) else { continue };
            let Some(space) = spaces.iter().position(|s| guid(&s.id) == id).filter(|&i| i != now) else { continue };
            if let Some(at) = frame_of(hwnd) {
                out.push(Far { space, hwnd: h, at });
            }
        }
    }
    // (more would not be made out in so small a picture)
    let most = out.len().saturating_sub(40);
    out.split_off(most)
}

fn guid(b: &[u8; 16]) -> GUID {
    GUID {
        data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        data2: u16::from_le_bytes([b[4], b[5]]),
        data3: u16::from_le_bytes([b[6], b[7]]),
        data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// p621: a maximized window's picture ends exactly where the window itself is.
    #[test]
    fn a_maximized_window_is_as_large_as_its_room() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let (mon, work) = (r(0, 0, 1920, 1080), r(0, 30, 1920, 1080));
        // (with its invisible border counted in, at 100% and at 200%, and without it)
        assert_eq!(filled(r(-8, 22, 1928, 1088), work, mon), work);
        assert_eq!(filled(r(-16, 14, 1936, 1096), work, mon), work);
        assert_eq!(filled(work, work, mon), work);
        // (one that keeps clear of the dock by itself stays as it is, and what reaches past the screen is not seen)
        assert_eq!(filled(r(0, 30, 1920, 1000), work, mon), r(0, 30, 1920, 1000));
        assert_eq!(filled(r(-8, -8, 1928, 1000), work, mon), r(0, 0, 1920, 1000));
    }

    #[test]
    fn the_desktops_have_names_and_an_order() {
        let (a, b, c) = ([1u8; 16], [2u8; 16], [3u8; 16]);
        let all = [a, b, c].concat();
        let own = |id: &[u8; 16]| if id[0] == 2 { "Work".to_string() } else { String::new() };
        let (s, at) = sort_out(&all, &c, own);
        assert_eq!(s.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Desktop 1", "Work", "Desktop 3"]);
        assert_eq!(at, 2);
        // one alone, nothing known, or the shown one not in the list
        let (s, at) = sort_out(&a, &a, |_| String::new());
        assert_eq!((s.len(), s[0].name.as_str(), at), (1, "Desktop", 0));
        let (s, _) = sort_out(&b, &b, own);
        assert_eq!(s[0].name, "Work");
        assert_eq!(sort_out(&[], &[], |_| String::new()).0.len(), 1);
        assert_eq!(sort_out(&all, &[9; 16], |_| String::new()).1, 0);
        // (half a number at the end is passed over)
        assert_eq!(sort_out(&all[..40], &a, |_| String::new()).0.len(), 2);
    }

    #[test]
    fn numbers_are_written_as_windows_does() {
        let id = [0x78, 0x56, 0x34, 0x12, 0xCD, 0xAB, 0x01, 0xEF, 1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(braces(&id), "{12345678-ABCD-EF01-0102-030405060708}");
        assert_eq!(guid(&id).data1, 0x1234_5678);
    }
}
