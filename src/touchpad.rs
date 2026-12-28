//! Three-finger swipe on a precision touchpad, read straight from the raw HID reports.
//!
//! Windows only sends these reports to a window that asked for them (usage page 0x0D, usage 0x05) and the
//! reports have no gesture in them, just the fingers' places. So: the fingers are counted and averaged, and
//! a sideways move of three of them is turned into steps of the app switcher (p620: a quick swipe is one step, however long it
//! is; fingers that stay on the pad and move on take one after the other), lifting them chooses.
//! Windows' own three-finger gestures must be off (Settings > Bluetooth & devices > Touchpad > Three-finger
//! gestures > Nothing), or Windows swipes as well. Nothing is blocked or recorded.
//!
//! The raw input and HID parser calls are declared by hand here, so nothing depends on how a crate spells them.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Mutex;

#[repr(C)]
struct RawDev {
    page: u16,
    usage: u16,
    flags: u32,
    target: isize,
}

#[repr(C)]
struct RawHdr {
    kind: u32,
    size: u32,
    device: isize,
    wparam: usize,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterRawInputDevices(devs: *const RawDev, n: u32, size: u32) -> i32;
    fn GetRawInputData(h: isize, cmd: u32, data: *mut c_void, size: *mut u32, hdr: u32) -> u32;
    fn GetRawInputDeviceInfoW(dev: isize, cmd: u32, data: *mut c_void, size: *mut u32) -> u32;
    fn GetMessageTime() -> i32;
}

#[link(name = "hid")]
extern "system" {
    fn HidP_GetCaps(pre: isize, caps: *mut u8) -> i32;
    fn HidP_GetValueCaps(kind: i32, caps: *mut u8, len: *mut u16, pre: isize) -> i32;
    fn HidP_GetUsageValue(
        kind: i32,
        page: u16,
        link: u16,
        usage: u16,
        value: *mut u32,
        pre: isize,
        report: *const u8,
        len: u32,
    ) -> i32;
    fn HidP_GetUsages(
        kind: i32,
        page: u16,
        link: u16,
        list: *mut u16,
        len: *mut u32,
        pre: isize,
        report: *const u8,
        rlen: u32,
    ) -> i32;
}

const RID_HEADER: u32 = 0x1000_0005;
const RID_INPUT: u32 = 0x1000_0003;
const RIM_TYPEHID: u32 = 2;
const RIDI_PREPARSEDDATA: u32 = 0x2000_0005;
const RIDEV_INPUTSINK: u32 = 0x100;
/// HidP_Input
const INPUT: i32 = 0;
/// A HIDP_VALUE_CAPS is 72 bytes; the few fields used are read at their offsets.
const VCAP: usize = 72;
const PAGE_DIGITIZER: u16 = 0x0D;
const PAGE_DESKTOP: u16 = 0x01;
const USAGE_X: u16 = 0x30;
const USAGE_Y: u16 = 0x31;
const USAGE_TIP: u16 = 0x42;
const USAGE_COUNT: u16 = 0x54;
const USAGE_SCAN: u16 = 0x56;
/// Fingers that make the gesture.
const FINGERS: u32 = 3;
/// How far (share of the pad's width) the fingers must go for one step, and to decide the direction.
const STEP: f32 = 0.07;
/// p620: how far the first step takes (a short flick counts too), how long after three fingers came down all of their movement is
/// one swipe, and so one step (seconds), and until when a swipe of one step is a quick one, that another may follow.
const FIRST: f32 = 0.045;
const ONE_SWIPE: f32 = 0.28;
const QUICK_SWIPE: f32 = 0.60;
const DECIDE: f32 = 0.03;
/// p617: how far back (seconds) the speed of the fingers is measured as they are lifted.
const SPEED_OVER: f32 = 0.07;
/// p618: fingers lifted before it was clear where they go (they went less than `DECIDE`): from this far and this fast (pad
/// heights a second) it was a flick all the same.
const TINY: f32 = 0.010;
const TINY_SPEED: f32 = 0.30;

/// What one raw input message turned out to be.
pub struct Out {
    /// It was a touchpad report (so the keyboard code must not look at it).
    pub hid: bool,
    /// Steps of the switcher to take (negative: back).
    pub steps: i32,
    /// p620: three fingers came down on the pad.
    pub touch: bool,
    /// The three fingers were lifted, and not after going up or down: whether that was a quick swipe (or a mere touch).
    pub end: Option<bool>,
    /// p617: three fingers go up (or down: less than 0) the pad: how far since it was clear that they do (share of its height).
    pub climb: Option<f32>,
    /// They were lifted: how far they had gone, and how fast they were going (pad heights a second, up is more than 0).
    pub let_go: Option<(f32, f32)>,
}

impl Out {
    const NONE: Self = Self { hid: false, steps: 0, touch: false, end: None, climb: None, let_go: None };
}

struct Dev {
    handle: isize,
    pre: Vec<u64>,
    /// Link collection of each finger slot.
    links: Vec<u16>,
    count_link: Option<u16>,
    /// p618: where the pad says when the report was made (tenths of a millisecond).
    scan_link: Option<u16>,
    x_span: f32,
    y_span: f32,
}

struct Pad {
    dev: Option<Dev>,
    buf: Vec<u64>,
    active: bool,
    /// 0 not decided yet, 1 sideways (ours), 2 something else (not ours).
    mode: u8,
    sx: f32,
    sy: f32,
    /// (the pad's height in its own units)
    tall: f32,
    last_x: f32,
    moved: bool,
    /// p620: when they came down (seconds, by the pad's clock), and how many steps they have taken since.
    began: f32,
    taken: i32,
    /// p617: where the fingers were lately (seconds, how far up the pad). p618: from their first touch on.
    path: Vec<(f32, f32)>,
    /// p618: so many moments in a row there were not three of them.
    few: u8,
    frame: Frame,
    clock: Clock,
}

/// p618: the fingers of one moment. A pad whose reports hold fewer fingers than lie on it sends several for one moment.
struct Frame {
    want: u32,
    slots: u32,
    tips: u32,
    x: f32,
    y: f32,
}

impl Frame {
    const NEW: Self = Self { want: 0, slots: 0, tips: 0, x: 0.0, y: 0.0 };

    /// One more report: how many fingers it says there are (0: it goes on where the one before ended), how many it has room
    /// for, and the ones that lie on the pad in it (`tips`, their places added up). Once all are there: how many lie on the
    /// pad, and their middle. (Fingers that were just lifted are still counted, but do not lie on it any more. All three
    /// lifted at once came as "three, none on the pad", which was passed over: Mission Control never heard of it.)
    fn add(&mut self, count: u32, slots: u32, tips: u32, x: f32, y: f32) -> Option<(u32, f32, f32)> {
        if count > 0 {
            *self = Self { want: count, ..Self::NEW };
        } else if self.want == 0 {
            return (tips == 0).then_some((0, 0.0, 0.0));
        }
        self.slots += slots.max(1);
        self.tips += tips;
        self.x += x;
        self.y += y;
        if self.slots < self.want {
            return None;
        }
        let (n, all) = (self.tips.max(1) as f32, std::mem::replace(self, Self::NEW));
        Some((all.tips, all.x / n, all.y / n))
    }
}

/// p618: when a report was made, as the pad says it. (It was the moment it was looked at: while the app is busy, as when Mission
/// Control opens, several are looked at in one go, and the fingers seemed to stand still or to fly.)
struct Clock {
    at: f32,
    scan: Option<u16>,
    msg: i32,
}

impl Clock {
    /// `scan`: the pad's own time, `msg`: Windows' for the message (milliseconds). Seconds, on a clock of its own.
    fn tell(&mut self, scan: Option<u16>, msg: i32) -> f32 {
        let gone = (msg.wrapping_sub(self.msg).max(0) as f32 / 1000.0).min(60.0);
        self.at += match (scan, self.scan) {
            // (its clock begins anew every 6.5 seconds)
            (Some(a), Some(b)) if gone < 3.0 => a.wrapping_sub(b) as f32 / 10_000.0,
            _ => gone,
        };
        (self.scan, self.msg) = (scan, msg);
        self.at
    }
}

impl Pad {
    const NEW: Self = Self {
        dev: None,
        buf: Vec::new(),
        active: false,
        mode: 0,
        sx: 0.0,
        sy: 0.0,
        tall: 1.0,
        last_x: 0.0,
        moved: false,
        began: 0.0,
        taken: 0,
        path: Vec::new(),
        few: 0,
        frame: Frame::NEW,
        clock: Clock { at: 0.0, scan: None, msg: 0 },
    };
}

static PAD: Mutex<Pad> = Mutex::new(Pad::NEW);

/// Ask Windows for the touchpad reports, also while this window is not in front.
pub fn register(hwnd: isize) -> bool {
    let d = RawDev { page: PAGE_DIGITIZER, usage: 0x05, flags: RIDEV_INPUTSINK, target: hwnd };
    unsafe { RegisterRawInputDevices(&d, 1, size_of::<RawDev>() as u32) != 0 }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn i32_at(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn bytes(v: &[u64]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 8) }
}

/// Read what the pad's reports are made of (once per pad).
fn open_dev(handle: isize) -> Option<Dev> {
    unsafe {
        let mut size = 0u32;
        GetRawInputDeviceInfoW(handle, RIDI_PREPARSEDDATA, std::ptr::null_mut(), &mut size);
        if size == 0 {
            return None;
        }
        let mut pre = vec![0u64; (size as usize).div_ceil(8)];
        if GetRawInputDeviceInfoW(handle, RIDI_PREPARSEDDATA, pre.as_mut_ptr() as *mut c_void, &mut size) == u32::MAX {
            return None;
        }
        let p = pre.as_ptr() as isize;
        let mut caps = [0u8; 64];
        if HidP_GetCaps(p, caps.as_mut_ptr()) < 0 {
            return None;
        }
        let n = u16_at(&caps, 48) as usize;
        if n == 0 {
            return None;
        }
        let mut vc = vec![[0u8; VCAP]; n];
        let mut len = n as u16;
        if HidP_GetValueCaps(INPUT, vc.as_mut_ptr() as *mut u8, &mut len, p) < 0 {
            return None;
        }
        let (mut links, mut count_link, mut scan_link) = (Vec::new(), None, None);
        let (mut x_span, mut y_span) = (0.0f32, 0.0f32);
        for c in vc.iter().take(len as usize) {
            let (page, link, usage) = (u16_at(c, 0), u16_at(c, 6), u16_at(c, 56));
            let span = (i32_at(c, 44) - i32_at(c, 40)).max(0) as f32;
            if page == PAGE_DESKTOP && usage == USAGE_X {
                links.push(link);
                x_span = x_span.max(span);
            } else if page == PAGE_DESKTOP && usage == USAGE_Y {
                y_span = y_span.max(span);
            } else if page == PAGE_DIGITIZER && usage == USAGE_COUNT {
                count_link = Some(link);
            } else if page == PAGE_DIGITIZER && usage == USAGE_SCAN {
                scan_link = Some(link);
            }
        }
        if links.is_empty() || x_span <= 0.0 {
            return None;
        }
        if y_span <= 0.0 {
            y_span = x_span;
        }
        Some(Dev { handle, pre, links, count_link, scan_link, x_span, y_span })
    }
}

/// One report: the fingers on the pad, their places added up, the number the pad says there are (0: a continuation), and its
/// time.
fn read_report(d: &Dev, rep: &[u8]) -> (u32, f32, f32, u32, Option<u16>) {
    let p = d.pre.as_ptr() as isize;
    let (mut tips, mut sx, mut sy) = (0u32, 0.0f32, 0.0f32);
    for &l in &d.links {
        let mut list = [0u16; 16];
        let mut len = 16u32;
        let ok = unsafe {
            HidP_GetUsages(INPUT, PAGE_DIGITIZER, l, list.as_mut_ptr(), &mut len, p, rep.as_ptr(), rep.len() as u32)
        };
        if ok < 0 || !list[..(len as usize).min(16)].contains(&USAGE_TIP) {
            continue;
        }
        let (mut x, mut y) = (0u32, 0u32);
        let rx =
            unsafe { HidP_GetUsageValue(INPUT, PAGE_DESKTOP, l, USAGE_X, &mut x, p, rep.as_ptr(), rep.len() as u32) };
        let ry =
            unsafe { HidP_GetUsageValue(INPUT, PAGE_DESKTOP, l, USAGE_Y, &mut y, p, rep.as_ptr(), rep.len() as u32) };
        if rx < 0 || ry < 0 {
            continue;
        }
        tips += 1;
        sx += x as f32;
        sy += y as f32;
    }
    let one = |link: Option<u16>, usage: u16| {
        let mut v = 0u32;
        let ok = unsafe {
            HidP_GetUsageValue(INPUT, PAGE_DIGITIZER, link?, usage, &mut v, p, rep.as_ptr(), rep.len() as u32)
        };
        (ok >= 0).then_some(v)
    };
    (tips, sx, sy, one(d.count_link, USAGE_COUNT).unwrap_or(tips), one(d.scan_link, USAGE_SCAN).map(|v| v as u16))
}

impl Pad {
    /// `now`: seconds on any clock.
    #[allow(clippy::too_many_arguments)]
    fn update(&mut self, fingers: u32, x: f32, y: f32, xs: f32, ys: f32, now: f32, out: &mut Out) {
        if fingers != FINGERS {
            // (one of them can lose touch for a moment: that alone is not the end)
            self.few = self.few.saturating_add(1);
            if self.active && (fingers == 0 || self.few > 1) {
                self.active = false;
                if self.mode != 2 {
                    out.end = Some(!self.moved || (self.taken <= 1 && now - self.began < QUICK_SWIPE));
                }
                if self.mode == 2 {
                    out.let_go = Some(self.speed(now));
                } else if let (0, Some(&(_, y0)), Some(&(_, y1))) = (self.mode, self.path.first(), self.path.last()) {
                    // p618: a flick so short that they were gone before it was clear
                    let (up, v) = (y1 - y0, self.speed(now).1);
                    if up.abs() >= TINY && v.abs() >= TINY_SPEED && up * v > 0.0 {
                        out.climb = Some(0.0);
                        out.let_go = Some((up, v));
                    }
                }
            }
            return;
        }
        self.few = 0;
        if !self.active {
            self.active = true;
            self.mode = 0;
            self.sx = x;
            self.sy = y;
            self.tall = ys;
            self.last_x = x;
            self.moved = false;
            (self.began, self.taken) = (now, 0);
            out.touch = true;
            self.path.clear();
            self.path.push((now, -y / ys));
            return;
        }
        // (the fingers climbing the pad: its Y grows downwards)
        self.path.retain(|p| now - p.0 <= SPEED_OVER);
        self.path.push((now, -y / ys));
        if self.mode == 2 {
            out.climb = Some((self.sy - y) / ys);
            return;
        }
        // p618: it looked like sideways at first, but up or down it goes (a quick flick often begins at a slant)
        if self.mode == 1 && !self.moved {
            let (dx, dy) = ((x - self.sx) / xs, (y - self.sy) / ys);
            if dy.abs() > DECIDE * 1.5 && dy.abs() > dx.abs() * 1.6 {
                self.mode = 0;
            }
        }
        if self.mode == 0 {
            let (dx, dy) = ((x - self.sx) / xs, (y - self.sy) / ys);
            if dx.abs().max(dy.abs()) < DECIDE {
                return;
            }
            self.mode = if dx.abs() > dy.abs() * 1.3 { 1 } else { 2 };
            if self.mode == 2 {
                // (it begins here: what they went until it was clear is not made up for in one jump)
                self.sy = y;
                out.climb = Some(0.0);
                return;
            }
        }
        // p620: what is left of the swipe that took the first step
        if self.moved && now - self.began < ONE_SWIPE {
            self.last_x = x;
            return;
        }
        let th = xs * STEP;
        let mut d = x - self.last_x;
        if !self.moved {
            // (however far the first swipe goes between two looks at it)
            if d.abs() >= xs * FIRST {
                out.steps += if d > 0.0 { 1 } else { -1 };
                self.last_x = x;
                self.moved = true;
                self.taken = 1;
            }
            return;
        }
        while d.abs() >= th {
            let way = d.signum();
            out.steps += way as i32;
            self.last_x += way * th;
            d -= way * th;
            self.taken += 1;
        }
    }
}

impl Pad {
    /// How far up the fingers have gone and how fast they were going at the end. (Held still before they were lifted: 0.)
    fn speed(&self, now: f32) -> (f32, f32) {
        let Some(&(t1, y1)) = self.path.last() else { return (0.0, 0.0) };
        // (over all of that time, or the last half of it, whichever was faster: a flick often slows down in its last moment)
        let over = |span: f32| match self.path.iter().find(|p| t1 - p.0 <= span) {
            Some(&(t0, y0)) if t1 - t0 > 0.004 && now - t1 < SPEED_OVER => (y1 - y0) / (t1 - t0),
            _ => 0.0,
        };
        let (a, b) = (over(SPEED_OVER), over(SPEED_OVER * 0.5));
        (y1 + self.sy / self.tall.max(1.0), if a.abs() >= b.abs() { a } else { b })
    }
}

/// Look at a WM_INPUT message (`lp` is its LPARAM). Touchpad reports are used up here (`hid` is set).
pub fn feed(lp: isize) -> Out {
    let mut out = Out::NONE;
    let mut hdr = RawHdr { kind: 0, size: 0, device: 0, wparam: 0 };
    let mut hs = size_of::<RawHdr>() as u32;
    let n = unsafe {
        GetRawInputData(lp, RID_HEADER, &mut hdr as *mut RawHdr as *mut c_void, &mut hs, size_of::<RawHdr>() as u32)
    };
    if n == u32::MAX || hdr.kind != RIM_TYPEHID {
        return out;
    }
    out.hid = true;
    let Ok(mut pad) = PAD.lock() else { return out };
    let mut size = hdr.size;
    let words = (size as usize).div_ceil(8).max(8);
    if pad.buf.len() < words {
        pad.buf.resize(words, 0);
    }
    let got = unsafe {
        GetRawInputData(lp, RID_INPUT, pad.buf.as_mut_ptr() as *mut c_void, &mut size, size_of::<RawHdr>() as u32)
    };
    if got == u32::MAX || (got as usize) < size_of::<RawHdr>() + 8 {
        return out;
    }
    if pad.dev.as_ref().map(|d| d.handle) != Some(hdr.device) {
        pad.dev = open_dev(hdr.device);
    }
    let Pad { dev, buf, .. } = &mut *pad;
    let Some(dev) = dev.as_ref() else { return out };
    let raw = &bytes(buf)[..(got as usize).min(buf.len() * 8)];
    let head = size_of::<RawHdr>();
    let (each, count) = (u32_at(raw, head) as usize, u32_at(raw, head + 4) as usize);
    if each == 0 {
        return out;
    }
    let (xs, ys) = (dev.x_span, dev.y_span);
    let mut reports = Vec::new();
    for i in 0..count {
        let a = head + 8 + i * each;
        if a + each > raw.len() {
            break;
        }
        reports.push(read_report(dev, &raw[a..a + each]));
    }
    let (msg, slots) = (unsafe { GetMessageTime() }, dev.links.len() as u32);
    if !pad.active && pad.clock.at > 500.0 {
        // (small numbers, so the thousandths stay exact)
        pad.clock.at = 0.0;
    }
    for (tips, x, y, count, scan) in reports {
        let now = pad.clock.tell(scan, msg);
        if let Some((fingers, x, y)) = pad.frame.add(count, slots, tips, x, y) {
            pad.update(fingers, x, y, xs, ys, now, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three fingers along `path` (seconds, x and y as shares of the pad), then lifted at `lift`.
    fn swipe(path: &[(f32, f32, f32)], lift: f32) -> (Vec<f32>, Option<(f32, f32)>) {
        let mut p = Pad::NEW;
        let mut seen = Vec::new();
        for &(t, x, y) in path {
            let mut o = Out::NONE;
            p.update(3, x * 1000.0, y * 600.0, 1000.0, 600.0, t, &mut o);
            seen.extend(o.climb);
        }
        let mut o = Out::NONE;
        p.update(2, 0.0, 0.0, 1000.0, 600.0, lift - 0.001, &mut o);
        assert!(o.let_go.is_none(), "one moment alone is not the end");
        p.update(2, 0.0, 0.0, 1000.0, 600.0, lift, &mut o);
        let end = o.let_go;
        // (said once, however many more fingers go)
        let mut o = Out::NONE;
        p.update(0, 0.0, 0.0, 1000.0, 600.0, lift + 0.01, &mut o);
        assert!(o.let_go.is_none());
        (seen, end)
    }

    #[test]
    fn a_slow_swipe_is_followed_and_a_flick_is_told_by_its_speed() {
        // slowly up, half the pad in a second
        let slow: Vec<_> = (0..=100).map(|i| (i as f32 * 0.01, 0.5, 0.9 - i as f32 * 0.005)).collect();
        let (seen, end) = swipe(&slow, 1.01);
        assert!(seen[0] == 0.0 && seen.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 0.01));
        let (up, v) = end.unwrap();
        assert!((0.44..0.48).contains(&up) && (v - 0.5).abs() < 0.05);
        // a small quick flick
        let flick: Vec<_> = (0..=8).map(|i| (i as f32 * 0.008, 0.5, 0.8 - i as f32 * 0.012)).collect();
        let (up, v) = swipe(&flick, 0.07).1.unwrap();
        assert!(up < 0.09 && v > 1.2);
        // down
        let down: Vec<_> = (0..=8).map(|i| (i as f32 * 0.008, 0.5, 0.3 + i as f32 * 0.012)).collect();
        assert!(swipe(&down, 0.07).1.unwrap().1 < -1.2);
        // held still before they were lifted: no speed left
        let mut held = flick.clone();
        held.extend((0..20).map(|i| (0.08 + i as f32 * 0.01, 0.5, 0.704)));
        assert_eq!(swipe(&held, 0.29).1.unwrap().1, 0.0);
        // sideways: not ours
        let side: Vec<_> = (0..=20).map(|i| (i as f32 * 0.01, 0.2 + i as f32 * 0.02, 0.5)).collect();
        assert!(swipe(&side, 0.3) == (vec![], None));
        // p618: gone before it was clear where they go: a flick all the same; a touch that hardly moved is none
        let tiny: Vec<_> = (0..=3).map(|i| (i as f32 * 0.007, 0.5, 0.6 - i as f32 * 0.008)).collect();
        let (seen, end) = swipe(&tiny, 0.028);
        assert!(seen.is_empty() && end.unwrap().0 > 0.02 && end.unwrap().1 > 1.0);
        let touch: Vec<_> = (0..=9).map(|i| (i as f32 * 0.007, 0.5, 0.6 - i as f32 * 0.0006)).collect();
        assert_eq!(swipe(&touch, 0.07).1, None);
        // a flick that begins at a slant
        let slant: Vec<_> = (0..=9)
            .map(|i| (i as f32 * 0.008, 0.5 + (i as f32 * 0.02).min(0.04), 0.8 - i as f32 * i as f32 * 0.003))
            .collect();
        assert!(swipe(&slant, 0.08).1.unwrap().1 > 1.0);
    }

    /// p620: three fingers sideways: the steps they take, and whether it was a quick swipe.
    fn sideways(path: &[(f32, f32)]) -> (Vec<(f32, i32)>, Option<bool>) {
        let mut p = Pad::NEW;
        let (mut steps, mut end) = (Vec::new(), None);
        for &(t, x) in path {
            let mut o = Out::NONE;
            p.update(3, x * 1000.0, 300.0, 1000.0, 600.0, t, &mut o);
            assert!(o.climb.is_none() && o.let_go.is_none());
            if o.steps != 0 {
                steps.push((t, o.steps));
            }
        }
        let t = path.last().unwrap().0;
        for _ in 0..3 {
            let mut o = Out::NONE;
            p.update(0, 0.0, 0.0, 1000.0, 600.0, t + 0.008, &mut o);
            assert!(end.is_none() || o.end.is_none(), "said once");
            end = end.or(o.end);
        }
        (steps, end)
    }

    #[test]
    fn a_swipe_is_one_step_and_a_slide_goes_on() {
        // a quick swipe over half the pad, right and left: one step that way, however far it goes
        let swipe = |to: f32| -> Vec<(f32, f32)> {
            (0..=18).map(|i| (5.0 + i as f32 * 0.008, 0.5 + to * i as f32 / 18.0)).collect()
        };
        for to in [0.45, 0.06, -0.06, -0.45] {
            let (steps, end) = sideways(&swipe(to));
            assert_eq!(steps.iter().map(|s| s.1).collect::<Vec<_>>(), [if to > 0.0 { 1 } else { -1 }], "{to}");
            assert_eq!(end, Some(true));
        }
        // fingers that slide on, to the right and back: step by step, and not a quick one
        let slide: Vec<_> = (0..=100)
            .map(|i| {
                (2.0 + i as f32 * 0.01, 0.2 + 0.5 * if i < 60 { i as f32 / 60.0 } else { (120 - i) as f32 / 60.0 })
            })
            .collect();
        let (steps, end) = sideways(&slide);
        let there = steps.iter().filter(|s| s.1 == 1).count();
        let back = steps.iter().filter(|s| s.1 == -1).count();
        assert!((3..=6).contains(&there) && (3..=5).contains(&back), "{steps:?}");
        assert!(steps.iter().all(|s| s.1.abs() == 1) && end == Some(false));
        // a mere touch: no step
        assert_eq!(sideways(&[(0.0, 0.5), (0.05, 0.505), (0.1, 0.502)]), (vec![], Some(true)));
    }

    /// p618: how the reports of a pad become moments: lifted fingers are still counted in the last report.
    #[test]
    fn all_fingers_lifted_at_once_are_noticed() {
        let mut f = Frame::NEW;
        assert_eq!(f.add(3, 5, 3, 30.0, 60.0), Some((3, 10.0, 20.0)));
        assert_eq!(f.add(3, 5, 0, 0.0, 0.0), Some((0, 0.0, 0.0)));
        assert_eq!(f.add(3, 5, 2, 20.0, 40.0), Some((2, 10.0, 20.0)));
        assert_eq!(f.add(0, 5, 0, 0.0, 0.0), Some((0, 0.0, 0.0)));
        // (two fingers in a report: three take two of them)
        assert_eq!(f.add(3, 2, 2, 20.0, 40.0), None);
        assert_eq!(f.add(0, 2, 1, 10.0, 20.0), Some((3, 10.0, 20.0)));
        // (the end of a moment whose beginning was missed)
        assert_eq!(f.add(0, 2, 1, 10.0, 20.0), None);
    }

    #[test]
    fn the_pads_own_clock_counts() {
        let mut c = Clock { at: 0.0, scan: None, msg: 0 };
        let from = c.tell(Some(65_500), 1000);
        // (three reports looked at in one go; the clock turns over)
        assert!((c.tell(Some(44), 1100) - from - 0.008).abs() < 1e-5);
        assert!((c.tell(Some(124), 1100) - from - 0.016).abs() < 1e-5);
        // (a pad that says nothing about it: Windows' time)
        let mut c = Clock { at: 0.0, scan: None, msg: 5000 };
        assert!((c.tell(None, 5016) - 0.016).abs() < 1e-5);
    }
}
