//! p633: the soft shade on the wallpaper behind the menu bar, as macOS 27 has it: its bar over the desktop does not blur at all (the
//! wallpaper's finest lines stay sharp under its words); the top of the wallpaper is only darker.
//!
//! Measured on 32 full screens of macOS 27 (no blur in any of them) and, for the shade, on eight strips of plain sky in three pictures
//! of a 3008 x 1692 screen and on the light parts of a 1408 x 881 one: 28 % of the light is gone at the top, as much down to 1.8 % of
//! the screen's height, and nothing from 7.6 % on. It is part of the wallpaper: every window lies in front of it.
//!
//! One still picture on the desktop that lets every click through: it costs nothing once it is there, and Windows' own live blur behind
//! the bar is no longer needed.

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, ShowWindow, HWND_BOTTOM,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS: PCWSTR = w!("DynamicNotchBarShade");

/// How much of the light the shade takes, down to where it is all there, and from where on there is none (shares of the screen's height).
const DARK: f32 = 0.28;
const FULL_TO: f32 = 0.018;
const GONE_AT: f32 = 0.076;

thread_local! {
    /// The shade there is now, and the screen it was made for (pixels: left, top, width, height).
    static NOW: RefCell<Option<(HWND, [i32; 4])>> = const { RefCell::new(None) };
}

/// How dark it is `y` down, a share of the screen's height.
fn dark(y: f32) -> f32 {
    let t = ((y - FULL_TO) / (GONE_AT - FULL_TO)).clamp(0.0, 1.0);
    DARK * (1.0 - t * t * (3.0 - 2.0 * t))
}

/// Puts the shade at the top of this screen, or takes it away. (There already: nothing is done.)
pub fn sync(screen: Option<[i32; 4]>) {
    let screen = screen.filter(|s| s[2] > 200 && s[3] > 200);
    if NOW.with(|n| n.borrow().map(|n| n.1)) == screen {
        return;
    }
    let old = NOW.with(|n| n.borrow_mut().take());
    if let Some(s) = screen {
        let made = unsafe { put(s) };
        NOW.with(|n| *n.borrow_mut() = made.map(|h| (h, s)));
    }
    if let Some((h, _)) = old {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

unsafe fn put([x, y, wide, high]: [i32; 4]) -> Option<HWND> {
    let module = GetModuleHandleW(None).ok()?;
    let class =
        WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: CLASS, ..Default::default() };
    // (there already, every time but the first)
    RegisterClassW(&class);
    let rows = (high as f32 * GONE_AT).ceil() as usize;
    let look = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let hwnd = CreateWindowExW(
        look,
        CLASS,
        w!(""),
        WS_POPUP,
        x,
        y,
        wide,
        rows as i32,
        crate::desk::desktop_owner(),
        None,
        Some(module.into()),
        None,
    )
    .ok()?;
    if !crate::roundscreen::picture(hwnd, (x, y), (wide as usize, rows), |px| shade(px, wide as usize, high as f32)) {
        let _ = DestroyWindow(hwnd);
        return None;
    }
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    Some(hwnd)
}

/// The shade's pixels: black, row by row less of it. The steps from one strength to the next are broken up so that none shows as a line.
fn shade(px: &mut [u32], wide: usize, high: f32) {
    // (the usual 4 x 4 order)
    const MIX: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    for (row, line) in px.chunks_exact_mut(wide.max(1)).enumerate() {
        let v = dark((row as f32 + 0.5) / high) * 255.0;
        for (i, p) in line.iter_mut().enumerate() {
            *p = ((v + (f32::from(MIX[row % 4][i % 4]) + 0.5) / 16.0) as u32) << 24;
        }
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is left of the light in Apple's own pictures: `MacStories`' three screens of 1692 points (the middle of eight strips).
    #[test]
    fn the_shade_is_apples() {
        for (y, left) in
            [(0.0, 0.715), (24.0, 0.72), (48.0, 0.755), (64.0, 0.80), (80.0, 0.855), (112.0, 0.965), (128.0, 0.99)]
        {
            let ours = 1.0 - dark(y / 1692.0);
            assert!((ours - left).abs() < 0.03, "{y}: {ours} for {left}");
        }
    }

    #[test]
    fn it_only_gets_lighter_and_ends_in_nothing() {
        let (wide, high) = (64usize, 1080f32);
        let rows = (high * GONE_AT).ceil() as usize;
        let mut px = vec![0u32; wide * rows];
        shade(&mut px, wide, high);
        let row = |r: usize| px[r * wide..][..wide].iter().map(|p| (p >> 24) as f32).sum::<f32>() / wide as f32;
        assert!((row(4) / 255.0 - DARK).abs() < 0.003);
        assert!((1..rows).all(|r| row(r) <= row(r - 1) + 0.3) && row(rows - 1) < 0.6);
        // (black, nothing else)
        assert!(px.iter().all(|p| p & 0xFF_FFFF == 0));
    }
}
