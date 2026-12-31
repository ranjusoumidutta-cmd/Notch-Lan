//! p623: the screen's corners are round, as on a MacBook: in each corner of every monitor lies a small black picture with Apple's
//! smooth curve cut out of it, in front of everything, letting every click through.
//!
//! Measured on a MacBook's screen (1231 x 808 in the picture): corners of 25.75, that is 2.1 % of the long side or 3.2 % of the
//! short one, with Apple's 60 % corner smoothing. So each monitor's follow its own size: 38 pixels on 1920 x 1200, 46 on
//! 2560 x 1440, 69 on 4K. An ultrawide screen goes by its height.
//!
//! The pictures never change, so they cost nothing: Windows keeps them (64 KB for one screen). They are left out of screen pictures
//! where Windows allows it, as the corners of a Mac's screen are.

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC, HMONITOR,
    MONITORINFO,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetTopWindow, GetWindow, GetWindowRect, IsWindowVisible,
    RegisterClassW, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, UpdateLayeredWindow, GW_HWNDNEXT, GW_HWNDPREV,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSENDCHANGING, SWP_NOSIZE, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WDA_EXCLUDEFROMCAPTURE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS: PCWSTR = w!("DynamicNotchRoundScreen");

/// How round Apple's screen is, as a share of its long and of its short side.
const OF_LONG: f32 = 25.75 / 1231.0;
const OF_SHORT: f32 = 25.75 / 808.0;

thread_local! {
    /// The corners on the screens now, and the screens they were made for (pixels: left, top, right, bottom).
    static ALL: RefCell<(Vec<HWND>, Vec<[i32; 4]>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

/// How round the corners of a screen of `w` x `h` pixels are (pixels).
fn radius(w: i32, h: i32) -> f32 {
    let (long, short) = (w.max(h) as f32, w.min(h) as f32);
    (long * OF_LONG).min(short * OF_SHORT)
}

/// The curve of a corner `r` round with Apple's smoothing, from where it leaves the top edge to where it reaches the left one: how far
/// right of the corner and how far below it (the same curve as `smooth_rounded_rect` draws).
fn curve(r: f32) -> Vec<(f32, f32)> {
    let s = crate::gfx::SMOOTHING;
    let arc = 90.0 * (1.0 - s);
    let chord = (arc * 0.5).to_radians().sin() * r * std::f32::consts::SQRT_2;
    let c = r * ((90.0 - arc) * 0.25).to_radians().tan() * (45.0 * s).to_radians().cos();
    let d = c * (45.0 * s).to_radians().tan();
    let p = (1.0 + s) * r;
    let b = ((p - chord - c - d) / 3.0).max(0.0);
    let from = (p - 3.0 * b - c, d);
    const N: usize = 32;
    let mut out = Vec::with_capacity(3 * N + 1);
    // the easing in, then the round part (its middle on the diagonal)
    for i in 0..N {
        let t = i as f32 / N as f32;
        let (k0, k1, k2, k3) = ((1.0 - t).powi(3), 3.0 * (1.0 - t).powi(2) * t, 3.0 * (1.0 - t) * t * t, t.powi(3));
        out.push((k0 * p + k1 * (p - 2.0 * b) + k2 * (p - 3.0 * b) + k3 * from.0, k3 * from.1));
    }
    let (a0, a1) = ((from.1 - r).atan2(from.0 - r), (from.0 - r).atan2(from.1 - r));
    let a1 = if a1 > a0 { a1 - std::f32::consts::TAU } else { a1 };
    for i in 0..=N {
        let a = a0 + (a1 - a0) * i as f32 / N as f32;
        out.push((r + r * a.cos(), r + r * a.sin()));
    }
    // (and out again, its mirror image)
    let back: Vec<_> = out[..N].iter().rev().map(|(x, y)| (*y, *x)).collect();
    out.extend(back);
    out
}

/// The black of a screen's top left corner: how many pixels wide and high it is, and how much of each pixel lies outside the curve
/// (0 - 255). The other three are its mirror images.
fn corner(w: i32, h: i32) -> (usize, Vec<u8>) {
    let line = curve(radius(w, h));
    let size = line.first().map_or(1, |p| p.0.ceil() as usize + 1);
    // how far in the black reaches at `y`
    let reach = |y: f32| {
        let i = line.partition_point(|p| p.1 < y).clamp(1, line.len() - 1);
        let (a, b) = (line[i - 1], line[i]);
        let k = if b.1 - a.1 > 1e-5 { ((y - a.1) / (b.1 - a.1)).clamp(0.0, 1.0) } else { 0.0 };
        a.0 + (b.0 - a.0) * k
    };
    const SUB: usize = 64;
    let mut sum = vec![0f32; size * size];
    for row in 0..size * SUB {
        let x = reach((row as f32 + 0.5) / SUB as f32);
        for (px, v) in sum[row / SUB * size..][..size].iter_mut().enumerate() {
            *v += (x - px as f32).clamp(0.0, 1.0);
        }
    }
    (size, sum.into_iter().map(|v| (v / SUB as f32 * 255.0 + 0.5) as u8).collect())
}

fn screens() -> Vec<[i32; 4]> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, to: LPARAM) -> windows::core::BOOL {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut mi).as_bool() {
            let r = mi.rcMonitor;
            (*(to.0 as *mut Vec<[i32; 4]>)).push([r.left, r.top, r.right, r.bottom]);
        }
        true.into()
    }
    let mut v: Vec<[i32; 4]> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Puts the corners on every screen as the screens are now (`on` false: takes them away). Called at the start, when a screen comes,
/// goes or changes its size, and when the setting changes.
pub fn sync(on: bool) {
    let now = if on { screens() } else { Vec::new() };
    if ALL.with(|a| a.borrow().1 == now) {
        raise();
        return;
    }
    let old = ALL.with(|a| std::mem::take(&mut *a.borrow_mut()));
    let mut made = Vec::with_capacity(now.len() * 4);
    for s in &now {
        let (w, h) = (s[2] - s[0], s[3] - s[1]);
        if w < 200 || h < 200 {
            continue;
        }
        let (n, cover) = corner(w, h);
        for i in 0..4 {
            let (right, foot) = (i % 2 == 1, i >= 2);
            let x = if right { s[2] - n as i32 } else { s[0] };
            let y = if foot { s[3] - n as i32 } else { s[1] };
            made.extend(unsafe { put(x, y, n, &cover, right, foot) });
        }
    }
    ALL.with(|a| *a.borrow_mut() = (made, now));
    for h in old.0 {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// One corner's window, with its picture.
unsafe fn put(x: i32, y: i32, n: usize, cover: &[u8], right: bool, foot: bool) -> Option<HWND> {
    let module = GetModuleHandleW(None).ok()?;
    let class =
        WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: CLASS, ..Default::default() };
    // (there already, every time but the first)
    RegisterClassW(&class);
    let look = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
    let side = n as i32;
    let hwnd =
        CreateWindowExW(look, CLASS, w!(""), WS_POPUP, x, y, side, side, None, None, Some(module.into()), None).ok()?;
    let shown = picture(hwnd, (x, y), (n, n), |px| {
        for (i, p) in px.iter_mut().enumerate() {
            let (cx, cy) = (i % n, i / n);
            let (sx, sy) = (if right { n - 1 - cx } else { cx }, if foot { n - 1 - cy } else { cy });
            // (black, as strong as the pixel lies outside the curve)
            *p = u32::from(cover[sy * n + sx]) << 24;
        }
    });
    if !shown {
        let _ = DestroyWindow(hwnd);
        return None;
    }
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    Some(hwnd)
}

/// Gives a layered window at `at` its picture of `wide` x `high` pixels, which `fill` draws. False: it could not be made.
pub unsafe fn picture(
    hwnd: HWND,
    (x, y): (i32, i32),
    (wide, high): (usize, usize),
    fill: impl FnOnce(&mut [u32]),
) -> bool {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: wide as i32,
            // (from the top down)
            biHeight: -(high as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(None);
    let mut bits = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(dc);
        return false;
    };
    if !bits.is_null() {
        fill(std::slice::from_raw_parts_mut(bits as *mut u32, wide * high));
    }
    let was = SelectObject(dc, bmp.into());
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let (at, size, from) = (POINT { x, y }, SIZE { cx: wide as i32, cy: high as i32 }, POINT::default());
    let done = !bits.is_null()
        && UpdateLayeredWindow(
            hwnd,
            None,
            Some(&at),
            Some(&size),
            Some(dc),
            Some(&from),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .is_ok();
    SelectObject(dc, was);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(dc);
    done
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

/// The window right in front of `h`, not counting the corners (they are in front of everything, and nobody's business).
pub fn over(h: HWND) -> Option<HWND> {
    let mine = ALL.with(|a| a.try_borrow().map(|a| a.0.clone())).unwrap_or_default();
    let mut at = h;
    loop {
        at = unsafe { GetWindow(at, GW_HWNDPREV) }.ok().filter(|h| !h.is_invalid())?;
        if !mine.contains(&at) {
            return Some(at);
        }
    }
}

/// Brings the corners back in front if another window came over one of them (looked at when another app comes to the front, and once
/// a second along with the menu bar's clock: a few dozen quick questions, and nothing is moved unless it has to be).
pub fn raise() {
    let Ok(mine) = ALL.with(|a| a.try_borrow().map(|a| a.0.clone())) else { return };
    if mine.is_empty() {
        return;
    }
    unsafe {
        let rect = |h: HWND| {
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).is_ok().then_some(r)
        };
        let spots: Vec<RECT> = mine.iter().filter_map(|h| rect(*h)).collect();
        let (mut left, mut covered) = (mine.len(), false);
        let mut at = GetTopWindow(None).ok();
        for _ in 0..400 {
            let Some(h) = at.filter(|h| !h.is_invalid()) else { break };
            if mine.contains(&h) {
                left -= 1;
                if left == 0 {
                    break;
                }
            } else if IsWindowVisible(h).as_bool() {
                covered = rect(h).is_some_and(|r| {
                    spots.iter().any(|s| r.left < s.right && s.left < r.right && r.top < s.bottom && s.top < r.bottom)
                }) && !crate::openwith::cloaked(h);
                if covered {
                    break;
                }
            }
            at = GetWindow(h, GW_HWNDNEXT).ok();
        }
        if covered {
            let stay = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING;
            for h in &mine {
                let _ = SetWindowPos(*h, Some(HWND_TOPMOST), 0, 0, 0, 0, stay);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_larger_screen_has_larger_corners() {
        let at = |w, h| radius(w, h).round();
        assert_eq!((at(1920, 1080), at(1920, 1200), at(2560, 1440), at(3840, 2160)), (34.0, 38.0, 46.0, 69.0));
        // (an ultrawide screen goes by its height, and one stood on its side is as round as it was lying)
        assert_eq!(at(3440, 1440), at(2560, 1440));
        assert_eq!(at(1200, 1920), at(1920, 1200));
    }

    /// The curve lies on the MacBook's own, as read off its picture: how far in the black reaches at each height (its screen 1231
    /// wide, both its upper corners).
    #[test]
    fn the_curve_is_the_macbooks() {
        let line = curve(radius(1231, 808));
        let apple =
            [(3.0, 14.0), (4.0, 12.1), (5.0, 10.2), (7.0, 7.95), (10.0, 5.15), (13.0, 3.35), (16.0, 1.9), (20.0, 1.15)];
        for (y, x) in apple.into_iter().chain([(24.0, 0.35f32), (30.0, 0.2), (40.0, 0.0)]) {
            let off = line.iter().map(|p| (p.0 - x).hypot(p.1 - y)).fold(f32::MAX, f32::min);
            assert!(off < 0.8, "{off} off at {y}");
        }
        let (n, c) = corner(1231, 808);
        // the same both ways, black in the very corner, nothing left where the picture ends
        assert!((0..n).all(|a| (0..n).all(|b| c[a * n + b].abs_diff(c[b * n + a]) < 6)));
        assert!(c[0] == 255 && c[n * n - 1] == 0 && (n - 1..n * n).step_by(n).skip(1).all(|i| c[i] < 40));
    }
}
