//! p618: three fingers down the touchpad with Mission Control closed: every open window goes into the dock, so the desktop is
//! seen. p619: three fingers up, and they are back where they were (it was down once more).

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, ShowWindowAsync, SW_RESTORE};

thread_local! {
    /// The windows that went last time, the one in front first, and whether nothing lay over each.
    static GONE: RefCell<Vec<(isize, bool)>> = const { RefCell::new(Vec::new()) };
}

/// Which of these (the one in front first) nothing lies over: only those are seen whole, so only their pictures pour.
fn clear(at: &[RECT]) -> Vec<bool> {
    // (two that touch do not cover each other)
    let meets = |a: &RECT, b: &RECT| {
        a.left < b.right - 2 && b.left < a.right - 2 && a.top < b.bottom - 2 && b.top < a.bottom - 2
    };
    at.iter().enumerate().map(|(i, r)| !at[..i].iter().any(|o| meets(o, r))).collect()
}

/// The windows of this desktop that are not minimized, the one in front first, and where they are.
fn open() -> Vec<(isize, RECT)> {
    crate::switcher::list_with(true)
        .into_iter()
        .filter(|w| !w.minimized)
        .filter_map(|w| Some((w.hwnd, crate::spaces::frame_of(HWND(w.hwnd as *mut _))?)))
        .collect()
}

/// p619: whether the desktop is seen because its windows went away here: then three fingers up are for them, and not for
/// Mission Control, which would have nothing to show.
pub fn waiting() -> bool {
    GONE.with(|g| g.borrow().iter().any(|b| away(b.0))) && open().is_empty()
}

/// Every window of this desktop that is not minimized goes.
pub fn show() {
    let open = open();
    if open.is_empty() {
        return;
    }
    let seen = clear(&open.iter().map(|o| o.1).collect::<Vec<_>>());
    let all: Vec<isize> = open.iter().map(|o| o.0).collect();
    let tops: Vec<isize> = all.iter().zip(&seen).filter(|s| *s.1).map(|s| *s.0).collect();
    GONE.with(|g| {
        let mut g = g.borrow_mut();
        // (one that went before and is still away comes back with the rest, under them)
        let before: Vec<_> = g.drain(..).filter(|b| away(b.0) && !all.contains(&b.0)).map(|b| (b.0, false)).collect();
        *g = all.iter().copied().zip(seen).chain(before).collect();
    });
    crate::genie::send_down(&all, &tops);
}

fn away(h: isize) -> bool {
    let h = HWND(h as *mut _);
    unsafe { IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() }
}

/// The ones that went last time come back.
pub fn come_back() {
    let back: Vec<(isize, bool)> = GONE.with(|g| g.borrow_mut().drain(..).filter(|b| away(b.0)).collect());
    let put = |h: isize| unsafe {
        let _ = ShowWindowAsync(HWND(h as *mut _), SW_RESTORE);
    };
    crate::genie::hush();
    // the lowest first; the ones that were seen whole pour out of the dock over them
    back.iter().rev().filter(|b| !b.1).for_each(|b| put(b.0));
    for &(h, _) in back.iter().rev().filter(|b| b.1) {
        if !crate::genie::restore(h) {
            put(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_windows_seen_whole_pour() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        // (two side by side, one under both, and one off to the side)
        let at = [r(0, 0, 960, 1000), r(959, 0, 1920, 1000), r(100, 100, 900, 700), r(1930, 0, 2500, 900)];
        assert_eq!(clear(&at), [true, true, false, true]);
        assert!(clear(&[]).is_empty());
    }
}
