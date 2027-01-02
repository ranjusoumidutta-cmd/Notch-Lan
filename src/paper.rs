//! p617: the desktop picture as it lies on one screen, for Mission Control: the windows part and the desktop shows, as on a
//! Mac, and it stands behind the names of the desktops, blurred.
//!
//! Cost: nothing is kept in memory while it is not on screen. A finished picture (already as large as the screen) is kept
//! as a file in the app's folder, so from the second time on it is only read, not unpacked again; when the desktop picture
//! or the screen has changed it is made again.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, IWICBitmapSource, IWICImagingFactory, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::gfx::ImageData;
use crate::util::Rect;

/// The desktop picture of one screen: as large as the screen, small (for the pictures of the desktops), and tiny and soft (it
/// is stretched to stand for the picture blurred).
pub struct Paper {
    pub screen: (i32, i32, i32, i32),
    pub full: ImageData,
    pub mini: ImageData,
    pub soft: ImageData,
    /// How light it is at its top (0 black - 1 white).
    pub light: f32,
}

pub type Slot = Arc<Mutex<Option<Paper>>>;

/// How the picture fills the screen, by Windows' own numbers.
const CENTRE: i32 = 0;
const TILE: i32 = 1;
const STRETCH: i32 = 2;
const FIT: i32 = 3;
const SPAN: i32 = 5;

/// Where a picture of `iw` x `ih` goes on a screen of `w` x `h` (`all`: every screen together, seen from this one's corner).
fn places(fit: i32, (iw, ih): (f32, f32), (w, h): (f32, f32), all: Rect) -> Vec<Rect> {
    let mid = |b: Rect, k: f32| Rect::centered(b.cx(), b.cy(), iw * k, ih * k);
    let me = Rect::new(0.0, 0.0, w, h);
    if iw < 1.0 || ih < 1.0 {
        return Vec::new();
    }
    match fit {
        CENTRE => vec![mid(me, 1.0)],
        STRETCH => vec![me],
        FIT => vec![mid(me, (w / iw).min(h / ih))],
        SPAN => vec![mid(all, (all.w / iw).max(all.h / ih))],
        TILE => {
            // (the first one begins at the corner of all the screens)
            let (x0, y0) = (all.x.rem_euclid(iw) - iw, all.y.rem_euclid(ih) - ih);
            let (nx, ny) = (((w - x0) / iw).ceil() as i32, ((h - y0) / ih).ceil() as i32);
            let one = |i: i32| Rect::new(x0 + (i % nx) as f32 * iw, y0 + (i / nx) as f32 * ih, iw, ih);
            (0..(nx * ny).min(4096)).map(one).filter(|r| r.right() > 0.0 && r.bottom() > 0.0).collect()
        }
        _ => vec![mid(me, (w / iw).max(h / ih))],
    }
}

/// What the desktop shows on a screen: the file, how it fills the screen, and the colour behind it (0x00BBGGRR).
struct What {
    path: String,
    fit: i32,
    ground: u32,
}

fn what(screen: RECT) -> What {
    let text = |p: windows::core::PWSTR| unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    };
    let asked = || unsafe {
        let d: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
        let fit = d.GetPosition().map_or(4, |p| p.0);
        let ground = d.GetBackgroundColor().map_or(0, |c| c.0);
        for i in 0..d.GetMonitorDevicePathCount().ok()? {
            let Ok(id) = d.GetMonitorDevicePathAt(i).map(text) else { continue };
            let id = HSTRING::from(id);
            if d.GetMonitorRECT(PCWSTR(id.as_ptr())).is_ok_and(|r| r == screen) {
                let path = d.GetWallpaper(PCWSTR(id.as_ptr())).map(text).unwrap_or_default();
                return Some(What { path, fit, ground });
            }
        }
        None
    };
    asked().unwrap_or_else(|| What { path: crate::winset::wallpaper(), fit: 4, ground: 0 })
}

/// Every screen together, in pixels, seen from the corner of `s`.
fn all_screens(s: RECT) -> Rect {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let m = |i| unsafe { GetSystemMetrics(i) } as f32;
    Rect::new(
        m(SM_XVIRTUALSCREEN) - s.left as f32,
        m(SM_YVIRTUALSCREEN) - s.top as f32,
        m(SM_CXVIRTUALSCREEN),
        m(SM_CYVIRTUALSCREEN),
    )
}

/// The screen filled with the picture as Windows does it (premultiplied BGRA).
fn paint(w: What, sw: usize, sh: usize, all: Rect) -> Vec<u8> {
    let c = w.ground.to_le_bytes();
    let mut out = vec![0u8; sw * sh * 4];
    out.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[c[2], c[1], c[0], 255]));
    let _ = unsafe { paint_on(&mut out, &w, sw, sh, all) };
    out
}

unsafe fn paint_on(out: &mut [u8], w: &What, sw: usize, sh: usize, all: Rect) -> windows::core::Result<()> {
    if w.path.is_empty() {
        return Ok(());
    }
    let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let bytes = std::fs::read(&w.path).map_err(|_| windows::core::Error::empty())?;
    let stream = wic.CreateStream()?;
    stream.InitializeFromMemory(&bytes)?;
    let dec = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
    let src: IWICBitmapSource = windows::core::Interface::cast(&dec.GetFrame(0)?)?;
    let (mut iw, mut ih) = (0u32, 0u32);
    src.GetSize(&mut iw, &mut ih)?;
    let to = places(w.fit, (iw as f32, ih as f32), (sw as f32, sh as f32), all);
    let Some(first) = to.first() else { return Ok(()) };
    // (its own shape is kept but for "stretch": then it is made as wide or tall as it needs to be, and stretched below)
    let side = first.w.max(first.h).ceil().clamp(1.0, 16_384.0) as u32;
    let pic = crate::gfx::image::from_source(&wic, &src, side)?;
    let (pw, ph) = (pic.width as usize, pic.height as usize);
    for r in to {
        let (x0, y0) = (r.x.round() as i64, r.y.round() as i64);
        let (dw, dh) = ((r.w.round() as i64).max(1), (r.h.round() as i64).max(1));
        for y in y0.max(0)..(y0 + dh).min(sh as i64) {
            let py = ((y - y0) as usize * ph / dh as usize).min(ph - 1);
            let line = &pic.pixels[py * pw * 4..(py + 1) * pw * 4];
            let (a, b) = (x0.max(0), (x0 + dw).min(sw as i64));
            if b <= a {
                continue;
            }
            let to = &mut out[(y as usize * sw + a as usize) * 4..(y as usize * sw + b as usize) * 4];
            let from = (a - x0) as usize;
            if dw as usize == pw {
                to.copy_from_slice(&line[from * 4..(from + (b - a) as usize) * 4]);
            } else {
                for (i, p) in to.chunks_exact_mut(4).enumerate() {
                    let px = ((from + i) * pw / dw as usize).min(pw - 1);
                    p.copy_from_slice(&line[px * 4..px * 4 + 4]);
                }
            }
        }
    }
    Ok(())
}

/// A picture made smaller: every new pixel the mean of the block it stands for.
fn smaller(px: &[u8], w: usize, h: usize, nw: usize) -> (Vec<u8>, usize, usize) {
    let nw = nw.clamp(1, w);
    let nh = (h * nw / w).max(1);
    let mut out = vec![255u8; nw * nh * 4];
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let mut s = [0u32; 3];
            for yy in y0..y1 {
                for p in px[(yy * w + x0) * 4..(yy * w + x1) * 4].chunks_exact(4) {
                    s[0] += p[0] as u32;
                    s[1] += p[1] as u32;
                    s[2] += p[2] as u32;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = &mut out[(y * nw + x) * 4..][..3];
            (o[0], o[1], o[2]) = ((s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8);
        }
    }
    (out, nw, nh)
}

/// How much stronger the colours are under the bar's glass.
const VIVID: f32 = 2.1;

/// The picture softened (a box of 7 x 7, four times over: near enough a bell curve, a twenty-fourth of its width soft, as the glass of a Mac's
/// desktops' bar) and its colours made stronger, which that glass does too (p635: measured in four places of one picture).
fn soften(px: &mut Vec<u8>, w: usize, h: usize) {
    for p in px.chunks_exact_mut(4) {
        let l = 0.0722 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.2126 * p[2] as f32;
        for c in &mut p[..3] {
            *c = (l + VIVID * (*c as f32 - l)).round().clamp(0.0, 255.0) as u8;
        }
    }
    for _ in 0..4 {
        let from = px.clone();
        let at = |x: i64, y: i64, c: usize| {
            from[(y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize) * 4 + c] as u32
        };
        for y in 0..h {
            for x in 0..w {
                for c in 0..3 {
                    let mut s = 0;
                    for dy in -3..=3 {
                        for dx in -3..=3 {
                            s += at(x as i64 + dx, y as i64 + dy, c);
                        }
                    }
                    px[(y * w + x) * 4 + c] = ((s + 24) / 49) as u8;
                }
            }
        }
    }
}

fn file() -> PathBuf {
    crate::util::app_dir().join("desktop-picture.raw")
}

/// The finished picture from last time, if it is of this (`key` says of what).
fn read_kept(key: &str, len: usize) -> Option<Vec<u8>> {
    let mut b = std::fs::read(file()).ok()?;
    let n = u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as usize;
    if b.get(4..4 + n)? != key.as_bytes() || b.len() != 4 + n + len {
        return None;
    }
    b.drain(..4 + n);
    Some(b)
}

fn keep(key: &str, px: &[u8]) {
    let mut b = Vec::with_capacity(4 + key.len() + px.len());
    b.extend((key.len() as u32).to_le_bytes());
    b.extend(key.as_bytes());
    b.extend(px);
    let tmp = file().with_extension("new");
    if std::fs::write(&tmp, b).is_ok() {
        let _ = std::fs::rename(&tmp, file());
    }
}

/// Look the desktop picture of a screen up on a thread of its own; `msg` is posted to `tell` when it is in `slot`.
pub fn fetch(screen: RECT, slot: Slot, tell: isize, msg: u32) {
    let _ = std::thread::Builder::new().name("desktop-picture".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let (sw, sh) = ((screen.right - screen.left) as usize, (screen.bottom - screen.top) as usize);
        let all = all_screens(screen);
        let w = what(screen);
        let when = std::fs::metadata(&w.path).ok().map(|m| (m.len(), m.modified().ok()));
        let key = format!("1|{}|{when:?}|{}|{}|{sw}x{sh}|{all:?}", w.path, w.fit, w.ground);
        let px = read_kept(&key, sw * sh * 4).unwrap_or_else(|| {
            let px = paint(w, sw, sh, all);
            keep(&key, &px);
            px
        });
        let (mini, mw, mh) = smaller(&px, sw, sh, 480);
        let (mut soft, tw, th) = smaller(&mini, mw, mh, 96);
        soften(&mut soft, tw, th);
        // (the strip the names of the desktops stand on)
        let top = &soft[..(th / 8).max(1) * tw * 4];
        let sum: f32 = top.chunks_exact(4).map(|p| 0.07 * p[0] as f32 + 0.72 * p[1] as f32 + 0.21 * p[2] as f32).sum();
        let light = sum / (top.len() / 4) as f32 / 255.0;
        let paper = Paper {
            screen: (screen.left, screen.top, sw as i32, sh as i32),
            full: ImageData::from_pbgra(sw as u32, sh as u32, px),
            mini: ImageData::from_pbgra(mw as u32, mh as u32, mini),
            soft: ImageData::from_pbgra(tw as u32, th as u32, soft),
            light,
        };
        if let Ok(mut s) = slot.lock() {
            *s = Some(paper);
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(tell as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_fills_the_screen_as_windows_does_it() {
        let me = (1920.0, 1080.0);
        let all = Rect::new(-1920.0, 0.0, 3840.0, 1080.0);
        let one = |fit| places(fit, (4000.0, 3000.0), me, all)[0];
        // fill: all of the screen, the rest cut off evenly; fit: all of the picture
        let r = one(4);
        assert!((r.w - 1920.0).abs() < 0.01 && (r.h - 1440.0).abs() < 0.01 && (r.y + 180.0).abs() < 0.01);
        let r = one(FIT);
        assert!((r.h - 1080.0).abs() < 0.01 && (r.w - 1440.0).abs() < 0.01 && (r.x - 240.0).abs() < 0.01);
        assert_eq!(one(STRETCH).w, 1920.0);
        // across both screens: this one shows the right half
        let r = one(SPAN);
        assert!((r.x + 1920.0).abs() < 0.01 && (r.w - 3840.0).abs() < 0.01);
        let r = one(CENTRE);
        assert!(r.w == 4000.0 && (r.cx() - 960.0).abs() < 0.01);
        // tiles: without a gap from edge to edge
        let t = places(TILE, (500.0, 400.0), me, all);
        assert!(
            t.iter().any(|r| r.x <= 0.0 && r.y <= 0.0) && t.iter().any(|r| r.right() >= 1920.0 && r.bottom() >= 1080.0)
        );
        let seen = |r: &Rect| {
            (r.right().min(1920.0) - r.x.max(0.0)).max(0.0) * (r.bottom().min(1080.0) - r.y.max(0.0)).max(0.0)
        };
        assert!((t.iter().map(seen).sum::<f32>() - 1920.0 * 1080.0).abs() < 1.0);
    }

    #[test]
    fn made_smaller_it_keeps_its_colours() {
        let (w, h) = (64, 32);
        let px: Vec<u8> =
            (0..w * h).flat_map(|i| if i % w < w / 2 { [200, 10, 0, 255] } else { [0, 10, 200, 255] }).collect();
        let (mut s, nw, nh) = smaller(&px, w, h, 8);
        assert_eq!((nw, nh, &s[..4], &s[28..32]), (8, 4, &[200, 10, 0, 255][..], &[0, 10, 200, 255][..]));
        soften(&mut s, nw, nh);
        // (the two sides run into each other; p635: a grey stays the grey it is, a colour gets stronger)
        assert!(s[12] < 255 && s[12] > 0 && s[3] == 255 && s[0] > s[28]);
        let (mut grey, mut warm) = ([90u8, 90, 90, 255].repeat(32), [80u8, 90, 110, 255].repeat(32));
        soften(&mut grey, 8, 4);
        soften(&mut warm, 8, 4);
        assert_eq!(&grey[..4], &[90, 90, 90, 255]);
        assert!(warm[2] > 118 && warm[0] < 72, "{:?}", &warm[..4]);
    }
}
