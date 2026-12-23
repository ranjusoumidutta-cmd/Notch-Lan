//! p590: the Settings window laid out like Apple's System Settings: a sidebar (a search field, the account, every
//! page with its coloured symbol), a header with back and forward and the page's name, and each page's rows in
//! rounded groups. It is drawn for dark mode; in light mode the window turns its greys round (see
//! `crate::gfx::set_grey_flip`), so it follows Windows' own light or dark setting.
//!
//! The pages after Dynamic Notch's own are Windows' settings, read and changed here as Windows' Settings app does
//! (see `crate::winset`), with a link to Windows' own page where there is more.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use super::{Focus, Settings, ROW_GAP, ROW_H};
use crate::gfx::{Icon, TextStyle};
use crate::modules::widgets::{segmented, slider, switch};
use crate::ui::Ui;
use crate::util::{palette, Color, Rect};
use crate::winset::{self, About, Touchpad};

/// The sidebar's width, the header's height, and the widest the page's rows get (as Apple's).
const SIDE_W: f32 = 228.0;
const HEAD_H: f32 = 46.0;
const PAGE_MAX: f32 = 640.0;
const ITEM_H: f32 = 30.0;

/// A symbol for the sidebar: one of the app's icons, or a few drawn here.
#[derive(Clone, Copy)]
enum G {
    I(Icon),
    Pad,
    Person,
}

/// The sidebar: (page, name, symbol, colour, words it is also found by). Page 200 is the account at the top.
type Item = (usize, &'static str, G, u32, &'static str);

const OURS: [Item; 16] = [
    (0, "General", G::I(Icon::Settings), 0x8E8E93, "startup hover fullscreen update version config"),
    (1, "Look & Feel", G::I(Icon::Sparkle), 0x5E5CE6, "appearance blur shadow opacity size font"),
    (6, "Notch", G::I(Icon::Pulse), 0x2C2C2E, "closed notch clock battery"),
    (2, "Home", G::I(Icon::Home), 0x0A84FF, "home page widgets"),
    (3, "Modules", G::I(Icon::Package), 0x34C759, "features on off"),
    (7, "Tabs", G::I(Icon::Copy), 0x30B0C7, "order"),
    (12, "Widgets", G::I(Icon::Grid), 0x0A84FF, "desktop widgets"),
    (4, "Weather", G::I(Icon::Cloud), 0x64D2FF, "city units forecast"),
    (5, "Siri & AI", G::I(Icon::Chat), 0xBF5AF2, "gemini ai key model groq voice"),
    (13, "Launcher", G::I(Icon::Globe), 0x8E8E93, "spotlight search ask"),
    (14, "Control Center", G::I(Icon::Control), 0x8E8E93, "tiles"),
    (8, "Desktop & Dock", G::I(Icon::Folder), 0x2C2C2E, "dock magnification icons"),
    (9, "Liquid Glass", G::I(Icon::Sparkle), 0x64D2FF, "glass refraction rim blur"),
    (15, "Tint", G::I(Icon::Edit), 0xFF9F0A, "colour color accent"),
    (10, "Shortcuts", G::I(Icon::Keyboard), 0xFF375F, "combos hotkeys keys"),
    (11, "Radial Menu", G::I(Icon::Refresh), 0xFF9F0A, "radial wheel"),
];

const WINDOWS: [Item; 22] = [
    (101, "Wi-Fi", G::I(Icon::Wifi), 0x0A84FF, "wireless internet network"),
    (102, "Bluetooth", G::I(Icon::Bluetooth), 0x0A84FF, "devices headphones"),
    (103, "Network", G::I(Icon::Globe), 0x0A84FF, "ethernet vpn proxy airplane hotspot"),
    (104, "Battery", G::I(Icon::Bolt), 0x34C759, "power energy sleep saver mode"),
    (105, "Appearance", G::I(Icon::Moon), 0x2C2C2E, "light dark mode theme transparency accent"),
    (106, "Wallpaper", G::I(Icon::Image), 0x30B0C7, "background desktop picture"),
    (107, "Displays", G::I(Icon::Brightness), 0x0A84FF, "brightness night light resolution scale"),
    (108, "Sound", G::I(Icon::Volume), 0xFF375F, "volume output input speakers microphone"),
    (109, "Notifications", G::I(Icon::Bell), 0xFF3B30, "alerts banners"),
    (110, "Focus", G::I(Icon::Moon), 0x5E5CE6, "do not disturb quiet"),
    (111, "Lock Screen", G::I(Icon::Unlock), 0x2C2C2E, "screen off sleep timeout"),
    (112, "Privacy & Security", G::I(Icon::Lock), 0x0A84FF, "defender firewall camera microphone location virus"),
    (113, "Users & Accounts", G::Person, 0x8E8E93, "account sign in password hello pin"),
    (114, "Software Update", G::I(Icon::Download), 0x8E8E93, "windows update upgrade"),
    (115, "Keyboard", G::I(Icon::Keyboard), 0x8E8E93, "repeat delay typing language caret"),
    (116, "Mouse", G::I(Icon::Mouse), 0x8E8E93, "pointer speed wheel buttons"),
    (117, "Trackpad", G::Pad, 0x8E8E93, "touchpad scroll direction natural tap click zoom gestures"),
    (118, "Accessibility", G::Person, 0x0A84FF, "reduce motion transparency text size magnifier narrator"),
    (119, "Storage", G::I(Icon::Ram), 0x8E8E93, "disk drive space"),
    (120, "Apps", G::I(Icon::Grid), 0x5E5CE6, "default apps startup installed"),
    (121, "Date & Time", G::I(Icon::Timer), 0x8E8E93, "clock time zone region language"),
    (122, "About This PC", G::I(Icon::Info), 0x8E8E93, "system processor memory graphics windows version"),
];

fn name_of(page: usize) -> &'static str {
    if page == 200 {
        return "Account";
    }
    OURS.iter().chain(WINDOWS.iter()).find(|i| i.0 == page).map_or("Settings", |i| i.1)
}

thread_local! {
    /// The rows each page drew last time (where they sit under the page's top): their rounded groups are drawn
    /// under them from these, so a group is one box with lines between its rows.
    static ROWS_LAST: RefCell<Vec<Rect>> = const { RefCell::new(Vec::new()) };
    static ROWS_NOW: RefCell<Vec<Rect>> = const { RefCell::new(Vec::new()) };
    static ORIGIN: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((0.0, 0.0)) };
}

/// A row of a page (every row helper calls it): it is kept so its group's box is drawn under it.
pub(super) fn group_row(row: Rect) {
    let (ox, oy) = ORIGIN.with(|o| o.get());
    ROWS_NOW.with(|v| v.borrow_mut().push(Rect::new(row.x - ox, row.y - oy, row.w, row.h)));
}

/// The rounded group boxes, with a fine line between rows (drawn under the rows).
fn draw_groups(ui: &mut Ui, ox: f32, oy: f32) {
    let mut rows = ROWS_LAST.with(|v| v.borrow().clone());
    rows.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    let mut i = 0;
    while i < rows.len() {
        let mut j = i;
        while j + 1 < rows.len()
            && (rows[j + 1].x - rows[i].x).abs() < 1.0
            && (rows[j + 1].w - rows[i].w).abs() < 1.0
            && rows[j + 1].y - rows[j].bottom() <= ROW_GAP + 1.5
            && rows[j + 1].y >= rows[j].bottom() - 0.5
        {
            j += 1;
        }
        let (a, b) = (rows[i], rows[j]);
        let boxr = Rect::new(a.x + ox, a.y + oy - 2.0, a.w, b.bottom() - a.y + 4.0);
        ui.p.fill_rounded(boxr, 11.0, Color::white(0.052));
        ui.p.stroke_rounded(boxr.inset(0.5), 10.5, 1.0, Color::white(0.055));
        for k in i..j {
            let y = (rows[k].bottom() + rows[k + 1].y) * 0.5 + oy;
            ui.p.fill_rect(Rect::new(boxr.x + 12.0, y - 0.5, boxr.w - 24.0, 1.0), Color::white(0.075));
        }
        i = j + 1;
    }
}

/// Windows' settings as they were when the page opened (read again after each change).
pub(super) struct Sys {
    page: usize,
    pad: Option<Touchpad>,
    pad_reg: Option<bool>,
    mouse_speed: u32,
    wheel: u32,
    accel: bool,
    swapped: bool,
    kdelay: u32,
    krate: u32,
    blink: u32,
    apps_light: bool,
    sys_light: bool,
    transp: bool,
    anim: bool,
    wall: String,
    fit: usize,
    screen: [Option<u32>; 2],
    sleep: [Option<u32>; 2],
    mode: Option<usize>,
    battery: Option<(u8, bool, bool)>,
    about: Option<About>,
    drives: Vec<(String, String, u64, u64)>,
    /// Wi-Fi and Bluetooth on or off (asked on a thread of its own: Windows can take a moment to say).
    radios: Arc<Mutex<[Option<bool>; 2]>>,
}

impl Sys {
    fn read(page: usize) -> Self {
        let radios = Arc::new(Mutex::new([None, None]));
        if matches!(page, 101 | 102) {
            let r = radios.clone();
            std::thread::spawn(move || {
                use crate::sys::radio::is_on;
                use windows::Devices::Radios::RadioKind;
                let v = [is_on(RadioKind::WiFi), is_on(RadioKind::Bluetooth)];
                if let Ok(mut g) = r.lock() {
                    *g = v;
                }
            });
        }
        Sys {
            page,
            pad: if page == 117 { Touchpad::read() } else { None },
            pad_reg: if page == 117 { winset::natural_reg() } else { None },
            mouse_speed: winset::mouse_speed(),
            wheel: winset::wheel_lines(),
            accel: winset::mouse_accel(),
            swapped: winset::buttons_swapped(),
            kdelay: winset::key_delay(),
            krate: winset::key_rate(),
            blink: winset::caret_blink(),
            apps_light: winset::apps_light(),
            sys_light: winset::system_light(),
            transp: winset::transparency(),
            anim: winset::animations(),
            wall: if page == 106 { winset::wallpaper() } else { String::new() },
            fit: winset::wallpaper_fit(),
            screen: if matches!(page, 104 | 111) {
                [winset::screen_off(true), winset::screen_off(false)]
            } else {
                [None, None]
            },
            sleep: if matches!(page, 104 | 111) {
                [winset::sleep_after(true), winset::sleep_after(false)]
            } else {
                [None, None]
            },
            mode: if page == 104 { winset::power_mode() } else { None },
            battery: winset::battery(),
            about: if matches!(page, 122 | 200) { Some(winset::about()) } else { None },
            drives: if matches!(page, 119 | 122) { winset::drives() } else { Vec::new() },
            radios,
        }
    }
}

/// Where the next row of a page goes (the Windows pages lay themselves out top to bottom).
struct Lay {
    x: f32,
    w: f32,
    y: f32,
    top: f32,
}

impl Lay {
    fn new(body: Rect) -> Self {
        Lay { x: body.x, w: body.w, y: body.y, top: body.y }
    }
    fn row(&mut self) -> Rect {
        let r = Rect::new(self.x, self.y, self.w, ROW_H);
        self.y += ROW_H + ROW_GAP;
        r
    }
    /// A group's title, over its box.
    fn head(&mut self, ui: &mut Ui, text: &str) {
        self.y += if self.y > self.top + 1.0 { 16.0 } else { 2.0 };
        ui.p.text(text, Rect::new(self.x + 4.0, self.y, self.w, 18.0), &TextStyle::new(13.0, palette::TEXT).semibold());
        self.y += 26.0;
    }
    /// A small grey line of explanation under a group.
    fn note(&mut self, ui: &mut Ui, text: &str) {
        let st = TextStyle::new(11.5, palette::TEXT_FAINT);
        ui.p.text(text, Rect::new(self.x + 4.0, self.y + 2.0, self.w - 8.0, 18.0), &st);
        self.y += 24.0;
    }
}

fn hex(c: u32) -> Color {
    Color::hex(c)
}

/// The right-hand end of a row: a value in grey.
fn value(ui: &mut Ui, row: Rect, v: &str) {
    ui.p.text(
        v,
        Rect::new(row.x + row.w * 0.35, row.y, row.w * 0.65 - 14.0, row.h),
        &TextStyle::new(13.0, palette::TEXT_DIM).right(),
    );
}

fn info(ui: &mut Ui, row: Rect, text: &str, v: &str) {
    super::label(ui, row, text);
    value(ui, row, v);
}

/// A row with a switch; true when it is flipped.
fn sw(ui: &mut Ui, row: Rect, text: &str, on: bool) -> bool {
    super::label(ui, row, text);
    let r = Rect::new(row.right() - 58.0, row.y, 48.0, row.h);
    let accent = ui.accent;
    switch(ui, r, on, accent)
}

/// A row with a slider (0..1); the new value when it is let go.
fn sl(ui: &mut Ui, row: Rect, text: &str, frac: f32, shown: &str) -> Option<f32> {
    super::label(ui, row, text);
    ui.p.text(
        shown,
        Rect::new(row.right() - 62.0, row.y, 50.0, row.h),
        &TextStyle::new(12.0, palette::TEXT_DIM).right(),
    );
    let r = Rect::new(row.right() - 62.0 - 196.0, row.cy() - 12.0, 186.0, 24.0);
    let accent = ui.accent;
    slider(ui, r, frac, accent)
}

/// A row with a choice of a few.
fn seg(ui: &mut Ui, row: Rect, text: &str, labels: &[&str], sel: Option<usize>) -> Option<usize> {
    super::label(ui, row, text);
    let w = (labels.len() as f32 * 88.0).min(row.w * 0.66);
    let r = Rect::new(row.right() - 10.0 - w, row.y + 5.0, w, row.h - 10.0);
    let accent = ui.accent;
    segmented(ui, r, labels, sel, accent)
}

/// A row that opens something (a Windows page): its name, a grey detail and a chevron. True when clicked.
fn link(ui: &mut Ui, row: Rect, text: &str, detail: &str) -> bool {
    let hov = ui.hovered(row);
    if hov {
        ui.hot = true;
        ui.p.fill_rounded(row.inset_xy(2.0, 0.0), 8.0, Color::white(0.04));
    }
    super::label(ui, row, text);
    let (cx, cy) = (row.right() - 18.0, row.cy());
    let c = palette::TEXT_FAINT;
    ui.p.line(cx - 3.0, cy - 5.0, cx + 2.0, cy, 1.6, c);
    ui.p.line(cx + 2.0, cy, cx - 3.0, cy + 5.0, 1.6, c);
    if !detail.is_empty() {
        ui.p.text(
            detail,
            Rect::new(row.x + row.w * 0.4, row.y, row.w * 0.6 - 32.0, row.h),
            &TextStyle::new(13.0, palette::TEXT_DIM).right(),
        );
    }
    ui.clicked(row)
}

/// Apple's push button (grey, a lighter top edge). True when clicked.
pub(super) fn button(ui: &mut Ui, r: Rect, text: &str) -> bool {
    let hov = ui.hovered(r);
    if hov {
        ui.hot = true;
    }
    let down = ui.pressed(r);
    let fill = Color::white(if down {
        0.26
    } else if hov {
        0.21
    } else {
        0.17
    });
    ui.p.fill_rounded(r, 7.0, fill);
    if let Some(g) = ui.p.path(|b| b.rounded_rect(r, 7.0, false)) {
        ui.p.fill_geometry_vgrad(&g, r.y, r.bottom(), &[(0.0, Color::white(0.07)), (0.5, Color::white(0.0))]);
    }
    ui.p.stroke_rounded(r.inset(0.5), 6.5, 1.0, Color::white(0.06));
    ui.p.text(text, r, &TextStyle::new(13.0, palette::TEXT).center());
    ui.clicked(r)
}

/// A row with a push button at its end.
fn btn(ui: &mut Ui, row: Rect, text: &str, label: &str) -> bool {
    super::label(ui, row, text);
    let st = TextStyle::new(13.0, palette::TEXT);
    let (tw, _) = ui.p.measure(label, &st);
    let r = Rect::new(row.right() - 12.0 - (tw + 28.0), row.y + 6.0, tw + 28.0, row.h - 12.0);
    button(ui, r, label)
}

/// How long before the screen turns off or the PC sleeps: the choices Windows' Settings offers most.
const WAITS: [(&str, u32); 6] =
    [("1 min", 60), ("5 min", 300), ("10 min", 600), ("15 min", 900), ("30 min", 1800), ("Never", 0)];

fn wait_sel(v: Option<u32>) -> Option<usize> {
    let v = v?;
    Some(WAITS.iter().position(|w| w.1 == v).unwrap_or_else(|| {
        // (a time not offered: the nearest one)
        if v == 0 {
            5
        } else {
            WAITS[..5].iter().enumerate().min_by_key(|(_, w)| (w.1 as i64 - v as i64).abs()).map_or(0, |(i, _)| i)
        }
    }))
}

fn gb(b: u64) -> String {
    let g = b as f64 / 1_000_000_000.0;
    if g >= 1000.0 {
        format!("{:.2} TB", g / 1000.0)
    } else {
        format!("{g:.0} GB")
    }
}

impl Settings {
    /// Open page `page` (and remember it for back and forward when `hist`).
    pub(super) fn go(&mut self, ui: &mut Ui, page: usize, hist: bool) {
        if page == self.tab && self.sys.is_some() == (page >= 100) {
            return;
        }
        if hist {
            self.hist.truncate(self.hpos + 1);
            if self.hist.last() != Some(&page) {
                self.hist.push(page);
            }
            self.hpos = self.hist.len() - 1;
        }
        self.tab = page;
        self.scroll = 0.0;
        self.picker = false;
        self.radial_slot = None;
        self.sys_h = 0.0;
        if self.recording {
            self.recording = false;
            crate::lowkeys::cancel_capture();
        }
        self.focus = Focus::None;
        ui.fx.keyboard_focus = Some(false);
        ui.fx.layout_changed = true;
        self.sys = (page >= 100).then(|| Sys::read(page));
        ROWS_LAST.with(|v| v.borrow_mut().clear());
    }

    /// The whole window: the sidebar, the header and the page.
    pub(super) fn mac_page(&mut self, ui: &mut Ui, r: Rect) {
        if self.hist.is_empty() {
            self.hist.push(self.tab);
            self.hpos = 0;
        }
        if self.tab >= 100 && self.sys.as_ref().is_none_or(|s| s.page != self.tab) {
            self.sys = Some(Sys::read(self.tab));
        }
        let side = Rect::new(r.x, r.y, SIDE_W.min(r.w * 0.34), r.h);
        self.sidebar(ui, side);

        // --- the header: back, forward and the page's name ---
        let main = Rect::new(side.right() + 12.0, r.y, (r.right() - side.right() - 12.0).max(80.0), r.h);
        let hb = Rect::new(main.x + 8.0, main.y + 9.0, 64.0, 28.0);
        ui.p.fill_rounded(hb, 14.0, Color::white(0.07));
        ui.p.stroke_rounded(hb.inset(0.5), 13.5, 1.0, Color::white(0.07));
        for (k, dir) in [(0usize, -1i32), (1, 1)] {
            let b = Rect::new(hb.x + k as f32 * 32.0, hb.y, 32.0, hb.h);
            let can = if dir < 0 { self.hpos > 0 } else { self.hpos + 1 < self.hist.len() };
            if can && ui.hovered(b) {
                ui.hot = true;
                ui.p.fill_rounded(b.inset(2.0), 12.0, Color::white(0.08));
            }
            let c = if can { palette::TEXT } else { palette::TEXT_FAINT.with_a(0.35) };
            let (x, y) = (b.cx() + if dir < 0 { 2.0 } else { -2.0 }, b.cy());
            let d = if dir < 0 { -4.5 } else { 4.5 };
            ui.p.line(x - d * 0.0, y - 6.5, x + d, y, 1.8, c);
            ui.p.line(x + d, y, x, y + 6.5, 1.8, c);
            if can && ui.clicked(b) {
                self.hpos = (self.hpos as i32 + dir) as usize;
                let to = self.hist[self.hpos];
                self.go(ui, to, false);
            }
        }
        ui.p.text(
            name_of(self.tab),
            Rect::new(hb.right() + 14.0, main.y, main.w - 100.0, HEAD_H),
            &TextStyle::new(15.0, palette::TEXT).semibold(),
        );

        // --- the page ---
        let pw = main.w.min(PAGE_MAX + 40.0) - 40.0;
        let page = Rect::new(main.x + (main.w - pw) * 0.5, main.y + HEAD_H + 8.0, pw, main.h - HEAD_H - 8.0 - 22.0);
        let content_h = if self.tab >= 100 { self.sys_h } else { super::tab_rows(self.tab) * (ROW_H + ROW_GAP) };
        let long = content_h > page.h + 0.5;
        let was_live = ui.interactive;
        let shown = if long {
            crate::alcove::scroll_rows(
                ui,
                page.inset_xy(-20.0, 0.0),
                &mut self.scroll,
                content_h + 12.0,
                ROW_H + ROW_GAP,
                "settings-scroll",
            )
        } else {
            self.scroll = 0.0;
            0.0
        };
        ui.p.push_clip(page.inset_xy(-20.0, 0.0));
        ui.interactive = was_live && ui.input.mouse.is_some_and(|(x, y)| page.inset_xy(-20.0, 0.0).contains(x, y));
        let body = Rect::new(page.x, page.y - shown + 2.0, page.w, content_h.max(page.h));
        ORIGIN.with(|o| o.set((body.x, body.y)));
        draw_groups(ui, body.x, body.y);
        ROWS_NOW.with(|v| v.borrow_mut().clear());
        if self.tab >= 100 {
            let h = self.sys_page(ui, body);
            if (h - self.sys_h).abs() > 0.5 {
                self.sys_h = h;
                ui.animate();
            }
        } else {
            self.old_page(ui, body);
        }
        ui.p.pop_clip();
        ui.interactive = was_live;
        // (the rows moved or changed: draw once more, so their boxes sit under them)
        let changed = ROWS_NOW.with(|n| ROWS_LAST.with(|l| *n.borrow() != *l.borrow()));
        if changed {
            ROWS_NOW.with(|n| ROWS_LAST.with(|l| *l.borrow_mut() = n.borrow().clone()));
            ui.animate();
        }

        // --- the status line under the page ---
        let foot = Rect::new(page.x, main.bottom() - 22.0, page.w, 22.0);
        if let Some((text, at, good)) = self.status.clone() {
            if at.elapsed() < std::time::Duration::from_secs(4) {
                let col = if good { palette::GREEN } else { palette::ORANGE };
                ui.p.text(&text, foot, &TextStyle::new(11.5, col).right());
            } else {
                self.status = None;
            }
        }
    }

    /// The sidebar: a frosted panel with the search field, the account and every page.
    fn sidebar(&mut self, ui: &mut Ui, side: Rect) {
        ui.p.fill_rounded(side, 14.0, Color::white(0.06));
        ui.p.stroke_rounded(side.inset(0.5), 13.5, 1.0, Color::white(0.08));

        // the search field
        let f = Rect::new(side.x + 10.0, side.y + 10.0, side.w - 20.0, 30.0);
        ui.p.fill_rounded(f, 9.0, Color::white(0.075));
        let focused = self.focus == Focus::Find;
        if focused {
            ui.p.stroke_rounded(f.inset(-1.5), 10.5, 3.0, Color::hex(0x0A84FF).with_a(0.55));
        }
        let (mx, my) = (f.x + 16.0, f.cy() - 1.0);
        ui.p.stroke_circle(mx, my, 4.6, 1.5, palette::TEXT_DIM);
        ui.p.line(mx + 3.4, my + 3.4, mx + 6.6, my + 6.6, 1.6, palette::TEXT_DIM);
        let tr = Rect::new(f.x + 28.0, f.y, f.w - 36.0, f.h);
        if self.find.draw_bare(ui, tr, "Search", focused, 13.0) || ui.clicked(f) {
            self.focus = Focus::Find;
            ui.fx.keyboard_focus = Some(true);
        }
        let q = self.find.text().trim().to_lowercase();

        // the list (it scrolls when there is more than the window shows)
        let list = Rect::new(side.x, f.bottom() + 8.0, side.w, side.bottom() - f.bottom() - 12.0);
        let mut rows: Vec<Option<(usize, &'static str, G, u32)>> = Vec::new();
        let mut heads: Vec<(usize, &'static str)> = Vec::new();
        let hit = |i: &Item| q.is_empty() || i.1.to_lowercase().contains(&q) || i.4.contains(&q);
        if q.is_empty() {
            rows.push(Some((200, "", G::Person, 0)));
        }
        for (title, items) in [("Dynamic Notch", &OURS[..]), ("Windows", &WINDOWS[..])] {
            let some: Vec<&Item> = items.iter().filter(|i| hit(i)).collect();
            if some.is_empty() {
                continue;
            }
            heads.push((rows.len(), title));
            rows.push(None);
            for i in some {
                rows.push(Some((i.0, i.1, i.2, i.3)));
            }
        }
        // (the account's row is taller)
        let hgt = |r: &Option<(usize, &str, G, u32)>| match r {
            Some((200, ..)) => 52.0,
            Some(_) => ITEM_H,
            None => 28.0,
        };
        let total: f32 = rows.iter().map(hgt).sum::<f32>() + 8.0;
        let shown = if total > list.h {
            crate::alcove::scroll_rows(ui, list, &mut self.side_scroll, total, ITEM_H, "settings-side")
        } else {
            self.side_scroll = 0.0;
            0.0
        };
        if q != self.last_find {
            self.last_find = q.clone();
            self.side_scroll = 0.0;
        }
        ui.p.push_clip(list);
        let live = ui.interactive;
        ui.interactive = live && ui.input.mouse.is_some_and(|(x, y)| list.contains(x, y));
        let mut y = list.y - shown;
        // (Enter in the search field opens the first page found)
        let first = rows.iter().flatten().map(|v| v.0).find(|&p| p != 200);
        for (n, r) in rows.iter().enumerate() {
            let h = hgt(r);
            if y + h < list.y - 2.0 || y > list.bottom() + 2.0 {
                y += h;
                continue;
            }
            match r {
                None => {
                    let title = heads.iter().find(|h| h.0 == n).map_or("", |h| h.1);
                    ui.p.text(
                        title,
                        Rect::new(side.x + 20.0, y + 8.0, side.w - 30.0, h - 8.0),
                        &TextStyle::new(11.0, palette::TEXT_FAINT).semibold(),
                    );
                }
                Some((page, name, g, col)) => {
                    let it = Rect::new(side.x + 10.0, y + 1.0, side.w - 20.0, h - 2.0);
                    let on = *page == self.tab;
                    if on {
                        ui.p.fill_rounded(it, 8.0, Color::hex(0x0A84FF));
                    } else if ui.hovered(it) {
                        ui.hot = true;
                        ui.p.fill_rounded(it, 8.0, Color::white(0.06));
                    }
                    if *page == 200 {
                        self.account_row(ui, it, on);
                    } else {
                        let ic = Rect::new(it.x + 6.0, it.cy() - 11.0, 22.0, 22.0);
                        symbol(ui, ic, *g, hex(*col));
                        let st = TextStyle::new(13.0, palette::TEXT);
                        let tr = Rect::new(ic.right() + 9.0, it.y, it.right() - ic.right() - 12.0, it.h);
                        if on {
                            // (white on the blue in light mode too)
                            let flip = crate::gfx::grey_flip();
                            crate::gfx::set_grey_flip(false);
                            ui.p.text(name, tr, &st.color(Color::white(1.0)));
                            crate::gfx::set_grey_flip(flip);
                        } else {
                            ui.p.text(name, tr, &st);
                        }
                    }
                    if ui.clicked(it) {
                        self.go(ui, *page, true);
                    }
                }
            }
            y += h;
        }
        ui.interactive = live;
        ui.p.pop_clip();
        self.find_first = first;
    }

    /// The account at the top of the sidebar: the Windows user, with a round picture of their first letter.
    fn account_row(&mut self, ui: &mut Ui, it: Rect, on: bool) {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "User".into());
        let (cx, cy, rad) = (it.x + 22.0, it.cy(), 16.0);
        let flip = crate::gfx::grey_flip();
        crate::gfx::set_grey_flip(false);
        if let Some(g) = ui.p.path(|b| b.circle(cx, cy, rad, true)) {
            ui.p.fill_geometry_vgrad(
                &g,
                cy - rad,
                cy + rad,
                &[(0.0, Color::hex(0xA9A9B0)), (1.0, Color::hex(0x6E6E76))],
            );
        }
        let first: String = user.chars().take(1).collect::<String>().to_uppercase();
        ui.p.text(
            &first,
            Rect::centered(cx, cy, 32.0, 32.0),
            &TextStyle::new(15.0, Color::white(1.0)).semibold().center(),
        );
        let (a, b) = if on {
            (Color::white(1.0), Color::white(0.8))
        } else if flip {
            (Color::black(0.88), Color::black(0.5))
        } else {
            (Color::white(1.0), Color::white(0.55))
        };
        let tx = it.x + 46.0;
        ui.p.text(&user, Rect::new(tx, it.y + 7.0, it.right() - tx - 6.0, 20.0), &TextStyle::new(13.0, a).semibold());
        ui.p.text("Windows account", Rect::new(tx, it.y + 25.0, it.right() - tx - 6.0, 18.0), &TextStyle::new(11.0, b));
        crate::gfx::set_grey_flip(flip);
    }

    /// Enter in the search field: open the first page found.
    pub(super) fn find_enter(&mut self) -> Option<usize> {
        self.find_first
    }

    /// One of Windows' pages; returns how tall it came out.
    fn sys_page(&mut self, ui: &mut Ui, body: Rect) -> f32 {
        let mut l = Lay::new(body);
        let Some(mut s) = self.sys.take() else { return 0.0 };
        let mut reread = false;
        match self.tab {
            200 => {
                let user = std::env::var("USERNAME").unwrap_or_default();
                l.head(ui, "Account");
                info(ui, l.row(), "Name", &user);
                if let Some(a) = &s.about {
                    info(ui, l.row(), "This PC", &a.name);
                }
                if link(ui, l.row(), "Your info", "") {
                    winset::open("ms-settings:yourinfo");
                }
                if link(ui, l.row(), "Sign-in options", "Password, PIN, Windows Hello") {
                    winset::open("ms-settings:signinoptions");
                }
                if link(ui, l.row(), "Email & accounts", "") {
                    winset::open("ms-settings:emailandaccounts");
                }
            }
            101 | 102 => {
                let k = (self.tab - 101) as usize;
                let state = s.radios.lock().ok().and_then(|g| g[k]);
                let name = if k == 0 { "Wi-Fi" } else { "Bluetooth" };
                l.head(ui, name);
                let row = l.row();
                match state {
                    Some(on) => {
                        if sw(ui, row, name, on) {
                            let r = s.radios.clone();
                            if let Ok(mut g) = r.lock() {
                                g[k] = Some(!on);
                            }
                            std::thread::spawn(move || {
                                use crate::sys::radio::{is_on, set_on};
                                use windows::Devices::Radios::RadioKind;
                                let kind = if k == 0 { RadioKind::WiFi } else { RadioKind::Bluetooth };
                                set_on(kind, !on);
                                let now = is_on(kind);
                                if let Ok(mut g) = r.lock() {
                                    g[k] = now;
                                }
                            });
                            ui.animate_slow();
                        }
                    }
                    None => {
                        info(ui, row, name, "…");
                        ui.animate_slow();
                    }
                }
                if k == 0 {
                    if link(ui, l.row(), "Networks", "Choose a network") {
                        winset::open("ms-settings:network-wifi");
                    }
                    if link(ui, l.row(), "Known networks", "") {
                        winset::open("ms-settings:network-wifisettings");
                    }
                    if link(ui, l.row(), "Hardware properties", "") {
                        winset::open("ms-settings:network-wifi");
                    }
                } else {
                    if link(ui, l.row(), "Devices", "Pair a new device") {
                        winset::open("ms-settings:bluetooth");
                    }
                    if link(ui, l.row(), "Printers & scanners", "") {
                        winset::open("ms-settings:printers");
                    }
                }
            }
            103 => {
                l.head(ui, "Network");
                for (t, u) in [
                    ("Ethernet", "ms-settings:network-ethernet"),
                    ("VPN", "ms-settings:network-vpn"),
                    ("Mobile hotspot", "ms-settings:network-mobilehotspot"),
                    ("Airplane mode", "ms-settings:network-airplanemode"),
                    ("Proxy", "ms-settings:network-proxy"),
                    ("Advanced network settings", "ms-settings:network-advancedsettings"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            104 => {
                l.head(ui, "Battery");
                match s.battery {
                    Some((pct, ac, saver)) => {
                        let state = if ac { "Charging" } else { "On battery" };
                        info(ui, l.row(), "Battery level", &format!("{pct}%  ·  {state}"));
                        info(ui, l.row(), "Battery saver", if saver { "On" } else { "Off" });
                    }
                    None => info(ui, l.row(), "Power source", "Plugged in (no battery)"),
                }
                l.head(ui, "Power mode");
                if let Some(i) = seg(ui, l.row(), "Energy", &["Efficiency", "Balanced", "Performance"], s.mode) {
                    if winset::set_power_mode(i) {
                        s.mode = Some(i);
                        self.say("Power mode changed", true);
                    } else {
                        self.say("Windows didn't take the power mode", false);
                    }
                }
                self.sleep_rows(ui, &mut l, &mut s);
                if link(ui, l.row(), "Battery saver", "") {
                    winset::open("ms-settings:batterysaver");
                }
                if link(ui, l.row(), "Battery usage", "") {
                    winset::open("ms-settings:batterysaver-usagedetails");
                }
            }
            105 => {
                l.head(ui, "Appearance");
                let both = if s.apps_light == s.sys_light { Some(if s.apps_light { 0 } else { 1 }) } else { Some(2) };
                if let Some(i) = seg(ui, l.row(), "Mode", &["Light", "Dark", "Custom"], both) {
                    if i < 2 {
                        winset::set_light(i == 0, i == 0);
                        s.apps_light = i == 0;
                        s.sys_light = i == 0;
                        crate::winset::theme_changed();
                    }
                }
                if let Some(i) = seg(ui, l.row(), "Apps", &["Light", "Dark"], Some(if s.apps_light { 0 } else { 1 })) {
                    winset::set_light(i == 0, s.sys_light);
                    s.apps_light = i == 0;
                    crate::winset::theme_changed();
                }
                if let Some(i) = seg(ui, l.row(), "Windows", &["Light", "Dark"], Some(if s.sys_light { 0 } else { 1 }))
                {
                    winset::set_light(s.apps_light, i == 0);
                    s.sys_light = i == 0;
                }
                if sw(ui, l.row(), "Transparency effects", s.transp) {
                    s.transp = !s.transp;
                    winset::set_transparency(s.transp);
                }
                l.note(ui, "This window follows the Apps setting: light or dark.");
                l.head(ui, "More");
                for (t, u) in [
                    ("Accent colour", "ms-settings:colors"),
                    ("Themes", "ms-settings:themes"),
                    ("Fonts", "ms-settings:fonts"),
                    ("Taskbar", "ms-settings:taskbar"),
                    ("Start", "ms-settings:personalization-start"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            106 => {
                l.head(ui, "Wallpaper");
                let file = std::path::Path::new(&s.wall)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_else(|| "A plain colour".into());
                info(ui, l.row(), "Now", &file);
                if btn(ui, l.row(), "Picture", "Choose Picture…") {
                    let owner = windows::Win32::Foundation::HWND(self.hwnd.0 as _);
                    if let Some(p) = winset::pick_picture(owner) {
                        if winset::set_wallpaper(&p, s.fit) {
                            s.wall = p;
                            self.say("Wallpaper changed", true);
                        } else {
                            self.say("Windows couldn't use that picture", false);
                        }
                    }
                }
                let names: Vec<&str> = winset::FITS.iter().map(|f| f.0).collect();
                if let Some(i) = seg(ui, l.row(), "Fit", &names, Some(s.fit)) {
                    s.fit = i;
                    if !s.wall.is_empty() {
                        winset::set_wallpaper(&s.wall.clone(), i);
                    }
                }
                if link(ui, l.row(), "More wallpaper settings", "Slideshow, Spotlight, colour") {
                    winset::open("ms-settings:personalization-background");
                }
                if link(ui, l.row(), "Lock screen picture", "") {
                    winset::open("ms-settings:lockscreen");
                }
            }
            107 => {
                l.head(ui, "Brightness");
                match crate::modules::osd::brightness_now() {
                    Some(b) => {
                        if let Some(v) = sl(ui, l.row(), "Brightness", b, &format!("{:.0}%", b * 100.0)) {
                            crate::modules::osd::set_brightness((v * 100.0).round() as u8);
                        }
                    }
                    None => info(ui, l.row(), "Brightness", "Set on the display itself"),
                }
                l.head(ui, "Display");
                for (t, d, u) in [
                    ("Night light", "Warmer colours at night", "ms-settings:nightlight"),
                    ("Scale & resolution", "", "ms-settings:display"),
                    ("HDR", "", "ms-settings:display-hdr"),
                    ("Graphics", "", "ms-settings:display-advancedgraphics"),
                    ("Arrange displays", "", "ms-settings:display"),
                ] {
                    if link(ui, l.row(), t, d) {
                        winset::open(u);
                    }
                }
            }
            108 => {
                l.head(ui, "Output");
                match crate::modules::osd::volume_now() {
                    Some(v) => {
                        if let Some(nv) = sl(ui, l.row(), "Output volume", v, &format!("{:.0}%", v * 100.0)) {
                            crate::modules::osd::set_volume(ui.bus, nv);
                        }
                    }
                    None => info(ui, l.row(), "Output volume", "…"),
                }
                for (t, u) in [
                    ("Output & input devices", "ms-settings:sound"),
                    ("Volume mixer", "ms-settings:apps-volume"),
                    ("All sound devices", "ms-settings:sound-devices"),
                    ("Sound effects", "mmsys.cpl"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            109 => {
                l.head(ui, "Notifications");
                for (t, d, u) in [
                    ("Notifications", "From apps and Windows", "ms-settings:notifications"),
                    ("Do not disturb", "", "ms-settings:notifications"),
                ] {
                    if link(ui, l.row(), t, d) {
                        winset::open(u);
                    }
                }
                l.note(ui, "Dynamic Notch's own banners follow Modules › Notifications.");
            }
            110 => {
                l.head(ui, "Focus");
                if link(ui, l.row(), "Focus session", "Start, length, alarms") {
                    winset::open("ms-settings:focus");
                }
                if link(ui, l.row(), "Do not disturb", "Turn on automatically") {
                    winset::open("ms-settings:notifications");
                }
            }
            111 => {
                l.head(ui, "Lock Screen");
                self.sleep_rows(ui, &mut l, &mut s);
                for (t, u) in
                    [("Lock screen", "ms-settings:lockscreen"), ("Screen saver", "control desk.cpl,,@screensaver")]
                {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            112 => {
                l.head(ui, "Security");
                for (t, d, u) in [
                    ("Windows Security", "Virus, firewall, device health", "windowsdefender:"),
                    ("Firewall & network protection", "", "windowsdefender://network"),
                    ("Find my device", "", "ms-settings:findmydevice"),
                    ("Device encryption", "", "ms-settings:deviceencryption"),
                    ("For developers", "", "ms-settings:developers"),
                ] {
                    if link(ui, l.row(), t, d) {
                        winset::open(u);
                    }
                }
                l.head(ui, "Privacy");
                for (t, u) in [
                    ("Location", "ms-settings:privacy-location"),
                    ("Camera", "ms-settings:privacy-webcam"),
                    ("Microphone", "ms-settings:privacy-microphone"),
                    ("Screenshots", "ms-settings:privacy-graphicscaptureprogrammatic"),
                    ("Diagnostics & feedback", "ms-settings:privacy-feedback"),
                    ("All privacy settings", "ms-settings:privacy"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            113 => {
                l.head(ui, "Users & Accounts");
                info(ui, l.row(), "Signed in as", &std::env::var("USERNAME").unwrap_or_default());
                for (t, u) in [
                    ("Your info", "ms-settings:yourinfo"),
                    ("Sign-in options", "ms-settings:signinoptions"),
                    ("Other users", "ms-settings:otherusers"),
                    ("Family", "ms-settings:family-group"),
                    ("Email & accounts", "ms-settings:emailandaccounts"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            114 => {
                l.head(ui, "Windows Update");
                if btn(ui, l.row(), "Windows", "Check for Updates") {
                    winset::open("ms-settings:windowsupdate-action");
                }
                for (t, u) in [
                    ("Update history", "ms-settings:windowsupdate-history"),
                    ("Advanced options", "ms-settings:windowsupdate-options"),
                    ("Optional updates", "ms-settings:windowsupdate-optionalupdates"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
                l.head(ui, "Dynamic Notch");
                info(ui, l.row(), "Version", crate::updater::VERSION);
                if link(ui, l.row(), "Check for app updates", "In General") {
                    self.sys = Some(s);
                    self.go(ui, 0, true);
                    return l.y - l.top;
                }
            }
            115 => {
                l.head(ui, "Key repeat");
                let fr = s.krate as f32 / 31.0;
                if let Some(v) = sl(
                    ui,
                    l.row(),
                    "Repeat rate",
                    fr,
                    if s.krate > 24 {
                        "Fast"
                    } else if s.krate > 10 {
                        "Medium"
                    } else {
                        "Slow"
                    },
                ) {
                    winset::set_key_rate((v * 31.0).round() as u32);
                    reread = true;
                }
                if let Some(i) = seg(
                    ui,
                    l.row(),
                    "Delay until repeat",
                    &["Short", "Medium", "Long", "Longer"],
                    Some(s.kdelay as usize),
                ) {
                    winset::set_key_delay(i as u32);
                    reread = true;
                }
                let fb = (s.blink.clamp(200, 1200) - 200) as f32 / 1000.0;
                if let Some(v) = sl(ui, l.row(), "Text cursor blink", 1.0 - fb, &format!("{} ms", s.blink)) {
                    winset::set_caret_blink(200 + ((1.0 - v) * 1000.0).round() as u32);
                    reread = true;
                }
                l.head(ui, "Typing");
                for (t, u) in [
                    ("Text suggestions & autocorrect", "ms-settings:typing"),
                    ("Language & region", "ms-settings:regionlanguage"),
                    ("Input methods", "ms-settings:keyboard"),
                    ("Emoji & more", "ms-settings:typing"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            116 => {
                l.head(ui, "Mouse");
                let f = (s.mouse_speed - 1) as f32 / 19.0;
                if let Some(v) = sl(ui, l.row(), "Tracking speed", f, &s.mouse_speed.to_string()) {
                    winset::set_mouse_speed(1 + (v * 19.0).round() as u32);
                    reread = true;
                }
                if let Some(v) = sl(
                    ui,
                    l.row(),
                    "Scrolling speed",
                    (s.wheel.clamp(1, 20) - 1) as f32 / 19.0,
                    &format!("{} lines", s.wheel),
                ) {
                    winset::set_wheel_lines(1 + (v * 19.0).round() as u32);
                    reread = true;
                }
                if sw(ui, l.row(), "Pointer acceleration", s.accel) {
                    winset::set_mouse_accel(!s.accel);
                    reread = true;
                }
                if let Some(i) = seg(ui, l.row(), "Primary button", &["Left", "Right"], Some(s.swapped as usize)) {
                    winset::set_buttons_swapped(i == 1);
                    reread = true;
                }
                if link(ui, l.row(), "Pointer size & colour", "") {
                    winset::open("ms-settings:easeofaccess-mousepointer");
                }
                if link(ui, l.row(), "More mouse settings", "") {
                    winset::open("ms-settings:mousetouchpad");
                }
            }
            117 => {
                l.head(ui, "Scroll & Zoom");
                match s.pad {
                    Some(t) => {
                        let mut change: Option<Box<dyn FnOnce(&mut Touchpad)>> = None;
                        if sw(ui, l.row(), "Natural scrolling", t.natural()) {
                            let v = !t.natural();
                            change = Some(Box::new(move |p| p.set_natural(v)));
                        }
                        if sw(ui, l.row(), "Two-finger scrolling", t.pan()) {
                            let v = !t.pan();
                            change = Some(Box::new(move |p| p.set_pan(v)));
                        }
                        if sw(ui, l.row(), "Pinch to zoom", t.zoom()) {
                            let v = !t.zoom();
                            change = Some(Box::new(move |p| p.set_zoom(v)));
                        }
                        l.note(ui, "Natural: the content follows your fingers, as on a Mac.");
                        l.head(ui, "Point & Click");
                        if let Some(v) =
                            sl(ui, l.row(), "Tracking speed", t.speed() as f32 / 20.0, &t.speed().to_string())
                        {
                            let n = (v * 20.0).round() as u32;
                            change = Some(Box::new(move |p| p.set_speed(n)));
                        }
                        if sw(ui, l.row(), "Tap to click", t.tap()) {
                            let v = !t.tap();
                            change = Some(Box::new(move |p| p.set_tap(v)));
                        }
                        if sw(ui, l.row(), "Tap twice and drag", t.tap_drag()) {
                            let v = !t.tap_drag();
                            change = Some(Box::new(move |p| p.set_tap_drag(v)));
                        }
                        if sw(ui, l.row(), "Secondary click with two fingers", t.two_finger_tap()) {
                            let v = !t.two_finger_tap();
                            change = Some(Box::new(move |p| p.set_two_finger_tap(v)));
                        }
                        let sens = ["Most", "High", "Medium", "Low"];
                        if let Some(i) =
                            seg(ui, l.row(), "Tap sensitivity", &sens, Some((t.sensitivity() as usize).min(3)))
                        {
                            change = Some(Box::new(move |p| p.set_sensitivity(i as u32)));
                        }
                        if let Some(c) = change {
                            match t.apply(c) {
                                Some(n) => s.pad = Some(n),
                                None => self.say("Windows didn't take the change", false),
                            }
                        }
                    }
                    None => match s.pad_reg {
                        Some(nat) => {
                            if sw(ui, l.row(), "Natural scrolling", nat) && winset::set_natural_reg(!nat) {
                                s.pad_reg = Some(!nat);
                                self.say("Scroll direction saved: sign out and in to use it", true);
                            }
                            l.note(ui, "This Windows applies it the next time you sign in.");
                        }
                        None => info(ui, l.row(), "Trackpad", "No precision touchpad found"),
                    },
                }
                if link(ui, l.row(), "Gestures", "Three- and four-finger swipes") {
                    winset::open("ms-settings:devices-touchpad");
                }
            }
            118 => {
                l.head(ui, "Vision");
                if sw(ui, l.row(), "Reduce motion", !s.anim) {
                    winset::set_animations(!s.anim);
                    reread = true;
                }
                if sw(ui, l.row(), "Reduce transparency", !s.transp) {
                    winset::set_transparency(!s.transp);
                    reread = true;
                }
                for (t, u) in [
                    ("Text size", "ms-settings:easeofaccess-display"),
                    ("Mouse pointer & touch", "ms-settings:easeofaccess-mousepointer"),
                    ("Text cursor", "ms-settings:easeofaccess-cursor"),
                    ("Magnifier", "ms-settings:easeofaccess-magnifier"),
                    ("Colour filters", "ms-settings:easeofaccess-colorfilter"),
                    ("Contrast themes", "ms-settings:easeofaccess-highcontrast"),
                    ("Narrator", "ms-settings:easeofaccess-narrator"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
                l.head(ui, "Hearing & Interaction");
                for (t, u) in [
                    ("Captions", "ms-settings:easeofaccess-closedcaptioning"),
                    ("Audio", "ms-settings:easeofaccess-audio"),
                    ("Speech", "ms-settings:easeofaccess-speechrecognition"),
                    ("Keyboard", "ms-settings:easeofaccess-keyboard"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            119 => {
                l.head(ui, "Drives");
                for (letter, name, used, total) in s.drives.clone() {
                    let row = l.row();
                    super::label(ui, row, &format!("{name} ({letter})"));
                    let bar = Rect::new(row.x + row.w * 0.42, row.cy() - 3.0, row.w * 0.3, 6.0);
                    let f = (used as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                    ui.p.fill_rounded(bar, 3.0, Color::white(0.12));
                    let col = if f > 0.9 { Color::hex(0xFF453A) } else { Color::hex(0x0A84FF) };
                    ui.p.fill_rounded(Rect::new(bar.x, bar.y, (bar.w * f).max(6.0), bar.h), 3.0, col);
                    let v = format!("{} of {}", gb(total - used), gb(total));
                    ui.p.text(
                        &v,
                        Rect::new(bar.right() + 8.0, row.y, row.right() - bar.right() - 20.0, row.h),
                        &TextStyle::new(12.0, palette::TEXT_DIM).right(),
                    );
                }
                l.note(ui, "Free of the whole drive.");
                for (t, u) in [
                    ("Storage Sense", "ms-settings:storagesense"),
                    ("Cleanup recommendations", "ms-settings:storagerecommendations"),
                    ("Advanced storage settings", "ms-settings:storagesense"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            120 => {
                l.head(ui, "Apps");
                for (t, u) in [
                    ("Installed apps", "ms-settings:appsfeatures"),
                    ("Default apps", "ms-settings:defaultapps"),
                    ("Startup apps", "ms-settings:startupapps"),
                    ("Optional features", "ms-settings:optionalfeatures"),
                    ("Apps for websites", "ms-settings:appsforwebsites"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            121 => {
                l.head(ui, "Date & Time");
                for (t, u) in [
                    ("Date, time & time zone", "ms-settings:dateandtime"),
                    ("Region & format", "ms-settings:regionformatting"),
                    ("Language", "ms-settings:regionlanguage"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
            _ => {
                // About This PC
                if let Some(a) = s.about.clone() {
                    l.head(ui, &a.name);
                    info(ui, l.row(), "Windows", &a.windows);
                    info(ui, l.row(), "Version", &a.version);
                    info(ui, l.row(), "Processor", &a.cpu);
                    info(ui, l.row(), "Graphics", &a.gpu);
                    info(ui, l.row(), "Memory", &format!("{:.0} GB", a.ram_gb.round()));
                    info(ui, l.row(), "Up for", &a.uptime);
                    if let Some((letter, _, used, total)) = s.drives.first() {
                        info(
                            ui,
                            l.row(),
                            &format!("Storage ({letter})"),
                            &format!("{} free of {}", gb(total - used), gb(*total)),
                        );
                    }
                }
                l.head(ui, "More");
                for (t, u) in [
                    ("About", "ms-settings:about"),
                    ("Rename this PC", "ms-settings:about"),
                    ("System information", "msinfo32"),
                    ("Device Manager", "devmgmt.msc"),
                ] {
                    if link(ui, l.row(), t, "") {
                        winset::open(u);
                    }
                }
            }
        }
        if reread {
            s = Sys::read(self.tab);
        }
        self.sys = Some(s);
        l.y - l.top + 8.0
    }

    /// Screen off and sleep, plugged in and on battery (Battery and Lock Screen).
    fn sleep_rows(&mut self, ui: &mut Ui, l: &mut Lay, s: &mut Sys) {
        let names: Vec<&str> = WAITS.iter().map(|w| w.0).collect();
        let battery = s.battery.is_some();
        for (ac, title) in [(true, if battery { "When plugged in" } else { "Screen & sleep" }), (false, "On battery")] {
            if !ac && !battery {
                continue;
            }
            let k = if ac { 0 } else { 1 };
            if s.screen[k].is_none() && s.sleep[k].is_none() {
                continue;
            }
            l.head(ui, title);
            if let Some(i) = seg(ui, l.row(), "Turn display off", &names, wait_sel(s.screen[k])) {
                winset::set_screen_off(ac, WAITS[i].1);
                s.screen[k] = Some(WAITS[i].1);
            }
            if let Some(i) = seg(ui, l.row(), "Sleep", &names, wait_sel(s.sleep[k])) {
                winset::set_sleep_after(ac, WAITS[i].1);
                s.sleep[k] = Some(WAITS[i].1);
            }
        }
    }
}

/// A sidebar symbol: a rounded square in its colour (a soft light from the top) with a white symbol on it.
fn symbol(ui: &mut Ui, r: Rect, g: G, col: Color) {
    let flip = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    if let Some(geo) = ui.p.path(|b| b.rounded_rect(r, 5.5, false)) {
        let top = col.lerp(Color::white(1.0), 0.16);
        ui.p.fill_geometry_vgrad(&geo, r.y, r.bottom(), &[(0.0, top), (1.0, col)]);
    }
    ui.p.stroke_rounded(r.inset(0.5), 5.0, 1.0, Color::white(0.10));
    let w = Color::white(1.0);
    match g {
        G::I(icon) => ui.p.icon_keep(icon, r.inset(4.5), w),
        G::Pad => {
            let p = Rect::new(r.x + 4.5, r.y + 5.5, r.w - 9.0, r.h - 11.0);
            ui.p.stroke_rounded(p, 2.5, 1.4, w);
            ui.p.line(p.cx(), p.bottom() - 3.4, p.cx(), p.bottom() - 0.8, 1.2, w);
        }
        G::Person => {
            let (cx, cy) = (r.cx(), r.cy());
            ui.p.fill_circle(cx, cy - 3.2, 2.9, w);
            if let Some(geo) = ui.p.path(|b| b.rounded_rect(Rect::new(cx - 5.6, cy + 1.2, 11.2, 6.2), 3.1, false)) {
                ui.p.fill_geometry_vgrad(&geo, cy, cy + 8.0, &[(0.0, w), (1.0, w)]);
            }
        }
    }
    crate::gfx::set_grey_flip(flip);
}
