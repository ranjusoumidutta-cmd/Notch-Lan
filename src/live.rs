//! p617: the live picture of another window, shown inside one of the app's own (Windows' compositor draws it: the one the
//! taskbar's previews use). Nothing is copied: what happens in the window is seen as it happens, on the graphics card.

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;

use crate::util::Rect;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Px {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Props {
    flags: u32,
    dest: Px,
    src: Px,
    opacity: u8,
    visible: i32,
    client_only: i32,
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmRegisterThumbnail(dest: *mut c_void, src: *mut c_void, id: *mut isize) -> i32;
    fn DwmUnregisterThumbnail(id: isize) -> i32;
    fn DwmUpdateThumbnailProperties(id: isize, props: *const Props) -> i32;
    fn DwmQueryThumbnailSourceSize(id: isize, size: *mut Size) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size {
    cx: i32,
    cy: i32,
}

/// The live picture of a window in another one. (Of two that lie over each other the one made later is in front.)
pub struct Live {
    id: isize,
    told: Option<(Px, Px, u8)>,
}

impl Live {
    /// `src`'s picture for `dest` (a window of this app). Nothing is seen before the first `show`.
    pub fn new(dest: HWND, src: isize) -> Option<Self> {
        let mut id = 0isize;
        let ok = unsafe { DwmRegisterThumbnail(dest.0, src as *mut c_void, &mut id) } >= 0 && id != 0;
        ok.then_some(Self { id, told: None })
    }

    /// The part of the picture that is seen of the window: `frame` in a window of the size `whole` (pixels). Windows leaves
    /// the invisible border round a window out of the picture of one that fills the screen.
    pub fn part(&self, whole: (i32, i32), frame: Px) -> Px {
        let mut s = Size::default();
        unsafe { DwmQueryThumbnailSourceSize(self.id, &mut s) };
        seen_part((s.cx, s.cy), whole, frame)
    }

    /// Shown just as another one is.
    pub fn follow(&mut self, other: &Live) {
        if let Some((dest, src, op)) = other.told {
            self.show(dest, src, op as f32 / 255.0);
        }
    }

    /// Show the part `src` of it at `dest` (pixels of the window it is in). Windows is told only what is new.
    pub fn show(&mut self, dest: Px, src: Px, opacity: f32) {
        let op = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let seen = op > 0 && dest.r > dest.l && dest.b > dest.t && src.r > src.l && src.b > src.t;
        let now = (dest, src, if seen { op } else { 0 });
        if self.told == Some(now) || (!seen && self.told.is_none_or(|t| t.2 == 0)) {
            return;
        }
        self.told = Some(now);
        let p = Props {
            // (place, part, how solid, seen or not, with the window's own frame)
            flags: 0x1 | 0x2 | 0x4 | 0x8 | 0x10,
            dest,
            src,
            opacity: op.max(1),
            visible: seen as i32,
            client_only: 0,
        };
        unsafe { DwmUpdateThumbnailProperties(self.id, &p) };
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        unsafe { DwmUnregisterThumbnail(self.id) };
    }
}

fn seen_part(pic: (i32, i32), whole: (i32, i32), frame: Px) -> Px {
    if pic.0 <= 0 || pic.1 <= 0 || (pic.0 >= whole.0 - 1 && pic.1 >= whole.1 - 1) {
        frame
    } else {
        Px { l: 0, t: 0, r: pic.0, b: pic.1 }
    }
}

/// A picture of the part `src` of a window, meant for `to`, cut off at the edges of `clip`: where it goes and which part of
/// it is left (all in pixels). None when nothing of it is.
pub fn cut(to: Rect, src: Px, clip: Rect) -> Option<(Px, Px)> {
    let (x0, y0) = (to.x.max(clip.x), to.y.max(clip.y));
    let (x1, y1) = (to.right().min(clip.right()), to.bottom().min(clip.bottom()));
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 || to.w <= 0.0 || to.h <= 0.0 {
        return None;
    }
    let (kx, ky) = ((src.r - src.l) as f32 / to.w, (src.b - src.t) as f32 / to.h);
    let at = |v: f32| v.round() as i32;
    let part = Px {
        l: src.l + at((x0 - to.x) * kx),
        t: src.t + at((y0 - to.y) * ky),
        r: src.l + at((x1 - to.x) * kx),
        b: src.t + at((y1 - to.y) * ky),
    };
    Some((Px { l: at(x0), t: at(y0), r: at(x1), b: at(y1) }, part))
}

/// A place in whole pixels: its corner and its size each rounded for itself, so a window on its way keeps its size steady.
pub fn px(r: Rect) -> Px {
    let (l, t) = (r.x.round() as i32, r.y.round() as i32);
    Px { l, t, r: l + r.w.round() as i32, b: t + r.h.round() as i32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_border_is_left_out_once() {
        let frame = Px { l: 8, t: 8, r: 1928, b: 1048 };
        assert_eq!(seen_part((1936, 1056), (1936, 1056), frame), frame);
        assert_eq!(seen_part((1920, 1040), (1936, 1056), frame), Px { l: 0, t: 0, r: 1920, b: 1040 });
        assert_eq!(seen_part((0, 0), (1936, 1056), frame), frame);
    }

    #[test]
    fn a_picture_is_cut_at_the_edge() {
        let src = Px { l: 10, t: 0, r: 1010, b: 500 };
        let clip = Rect::new(0.0, 0.0, 100.0, 100.0);
        // half of it is left of the edge
        let (d, s) = cut(Rect::new(-50.0, 20.0, 100.0, 50.0), src, clip).unwrap();
        assert_eq!((d, s), (Px { l: 0, t: 20, r: 50, b: 70 }, Px { l: 510, t: 0, r: 1010, b: 500 }));
        // all of it inside: nothing is cut
        assert_eq!(cut(Rect::new(0.0, 0.0, 100.0, 50.0), src, clip).unwrap().1, src);
        assert!(cut(Rect::new(200.0, 0.0, 50.0, 50.0), src, clip).is_none());
        // a step on its way does not change its size
        for i in 0..20 {
            let p = px(Rect::new(3.0 + i as f32 * 0.37, 0.0, 99.6, 10.0));
            assert_eq!(p.r - p.l, 100);
        }
    }
}
