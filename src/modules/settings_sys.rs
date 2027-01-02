//! p590: the Settings window laid out like Apple's System Settings: a sidebar (a search field, the account, every
//! page with its coloured symbol), a header with back and forward and the page's name, and each page's rows in
//! rounded groups. It is drawn for dark mode; in light mode the window turns its greys round (see
//! `crate::gfx::set_grey_flip`), so it follows Windows' own light or dark setting.
//!
//! The pages after Dynamic Notch's own are Windows' settings, read and changed here as Windows' Settings app does
//! (see `crate::winset`), with a link to Windows' own page where there is more.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;

use super::{Focus, Part, Settings, ROW_GAP, ROW_H};
use crate::gfx::TextStyle;
use crate::modules::widgets::{segmented, slider, slider_shown, switch};
use crate::ui::{gkey, Stop, StopKind, Ui};
use crate::util::{palette, Color, Rect};
use crate::winnative::{self, job, ready, Entry, Job};
use crate::winset::{self, About, Touchpad};

/// The sidebar's width, the header's height, and the widest the page's rows get (as Apple's).
const SIDE_W: f32 = 232.0;
const HEAD_H: f32 = 52.0;
const PAGE_MAX: f32 = 640.0;
const ITEM_H: f32 = 32.0;
/// p631: the words of a page: 85 of 100, as Apple's (223 of 255 over its dark boxes, 38 over its light ones).
const TEXT: Color = super::TEXT;

/// p591: a sidebar symbol, each drawn here as a filled glyph (as Apple's System Settings draws its own), not one of
/// the app's line icons.
#[derive(Clone, Copy, PartialEq)]
enum G {
    Gear,
    Palette,
    Notch,
    House,
    Dots,
    List,
    Tiles,
    Weather,
    Orb,
    Magnifier,
    Toggles,
    Dock,
    Drop,
    Circles,
    Command,
    Ring,
    Wifi,
    Rune,
    Globe,
    Battery,
    HalfMoon,
    Picture,
    Monitor,
    Speaker,
    Bell,
    Moon,
    Padlock,
    Hand,
    People,
    Arrows,
    Keys,
    Mouse,
    Pad,
    Figure,
    Drive,
    Grid,
    Clock,
    Windows,
    Person,
}

/// The sidebar: (page, name, symbol, colour, words it is also found by). Page 200 is the account at the top.
type Item = (usize, &'static str, G, u32, &'static str);

const OURS: [Item; 17] = [
    (0, "General", G::Gear, 0x8E8E93, "startup hover fullscreen update version config bubbles dial idle pill hidden monitor greeting name hello font"),
    (1, "Look & Feel", G::Palette, 0xFF9F0A, "appearance blur shadow opacity size font width bounce animation speed accent colour color clock frame rate icons island hot corners round screen corners macbook top bar menu bar weather genie position"),
    (6, "Notch", G::Notch, 0x1C1C1E, "closed notch clock battery"),
    (16, "Droppy", G::Drop, 0x4B4DF5, "droppy look island notch shape size glass widgets pages pill tray"),
    (2, "Home", G::House, 0x0A84FF, "home page widgets"),
    (3, "Modules", G::Dots, 0x34C759, "features on off"),
    (7, "Tabs", G::List, 0x30B0C7, "order"),
    (12, "Widgets", G::Tiles, 0x5E5CE6, "desktop widgets glass clock size position"),
    (4, "Weather", G::Weather, 0x32ADE6, "city units forecast"),
    (5, "Siri & AI", G::Orb, 0x1C1C1E, "gemini ai key model groq voice"),
    (13, "Launcher", G::Magnifier, 0x8E8E93, "spotlight search ask blur darkness black size tint light siri orb results"),
    (14, "Control Center", G::Toggles, 0x8E8E93, "tiles"),
    (8, "Desktop & Dock", G::Dock, 0x1C1C1E, "dock magnification icons taskbar hide auto-hide size rim switcher alt tab blur"),
    (9, "Liquid Glass", G::Drop, 0x64D2FF, "glass clear tinted tint slider refraction rim blur edge bend fringe frost highlight shadow glow snell screenshots power"),
    (15, "Tint", G::Circles, 0xFF375F, "colour color accent"),
    (10, "Shortcuts", G::Command, 0x8E8E93, "combos hotkeys keys"),
    (11, "Radial Menu", G::Ring, 0xAF52DE, "radial wheel slices apps win+m"),
];

const WINDOWS: [Item; 22] = [
    (101, "Wi-Fi", G::Wifi, 0x0A84FF, "wireless internet network join password"),
    (102, "Bluetooth", G::Rune, 0x0A84FF, "devices headphones pair printers"),
    (103, "Network", G::Globe, 0x0A84FF, "ethernet vpn proxy airplane adapters ip dns"),
    (104, "Battery", G::Battery, 0x34C759, "power energy sleep saver mode"),
    (105, "Appearance", G::HalfMoon, 0x1C1C1E, "light dark mode theme transparency accent taskbar fonts"),
    (106, "Wallpaper", G::Picture, 0x30B0C7, "background desktop picture colour"),
    (107, "Displays", G::Monitor, 0x0A84FF, "brightness resolution refresh scale"),
    (108, "Sound", G::Speaker, 0xFF2D55, "volume output input speakers microphone mixer"),
    (109, "Notifications", G::Bell, 0xFF3B30, "alerts banners"),
    (110, "Focus", G::Moon, 0x5E5CE6, "do not disturb quiet"),
    (111, "Lock Screen", G::Padlock, 0x1C1C1E, "screen off sleep timeout screen saver"),
    (112, "Privacy & Security", G::Hand, 0x0A84FF, "defender firewall camera microphone location virus"),
    (113, "Users & Accounts", G::People, 0x8E8E93, "account sign out lock users"),
    (114, "Software Update", G::Arrows, 0x8E8E93, "windows update upgrade history"),
    (115, "Keyboard", G::Keys, 0x8E8E93, "repeat delay typing language caret autocorrect"),
    (116, "Mouse", G::Mouse, 0x8E8E93, "pointer speed wheel buttons double click size"),
    (117, "Trackpad", G::Pad, 0x8E8E93, "touchpad scroll direction natural tap click zoom gestures"),
    (
        118,
        "Accessibility",
        G::Figure,
        0x0A84FF,
        "reduce motion transparency text size magnifier narrator contrast sticky",
    ),
    (119, "Storage", G::Drive, 0x8E8E93, "disk drive space recycle bin temporary clean"),
    (120, "Apps", G::Grid, 0x5E5CE6, "installed uninstall default apps startup login items"),
    (121, "Date & Time", G::Clock, 0x8E8E93, "clock time zone 24 hour region"),
    (122, "About This PC", G::Windows, 0x8E8E93, "system processor memory graphics windows version rename"),
];

/// Pages inside other pages: the search finds them too (page, name, the words it is also found by).
const INNER: [(usize, &str, &str); 14] = [
    (301, "Known Networks", "wifi forget saved password"),
    (302, "Printers & Scanners", "print default printer"),
    (304, "VPN", "private network connect"),
    (305, "Proxy", "server address"),
    (306, "Fonts", "typeface installed families"),
    (308, "Volume Mixer", "sound each app"),
    (309, "Screen Saver", "preview idle"),
    (311, "Update History", "installed failed updates"),
    (312, "Gestures", "three four fingers swipe tap trackpad"),
    (313, "Clean Up", "recycle bin temporary files space delete"),
    (314, "Installed Apps", "uninstall remove programs"),
    (316, "Login Items", "startup open at login"),
    (317, "Default Apps", "browser mail opens files links"),
    (318, "Time Zone", "clock region"),
];

/// Does every word of the search `q` sit in a page's name or its other words?
fn found(q: &str, name: &str, words: &str) -> bool {
    let name = name.to_lowercase();
    q.split_whitespace().all(|w| name.contains(w) || words.contains(w))
}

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
        // (p631: Apple's: flat, a breath lighter or darker than the page, corners of 12.5, the lines 10 from its sides)
        let boxr = Rect::new(a.x + ox, a.y + oy - 1.0, a.w, b.bottom() - a.y + 2.0);
        ui.p.fill_rounded(boxr, 12.5, Color::white(0.03));
        for k in i..j {
            let y = (rows[k].bottom() + rows[k + 1].y) * 0.5 + oy;
            ui.p.fill_rect(Rect::new(boxr.x + 10.0, y - 0.5, boxr.w - 20.0, 1.0), Color::white(0.0485));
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
    /// p591: what the page is about (a network, an app, a display), the page's lists (read on a thread), a slow
    /// change being made, and when to look again (after Wi-Fi or Bluetooth is turned on).
    sel: String,
    list: Option<Job<Vec<Entry>>>,
    list2: Option<Job<Vec<Entry>>>,
    act: Option<Job<Result<String, String>>>,
    later_read: Option<Instant>,
    displays: Vec<winnative::Display>,
    hw: (String, String, String),
    /// Magnifier, Narrator and the on-screen keyboard running.
    helpers: [bool; 3],
    /// Apps' icons, loaded a few at a time.
    icons: HashMap<String, Option<crate::gfx::ImageData>>,
    icon_budget: (u64, u32),
    born: Instant,
}

thread_local! {
    /// The last thing each page was about (so back and forward land on the same network or app).
    static LAST_SEL: RefCell<HashMap<usize, String>> = RefCell::new(HashMap::new());
}

impl Sys {
    /// Has Windows said whether Wi-Fi and Bluetooth are on (or had long enough to)?
    fn radios_read(&self) -> bool {
        self.radios.lock().ok().is_some_and(|g| g.iter().any(|v| v.is_some()))
            || self.born.elapsed().as_secs_f32() > 4.0
    }

    /// An app's icon (None until it is loaded; at most three a frame are loaded).
    fn icon(&mut self, path: &str, name: &str) -> Option<crate::gfx::ImageData> {
        let k = format!("{path}|{name}");
        if let Some(v) = self.icons.get(&k) {
            return v.clone();
        }
        let frame = (self.born.elapsed().as_millis() / 16) as u64;
        if self.icon_budget.0 != frame {
            self.icon_budget = (frame, 0);
        }
        if self.icon_budget.1 >= 3 {
            return None;
        }
        self.icon_budget.1 += 1;
        let img = if path.is_empty() { None } else { crate::dock::icon_for_path(path, name) };
        self.icons.insert(k, img.clone());
        img
    }

    /// The page's list, read on a thread.
    fn list_for(page: usize, sel: &str) -> Option<Job<Vec<Entry>>> {
        let sel = sel.to_string();
        let err = |e: String| vec![Entry { key: "!err".into(), name: e, ..Default::default() }];
        Some(match page {
            101 => job(move || winnative::wifi_scan().unwrap_or_else(err)),
            301 => job(winnative::wifi_known),
            102 => job(move || match crate::modules::bluetooth::settings_list() {
                Ok(v) => v
                    .into_iter()
                    .map(|(id, name, paired, connected)| Entry {
                        key: id,
                        name,
                        on: Some(connected),
                        n: paired as i64,
                        ..Default::default()
                    })
                    .collect(),
                Err(e) => err(e),
            }),
            302 => job(winnative::printers),
            103 | 303 => job(winnative::adapters),
            304 => job(winnative::vpns),
            104 => job(|| {
                vec![Entry {
                    key: "saver".into(),
                    n: winnative::saver_level().unwrap_or(20) as i64,
                    ..Default::default()
                }]
            }),
            306 => job(winnative::fonts),
            108 => job(|| devices(crate::modules::osd::outputs())),
            308 => job(winnative::app_volumes),
            109 => job(winnative::toast_apps),
            309 => job(winnative::savers),
            112 => job(winnative::security),
            310 => job(move || winnative::consent_apps(&sel)),
            319 => job(winnative::users),
            114 => job(move || winnative::updates().unwrap_or_else(err)),
            311 => job(winnative::update_history),
            320 => job(winnative::languages),
            313 => job(|| {
                let (bytes, items) = winnative::bin();
                vec![
                    Entry {
                        key: "bin".into(),
                        name: "Recycle Bin".into(),
                        detail: format!("{} · {items} items", winnative::size(bytes)),
                        ..Default::default()
                    },
                    Entry {
                        key: "temp".into(),
                        name: "Temporary files".into(),
                        detail: winnative::size(winnative::temp_size()),
                        ..Default::default()
                    },
                    Entry {
                        key: "down".into(),
                        name: "Downloads".into(),
                        detail: winnative::size(winnative::downloads_size()),
                        ..Default::default()
                    },
                ]
            }),
            314 | 315 => job(winnative::installed),
            316 => job(winnative::login_items),
            317 => job(winnative::default_apps),
            121 | 318 => job(winnative::time_zones),
            _ => return None,
        })
    }

    fn read(page: usize, sel: String) -> Self {
        let sel = LAST_SEL.with(|m| {
            let mut m = m.borrow_mut();
            if sel.is_empty() {
                m.get(&page).cloned().unwrap_or_default()
            } else {
                m.insert(page, sel.clone());
                sel
            }
        });
        let radios = Arc::new(Mutex::new([None, None]));
        if matches!(page, 101 | 102 | 103) {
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
            list: Sys::list_for(page, &sel),
            list2: if page == 108 { Some(job(|| devices(crate::modules::osd::inputs()))) } else { None },
            act: None,
            later_read: None,
            displays: if matches!(page, 107 | 307) { winnative::displays() } else { Vec::new() },
            hw: if page == 122 { winnative::hardware() } else { Default::default() },
            helpers: if page == 118 {
                [winnative::running("Magnify.exe"), winnative::running("Narrator.exe"), winnative::running("osk.exe")]
            } else {
                [false; 3]
            },
            icons: HashMap::new(),
            icon_budget: (0, 0),
            born: Instant::now(),
            sel,
        }
    }
}

/// Sound devices as rows: on = the one in use, n = its volume (0–100).
fn devices(v: Vec<(String, String, bool, f32)>) -> Vec<Entry> {
    v.into_iter()
        .map(|(id, name, on, vol)| Entry {
            key: id,
            name,
            on: Some(on),
            n: (vol * 100.0).round() as i64,
            ..Default::default()
        })
        .collect()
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
        self.y += if self.y > self.top + 1.0 { 26.0 } else { 2.0 };
        ui.p.text(text, Rect::new(self.x + 10.0, self.y, self.w - 10.0, 18.0), &TextStyle::new(13.0, TEXT).semibold());
        self.y += 27.0;
    }
    /// A small grey line of explanation under a group.
    fn note(&mut self, ui: &mut Ui, text: &str) {
        let st = TextStyle::new(11.5, super::FAINT).wrap();
        let h = ui.p.measure_wrapped(text, &st, self.w - 20.0).max(16.0);
        ui.p.text(text, Rect::new(self.x + 10.0, self.y + 3.0, self.w - 20.0, h), &st);
        self.y += h + 8.0;
    }
}

fn hex(c: u32) -> Color {
    Color::hex(c)
}

/// Draws with a colour of its own in the light and in the dark window (this one's greys are not turned round).
fn own(light: Color, dark: Color, draw: impl FnOnce(Color)) {
    let flip = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    draw(if flip { light } else { dark });
    crate::gfx::set_grey_flip(flip);
}

/// The right-hand end of a row: a value in grey.
fn value(ui: &mut Ui, row: Rect, v: &str) {
    ui.p.text(
        v,
        Rect::new(row.x + row.w * 0.35, row.y, row.w * 0.65 - 10.0, row.h),
        &TextStyle::new(13.0, palette::TEXT_DIM).right(),
    );
}

fn info(ui: &mut Ui, row: Rect, text: &str, v: &str) {
    super::label(ui, row, text);
    value(ui, row, v);
}

/// A row with a switch; true when it is flipped.
fn sw(ui: &mut Ui, row: Rect, text: &str, on: bool) -> bool {
    super::label_in(ui, row, text, row.w - 80.0);
    let r = Rect::new(row.right() - 46.0, row.y, 36.0, row.h);
    let accent = ui.accent;
    switch(ui, r, on, accent)
}

fn percent(v: f32) -> String {
    format!("{:.0}%", v * 100.0)
}

/// A row with a slider (0..1); the new value when it is let go. `words` says a place on it in words: they follow the
/// knob while it is moved.
fn sl(ui: &mut Ui, row: Rect, text: &str, frac: f32, words: impl Fn(f32) -> String) -> Option<f32> {
    super::label(ui, row, text);
    let r = Rect::new(row.right() - 70.0 - 196.0, row.cy() - 12.0, 186.0, 24.0);
    ui.p.text(
        &words(slider_shown(ui, r, frac)),
        Rect::new(row.right() - 72.0, row.y, 62.0, row.h),
        &TextStyle::new(12.0, palette::TEXT_DIM).right(),
    );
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
        row_light(ui, row);
    }
    super::label(ui, row, text);
    let (cx, cy) = (row.right() - 18.0, row.cy());
    let c = super::FAINT;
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

/// The light on a row that can be clicked: faint under the pointer, stronger while it is pressed.
fn row_light(ui: &mut Ui, row: Rect) {
    let a = if ui.pressed(row) { 0.10 } else { 0.04 };
    ui.p.fill_rounded(row.inset_xy(2.0, 0.0), 8.0, Color::white(a));
}

/// Apple's push button (grey, a lighter top edge). True when clicked.
pub(super) fn button(ui: &mut Ui, r: Rect, text: &str) -> bool {
    button_of(ui, r, text, None, true, false)
}

/// The same with a small icon, or that can't be pressed now (`on` false: fainter, and it does not answer), or blue
/// (`main`: the one thing going on).
pub(super) fn button_of(
    ui: &mut Ui,
    r: Rect,
    text: &str,
    icon: Option<crate::gfx::Icon>,
    on: bool,
    main: bool,
) -> bool {
    let hov = on && ui.hovered(r);
    if hov {
        ui.hot = true;
    }
    let down = on && ui.pressed(r);
    let ink = if main {
        crate::gfx::flipped(Color::white(1.0))
    } else if on {
        TEXT
    } else {
        TEXT.with_a(0.36)
    };
    if main {
        ui.p.fill_rounded(r, 6.0, if down { crate::gfx::accent_held() } else { crate::gfx::accent() });
    } else {
        let a = match (on, down, hov) {
            // (p606: Apple's flat push button: at rest, held and off as its kit has them)
            (false, ..) => 0.045,
            (_, true, _) => 0.16,
            (_, _, true) => 0.11,
            _ => 0.08,
        };
        ui.p.fill_rounded(r, 6.0, Color::white(a));
    }
    let st = TextStyle::new(13.0, ink);
    match icon {
        Some(ic) => {
            let (tw, _) = ui.p.measure(text, &st);
            let x = r.cx() - (tw + 20.0) * 0.5;
            ui.p.icon(ic, Rect::new(x, r.cy() - 7.0, 14.0, 14.0), ink);
            ui.p.text(text, Rect::new(x + 20.0, r.y, (r.right() - x - 22.0).max(4.0), r.h), &st);
        }
        None => ui.p.text(text, r.inset_xy(4.0, 0.0), &st.center()),
    }
    if !on {
        return false;
    }
    crate::ui::stop(r, 7.0, StopKind::Press);
    ui.clicked(r)
}

/// A row with a push button at its end.
fn btn(ui: &mut Ui, row: Rect, text: &str, label: &str) -> bool {
    super::label(ui, row, text);
    let st = TextStyle::new(13.0, TEXT);
    let (tw, _) = ui.p.measure(label, &st);
    let r = Rect::new(row.right() - 10.0 - (tw + 24.0), row.y + 6.0, tw + 24.0, row.h - 12.0);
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
        self.side_show = true;
        self.act = None;
        self.slide_t0 = None;
        // (from a control that went with the old page, Tab goes on at the new one's first)
        self.kb = self.kb.map(|id| if id.0 == Part::Page { (Part::Page, 0, 0) } else { id });
        if self.recording {
            self.recording = false;
            crate::lowkeys::cancel_capture();
        }
        self.focus = Focus::None;
        ui.fx.keyboard_focus = Some(false);
        ui.fx.layout_changed = true;
        let sel = std::mem::take(&mut self.next_sel);
        self.sysf.clear();
        self.syspw.clear();
        self.sys_enter = false;
        self.sys = (page >= 100).then(|| Sys::read(page, sel));
        ROWS_LAST.with(|v| v.borrow_mut().clear());
    }

    /// The whole window: the sidebar, the header and the page.
    pub(super) fn mac_page(&mut self, ui: &mut Ui, r: Rect) {
        if self.hist.is_empty() {
            self.hist.push(self.tab);
            self.hpos = 0;
        }
        if self.tab >= 100 && self.sys.as_ref().is_none_or(|s| s.page != self.tab) {
            self.sys = Some(Sys::read(self.tab, String::new()));
        }
        self.stops.clear();
        let side = Rect::new(r.x, r.y, SIDE_W.min(r.w * 0.34), r.h);
        self.sidebar(ui, side);

        // --- the header: back, forward and the page's name ---
        let main = Rect::new(side.right() + 12.0, r.y, (r.right() - side.right() - 12.0).max(80.0), r.h);
        // (p631: Apple's: a capsule of 74 by 36 with a hairline, a short line between the two arrows)
        let hb = Rect::new(main.x + 8.0, main.y + (HEAD_H - 36.0) * 0.5, 74.0, 36.0);
        own(Color::black(0.028), Color::white(0.09), |c| ui.p.fill_rounded(hb, 18.0, c));
        own(Color::black(0.13), Color::black(0.45), |c| ui.p.stroke_rounded(hb.inset(0.5), 17.5, 1.0, c));
        ui.p.fill_rect(Rect::new(hb.cx() - 0.5, hb.cy() - 10.0, 1.0, 20.0), Color::white(0.20));
        let mut step = 0;
        for (k, dir) in [(0usize, -1i32), (1, 1)] {
            let b = Rect::new(hb.x + k as f32 * 37.0, hb.y, 37.0, hb.h);
            let can = if dir < 0 { self.hpos > 0 } else { self.hpos + 1 < self.hist.len() };
            if can && ui.hovered(b) {
                ui.hot = true;
                let a = if ui.pressed(b) { 0.16 } else { 0.08 };
                ui.p.fill_rounded(b.inset(2.0), 16.0, Color::white(a));
            }
            let c = if can { TEXT } else { Color::white(0.26) };
            let (x, y) = (b.cx() + if dir < 0 { 3.3 } else { -3.3 }, b.cy());
            let d = if dir < 0 { -6.6 } else { 6.6 };
            ui.p.line(x, y - 6.5, x + d, y, 1.8, c);
            ui.p.line(x + d, y, x, y + 6.5, 1.8, c);
            if can {
                crate::ui::stop(b.inset(1.0), 17.0, StopKind::Press);
                if ui.clicked(b) {
                    step = dir;
                }
            }
        }
        if step != 0 {
            self.step(ui, step);
        }
        let title = match self.sys.as_ref().and_then(|s| sub_name(self.tab, &s.sel)) {
            Some(t) => t,
            None => name_of(self.tab).to_string(),
        };
        let st = TextStyle::new(15.0, TEXT).semibold();
        let tr = Rect::new(hb.right() + 14.0, main.y, main.right() - hb.right() - 22.0, HEAD_H);
        // p629: another page: its name takes the place of the last one's, and it comes up softly (it was simply another picture)
        let (was, new) = crate::motion::words(crate::motion::Who::Notch, ("settings-page", 0), &title);
        ui.fx.animate |= was.is_some();
        ui.p.text_to(was.as_deref(), &title, new, tr, &st);
        let tw = ui.p.measure(&title, &st).0.min(tr.w);
        let told = self.status.as_ref().map(|s| s.1);
        self.message(ui, Rect::new(tr.x + tw + 20.0, tr.y, (tr.w - tw - 20.0).max(0.0), HEAD_H));
        for st in crate::ui::stops_take(true) {
            self.keep_stop(ui, Part::Head, st, main.x, main.y);
        }
        super::TITLE.with(|t| {
            if *t.borrow() != title {
                *t.borrow_mut() = title;
            }
        });

        // --- the page ---
        let pw = main.w.min(PAGE_MAX + 40.0) - 40.0;
        let page = Rect::new(main.x + (main.w - pw) * 0.5, main.y + HEAD_H + 8.0, pw, main.h - HEAD_H - 8.0);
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
        (self.view_h, self.content_h) = (page.h, content_h);
        self.scroll_bar(ui, false, page.inset_xy(-20.0, 0.0), shown, content_h + 12.0);
        ui.p.push_scroll_clip(page.inset_xy(-20.0, 0.0), shown, content_h + 12.0 - page.h - shown);
        ui.interactive = was_live && ui.input.mouse.is_some_and(|(x, y)| page.inset_xy(-20.0, 0.0).contains(x, y));
        let body = Rect::new(page.x, page.y - shown + 2.0, page.w, content_h.max(page.h));
        ORIGIN.with(|o| o.set((body.x, body.y)));
        VIEW.with(|v| v.set((page.y, page.bottom())));
        let whole_a = ui.p.alpha;
        if was.is_some() {
            ui.p.alpha = whole_a * (0.2 + 0.8 * (new / 0.7).min(1.0));
        }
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
        ui.p.alpha = whole_a;
        // the controls, in reading order, and the ring round the one the keyboard is on
        let first = self.stops.len();
        for st in crate::ui::stops_take(true) {
            self.keep_stop(ui, Part::Page, st, body.x, body.y);
        }
        let v = &mut self.stops[first..];
        v.sort_by_key(|(id, _)| id.2);
        let mut i = 0;
        while i < v.len() {
            let n = v[i..].iter().take_while(|(id, _)| id.2 - v[i].0 .2 < 9).count().max(1);
            v[i..i + n].sort_by_key(|(id, _)| id.1);
            i += n;
        }
        ui.p.pop_clip();
        ui.interactive = was_live;
        // (the rows moved or changed: draw once more, so their boxes sit under them)
        let changed = ROWS_NOW.with(|n| ROWS_LAST.with(|l| *n.borrow() != *l.borrow()));
        if changed {
            ROWS_NOW.with(|n| ROWS_LAST.with(|l| *l.borrow_mut() = n.borrow().clone()));
            ui.animate();
        }
        // (the page had something to say after the header was drawn)
        if self.status.as_ref().map(|s| s.1) != told {
            ui.animate();
        }
    }

    /// Remember a control for the keyboard (its place is under the top of its part), and draw its ring if it is the
    /// one the keyboard is on.
    fn keep_stop(&mut self, ui: &mut Ui, part: Part, s: Stop, ox: f32, oy: f32) {
        let id = (part, (s.r.x - ox).round() as i32, (s.r.cy() - oy).round() as i32);
        // (a box being typed in has its own ring)
        if self.kb_show && self.kb == Some(id) && s.kind != StopKind::Text {
            ui.p.stroke_rounded(s.ring.inset(-2.5), s.radius + 2.5, 2.5, super::ring());
        }
        self.stops.push((id, s));
    }

    /// What was just done, or what went wrong, at the end of the header: always in sight, beside what it is about. It
    /// goes away by itself (an error stays longer), and Undo is with it when the change can be put back.
    fn message(&mut self, ui: &mut Ui, r: Rect) {
        let Some((text, at, good)) = self.status.clone() else { return };
        let life = if self.undo.is_some() {
            10.0
        } else if good {
            4.0
        } else {
            9.0
        };
        let left = life - at.elapsed().as_secs_f32();
        if left <= 0.0 {
            self.status = None;
            self.undo = None;
            return;
        }
        const FADE: f32 = 0.25;
        let still = crate::ui::still();
        let a = if still { 1.0 } else { (left / FADE).min(at.elapsed().as_secs_f32() / 0.15).min(1.0) };
        if a < 1.0 {
            ui.animate();
        } else {
            let wait = if still { left } else { left - FADE };
            crate::ui::wake_in((wait * 1000.0) as u32 + 5);
        }
        let mut right = r.right();
        let undo = self.undo.is_some() && right - r.x > 120.0;
        if undo {
            let b = Rect::new(right - 60.0, r.cy() - 12.0, 60.0, 24.0);
            if button(ui, b, "Undo") {
                self.undo_now(ui);
                return;
            }
            right = b.x - 10.0;
        }
        let st = TextStyle::new(12.0, TEXT.with_a(a));
        let room = right - r.x - 22.0;
        if room < 40.0 {
            return;
        }
        // (a long one takes a second line)
        let tw = ui.p.measure(&text, &st).0;
        let w = (tw + 1.0).min(room);
        let st = if tw > room { st.wrap() } else { st };
        ui.p.text(&text, Rect::new(right - w, r.y, w, r.h), &st);
        // a tick or an exclamation mark: not told by its colour alone
        let (cx, cy) = (right - w - 13.0, r.cy());
        let flip = crate::gfx::grey_flip();
        crate::gfx::set_grey_flip(false);
        let c = Color::white(a);
        ui.p.fill_circle(cx, cy, 7.0, hex(if good { 0x248A3D } else { 0xC93400 }).with_a(a));
        if good {
            ui.p.line(cx - 3.0, cy + 0.2, cx - 0.9, cy + 2.4, 1.6, c);
            ui.p.line(cx - 0.9, cy + 2.4, cx + 3.2, cy - 2.6, 1.6, c);
        } else {
            ui.p.line(cx, cy - 3.6, cx, cy + 0.8, 1.7, c);
            ui.p.fill_circle(cx, cy + 3.3, 1.0, c);
        }
        crate::gfx::set_grey_flip(flip);
    }

    /// The thin bar at the end of a list that is longer than its place: it shows while the pointer is over the list
    /// or it scrolls, and can be dragged; a click over or under it goes one view further.
    fn scroll_bar(&mut self, ui: &mut Ui, side: bool, area: Rect, shown: f32, content: f32) {
        let max = content - area.h;
        if ui.input.down.is_none() {
            self.bar_drag = None;
        }
        if max <= 0.5 {
            return;
        }
        let tag = if side { "settings-side" } else { "settings-scroll" };
        let h = (area.h * area.h / content).max(32.0);
        let room = area.h - 8.0 - h;
        let y = area.y + 4.0 + room * (shown / max).clamp(0.0, 1.0);
        let col = Rect::new(area.right() - 11.0, area.y, 11.0, area.h);
        let to = if side { &mut self.side_scroll } else { &mut self.scroll };
        let (press, mouse) = (ui.input.down, ui.input.mouse);
        if let (Some((px, py)), None, true) = (press, self.bar_drag, ui.interactive) {
            if col.contains(px, py) && py >= y && py <= y + h {
                self.bar_drag = Some((side, py - y));
            }
        }
        let held = self.bar_drag.filter(|d| d.0 == side);
        if let (Some((_, grab)), Some((_, my))) = (held, mouse) {
            *to = ((my - grab - area.y - 4.0) / room.max(1.0) * max).clamp(0.0, max);
            let v = *to;
            ui.scroll_set(gkey(tag, 0), v);
            ui.animate();
        } else if let Some(((_, py), (ux, uy))) = ui.input.click {
            // (not for the end of a drag)
            if col.contains(ux, uy) && (uy < y || uy > y + h) && (uy - py).abs() < 4.0 {
                *to += if uy < y { -area.h * 0.9 } else { area.h * 0.9 };
                ui.animate();
            }
        }
        let moving = (*to - shown).abs() > 0.5;
        // (p635: not for the pointer being anywhere over the list: only at the bar, or while the list moves, as the launcher's)
        let on_bar = ui.interactive
            && mouse.is_some_and(|(x, y)| {
                col.contains(x, y) || x > col.x - 6.0 && x < col.right() && col.contains(col.cx(), y)
            });
        let want = if held.is_some() {
            0.6
        } else if on_bar {
            0.5
        } else if moving {
            0.32
        } else {
            0.0
        };
        let a = ui.glide(gkey(tag, 7), want);
        if a > 0.01 {
            // (p635: under the pointer it is as wide as its groove, a breath of white on what is there)
            let near = ui.glide(gkey(tag, 8), if on_bar || held.is_some() { 1.0 } else { 0.0 });
            let w = 5.0 + 3.0 * near;
            ui.p.fill_rounded(
                Rect::new(col.right() - 9.5, area.y + 4.0, 8.0, area.h - 8.0),
                4.0,
                Color::white(0.10 * near),
            );
            ui.p.fill_rounded(Rect::new(col.right() - 1.5 - w - 1.5 * (1.0 - near), y, w, h), w * 0.5, Color::white(a));
        }
    }

    /// The sidebar: a frosted panel with the search field, the account and every page.
    fn sidebar(&mut self, ui: &mut Ui, side: Rect) {
        // (p631: darker than the page, in light and in dark mode, and with no line round it, as macOS 27's)
        own(Color::black(0.07), Color::black(0.30), |c| ui.p.fill_rounded(side, 14.0, c));

        // the search field
        // (p631: Apple's: a capsule of 28, a touch lighter than what it lies on, with a hairline)
        let f = Rect::new(side.x + 10.0, side.y + 10.0, side.w - 20.0, 28.0);
        own(Color::white(0.28), Color::white(0.19), |c| ui.p.fill_rounded(f, 14.0, c));
        own(Color::black(0.10), Color::white(0.05), |c| ui.p.stroke_rounded(f.inset(0.5), 13.5, 1.0, c));
        let focused = self.focus == Focus::Find && super::ACTIVE.with(|a| a.get());
        if focused {
            ui.p.stroke_rounded(f.inset(-1.5), 15.5, 3.0, super::ring());
        }
        let (mx, my) = (f.x + 16.0, f.cy() - 1.0);
        ui.p.stroke_circle(mx, my, 4.6, 1.5, palette::TEXT_DIM);
        ui.p.line(mx + 3.4, my + 3.4, mx + 6.6, my + 6.6, 1.6, palette::TEXT_DIM);
        let clear = Rect::new(f.right() - 27.0, f.y + 3.0, 24.0, f.h - 6.0);
        let has = !self.find.is_empty();
        let tr = Rect::new(f.x + 28.0, f.y, f.w - if has { 58.0 } else { 36.0 }, f.h);
        let into = self.find.draw_bare(ui, tr, "Search", focused, 13.0) || ui.clicked(f);
        if has && self.clear_cross(ui, clear) {
            self.find.clear();
            self.focus = Focus::Find;
        } else if into {
            self.focus = Focus::Find;
            ui.fx.keyboard_focus = Some(true);
        }
        if let Some(s) = crate::ui::stops_take(true).first().copied() {
            self.stops.push(((Part::Search, 0, 0), s));
        }
        let q = self.find.text().trim().to_lowercase();

        // the list (it scrolls when there is more than the window shows)
        let list = Rect::new(side.x, f.bottom() + 8.0, side.w, side.bottom() - f.bottom() - 12.0);
        let mut rows: Vec<Option<(usize, &'static str, G, u32)>> = Vec::new();
        let mut heads: Vec<(usize, &'static str)> = Vec::new();
        let hit = |i: &Item| found(&q, i.1, i.4);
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
        // (while searching, the pages inside pages too, each with its own page's symbol)
        let inner: Vec<_> = INNER.iter().filter(|i| !q.is_empty() && found(&q, i.1, i.2)).collect();
        if !inner.is_empty() {
            heads.push((rows.len(), "More"));
            rows.push(None);
            for i in inner {
                if let Some(up) = WINDOWS.iter().find(|w| w.0 == parent(i.0)) {
                    rows.push(Some((i.0, i.1, up.2, up.3)));
                }
            }
        }
        self.side_pages = rows.iter().flatten().map(|v| v.0).collect();
        // (the account's row is taller)
        let hgt = |r: &Option<(usize, &str, G, u32)>| match r {
            Some((200, ..)) => 52.0,
            Some(_) => ITEM_H,
            None => 28.0,
        };
        let total: f32 = rows.iter().map(hgt).sum::<f32>() + 8.0;
        let tab = self.tab;
        let is_open = |page: usize| if q.is_empty() { page == parent(tab) } else { page == tab };
        if std::mem::take(&mut self.side_show) {
            // the page that was opened some other way (an arrow key, back, a link) comes into view in the list
            let mut y = 0.0;
            for r in &rows {
                let h = hgt(r);
                if r.as_ref().is_some_and(|v| is_open(v.0)) {
                    if y - 30.0 < self.side_scroll {
                        self.side_scroll = y - 30.0;
                    } else if y + h + 8.0 > self.side_scroll + list.h {
                        self.side_scroll = y + h + 8.0 - list.h;
                    }
                }
                y += h;
            }
        }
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
        self.scroll_bar(ui, true, list, shown, total);
        if rows.is_empty() {
            let r = Rect::new(side.x + 16.0, list.y + 24.0, side.w - 32.0, 20.0);
            ui.p.text("No Results", r, &TextStyle::new(13.0, TEXT).semibold().center());
            let r = Rect::new(r.x, r.bottom() + 2.0, r.w, 32.0);
            let st = TextStyle::new(11.5, super::FAINT).wrap().center();
            ui.p.text("Check the spelling, or try another word.", r, &st);
        }
        ui.p.push_scroll_clip(list, shown, total - list.h - shown);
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
                        &TextStyle::new(11.0, super::FAINT).semibold(),
                    );
                }
                Some((page, name, g, col)) => {
                    let it = Rect::new(side.x + 10.0, y, side.w - 20.0, h);
                    let open = is_open(*page);
                    // (blue in the window in front, grey behind other windows)
                    let on = open && super::ACTIVE.with(|a| a.get());
                    if on {
                        ui.p.fill_rounded(it, 8.75, crate::gfx::accent());
                    } else if open {
                        ui.p.fill_rounded(it, 8.75, Color::white(0.14));
                    } else if ui.hovered(it) {
                        ui.hot = true;
                        let a = if ui.pressed(it) { 0.12 } else { 0.06 };
                        ui.p.fill_rounded(it, 8.75, Color::white(a));
                    }
                    if open && self.kb_show && matches!(self.kb, Some((Part::List, ..))) {
                        let flip = crate::gfx::grey_flip();
                        crate::gfx::set_grey_flip(flip && !on);
                        ui.p.stroke_rounded(it.inset(1.5), 6.5, 2.0, Color::white(0.85));
                        crate::gfx::set_grey_flip(flip);
                    }
                    if *page == 200 {
                        self.account_row(ui, it, on);
                    } else {
                        let ic = Rect::new(it.x + 9.0, it.cy() - 10.0, 20.0, 20.0);
                        symbol(ui, ic, *g, hex(*col));
                        let st = TextStyle::new(13.0, TEXT);
                        let tr = Rect::new(ic.right() + 7.5, it.y, it.right() - ic.right() - 12.0, it.h);
                        if on {
                            // (white on the blue in light mode too)
                            let flip = crate::gfx::grey_flip();
                            crate::gfx::set_grey_flip(false);
                            ui.p.text(name, tr, &st.semibold().color(Color::white(1.0)));
                            crate::gfx::set_grey_flip(flip);
                        } else {
                            ui.p.text(name, tr, &st);
                        }
                    }
                    if ui.clicked(it) {
                        self.go(ui, *page, true);
                        self.side_show = false;
                    }
                }
            }
            y += h;
        }
        ui.interactive = live;
        ui.p.pop_clip();
        self.find_first = first;
        // (the list is one place for Tab; the arrows move in it)
        crate::ui::stops_take(true);
        if !rows.is_empty() {
            let s = Stop { r: list, ring: list, radius: 8.0, kind: StopKind::Press };
            self.stops.push(((Part::List, 0, 0), s));
        }
    }

    /// The small round cross that empties the search field. True when clicked.
    fn clear_cross(&mut self, ui: &mut Ui, r: Rect) -> bool {
        let hov = ui.hovered(r);
        let (x, y) = (r.cx(), r.cy());
        ui.p.fill_circle(x, y, 7.0, Color::white(if hov { 0.62 } else { 0.45 }));
        let c = crate::gfx::flipped(Color::hex(0x2A2A2A));
        let flip = crate::gfx::grey_flip();
        crate::gfx::set_grey_flip(false);
        ui.p.line(x - 2.5, y - 2.5, x + 2.5, y + 2.5, 1.5, c);
        ui.p.line(x + 2.5, y - 2.5, x - 2.5, y + 2.5, 1.5, c);
        crate::gfx::set_grey_flip(flip);
        ui.hot |= hov;
        ui.clicked(r)
    }

    /// The account at the top of the sidebar: the Windows user, with a round picture of their first letter.
    fn account_row(&mut self, ui: &mut Ui, it: Rect, on: bool) {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "User".into());
        let (cx, cy, rad) = (it.x + 25.0, it.cy(), 18.5);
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
            (Color::white(1.0), Color::white(0.9))
        } else if flip {
            (Color::black(0.88), Color::black(0.6))
        } else {
            (Color::white(1.0), Color::white(0.55))
        };
        let tx = it.x + 52.5;
        ui.p.text(&user, Rect::new(tx, it.y + 7.0, it.right() - tx - 6.0, 20.0), &TextStyle::new(13.0, a).semibold());
        ui.p.text("Windows account", Rect::new(tx, it.y + 25.0, it.right() - tx - 6.0, 18.0), &TextStyle::new(11.0, b));
        crate::gfx::set_grey_flip(flip);
    }

    /// Enter in the search field: open the first page found.
    pub(super) fn find_enter(&mut self) -> Option<usize> {
        self.find_first
    }
}

/// p591: a row that waits for something read on a thread (it asks to be drawn again until it comes).
fn waiting(ui: &mut Ui, l: &mut Lay, text: &str) {
    let row = l.row();
    super::label(ui, row, text);
    let t = WAIT_T0.with(|t0| ui.now.duration_since(*t0)).as_secs_f32();
    for k in 0..3 {
        // (steady while Windows' animations are off)
        let wave = if crate::ui::still() { 0.5 } else { ((t * 3.0 - k as f32 * 0.5).sin() + 1.0) * 0.5 };
        let a = 0.25 + 0.5 * wave;
        ui.p.fill_circle(row.right() - 40.0 + k as f32 * 9.0, row.cy(), 2.4, palette::TEXT_DIM.with_a(a));
    }
    ui.animate_slow();
}

thread_local! {
    static WAIT_T0: Instant = Instant::now();
    /// The part of the page that shows (long lists skip drawing the rows outside it).
    static VIEW: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((0.0, f32::MAX)) };
}

/// Is this row where it can be seen?
fn seen(row: Rect) -> bool {
    let (top, bottom) = VIEW.with(|v| v.get());
    row.bottom() >= top - 40.0 && row.y <= bottom + 40.0
}

/// A blue tick at the end of a row (the one chosen).
fn tick(ui: &mut Ui, row: Rect) {
    let (x, y) = (row.right() - 24.0, row.cy());
    let c = crate::gfx::accent();
    ui.p.line(x - 5.0, y, x - 1.5, y + 3.8, 2.0, c);
    ui.p.line(x - 1.5, y + 3.8, x + 5.5, y - 4.5, 2.0, c);
}

/// A row that can be clicked (no chevron): true when clicked.
fn pick(ui: &mut Ui, row: Rect, text: &str, detail: &str, chosen: bool) -> bool {
    if ui.hovered(row) {
        ui.hot = true;
        row_light(ui, row);
    }
    super::label(ui, row, text);
    if !detail.is_empty() {
        ui.p.text(
            detail,
            Rect::new(row.x + row.w * 0.45, row.y, row.w * 0.55 - 44.0, row.h),
            &TextStyle::new(12.5, palette::TEXT_DIM).right(),
        );
    }
    if chosen {
        tick(ui, row);
    }
    ui.clicked(row)
}

/// A row with two or more push buttons at its end; which was clicked.
fn btns(ui: &mut Ui, row: Rect, text: &str, labels: &[&str]) -> Option<usize> {
    super::label(ui, row, text);
    let st = TextStyle::new(13.0, TEXT);
    let mut x = row.right() - 10.0;
    let mut hit = None;
    for (i, lb) in labels.iter().enumerate().rev() {
        let (tw, _) = ui.p.measure(lb, &st);
        let w = tw + 24.0;
        let r = Rect::new(x - w, row.y + 6.0, w, row.h - 12.0);
        if button(ui, r, lb) {
            hit = Some(i);
        }
        x -= w + 8.0;
    }
    hit
}

/// A row with an icon (an app's, from its file) at its start.
fn icon_row(ui: &mut Ui, row: Rect, s: &mut Sys, path: &str, name: &str, detail: &str) -> Rect {
    let ic = Rect::new(row.x + 10.0, row.cy() - 11.0, 22.0, 22.0);
    let img = s.icon(path, name);
    if img.is_none() && !path.is_empty() && !s.icons.contains_key(&format!("{path}|{name}")) {
        // (not loaded yet: a few are loaded each drawing)
        ui.animate();
    }
    match img {
        Some(img) => ui.p.image(&img, ic, 5.0, 1.0),
        None => {
            ui.p.fill_rounded(ic, 5.0, Color::white(0.12));
        }
    }
    let tx = ic.right() + 10.0;
    let st = TextStyle::new(13.0, TEXT);
    if detail.is_empty() {
        ui.p.text(name, Rect::new(tx, row.y, row.w * 0.6, row.h), &st);
    } else {
        ui.p.text(name, Rect::new(tx, row.y + 1.0, row.w * 0.6, row.h * 0.6), &st);
        ui.p.text(
            detail,
            Rect::new(tx, row.y + row.h * 0.52, row.w * 0.6, row.h * 0.45),
            &TextStyle::new(10.5, super::FAINT),
        );
    }
    group_row(row);
    ic
}

/// Ask a question (Yes or No) without stopping the window: on a thread of its own (in the app's macOS-style alert).
pub(super) fn confirm(title: &str, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_TOPMOST, MB_YESNO,
    };
    let (t, m) = (HSTRING::from(title), HSTRING::from(text));
    // (each of these takes something away: Enter pressed without reading says No)
    unsafe { MessageBoxW(None, &m, &t, MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST) == IDYES }
}

/// Change a list that was read (so a switch shows its new state at once).
fn edit(j: &Option<Job<Vec<Entry>>>, key: &str, f: impl FnOnce(&mut Entry)) {
    if let Some(j) = j {
        if let Ok(mut g) = j.lock() {
            if let Some(e) = g.as_mut().and_then(|v| v.iter_mut().find(|e| e.key == key)) {
                f(e);
            }
        }
    }
}

fn got(j: &Option<Job<Vec<Entry>>>) -> Option<Vec<Entry>> {
    j.as_ref().and_then(ready)
}

/// The privacy pages: (capability, its name).
const CAPS: [(&str, &str); 4] = [
    ("location", "Location"),
    ("webcam", "Camera"),
    ("microphone", "Microphone"),
    ("graphicsCaptureProgrammatic", "Screenshots"),
];

/// The page a page belongs to (its sidebar item).
pub(super) fn parent(page: usize) -> usize {
    match page {
        301 => 101,
        302 => 102,
        303..=305 => 103,
        306 => 105,
        307 => 107,
        308 => 108,
        309 => 111,
        310 => 112,
        311 => 114,
        312 => 117,
        313 => 119,
        314..=317 => 120,
        318 => 121,
        319 => 113,
        320 => 115,
        p => p,
    }
}

fn sub_name(page: usize, sel: &str) -> Option<String> {
    Some(
        match page {
            301 => "Known Networks",
            302 => "Printers & Scanners",
            303 => return Some(sel.to_string()),
            304 => "VPN",
            305 => "Proxy",
            306 => "Fonts",
            307 => "Resolution",
            308 => "Volume Mixer",
            309 => "Screen Saver",
            310 => return CAPS.iter().find(|c| c.0 == sel).map(|c| c.1.to_string()),
            311 => "Update History",
            312 => "Gestures",
            313 => "Clean Up",
            314 => "Installed Apps",
            315 => return Some(sel.to_string()),
            316 => "Login Items",
            317 => "Default Apps",
            318 => "Time Zone",
            319 => "Other Users",
            320 => "Languages",
            _ => return None,
        }
        .to_string(),
    )
}

thread_local! {
    /// A display change waiting to be kept (it goes back by itself after 15 seconds otherwise).
    static REVERT: RefCell<Option<(Arc<AtomicBool>, Instant, String, u32, u32, u32)>> = const { RefCell::new(None) };
}

impl Settings {
    /// Open a page about one thing (a network, an app, a display).
    fn go_sel(&mut self, ui: &mut Ui, page: usize, sel: &str) {
        self.next_sel = sel.to_string();
        self.go(ui, page, true);
    }

    /// Run something slow on a thread; its word is shown when it is done, and the page is read again.
    fn act(s: &mut Sys, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        if s.act.is_some() {
            // (one at a time: a second click does not ask or start it twice)
            return;
        }
        s.act = Some(job(f));
    }

    /// A text box row: its label, the box and a button. True when the button is pressed (or Enter).
    fn field_row(&mut self, ui: &mut Ui, row: Rect, text: &str, hint: &str, pw: bool, label: &str) -> bool {
        super::label(ui, row, text);
        let st = TextStyle::new(13.0, TEXT);
        let (tw, _) = ui.p.measure(label, &st);
        let b = Rect::new(row.right() - 10.0 - (tw + 24.0), row.y + 6.0, tw + 24.0, row.h - 12.0);
        let f = Rect::new(row.x + row.w * 0.36, row.y + 6.0, b.x - 10.0 - (row.x + row.w * 0.36), row.h - 12.0);
        let focus = if pw { Focus::SysPw } else { Focus::SysText };
        let on = self.focus == focus;
        let clicked = super::field_box(ui, if pw { &mut self.syspw } else { &mut self.sysf }, f, hint, on);
        if clicked {
            self.focus = focus;
            ui.fx.keyboard_focus = Some(true);
        }
        let pressed = button(ui, b, label);
        let enter = std::mem::take(&mut self.sys_enter);
        pressed || enter
    }

    /// One of Windows' pages; returns how tall it came out.
    fn sys_page(&mut self, ui: &mut Ui, body: Rect) -> f32 {
        let mut l = Lay::new(body);
        let Some(mut s) = self.sys.take() else { return 0.0 };
        let mut reread = false;
        // a slow change finished: say how it went, and read the page again
        if let Some(a) = &s.act {
            match ready(a) {
                Some(r) => {
                    match r {
                        Ok(m) if !m.is_empty() => self.say(&m, true),
                        Err(m) if !m.is_empty() => self.say(&m, false),
                        _ => {}
                    }
                    s.act = None;
                    reread = true;
                }
                None => ui.animate_slow(),
            }
        }
        let owner = HWND(self.hwnd.0 as _);
        match self.tab {
            200 => {
                let user = std::env::var("USERNAME").unwrap_or_default();
                l.head(ui, "Account");
                info(ui, l.row(), "Name", &user);
                info(ui, l.row(), "Account type", if winnative::is_admin() { "Administrator" } else { "Standard" });
                if let Some(a) = &s.about {
                    info(ui, l.row(), "This PC", &a.name);
                }
                match btns(ui, l.row(), "This session", &["Lock", "Sign Out…"]) {
                    Some(0) => winnative::lock(),
                    Some(_) => Self::act(&mut s, || {
                        if confirm("Sign out?", "Apps that are open will close. Save your work first.") {
                            winnative::sign_out();
                        }
                        Ok(String::new())
                    }),
                    None => {}
                }
                l.note(ui, "Windows keeps your password, PIN and Windows Hello behind its own secure screens.");
            }
            101 => {
                let state = s.radios.lock().ok().and_then(|g| g[0]);
                l.head(ui, "Wi-Fi");
                self.radio_row(ui, &mut l, &mut s, 0, "Wi-Fi", state);
                if state == Some(true) {
                    match got(&s.list) {
                        None => waiting(ui, &mut l, "Looking for networks"),
                        Some(v) => {
                            if let Some(e) = v.iter().find(|e| e.key == "!err") {
                                info(ui, l.row(), "Networks", &e.name);
                            }
                            let nets: Vec<Entry> = v.into_iter().filter(|e| e.key != "!err").collect();
                            if let Some(cur) = nets.iter().find(|e| e.on == Some(true)).cloned() {
                                l.head(ui, "Connected");
                                let row = l.row();
                                wifi_bars(ui, row, cur.n);
                                ui.p.text(
                                    &cur.name,
                                    Rect::new(row.x + 40.0, row.y, row.w * 0.5, row.h),
                                    &TextStyle::new(13.0, TEXT),
                                );
                                group_row(row);
                                let b = Rect::new(row.right() - 110.0, row.y + 6.0, 100.0, row.h - 12.0);
                                if button(ui, b, "Disconnect") {
                                    Self::act(&mut s, || {
                                        if winnative::wifi_disconnect() {
                                            Ok("Disconnected".into())
                                        } else {
                                            Err("Windows didn't let go of the network".into())
                                        }
                                    });
                                }
                            }
                            l.head(ui, "Other Networks");
                            let others: Vec<&Entry> = nets.iter().filter(|e| e.on != Some(true)).collect();
                            if others.is_empty() {
                                info(ui, l.row(), "No networks found", "");
                            }
                            for e in others {
                                let row = l.row();
                                if ui.hovered(row) {
                                    ui.hot = true;
                                    row_light(ui, row);
                                }
                                wifi_bars(ui, row, e.n);
                                ui.p.text(
                                    &e.name,
                                    Rect::new(row.x + 40.0, row.y, row.w * 0.6, row.h),
                                    &TextStyle::new(13.0, TEXT),
                                );
                                group_row(row);
                                if !e.path.is_empty() {
                                    lock_glyph(ui, row.right() - 22.0, row.cy());
                                }
                                if ui.clicked(row) {
                                    if e.path.is_empty() {
                                        let ssid = e.key.clone();
                                        Self::act(&mut s, move || winnative::wifi_join(&ssid, None));
                                    } else {
                                        s.sel = e.key.clone();
                                        self.syspw.clear();
                                        self.focus = Focus::SysPw;
                                        ui.fx.keyboard_focus = Some(true);
                                    }
                                }
                                if s.sel == e.key {
                                    let r2 = l.row();
                                    if self.field_row(ui, r2, "Password", "Password", true, "Join") {
                                        let (ssid, pw) = (e.key.clone(), self.syspw.text());
                                        self.syspw.clear();
                                        s.sel.clear();
                                        self.focus = Focus::None;
                                        ui.fx.keyboard_focus = Some(false);
                                        Self::act(&mut s, move || winnative::wifi_join(&ssid, Some(&pw)));
                                    }
                                }
                            }
                            if btn(ui, l.row(), "Networks in reach", "Look Again") {
                                reread = true;
                            }
                        }
                    }
                    if s.act.is_some() {
                        waiting(ui, &mut l, "Working on it");
                    }
                }
                l.head(ui, "More");
                if link(ui, l.row(), "Known Networks", "") {
                    self.sys = Some(s);
                    self.go(ui, 301, true);
                    return l.y - l.top;
                }
                l.note(
                    ui,
                    "No networks? Windows may need Location on for desktop apps (Privacy & Security › Location).",
                );
            }
            301 => {
                l.head(ui, "Known Networks");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => info(ui, l.row(), "Windows remembers no networks", ""),
                    Some(v) => {
                        for e in v {
                            if btn(ui, l.row(), &e.name, "Forget…") {
                                let n = e.key.clone();
                                Self::act(&mut s, move || {
                                    if !confirm(
                                        "Forget this network?",
                                        &format!("Windows will forget \"{n}\" and its password."),
                                    ) {
                                        return Ok(String::new());
                                    }
                                    if winnative::wifi_forget(&n) {
                                        Ok("Forgotten".into())
                                    } else {
                                        Err("Windows didn't forget it".into())
                                    }
                                });
                            }
                        }
                    }
                }
            }
            102 => {
                let state = s.radios.lock().ok().and_then(|g| g[1]);
                l.head(ui, "Bluetooth");
                self.radio_row(ui, &mut l, &mut s, 1, "Bluetooth", state);
                if state == Some(true) {
                    match got(&s.list) {
                        None => waiting(ui, &mut l, "Looking for devices"),
                        Some(v) => {
                            if let Some(e) = v.iter().find(|e| e.key == "!err") {
                                info(ui, l.row(), "Devices", &e.name);
                            }
                            l.head(ui, "My Devices");
                            let mine: Vec<&Entry> = v.iter().filter(|e| e.n == 1).collect();
                            if mine.is_empty() {
                                info(ui, l.row(), "No devices paired yet", "");
                            }
                            for e in mine {
                                let connected = e.on == Some(true);
                                let row = l.row();
                                let first = if connected { "Disconnect" } else { "Connect" };
                                let pressed = btns(ui, row, &e.name, &[first, "Remove…"]);
                                ui.p.text(
                                    if connected { "Connected" } else { "Not Connected" },
                                    Rect::new(row.x + row.w * 0.3, row.y, row.w * 0.3, row.h),
                                    &TextStyle::new(12.0, palette::TEXT_DIM),
                                );
                                if let Some(i) = pressed {
                                    let (id, name) = (e.key.clone(), e.name.clone());
                                    Self::act(&mut s, move || {
                                        let what = match i {
                                            0 if connected => 2,
                                            0 => 1,
                                            _ => {
                                                if !confirm(
                                                    "Remove this device?",
                                                    &format!("\"{name}\" will need pairing again to be used."),
                                                ) {
                                                    return Ok(String::new());
                                                }
                                                3
                                            }
                                        };
                                        let (ok, text) = crate::modules::bluetooth::settings_act(what, &id);
                                        if ok {
                                            Ok(text)
                                        } else {
                                            Err(text)
                                        }
                                    });
                                }
                            }
                            l.head(ui, "Nearby Devices");
                            let near: Vec<&Entry> = v.iter().filter(|e| e.n == 0 && e.key != "!err").collect();
                            if near.is_empty() {
                                info(ui, l.row(), "None in reach (put a device in pairing mode)", "");
                            }
                            for e in near {
                                if btn(ui, l.row(), &e.name, "Connect") {
                                    let id = e.key.clone();
                                    Self::act(&mut s, move || {
                                        let (ok, text) = crate::modules::bluetooth::settings_act(0, &id);
                                        if ok {
                                            Ok(text)
                                        } else {
                                            Err(text)
                                        }
                                    });
                                }
                            }
                            if btn(ui, l.row(), "Devices in reach", "Look Again") {
                                reread = true;
                            }
                        }
                    }
                    if s.act.is_some() {
                        waiting(ui, &mut l, "Working on it");
                    }
                }
                l.head(ui, "More");
                if link(ui, l.row(), "Printers & Scanners", "") {
                    self.sys = Some(s);
                    self.go(ui, 302, true);
                    return l.y - l.top;
                }
            }
            302 => {
                l.head(ui, "Printers");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => info(ui, l.row(), "No printers", ""),
                    Some(v) => {
                        for e in v {
                            let def = e.on == Some(true);
                            let detail = if def { "Default".to_string() } else { e.detail.clone() };
                            if pick(ui, l.row(), &e.name, &detail, def) && !def {
                                let n = e.key.clone();
                                Self::act(&mut s, move || {
                                    if winnative::set_default_printer(&n) {
                                        Ok(format!("{n} is the default printer"))
                                    } else {
                                        Err("Windows didn't change the default printer".into())
                                    }
                                });
                            }
                        }
                        l.note(ui, "Click a printer to make it the default.");
                    }
                }
            }
            103 => {
                l.head(ui, "Network");
                let st = s.radios.lock().ok().map(|g| *g).unwrap_or([None, None]);
                match (st[0], st[1]) {
                    (None, None) if !s.radios_read() => waiting(ui, &mut l, "Airplane mode"),
                    (w, b) => {
                        let air = !w.unwrap_or(false) && !b.unwrap_or(false);
                        if sw(ui, l.row(), "Airplane mode", air) {
                            if let Ok(mut g) = s.radios.lock() {
                                *g = [Some(air), Some(air)];
                            }
                            let r = s.radios.clone();
                            std::thread::spawn(move || {
                                winnative::set_airplane(!air);
                                use windows::Devices::Radios::RadioKind;
                                let v = [
                                    crate::sys::radio::is_on(RadioKind::WiFi),
                                    crate::sys::radio::is_on(RadioKind::Bluetooth),
                                ];
                                if let Ok(mut g) = r.lock() {
                                    *g = v;
                                }
                            });
                            ui.animate_slow();
                        }
                    }
                }
                l.note(ui, "Airplane mode turns off Wi-Fi, Bluetooth and mobile data.");
                l.head(ui, "Connections");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading the adapters"),
                    Some(v) => {
                        for e in v {
                            let d = if e.on == Some(true) {
                                format!("Connected · {}", e.detail)
                            } else {
                                e.detail.clone()
                            };
                            if link(ui, l.row(), &e.name, &d) {
                                self.sys = Some(s);
                                self.go_sel(ui, 303, &e.key);
                                return l.y - l.top;
                            }
                        }
                    }
                }
                l.head(ui, "More");
                for (t, p) in [("VPN", 304usize), ("Proxy", 305)] {
                    if link(ui, l.row(), t, "") {
                        self.sys = Some(s);
                        self.go(ui, p, true);
                        return l.y - l.top;
                    }
                }
            }
            303 => match got(&s.list) {
                None => waiting(ui, &mut l, "Reading"),
                Some(v) => match v.iter().find(|e| e.key == s.sel) {
                    None => info(ui, l.row(), "This adapter is gone", ""),
                    Some(e) => {
                        l.head(ui, &e.name);
                        let parts: Vec<&str> = e.path.split('\t').collect();
                        let up = e.on == Some(true);
                        info(ui, l.row(), "Status", if up { "Connected" } else { "Not connected" });
                        if up {
                            info(ui, l.row(), "Speed", &e.detail);
                        }
                        for (i, t) in
                            ["IP address", "Router", "DNS servers", "Hardware address", "Hardware"].iter().enumerate()
                        {
                            let v = parts.get(i).copied().unwrap_or("");
                            if !v.is_empty() {
                                info(ui, l.row(), t, v);
                            }
                        }
                    }
                },
            },
            304 => {
                l.head(ui, "VPN");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => {
                        info(ui, l.row(), "No VPN connections", "");
                        l.note(ui, "VPN apps put their connections here when you set them up.");
                    }
                    Some(v) => {
                        for e in v {
                            let on = e.on == Some(true);
                            if sw(ui, l.row(), &e.name, on) {
                                let n = e.key.clone();
                                edit(&s.list, &n, |x| x.on = Some(!on));
                                Self::act(&mut s, move || {
                                    if winnative::vpn_set(&n, !on) {
                                        Ok(if on { "Disconnected".into() } else { "Connected".into() })
                                    } else {
                                        Err("The VPN didn't connect (it may need its own sign-in)".into())
                                    }
                                });
                            }
                        }
                    }
                }
            }
            305 => {
                let (on, server) = winnative::proxy();
                l.head(ui, "Manual proxy");
                if sw(ui, l.row(), "Use a proxy server", on) {
                    winnative::set_proxy(!on, "");
                }
                let row = l.row();
                if self.field_row(ui, row, "Address", "host:port", false, "Save") {
                    let v = self.sysf.text().trim().to_string();
                    if v.is_empty() {
                        self.say("Type the proxy's address first (host:port)", false);
                    } else if winnative::set_proxy(true, &v) {
                        self.say("Proxy saved", true);
                    } else {
                        self.say("Windows didn't take the proxy", false);
                    }
                }
                if !server.is_empty() {
                    l.note(ui, &format!("Now: {server}"));
                }
            }
            104 => {
                l.head(ui, "Battery");
                match s.battery {
                    Some((pct, ac, saver)) => {
                        let state = if ac { "Charging" } else { "On battery" };
                        info(ui, l.row(), "Battery level", &format!("{pct}%  ·  {state}"));
                        if let Some(secs) = winnative::battery_left() {
                            info(ui, l.row(), "Time left", &format!("{} h {:02} min", secs / 3600, secs / 60 % 60));
                        }
                        info(ui, l.row(), "Energy saver", if saver { "On" } else { "Off" });
                        let levels = [0u32, 10, 20, 30, 100];
                        let now = got(&s.list).and_then(|v| v.first().map(|e| e.n as u32));
                        let sel = now.map(|n| levels.iter().position(|&x| x == n).unwrap_or(2));
                        if let Some(i) =
                            seg(ui, l.row(), "Energy saver turns on", &["Never", "10%", "20%", "30%", "Always"], sel)
                        {
                            let v = levels[i];
                            edit(&s.list, "saver", |e| e.n = v as i64);
                            Self::act(&mut s, move || {
                                if winnative::set_saver_level(v) {
                                    Ok("Energy saver changed".into())
                                } else {
                                    Err("Windows didn't take it".into())
                                }
                            });
                        }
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
                l.head(ui, "Accent colour");
                let t = winnative::accent_on_titles();
                if sw(ui, l.row(), "On title bars and window borders", t) {
                    winnative::set_accent_on_titles(!t);
                }
                let k = winnative::accent_on_taskbar();
                if sw(ui, l.row(), "On Start and the taskbar", k) {
                    winnative::set_accent_on_taskbar(!k);
                }
                l.head(ui, "Taskbar");
                let c = winnative::taskbar_centred();
                if let Some(i) = seg(ui, l.row(), "Alignment", &["Left", "Centre"], Some(c as usize)) {
                    winnative::set_taskbar_centred(i == 1);
                }
                let sm = winnative::taskbar_search();
                let sel = Some(match sm {
                    0 => 0,
                    2 => 2,
                    _ => 1,
                });
                if let Some(i) = seg(ui, l.row(), "Search", &["Hidden", "Icon", "Box"], sel) {
                    winnative::set_taskbar_search(i as u32);
                }
                let tv = winnative::task_view_button();
                if sw(ui, l.row(), "Task view button", tv) {
                    winnative::set_task_view_button(!tv);
                }
                let ah = winnative::taskbar_autohide();
                if sw(ui, l.row(), "Hide the taskbar automatically", ah) {
                    winnative::set_taskbar_autohide(!ah);
                }
                l.head(ui, "More");
                if link(ui, l.row(), "Fonts", "") {
                    self.sys = Some(s);
                    self.go(ui, 306, true);
                    return l.y - l.top;
                }
            }
            306 => match got(&s.list) {
                None => waiting(ui, &mut l, "Reading the fonts"),
                Some(v) => {
                    l.head(ui, &format!("{} font families", v.len()));
                    for e in v {
                        info(ui, l.row(), &e.name, "");
                    }
                }
            },
            106 => {
                l.head(ui, "Wallpaper");
                let file = std::path::Path::new(&s.wall)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_else(|| "A plain colour".into());
                info(ui, l.row(), "Now", &file);
                if btn(ui, l.row(), "Picture", "Choose Picture…") {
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
                l.head(ui, "Plain colour");
                let row = l.row();
                super::label(ui, row, "Colour");
                const SW: [u32; 8] = [0x1C1C1E, 0x3A3A3C, 0x0A3D62, 0x1B4332, 0x5E2750, 0x7F1D1D, 0xB45309, 0x0E7490];
                for (i, c) in SW.iter().enumerate() {
                    let (cx, cy) = (row.right() - 20.0 - (SW.len() - 1 - i) as f32 * 26.0, row.cy());
                    let r = Rect::centered(cx, cy, 20.0, 20.0);
                    let flip = crate::gfx::grey_flip();
                    crate::gfx::set_grey_flip(false);
                    ui.p.fill_circle(cx, cy, 9.0, Color::hex(*c));
                    ui.p.stroke_circle(cx, cy, 9.5, 1.0, Color::white(0.25));
                    crate::gfx::set_grey_flip(flip);
                    if ui.hovered(r) {
                        ui.hot = true;
                    }
                    if ui.clicked(r) {
                        if winnative::set_desktop_colour(*c) {
                            s.wall.clear();
                            self.say("Desktop colour changed", true);
                        }
                    }
                }
                l.note(ui, "Windows keeps the lock screen's picture to itself: apps can't set it.");
            }
            107 => {
                l.head(ui, "Brightness");
                match crate::modules::osd::brightness_now() {
                    Some(b) => {
                        if let Some(v) = sl(ui, l.row(), "Brightness", b, percent) {
                            crate::modules::osd::set_brightness((v * 100.0).round() as u8);
                        }
                    }
                    None => info(ui, l.row(), "Brightness", "Set on the display itself"),
                }
                self.revert_row(ui, &mut l);
                for (i, d) in s.displays.clone().iter().enumerate() {
                    l.head(ui, &d.name);
                    if link(ui, l.row(), "Resolution", &format!("{} × {}", d.w, d.h)) {
                        self.sys = Some(s);
                        self.go_sel(ui, 307, &i.to_string());
                        return l.y - l.top;
                    }
                    if d.rates.len() > 1 {
                        let labels: Vec<String> = d.rates.iter().take(5).map(|r| format!("{r} Hz")).collect();
                        let lr: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
                        let sel = d.rates.iter().take(5).position(|&r| r == d.hz);
                        if let Some(k) = seg(ui, l.row(), "Refresh rate", &lr, sel) {
                            self.change_display(&mut s, i, d.w, d.h, d.rates[k]);
                        }
                    } else {
                        info(ui, l.row(), "Refresh rate", &format!("{} Hz", d.hz));
                    }
                }
                info(ui, l.row(), "Scale", &format!("{}%", winnative::scale_pct()));
                l.note(ui, "Windows keeps scale, night light and HDR to its own screens: apps can't set them.");
            }
            307 => {
                self.revert_row(ui, &mut l);
                let i: usize = s.sel.parse().unwrap_or(0);
                match s.displays.get(i).cloned() {
                    None => info(ui, l.row(), "This display is gone", ""),
                    Some(d) => {
                        l.head(ui, &d.name);
                        for (w, h) in d.sizes.iter().copied() {
                            if pick(ui, l.row(), &format!("{w} × {h}"), "", (w, h) == (d.w, d.h))
                                && (w, h) != (d.w, d.h)
                            {
                                self.change_display(&mut s, i, w, h, 0);
                            }
                        }
                    }
                }
            }
            108 => {
                l.head(ui, "Output");
                match crate::modules::osd::volume_now() {
                    Some(v) => {
                        if let Some(nv) = sl(ui, l.row(), "Output volume", v, percent) {
                            crate::modules::osd::set_volume(ui.bus, nv);
                        }
                    }
                    None => info(ui, l.row(), "Output volume", "…"),
                }
                self.device_rows(ui, &mut l, &mut s, false);
                l.head(ui, "Input");
                if let Some(v) = got(&s.list2) {
                    if let Some(d) = v.iter().find(|e| e.on == Some(true)) {
                        let f = d.n as f32 / 100.0;
                        if let Some(nv) = sl(ui, l.row(), "Input volume", f, percent) {
                            let key = d.key.clone();
                            edit(&s.list2, &key, |e| e.n = (nv * 100.0).round() as i64);
                            std::thread::spawn(move || {
                                let _ = crate::sys::audio::endpoint_set(true, None, Some(nv));
                            });
                        }
                    }
                }
                self.device_rows(ui, &mut l, &mut s, true);
                l.head(ui, "Apps");
                if link(ui, l.row(), "Volume Mixer", "The volume of each app") {
                    self.sys = Some(s);
                    self.go(ui, 308, true);
                    return l.y - l.top;
                }
            }
            308 => {
                l.head(ui, "Apps playing sound");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => info(ui, l.row(), "No app is playing sound", ""),
                    Some(v) => {
                        for e in v {
                            let f = e.n as f32 / 100.0;
                            if let Some(nv) = sl(ui, l.row(), &e.name, f, percent) {
                                let key = e.key.clone();
                                edit(&s.list, &key, |x| x.n = (nv * 100.0).round() as i64);
                                let pid: u32 = key.parse().unwrap_or(0);
                                std::thread::spawn(move || winnative::set_app_volume(pid, nv));
                            }
                        }
                        if btn(ui, l.row(), "", "Refresh") {
                            reread = true;
                        }
                    }
                }
            }
            109 => {
                l.head(ui, "Notifications");
                let on = winnative::toasts_on();
                if sw(ui, l.row(), "Allow notifications", on) {
                    winnative::set_toasts_on(!on);
                }
                let lk = winnative::toasts_on_lock();
                if sw(ui, l.row(), "Show on the lock screen", lk) {
                    winnative::set_toasts_on_lock(!lk);
                }
                let snd = winnative::toast_sound();
                if sw(ui, l.row(), "Play a sound", snd) {
                    winnative::set_toast_sound(!snd);
                }
                l.note(ui, "Dynamic Notch's own banners follow Modules › Notifications.");
                l.head(ui, "Apps");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) => {
                        for e in v {
                            let a = e.on == Some(true);
                            if sw(ui, l.row(), &e.name, a) {
                                winnative::set_toast_app(&e.key, !a);
                                edit(&s.list, &e.key, |x| x.on = Some(!a));
                            }
                        }
                    }
                }
            }
            110 => {
                l.head(ui, "Focus");
                let dnd = !winnative::toasts_on();
                if sw(ui, l.row(), "Do Not Disturb", dnd) {
                    winnative::set_toasts_on(dnd);
                }
                l.note(ui, "Do Not Disturb silences every banner until you turn it off.");
                l.note(ui, "Windows keeps its Focus schedules to its own screens: apps can't set them.");
            }
            111 => {
                l.head(ui, "Lock Screen");
                if btn(ui, l.row(), "Lock the PC", "Lock Now") {
                    winnative::lock();
                }
                self.sleep_rows(ui, &mut l, &mut s);
                l.head(ui, "Screen saver");
                let file = winnative::saver_file();
                let name = if file.is_empty() || !winnative::saver_on() {
                    "None".to_string()
                } else {
                    std::path::Path::new(&file).file_stem().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()
                };
                if link(ui, l.row(), "Screen saver", &name) {
                    self.sys = Some(s);
                    self.go(ui, 309, true);
                    return l.y - l.top;
                }
                let waits = [60u32, 300, 600, 900, 1800];
                let now = winnative::saver_wait();
                let sel = waits.iter().position(|&w| w == now);
                if let Some(i) = seg(ui, l.row(), "Start after", &["1 min", "5 min", "10 min", "15 min", "30 min"], sel)
                {
                    winnative::set_saver_wait(waits[i]);
                }
                let sec = winnative::saver_secure();
                if sw(ui, l.row(), "Ask for the password when it ends", sec) {
                    winnative::set_saver_secure(!sec);
                }
                l.note(ui, "Windows keeps the lock screen's picture to itself: apps can't set it.");
            }
            309 => {
                l.head(ui, "Screen Saver");
                let cur = if winnative::saver_on() { winnative::saver_file() } else { String::new() };
                if pick(ui, l.row(), "None", "", cur.is_empty()) {
                    winnative::set_saver_file("");
                }
                for e in got(&s.list).unwrap_or_default() {
                    let chosen = cur.eq_ignore_ascii_case(&e.key);
                    if pick(ui, l.row(), &e.name, "", chosen) {
                        winnative::set_saver_file(&e.key);
                    }
                }
                if !cur.is_empty() && btn(ui, l.row(), "See it now", "Preview") {
                    let _ = winnative::start(&cur, &["/s"]);
                }
            }
            112 => {
                l.head(ui, "Windows Security");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Asking Windows Security"),
                    Some(v) => {
                        for e in v {
                            if let Some(profile) = e.key.strip_prefix("fw:") {
                                let on = e.on == Some(true);
                                if sw(ui, l.row(), &e.name, on) {
                                    let p = profile.to_string();
                                    Self::act(&mut s, move || {
                                        if winnative::set_firewall(&p, !on) {
                                            Ok("Firewall changed".into())
                                        } else {
                                            Err("The firewall wasn't changed".into())
                                        }
                                    });
                                }
                            } else {
                                info(ui, l.row(), &e.name, &e.detail);
                            }
                        }
                    }
                }
                match btns(ui, l.row(), "Microsoft Defender", &["Quick Scan", "Update"]) {
                    Some(0) => {
                        self.say("Scanning… this can take a few minutes", true);
                        Self::act(&mut s, || {
                            if winnative::quick_scan() {
                                Ok("Quick scan finished: no threats found".into())
                            } else {
                                Err("The scan found something or couldn't run: open Windows Security to see".into())
                            }
                        })
                    }
                    Some(_) => Self::act(&mut s, || {
                        if winnative::update_protection() {
                            Ok("Protection is up to date".into())
                        } else {
                            Err("Defender couldn't update just now".into())
                        }
                    }),
                    None => {}
                }
                if s.act.is_some() {
                    waiting(ui, &mut l, "Working on it");
                }
                l.head(ui, "Privacy");
                for (cap, name) in CAPS {
                    let d = if winnative::consent(cap) { "Allowed" } else { "Off" };
                    if link(ui, l.row(), name, d) {
                        self.sys = Some(s);
                        self.go_sel(ui, 310, cap);
                        return l.y - l.top;
                    }
                }
                l.head(ui, "General");
                for (i, (name, ..)) in winnative::PRIVACY.iter().enumerate() {
                    let on = winnative::privacy_flag(i);
                    if sw(ui, l.row(), name, on) {
                        winnative::set_privacy_flag(i, !on);
                    }
                }
                l.head(ui, "For developers");
                let dm = winnative::developer_mode();
                if sw(ui, l.row(), "Developer Mode", dm) {
                    Self::act(&mut s, move || {
                        if winnative::set_developer_mode(!dm) {
                            Ok("Developer Mode changed".into())
                        } else {
                            Err("Developer Mode wasn't changed".into())
                        }
                    });
                }
                l.note(ui, "Firewall and Developer Mode changes ask for Windows' permission first.");
            }
            310 => {
                let cap = s.sel.clone();
                let name = CAPS.iter().find(|c| c.0 == cap).map_or("this", |c| c.1);
                l.head(ui, name);
                let on = winnative::consent(&cap);
                if sw(ui, l.row(), &format!("Let apps use your {}", name.to_lowercase()), on) {
                    winnative::set_consent(&cap, !on);
                }
                let dk = winnative::consent_desktop(&cap);
                if sw(ui, l.row(), "Let desktop apps use it", dk) {
                    winnative::set_consent_desktop(&cap, !dk);
                }
                l.head(ui, "Apps");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => info(ui, l.row(), "No app has asked yet", ""),
                    Some(v) => {
                        for e in v {
                            let a = e.on == Some(true);
                            if sw(ui, l.row(), &e.name, a) {
                                winnative::set_consent_app(&cap, &e.key, !a);
                                edit(&s.list, &e.key, |x| x.on = Some(!a));
                            }
                        }
                    }
                }
            }
            113 => {
                l.head(ui, "Users & Accounts");
                info(ui, l.row(), "Signed in as", &std::env::var("USERNAME").unwrap_or_default());
                info(ui, l.row(), "Account type", if winnative::is_admin() { "Administrator" } else { "Standard" });
                match btns(ui, l.row(), "This session", &["Lock", "Sign Out…"]) {
                    Some(0) => winnative::lock(),
                    Some(_) => Self::act(&mut s, || {
                        if confirm("Sign out?", "Apps that are open will close. Save your work first.") {
                            winnative::sign_out();
                        }
                        Ok(String::new())
                    }),
                    None => {}
                }
                l.head(ui, "Everyone");
                if link(ui, l.row(), "Other Users", "") {
                    self.sys = Some(s);
                    self.go(ui, 319, true);
                    return l.y - l.top;
                }
                l.note(ui, "Windows keeps passwords, PINs and family settings behind its own secure screens.");
            }
            319 => {
                l.head(ui, "Accounts on this PC");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) => {
                        for e in v {
                            info(ui, l.row(), &e.name, &e.detail);
                        }
                    }
                }
            }
            114 => {
                l.head(ui, "Windows Update");
                if winnative::restart_pending() && btn(ui, l.row(), "A restart finishes updating", "Restart Now…") {
                    Self::act(&mut s, || {
                        if confirm("Restart now?", "Apps that are open will close. Save your work first.") {
                            winnative::restart();
                        }
                        Ok(String::new())
                    });
                }
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Checking for updates"),
                    Some(v) => {
                        if let Some(e) = v.iter().find(|e| e.key == "!err") {
                            info(ui, l.row(), "Windows Update", &e.name);
                        } else if v.is_empty() {
                            info(ui, l.row(), "Your PC is up to date", "");
                        } else {
                            for e in &v {
                                let sz = if e.n > 0 { winnative::size(e.n as u64) } else { String::new() };
                                info(ui, l.row(), &e.name, &sz);
                            }
                            if btn(ui, l.row(), &format!("{} waiting", v.len()), "Install Now") {
                                self.say("Installing… Windows asks for permission first", true);
                                Self::act(&mut s, || match winnative::install_updates() {
                                    Some(0) => Ok("Updates installed".into()),
                                    Some(3010) => Ok("Updates installed: restart to finish".into()),
                                    Some(_) => Err("Some updates didn't install".into()),
                                    None => Err("Not installed (permission wasn't given)".into()),
                                });
                            }
                        }
                        if s.act.is_some() {
                            waiting(ui, &mut l, "Installing");
                        } else if btn(ui, l.row(), "", "Check Again") {
                            reread = true;
                        }
                    }
                }
                if link(ui, l.row(), "Update History", "") {
                    self.sys = Some(s);
                    self.go(ui, 311, true);
                    return l.y - l.top;
                }
                l.head(ui, "Dynamic Notch");
                info(ui, l.row(), "Version", crate::updater::VERSION);
                if link(ui, l.row(), "Check for app updates", "In General") {
                    self.sys = Some(s);
                    self.go(ui, 0, true);
                    return l.y - l.top;
                }
            }
            311 => {
                l.head(ui, "Installed lately");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => info(ui, l.row(), "Nothing yet", ""),
                    Some(v) => {
                        for e in v {
                            let d =
                                if e.on == Some(true) { e.detail.clone() } else { format!("Failed · {}", e.detail) };
                            info(ui, l.row(), &e.name, &d);
                        }
                    }
                }
            }
            115 => {
                l.head(ui, "Key repeat");
                let fr = s.krate as f32 / 31.0;
                if let Some(v) = sl(ui, l.row(), "Repeat rate", fr, |v| {
                    match (v * 31.0).round() as u32 {
                        25.. => "Fast",
                        11.. => "Medium",
                        _ => "Slow",
                    }
                    .to_string()
                }) {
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
                if let Some(v) =
                    sl(ui, l.row(), "Text cursor blink", 1.0 - fb, |v| format!("{:.0} ms", 200.0 + (1.0 - v) * 1000.0))
                {
                    winset::set_caret_blink(200 + ((1.0 - v) * 1000.0).round() as u32);
                    reread = true;
                }
                l.head(ui, "Typing");
                let ts = winnative::text_suggestions();
                if sw(ui, l.row(), "Show text suggestions", ts) {
                    winnative::set_text_suggestions(!ts);
                }
                let ac = winnative::autocorrect();
                if sw(ui, l.row(), "Correct spelling automatically", ac) {
                    winnative::set_autocorrect(!ac);
                }
                if link(ui, l.row(), "Languages", "") {
                    self.sys = Some(s);
                    self.go(ui, 320, true);
                    return l.y - l.top;
                }
            }
            320 => {
                l.head(ui, "Input languages");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) => {
                        for e in v {
                            info(ui, l.row(), &e.name, &e.detail);
                        }
                    }
                }
                l.note(ui, "Switch between them with Windows + Space.");
            }
            116 => {
                l.head(ui, "Mouse");
                let f = (s.mouse_speed - 1) as f32 / 19.0;
                if let Some(v) = sl(ui, l.row(), "Tracking speed", f, |v| format!("{:.0}", 1.0 + v * 19.0)) {
                    winset::set_mouse_speed(1 + (v * 19.0).round() as u32);
                    reread = true;
                }
                if let Some(v) = sl(ui, l.row(), "Scrolling speed", (s.wheel.clamp(1, 20) - 1) as f32 / 19.0, |v| {
                    match 1 + (v * 19.0).round() as u32 {
                        1 => "1 line".to_string(),
                        n => format!("{n} lines"),
                    }
                }) {
                    winset::set_wheel_lines(1 + (v * 19.0).round() as u32);
                    reread = true;
                }
                let dc = winnative::double_click_ms();
                let fdc = 1.0 - (dc.clamp(200, 900) - 200) as f32 / 700.0;
                if let Some(v) =
                    sl(ui, l.row(), "Double-click speed", fdc, |v| format!("{:.0} ms", 200.0 + (1.0 - v) * 700.0))
                {
                    winnative::set_double_click_ms(200 + ((1.0 - v) * 700.0).round() as u32);
                }
                if sw(ui, l.row(), "Pointer acceleration", s.accel) {
                    winset::set_mouse_accel(!s.accel);
                    reread = true;
                }
                if let Some(i) = seg(ui, l.row(), "Primary button", &["Left", "Right"], Some(s.swapped as usize)) {
                    winset::set_buttons_swapped(i == 1);
                    reread = true;
                }
                l.head(ui, "Pointer");
                let ps = winnative::pointer_size();
                if let Some(v) =
                    sl(ui, l.row(), "Pointer size", (ps - 1) as f32 / 14.0, |v| format!("{:.0}", 1.0 + v * 14.0))
                {
                    winnative::set_pointer_size(1 + (v * 14.0).round() as u32);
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
                            sl(ui, l.row(), "Tracking speed", t.speed() as f32 / 20.0, |v| format!("{:.0}", v * 20.0))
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
                l.head(ui, "More Gestures");
                if link(ui, l.row(), "Gestures", "Three- and four-finger swipes and taps") {
                    self.sys = Some(s);
                    self.go(ui, 312, true);
                    return l.y - l.top;
                }
            }
            312 => {
                l.head(ui, "Three fingers");
                let swipe = ["Nothing", "Apps", "Desktops", "Volume"];
                let tap = ["Nothing", "Search", "Alerts", "Play", "Middle"];
                for (name, key, labels, def) in [
                    ("Swipe", "ThreeFingerSlideEnabled", &swipe[..], 1u32),
                    ("Tap", "ThreeFingerTapEnabled", &tap[..], 1),
                ] {
                    let v = winnative::gesture(key, def) as usize;
                    if let Some(i) = seg(ui, l.row(), name, labels, Some(v.min(labels.len() - 1))) {
                        winnative::set_gesture(key, i as u32);
                        self.say("Saved: it applies the next time you sign in", true);
                    }
                }
                l.head(ui, "Four fingers");
                for (name, key, labels, def) in [
                    ("Swipe", "FourFingerSlideEnabled", &swipe[..], 2u32),
                    ("Tap", "FourFingerTapEnabled", &tap[..], 2),
                ] {
                    let v = winnative::gesture(key, def) as usize;
                    if let Some(i) = seg(ui, l.row(), name, labels, Some(v.min(labels.len() - 1))) {
                        winnative::set_gesture(key, i as u32);
                        self.say("Saved: it applies the next time you sign in", true);
                    }
                }
                l.note(
                    ui,
                    "Apps: switch apps and show them all. Desktops: switch desktops. Alerts: notification centre.",
                );
                l.note(ui, "Windows reads these when you sign in.");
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
                let ts = winnative::text_scale();
                if let Some(v) = sl(ui, l.row(), "Text size", (ts - 100) as f32 / 125.0, |v| {
                    format!("{}%", 100 + (v * 125.0 / 5.0).round() as u32 * 5)
                }) {
                    winnative::set_text_scale(100 + (v * 125.0 / 5.0).round() as u32 * 5);
                    self.say("Text size saved: some apps show it after you sign in again", true);
                }
                let cw = winnative::caret_width();
                if let Some(v) = sl(ui, l.row(), "Text cursor thickness", (cw - 1) as f32 / 9.0, |v| {
                    format!("{:.0} px", 1.0 + v * 9.0)
                }) {
                    winnative::set_caret_width(1 + (v * 9.0).round() as u32);
                }
                let hc = winnative::high_contrast();
                if sw(ui, l.row(), "High contrast", hc) {
                    winnative::set_high_contrast(!hc);
                }
                for (i, (name, exe)) in [("Magnifier", "Magnify.exe"), ("Narrator", "Narrator.exe")].iter().enumerate()
                {
                    let on = s.helpers[i];
                    if sw(ui, l.row(), name, on) {
                        winnative::set_helper(exe, !on);
                        s.helpers[i] = !on;
                    }
                }
                l.head(ui, "Keyboard");
                for (k, name) in [(0u8, "Sticky keys"), (1, "Filter keys"), (2, "Toggle keys")] {
                    let on = winnative::keys_help(k);
                    if sw(ui, l.row(), name, on) {
                        winnative::set_keys_help(k, !on);
                    }
                }
                let osk = s.helpers[2];
                if sw(ui, l.row(), "On-screen keyboard", osk) {
                    winnative::set_helper("osk.exe", !osk);
                    s.helpers[2] = !osk;
                }
                l.note(ui, "Sticky keys: press shortcuts one key at a time. Toggle keys: a sound for Caps Lock.");
            }
            119 => {
                l.head(ui, "Drives");
                for (letter, name, used, total) in s.drives.clone() {
                    let row = l.row();
                    super::label(ui, row, &format!("{name} ({letter})"));
                    let bar = Rect::new(row.x + row.w * 0.42, row.cy() - 3.0, row.w * 0.3, 6.0);
                    let f = (used as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                    ui.p.fill_rounded(bar, 3.0, Color::white(0.12));
                    let col = if f > 0.9 { Color::hex(0xFF453A) } else { crate::gfx::accent() };
                    ui.p.fill_rounded(Rect::new(bar.x, bar.y, (bar.w * f).max(6.0), bar.h), 3.0, col);
                    let v = format!("{} of {}", gb(total - used), gb(total));
                    ui.p.text(
                        &v,
                        Rect::new(bar.right() + 8.0, row.y, row.right() - bar.right() - 20.0, row.h),
                        &TextStyle::new(12.0, palette::TEXT_DIM).right(),
                    );
                }
                l.note(ui, "Free of the whole drive.");
                l.head(ui, "Storage");
                let sense = winnative::storage_sense();
                if sw(ui, l.row(), "Storage Sense", sense) {
                    winnative::set_storage_sense(!sense);
                }
                l.note(ui, "Storage Sense clears temporary files and the Recycle Bin when space runs low.");
                if link(ui, l.row(), "Clean Up", "Recycle Bin, temporary files") {
                    self.sys = Some(s);
                    self.go(ui, 313, true);
                    return l.y - l.top;
                }
            }
            313 => {
                l.head(ui, "Clean Up");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Measuring"),
                    Some(v) => {
                        for e in v {
                            let label = match e.key.as_str() {
                                "bin" => "Empty…",
                                "temp" => "Delete",
                                _ => "Show",
                            };
                            let row = l.row();
                            let hit = btns(ui, row, &e.name, &[label]);
                            ui.p.text(
                                &e.detail,
                                Rect::new(row.x + row.w * 0.4, row.y, row.w * 0.3, row.h),
                                &TextStyle::new(12.0, palette::TEXT_DIM),
                            );
                            if hit.is_some() {
                                match e.key.as_str() {
                                    "bin" => {
                                        let o = self.hwnd.0;
                                        Self::act(&mut s, move || {
                                            if !confirm(
                                                "Empty the Recycle Bin?",
                                                "Everything in it will be deleted for good.",
                                            ) {
                                                return Ok(String::new());
                                            }
                                            if winnative::empty_bin(HWND(o as _)) {
                                                Ok("Recycle Bin emptied".into())
                                            } else {
                                                Err("The Recycle Bin wasn't emptied".into())
                                            }
                                        });
                                    }
                                    "temp" => Self::act(&mut s, || {
                                        let freed = winnative::clean_temp();
                                        Ok(format!("{} freed (files in use were left)", winnative::size(freed)))
                                    }),
                                    _ => {
                                        if let Ok(h) = std::env::var("USERPROFILE") {
                                            let _ = winnative::shell(&format!(r"{h}\Downloads"), "");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if s.act.is_some() {
                    waiting(ui, &mut l, "Cleaning");
                }
            }
            120 => {
                l.head(ui, "Apps");
                for (t, d, p) in [
                    ("Installed Apps", "See, and remove, the apps on this PC", 314usize),
                    ("Login Items", "Apps that open when you sign in", 316),
                    ("Default Apps", "What opens links and files", 317),
                ] {
                    if link(ui, l.row(), t, d) {
                        self.sys = Some(s);
                        self.go(ui, p, true);
                        return l.y - l.top;
                    }
                }
            }
            314 => {
                let row = l.row();
                if self.field_row(ui, row, "Search", "Name or maker", false, "Clear") {
                    self.sysf.clear();
                }
                let q = self.sysf.text().trim().to_lowercase();
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading the apps"),
                    Some(v) => {
                        let shown: Vec<&Entry> = v
                            .iter()
                            .filter(|e| {
                                q.is_empty()
                                    || e.name.to_lowercase().contains(&q)
                                    || e.detail.to_lowercase().contains(&q)
                            })
                            .collect();
                        l.head(ui, &format!("{} apps", shown.len()));
                        for e in shown {
                            let row = l.row();
                            if !seen(row) {
                                continue;
                            }
                            if ui.hovered(row) {
                                ui.hot = true;
                                row_light(ui, row);
                            }
                            icon_row(ui, row, &mut s, &e.path, &e.name, &e.detail);
                            if e.n > 0 {
                                ui.p.text(
                                    &winnative::size(e.n as u64),
                                    Rect::new(row.right() - 130.0, row.y, 96.0, row.h),
                                    &TextStyle::new(12.0, palette::TEXT_DIM).right(),
                                );
                            }
                            chevron(ui, row);
                            if ui.clicked(row) {
                                let n = e.name.clone();
                                self.sys = Some(s);
                                self.go_sel(ui, 315, &n);
                                return l.y - l.top;
                            }
                        }
                    }
                }
            }
            315 => match got(&s.list) {
                None => waiting(ui, &mut l, "Reading"),
                Some(v) => match v.iter().find(|e| e.name == s.sel).cloned() {
                    None => info(ui, l.row(), "This app is gone", ""),
                    Some(e) => {
                        l.head(ui, &e.name);
                        let row = l.row();
                        icon_row(ui, row, &mut s, &e.path, &e.name, &e.detail);
                        if e.n > 0 {
                            info(ui, l.row(), "Size", &winnative::size(e.n as u64));
                        }
                        if btn(ui, l.row(), "Remove this app", "Uninstall…") {
                            let (name, cmd) = (e.name.clone(), e.key.clone());
                            Self::act(&mut s, move || {
                                if !confirm("Uninstall?", &format!("\"{name}\" and its files will be removed.")) {
                                    return Ok(String::new());
                                }
                                if winnative::uninstall(&cmd) {
                                    Ok(format!("{name}'s uninstaller has opened"))
                                } else {
                                    Err("The uninstaller didn't start".into())
                                }
                            });
                        }
                        l.note(ui, "The app's own uninstaller finishes the job (it may ask a question or two).");
                    }
                },
            },
            316 => {
                l.head(ui, "Open at Login");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) if v.is_empty() => info(ui, l.row(), "Nothing opens when you sign in", ""),
                    Some(v) => {
                        for e in v {
                            let row = l.row();
                            icon_row(ui, row, &mut s, &e.path, &e.name, &e.detail);
                            let on = e.on == Some(true);
                            let r = Rect::new(row.right() - 46.0, row.y, 36.0, row.h);
                            let accent = ui.accent;
                            if switch(ui, r, on, accent) {
                                let k = e.key.clone();
                                if k.starts_with("hklm:") {
                                    edit(&s.list, &k, |x| x.on = Some(!on));
                                    Self::act(&mut s, move || {
                                        if winnative::set_login_item(&k, !on) {
                                            Ok("Changed".into())
                                        } else {
                                            Err("Not changed (permission wasn't given)".into())
                                        }
                                    });
                                } else if winnative::set_login_item(&k, !on) {
                                    edit(&s.list, &k, |x| x.on = Some(!on));
                                }
                            }
                        }
                    }
                }
                l.note(ui, "Items for everyone on this PC ask for Windows' permission to change.");
            }
            317 => {
                l.head(ui, "Default Apps");
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) => {
                        for e in v {
                            if link(ui, l.row(), &e.name, &e.detail) {
                                let (k, o) = (e.key.clone(), self.hwnd.0);
                                Self::act(&mut s, move || {
                                    unsafe {
                                        let _ = windows::Win32::System::Com::CoInitializeEx(
                                            None,
                                            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                                        );
                                    }
                                    winnative::choose_default(HWND(o as _), &k);
                                    Ok(String::new())
                                });
                            }
                        }
                    }
                }
                l.note(ui, "Windows protects these choices: it asks you itself, so no app can take them over.");
            }
            121 => {
                l.head(ui, "Date & Time");
                info(ui, l.row(), "Now", &now_text());
                let tz = winnative::time_zone();
                let tzn = got(&s.list)
                    .and_then(|v| v.into_iter().find(|e| e.key == tz).map(|e| e.name))
                    .unwrap_or(tz.clone());
                if link(ui, l.row(), "Time zone", &tzn) {
                    self.sys = Some(s);
                    self.go(ui, 318, true);
                    return l.y - l.top;
                }
                let h24 = winnative::clock_24h();
                if sw(ui, l.row(), "24-hour time", h24) {
                    winnative::set_clock_24h(!h24);
                }
                if btn(ui, l.row(), "Set the time from the internet", "Sync Now") {
                    Self::act(&mut s, || {
                        if winnative::sync_time() {
                            Ok("The time is right".into())
                        } else {
                            Err("The time server didn't answer".into())
                        }
                    });
                }
                info(ui, l.row(), "Region", &winnative::region());
            }
            318 => {
                l.head(ui, "Time Zone");
                let tz = winnative::time_zone();
                match got(&s.list) {
                    None => waiting(ui, &mut l, "Reading"),
                    Some(v) => {
                        for e in v {
                            let row = l.row();
                            if !seen(row) {
                                continue;
                            }
                            if pick(ui, row, &e.name, "", e.key == tz) && e.key != tz {
                                let id = e.key.clone();
                                Self::act(&mut s, move || {
                                    if winnative::set_time_zone(&id) {
                                        Ok("Time zone changed".into())
                                    } else {
                                        Err("Windows didn't change the time zone".into())
                                    }
                                });
                            }
                        }
                    }
                }
            }
            _ => {
                // About This PC
                if let Some(a) = s.about.clone() {
                    l.head(ui, &a.name);
                    let (maker, model, bios) = s.hw.clone();
                    if !maker.is_empty() {
                        info(ui, l.row(), "Made by", &maker);
                    }
                    if !model.is_empty() {
                        info(ui, l.row(), "Model", &model);
                    }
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
                    if !bios.is_empty() {
                        info(ui, l.row(), "Firmware", &bios);
                    }
                }
                l.head(ui, "Name");
                let row = l.row();
                if self.field_row(ui, row, "PC name", "A new name", false, "Rename…") {
                    let n = self.sysf.text().trim().to_string();
                    if n.is_empty() || n.len() > 15 || n.contains(' ') {
                        self.say("Use up to 15 letters, numbers or hyphens, with no spaces", false);
                    } else {
                        Self::act(&mut s, move || {
                            if winnative::rename_pc(&n) {
                                Ok(format!("Renamed to {n}: restart to finish"))
                            } else {
                                Err("Not renamed (permission wasn't given, or the name isn't allowed)".into())
                            }
                        });
                    }
                }
                l.note(ui, "Renaming asks for Windows' permission, and finishes after a restart.");
            }
        }
        if reread {
            let sel = std::mem::take(&mut s.sel);
            s = Sys::read(self.tab, sel);
        }
        self.sys = Some(s);
        l.y - l.top + 8.0
    }

    /// The Wi-Fi or Bluetooth switch (its state is asked on a thread).
    fn radio_row(&mut self, ui: &mut Ui, l: &mut Lay, s: &mut Sys, k: usize, name: &str, state: Option<bool>) {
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
                    if !on {
                        // switched on: look for networks or devices once it is up
                        s.later_read = Some(Instant::now());
                    }
                    ui.animate_slow();
                }
            }
            None => {
                if s.radios_read() {
                    info(ui, row, name, "Not found");
                } else {
                    info(ui, row, name, "…");
                    ui.animate_slow();
                }
            }
        }
        if s.later_read.is_some_and(|t| t.elapsed().as_secs_f32() > 2.5) {
            s.later_read = None;
            s.list = Sys::list_for(self.tab, &s.sel);
        } else if s.later_read.is_some() {
            ui.animate_slow();
        }
    }

    /// The playback (or recording) devices, the one in use ticked; a click makes another the one in use.
    fn device_rows(&mut self, ui: &mut Ui, l: &mut Lay, s: &mut Sys, input: bool) {
        let j = if input { &s.list2 } else { &s.list };
        match got(j) {
            None => waiting(ui, l, "Reading the devices"),
            Some(v) if v.is_empty() => info(ui, l.row(), "No devices", ""),
            Some(v) => {
                for e in v {
                    let on = e.on == Some(true);
                    if pick(ui, l.row(), &e.name, "", on) && !on {
                        crate::modules::osd::use_device(e.key.clone());
                        if let Some(j) = j {
                            if let Ok(mut g) = j.lock() {
                                if let Some(list) = g.as_mut() {
                                    for x in list.iter_mut() {
                                        x.on = Some(x.key == e.key);
                                    }
                                }
                            }
                        }
                        self.say(&format!("Now using {}", e.name), true);
                    }
                }
            }
        }
    }

    /// Show a display another way; it goes back by itself in 15 seconds unless it is kept.
    fn change_display(&mut self, s: &mut Sys, i: usize, w: u32, h: u32, hz: u32) {
        let Some(d) = s.displays.get(i).cloned() else { return };
        if !winnative::set_display(&d.device, w, h, hz) {
            self.say("The display can't show that", false);
            return;
        }
        let kept = Arc::new(AtomicBool::new(false));
        let k2 = kept.clone();
        let (dev, ow, oh, ohz) = (d.device.clone(), d.w, d.h, d.hz);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(15));
            if !k2.load(Ordering::Relaxed) {
                winnative::set_display(&dev, ow, oh, ohz);
            }
        });
        REVERT.with(|r| *r.borrow_mut() = Some((kept, Instant::now(), d.device.clone(), d.w, d.h, d.hz)));
        s.displays = winnative::displays();
    }

    /// "Keep these settings?" while a display change waits to be kept.
    fn revert_row(&mut self, ui: &mut Ui, l: &mut Lay) {
        let Some((kept, at, dev, ow, oh, ohz)) = REVERT.with(|r| r.borrow().clone()) else { return };
        let left = 15.0 - at.elapsed().as_secs_f32();
        if left <= 0.0 || kept.load(Ordering::Relaxed) {
            REVERT.with(|r| *r.borrow_mut() = None);
            if let Some(s) = self.sys.as_mut() {
                s.displays = winnative::displays();
            }
            return;
        }
        l.head(ui, "Keep these display settings?");
        match btns(ui, l.row(), &format!("Going back in {} s", left.ceil() as u32), &["Go Back", "Keep"]) {
            Some(1) => {
                kept.store(true, Ordering::Relaxed);
                REVERT.with(|r| *r.borrow_mut() = None);
            }
            Some(_) => {
                // put it back now (and the thread then has nothing to do)
                kept.store(true, Ordering::Relaxed);
                REVERT.with(|r| *r.borrow_mut() = None);
                winnative::set_display(&dev, ow, oh, ohz);
                if let Some(s) = self.sys.as_mut() {
                    s.displays = winnative::displays();
                }
            }
            None => {}
        }
        ui.animate_slow();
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

/// The date and time now, as Windows writes them for this region.
fn now_text() -> String {
    use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_LONGDATE, TIME_NOSECONDS};
    unsafe {
        let mut d = [0u16; 80];
        let mut t = [0u16; 40];
        let nd = GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut d), PCWSTR::null());
        let nt = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut t));
        let ds = String::from_utf16_lossy(&d[..(nd.max(1) - 1) as usize]);
        let ts = String::from_utf16_lossy(&t[..(nt.max(1) - 1) as usize]);
        format!("{ds}  {ts}")
    }
}

/// The signal of a Wi-Fi network: Apple's fan of arcs, the bars it has in white, the rest faint.
fn wifi_bars(ui: &mut Ui, row: Rect, bars: i64) {
    let (cx, cy) = (row.x + 22.0, row.cy() + 5.0);
    let lit = (bars.clamp(0, 4) as f32 / 4.0 * 3.0).ceil() as i32;
    for (k, rad) in [(1, 0.0f32), (2, 6.0), (3, 11.0)] {
        let c = if k <= lit.max(1) { TEXT } else { TEXT.with_a(0.22) };
        if rad == 0.0 {
            ui.p.fill_circle(cx, cy - 1.0, 1.9, c);
        } else if let Some(g) = ui.p.path(|b| {
            b.arc_stroke(cx, cy, rad, (-45.0f32).to_radians(), 90.0f32.to_radians(), 2.2);
        }) {
            ui.p.fill_geometry(&g, c);
        }
    }
}

fn lock_glyph(ui: &mut Ui, cx: f32, cy: f32) {
    let c = palette::TEXT_DIM;
    if let Some(g) = ui.p.path(|b| b.arc_stroke(cx, cy - 2.0, 3.2, (-90.0f32).to_radians(), 180.0f32.to_radians(), 1.6))
    {
        ui.p.fill_geometry(&g, c);
    }
    ui.p.fill_rounded(Rect::new(cx - 4.6, cy - 1.8, 9.2, 7.0), 1.6, c);
}

fn chevron(ui: &mut Ui, row: Rect) {
    let (cx, cy) = (row.right() - 18.0, row.cy());
    let c = super::FAINT;
    ui.p.line(cx - 3.0, cy - 5.0, cx + 2.0, cy, 1.6, c);
    ui.p.line(cx + 2.0, cy, cx - 3.0, cy + 5.0, 1.6, c);
}

/// p591: a sidebar symbol as Apple draws them: a squircle (smooth corners) in its colour, lit a little from the top,
/// with a filled white glyph drawn for it. Holes in a glyph are painted with the squircle's own gradient, so they
/// show the colour under them exactly.
fn symbol(ui: &mut Ui, r: Rect, g: G, col: Color) {
    let flip = crate::gfx::grey_flip();
    crate::gfx::set_grey_flip(false);
    let stops = [(0.0, col.lerp(Color::white(1.0), 0.20)), (1.0, col.lerp(Color::black(1.0), 0.06))];
    if let Some(geo) = ui.p.path(|b| b.smooth_rounded_rect(r, r.w * 0.235)) {
        ui.p.fill_geometry_vgrad(&geo, r.y, r.bottom(), &stops);
    }
    let gl = Glyph { r, stops };
    gl.draw(ui, g);
    crate::gfx::set_grey_flip(flip);
}

struct Glyph {
    r: Rect,
    stops: [(f32, Color); 2],
}

const W: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

impl Glyph {
    /// A point in the symbol's square (0–1 across and down).
    fn p(&self, x: f32, y: f32) -> (f32, f32) {
        (self.r.x + x * self.r.w, self.r.y + y * self.r.h)
    }
    fn s(&self, v: f32) -> f32 {
        v * self.r.w
    }
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        let (a, b) = self.p(x0, y0);
        let (c, d) = self.p(x1, y1);
        Rect::new(a, b, c - a, d - b)
    }
    fn fill(&self, ui: &mut Ui, build: impl FnOnce(&crate::gfx::PathBuilder)) {
        if let Some(geo) = ui.p.path(build) {
            ui.p.fill_geometry(&geo, W);
        }
    }
    fn fill_c(&self, ui: &mut Ui, c: Color, build: impl FnOnce(&crate::gfx::PathBuilder)) {
        if let Some(geo) = ui.p.path(build) {
            ui.p.fill_geometry(&geo, c);
        }
    }
    /// Cut a hole: paint the squircle's colour back.
    fn hole(&self, ui: &mut Ui, build: impl FnOnce(&crate::gfx::PathBuilder)) {
        if let Some(geo) = ui.p.path(build) {
            ui.p.fill_geometry_vgrad(&geo, self.r.y, self.r.bottom(), &self.stops);
        }
    }
    fn rr(&self, ui: &mut Ui, x0: f32, y0: f32, x1: f32, y1: f32, rad: f32) {
        let r = self.rect(x0, y0, x1, y1);
        let rad = self.s(rad);
        self.fill(ui, |b| b.rounded_rect(r, rad, true));
    }
    fn rr_hole(&self, ui: &mut Ui, x0: f32, y0: f32, x1: f32, y1: f32, rad: f32) {
        let r = self.rect(x0, y0, x1, y1);
        let rad = self.s(rad);
        self.hole(ui, |b| b.rounded_rect(r, rad, true));
    }
    fn dot(&self, ui: &mut Ui, x: f32, y: f32, rad: f32) {
        let (cx, cy) = self.p(x, y);
        let rad = self.s(rad);
        self.fill(ui, |b| b.circle(cx, cy, rad, true));
    }
    fn dot_hole(&self, ui: &mut Ui, x: f32, y: f32, rad: f32) {
        let (cx, cy) = self.p(x, y);
        let rad = self.s(rad);
        self.hole(ui, |b| b.circle(cx, cy, rad, true));
    }
    /// A thick line with round ends.
    fn bar(&self, ui: &mut Ui, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        let (a, b) = self.p(x0, y0);
        let (c, d) = self.p(x1, y1);
        let w = self.s(w);
        ui.p.line(a, b, c, d, w, W);
        ui.p.fill_circle(a, b, w * 0.5, W);
        ui.p.fill_circle(c, d, w * 0.5, W);
    }
    fn bar_hole(&self, ui: &mut Ui, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        let (a, b) = self.p(x0, y0);
        let (c, d) = self.p(x1, y1);
        let h = self.s(w) * 0.5;
        let len = ((c - a).powi(2) + (d - b).powi(2)).sqrt().max(0.001);
        let (nx, ny) = (-(d - b) / len * h, (c - a) / len * h);
        self.hole(ui, |pb| {
            pb.move_to(a + nx, b + ny);
            pb.line_to(c + nx, d + ny);
            pb.line_to(c - nx, d - ny);
            pb.line_to(a - nx, b - ny);
            pb.close();
            pb.circle(a, b, h, true);
            pb.circle(c, d, h, true);
        });
    }
    /// A thick arc (angles clockwise from twelve o'clock, in degrees).
    fn arc(&self, ui: &mut Ui, x: f32, y: f32, rad: f32, from: f32, sweep: f32, w: f32) {
        let (cx, cy) = self.p(x, y);
        let (rad, w) = (self.s(rad), self.s(w));
        self.fill(ui, |b| b.arc_stroke(cx, cy, rad, from.to_radians(), sweep.to_radians(), w));
    }
    fn poly(&self, ui: &mut Ui, pts: &[(f32, f32)], round: f32) {
        let pts: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| self.p(x, y)).collect();
        let round = self.s(round);
        self.fill(ui, |b| b.rounded_poly(&pts, round));
    }

    fn draw(&self, ui: &mut Ui, g: G) {
        match g {
            G::Gear => {
                let (cx, cy) = self.p(0.5, 0.5);
                let (ri, ro) = (self.s(0.27), self.s(0.37));
                let mut pts = Vec::new();
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    for (da, rr) in [(-0.30f32, ri), (-0.17, ro), (0.17, ro), (0.30, ri)] {
                        pts.push((cx + rr * (a + da).sin(), cy - rr * (a + da).cos()));
                    }
                }
                let round = self.s(0.03);
                self.fill(ui, |b| b.rounded_poly(&pts, round));
                self.dot_hole(ui, 0.5, 0.5, 0.11);
            }
            G::Arrows => {
                // two arrows chasing round a circle
                self.arc(ui, 0.5, 0.5, 0.25, 20.0, 140.0, 0.085);
                self.arc(ui, 0.5, 0.5, 0.25, 200.0, 140.0, 0.085);
                let (c, s) = (0.5, 0.25);
                // heads at the ends of the arcs (160° and 340°)
                for (deg, dir) in [(160.0f32, 1.0f32), (340.0, 1.0)] {
                    let a = deg.to_radians();
                    let (x, y) = (c + s * a.sin(), c - s * a.cos());
                    let (tx, ty) = (a.cos() * dir, a.sin() * dir);
                    let (nx, ny) = (a.sin(), -a.cos());
                    self.poly(
                        ui,
                        &[
                            (x + tx * 0.13, y + ty * 0.13),
                            (x + nx * 0.09, y + ny * 0.09),
                            (x - nx * 0.09, y - ny * 0.09),
                        ],
                        0.015,
                    );
                }
            }
            G::Palette => {
                let (cx, cy) = self.p(0.5, 0.5);
                let rad = self.s(0.32);
                self.fill(ui, |b| b.circle(cx, cy, rad, true));
                self.dot_hole(ui, 0.66, 0.66, 0.08);
                for (x, y) in [(0.36, 0.40), (0.50, 0.32), (0.64, 0.40), (0.34, 0.56)] {
                    self.dot_hole(ui, x, y, 0.052);
                }
            }
            G::Notch => {
                self.rr(ui, 0.14, 0.24, 0.86, 0.76, 0.08);
                self.rr_hole(ui, 0.39, 0.24, 0.61, 0.33, 0.045);
                self.rr_hole(ui, 0.39, 0.24, 0.61, 0.29, 0.0);
            }
            G::House => {
                self.poly(
                    ui,
                    &[(0.5, 0.18), (0.84, 0.48), (0.74, 0.48), (0.74, 0.8), (0.26, 0.8), (0.26, 0.48), (0.16, 0.48)],
                    0.03,
                );
                self.rr_hole(ui, 0.44, 0.58, 0.56, 0.8, 0.03);
            }
            G::Dots => {
                for (x, y) in [(0.34, 0.34), (0.66, 0.34), (0.34, 0.66), (0.66, 0.66)] {
                    self.dot(ui, x, y, 0.12);
                }
            }
            G::List => {
                for y in [0.31, 0.5, 0.69] {
                    self.dot(ui, 0.27, y, 0.055);
                    self.bar(ui, 0.41, y, 0.76, y, 0.085);
                }
            }
            G::Tiles => {
                self.rr(ui, 0.18, 0.2, 0.47, 0.8, 0.07);
                self.rr(ui, 0.53, 0.2, 0.82, 0.47, 0.07);
                self.rr(ui, 0.53, 0.53, 0.82, 0.8, 0.07);
            }
            G::Weather => {
                // a sun behind a cloud
                for k in 0..8 {
                    let a = (k as f32 * 45.0).to_radians();
                    let (x, y) = (0.6 + 0.2 * a.sin(), 0.38 - 0.2 * a.cos());
                    let (x1, y1) = (0.6 + 0.26 * a.sin(), 0.38 - 0.26 * a.cos());
                    self.bar(ui, x, y, x1, y1, 0.05);
                }
                self.dot(ui, 0.6, 0.38, 0.13);
                let cloud = Color::white(1.0);
                let (a, b) = self.p(0.36, 0.6);
                let (c, d) = self.p(0.54, 0.54);
                let (e, f) = self.p(0.68, 0.63);
                let base = self.rect(0.2, 0.6, 0.8, 0.76);
                let (r1, r2, r3, rb) = (self.s(0.15), self.s(0.17), self.s(0.12), self.s(0.08));
                // the cloud's edge, then the cloud
                self.hole(ui, |p| {
                    p.circle(a, b, r1 + self.s(0.04), true);
                    p.circle(c, d, r2 + self.s(0.04), true);
                    p.circle(e, f, r3 + self.s(0.04), true);
                });
                self.fill_c(ui, cloud, |p| {
                    p.circle(a, b, r1, true);
                    p.circle(c, d, r2, true);
                    p.circle(e, f, r3, true);
                    p.rounded_rect(base, rb, true);
                });
            }
            G::Orb => {
                let (cx, cy) = self.p(0.5, 0.5);
                let rad = self.s(0.32);
                if let Some(geo) = ui.p.path(|b| b.circle(cx, cy, rad, true)) {
                    ui.p.fill_geometry_hgrad(
                        &geo,
                        cx - rad,
                        cx + rad,
                        &[
                            (0.0, Color::hex(0xFF375F)),
                            (0.35, Color::hex(0xBF5AF2)),
                            (0.7, Color::hex(0x0A84FF)),
                            (1.0, Color::hex(0x5AC8FA)),
                        ],
                    );
                    ui.p.fill_geometry_vgrad(
                        &geo,
                        cy - rad,
                        cy + rad,
                        &[(0.0, Color::white(0.45)), (0.45, Color::white(0.0)), (1.0, Color::black(0.15))],
                    );
                }
            }
            G::Magnifier => {
                self.arc(ui, 0.44, 0.44, 0.19, 0.0, 359.9, 0.09);
                self.bar(ui, 0.58, 0.58, 0.77, 0.77, 0.11);
            }
            G::Toggles => {
                self.rr(ui, 0.16, 0.24, 0.84, 0.46, 0.11);
                self.dot_hole(ui, 0.73, 0.35, 0.075);
                self.rr(ui, 0.16, 0.54, 0.84, 0.76, 0.11);
                self.rr_hole(ui, 0.19, 0.57, 0.81, 0.73, 0.08);
                self.dot(ui, 0.27, 0.65, 0.075);
            }
            G::Dock => {
                self.rr(ui, 0.14, 0.22, 0.86, 0.78, 0.07);
                self.rr_hole(ui, 0.28, 0.63, 0.72, 0.72, 0.035);
                for x in [0.36, 0.46, 0.56, 0.64] {
                    self.dot(ui, x, 0.675, 0.025);
                }
            }
            G::Drop => {
                let s: f32 = 0.2;
                let (top, c): ((f32, f32), (f32, f32)) = ((0.5, 0.17), (0.5, 0.6));
                let d = c.1 - top.1;
                let phi = (s / d).acos();
                let (lx, ly) = (c.0 - s * phi.sin(), c.1 - s * phi.cos());
                let (rx, _) = (c.0 + s * phi.sin(), ly);
                let (a, b) = self.p(top.0, top.1);
                let (l0, l1) = self.p(lx, ly);
                let (r0, r1) = self.p(rx, ly);
                let rad = self.s(s);
                self.fill(ui, |p| {
                    p.move_to(a, b);
                    p.line_to(l0, l1);
                    p.arc_to_ex(r0, r1, rad, false, true);
                    p.close();
                });
                // a highlight inside
                self.arc(ui, 0.5, 0.6, 0.12, 215.0, 55.0, 0.04);
            }
            G::Circles => {
                for (x, y) in [(0.5, 0.37), (0.38, 0.6), (0.62, 0.6)] {
                    let (cx, cy) = self.p(x, y);
                    let rad = self.s(0.18);
                    self.fill_c(ui, Color::white(0.62), |b| b.circle(cx, cy, rad, true));
                }
            }
            G::Command => {
                let st = TextStyle::new(self.s(0.62), W).semibold().center();
                let r = self.rect(0.0, -0.04, 1.0, 1.0);
                ui.p.text("\u{2318}", r, &st);
            }
            G::Ring => {
                for k in 0..4 {
                    self.arc(ui, 0.5, 0.5, 0.25, k as f32 * 90.0 + 12.0, 66.0, 0.11);
                }
                self.dot(ui, 0.5, 0.5, 0.07);
            }
            G::Wifi => {
                self.arc(ui, 0.5, 0.74, 0.43, -45.0, 90.0, 0.095);
                self.arc(ui, 0.5, 0.74, 0.27, -45.0, 90.0, 0.095);
                let (cx, cy) = self.p(0.5, 0.74);
                let rr = self.s(0.13);
                // the small wedge at the bottom
                self.fill(ui, |b| {
                    b.move_to(cx, cy);
                    let a = (-45.0f32).to_radians();
                    b.line_to(cx + rr * a.sin(), cy - rr * a.cos());
                    let a2 = 45.0f32.to_radians();
                    b.arc_to(cx + rr * a2.sin(), cy - rr * a2.cos(), rr, true);
                    b.close();
                });
            }
            G::Rune => {
                let w = 0.075;
                self.bar(ui, 0.5, 0.17, 0.5, 0.83, w);
                self.bar(ui, 0.5, 0.17, 0.69, 0.34, w);
                self.bar(ui, 0.69, 0.34, 0.31, 0.66, w);
                self.bar(ui, 0.5, 0.83, 0.69, 0.66, w);
                self.bar(ui, 0.69, 0.66, 0.31, 0.34, w);
            }
            G::Globe => {
                self.arc(ui, 0.5, 0.5, 0.29, 0.0, 359.9, 0.07);
                // the meridian: an ellipse's outline
                let (cx, cy) = self.p(0.5, 0.5);
                let (rx, ry, t) = (self.s(0.13), self.s(0.29), self.s(0.07));
                let k = 0.5523;
                let ell = |b: &crate::gfx::PathBuilder, rx: f32, ry: f32| {
                    b.move_to(cx, cy - ry);
                    b.cubic_to(cx + rx * k, cy - ry, cx + rx, cy - ry * k, cx + rx, cy);
                    b.cubic_to(cx + rx, cy + ry * k, cx + rx * k, cy + ry, cx, cy + ry);
                    b.cubic_to(cx - rx * k, cy + ry, cx - rx, cy + ry * k, cx - rx, cy);
                    b.cubic_to(cx - rx, cy - ry * k, cx - rx * k, cy - ry, cx, cy - ry);
                    b.close();
                };
                self.fill(ui, |b| ell(b, rx + t * 0.5, ry));
                self.hole(ui, |b| ell(b, (rx - t * 0.5).max(0.5), ry - t));
                self.bar(ui, 0.22, 0.5, 0.78, 0.5, 0.06);
                self.bar(ui, 0.27, 0.36, 0.73, 0.36, 0.05);
                self.bar(ui, 0.27, 0.64, 0.73, 0.64, 0.05);
            }
            G::Battery => {
                self.rr(ui, 0.14, 0.33, 0.78, 0.67, 0.09);
                self.rr_hole(ui, 0.19, 0.38, 0.73, 0.62, 0.055);
                self.rr(ui, 0.23, 0.42, 0.56, 0.58, 0.035);
                self.rr(ui, 0.8, 0.43, 0.86, 0.57, 0.025);
            }
            G::HalfMoon => {
                self.arc(ui, 0.5, 0.5, 0.27, 0.0, 359.9, 0.07);
                let (cx, cy) = self.p(0.5, 0.5);
                let rad = self.s(0.27);
                self.fill(ui, |b| {
                    b.move_to(cx, cy - rad);
                    b.arc_to(cx, cy + rad, rad, false);
                    b.close();
                });
            }
            G::Picture => {
                self.rr(ui, 0.14, 0.22, 0.86, 0.78, 0.08);
                self.rr_hole(ui, 0.2, 0.28, 0.8, 0.72, 0.04);
                self.poly(ui, &[(0.2, 0.72), (0.43, 0.44), (0.58, 0.62), (0.66, 0.53), (0.8, 0.72)], 0.02);
                self.dot(ui, 0.66, 0.39, 0.06);
            }
            G::Monitor => {
                self.rr(ui, 0.14, 0.2, 0.86, 0.64, 0.06);
                self.rr(ui, 0.45, 0.62, 0.55, 0.75, 0.0);
                self.rr(ui, 0.32, 0.74, 0.68, 0.8, 0.03);
            }
            G::Speaker => {
                self.poly(ui, &[(0.16, 0.4), (0.3, 0.4), (0.48, 0.24), (0.48, 0.76), (0.3, 0.6), (0.16, 0.6)], 0.035);
                self.arc(ui, 0.48, 0.5, 0.13, 50.0, 80.0, 0.075);
                self.arc(ui, 0.48, 0.5, 0.26, 45.0, 90.0, 0.075);
            }
            G::Bell => {
                let (l, t) = self.p(0.27, 0.66);
                let (rx, _) = self.p(0.73, 0.66);
                let (dl, dt) = self.p(0.33, 0.42);
                let (dr, _) = self.p(0.67, 0.42);
                let rad = self.s(0.17);
                let (fl, fb) = self.p(0.2, 0.71);
                let (fr, _) = self.p(0.8, 0.71);
                self.fill(ui, |b| {
                    b.move_to(fl, fb);
                    b.line_to(l, t);
                    b.line_to(dl, dt);
                    b.arc_to(dr, dt, rad, true);
                    b.line_to(rx, t);
                    b.line_to(fr, fb);
                    b.close();
                });
                self.dot(ui, 0.5, 0.78, 0.07);
                self.dot(ui, 0.5, 0.22, 0.04);
            }
            G::Moon => {
                let (cx, cy) = self.p(0.5, 0.5);
                let rad = self.s(0.29);
                self.fill(ui, |b| b.circle(cx, cy, rad, true));
                self.dot_hole(ui, 0.63, 0.38, 0.25);
            }
            G::Padlock => {
                self.arc(ui, 0.5, 0.45, 0.14, -90.0, 180.0, 0.085);
                self.bar(ui, 0.36, 0.45, 0.36, 0.5, 0.085);
                self.bar(ui, 0.64, 0.45, 0.64, 0.5, 0.085);
                self.rr(ui, 0.26, 0.47, 0.74, 0.8, 0.07);
            }
            G::Hand => {
                for (x, top) in [(0.355, 0.27), (0.455, 0.19), (0.555, 0.21), (0.655, 0.3)] {
                    self.rr(ui, x - 0.045, top, x + 0.045, 0.6, 0.045);
                }
                self.rr(ui, 0.31, 0.46, 0.7, 0.82, 0.14);
                self.bar(ui, 0.21, 0.5, 0.35, 0.66, 0.09);
            }
            G::People | G::Person => {
                if g == G::People {
                    // the one behind
                    let back = Color::white(0.62);
                    let (cx, cy) = self.p(0.64, 0.36);
                    let rh = self.s(0.1);
                    self.fill_c(ui, back, |b| b.circle(cx, cy, rh, true));
                    let (a, b0) = self.p(0.45, 0.72);
                    let (c, _) = self.p(0.85, 0.72);
                    let rad = self.s(0.2);
                    self.fill_c(ui, back, |b| {
                        b.move_to(a, b0);
                        b.arc_to(c, b0, rad, true);
                        b.close();
                    });
                }
                let ox = if g == G::People { -0.08 } else { 0.0 };
                let (cx, cy) = self.p(0.5 + ox, 0.37);
                let rh = self.s(0.12);
                self.fill(ui, |b| b.circle(cx, cy, rh, true));
                let (a, b0) = self.p(0.26 + ox, 0.78);
                let (c, _) = self.p(0.74 + ox, 0.78);
                let rad = self.s(0.24);
                self.fill(ui, |b| {
                    b.move_to(a, b0);
                    b.arc_to(c, b0, rad, true);
                    b.close();
                });
            }
            G::Keys => {
                self.rr(ui, 0.12, 0.3, 0.88, 0.7, 0.07);
                for (row, y) in [0.39, 0.49].iter().enumerate() {
                    for k in 0..6 {
                        let x = 0.2 + k as f32 * 0.11 + if row == 1 { 0.03 } else { 0.0 };
                        if row == 1 && k == 5 {
                            continue;
                        }
                        self.rr_hole(ui, x, *y, x + 0.07, y + 0.06, 0.015);
                    }
                }
                self.rr_hole(ui, 0.3, 0.59, 0.7, 0.64, 0.02);
            }
            G::Mouse => {
                self.rr(ui, 0.33, 0.18, 0.67, 0.82, 0.17);
                self.rr_hole(ui, 0.49, 0.18, 0.51, 0.42, 0.0);
                self.rr_hole(ui, 0.33, 0.41, 0.67, 0.43, 0.0);
            }
            G::Pad => {
                self.rr(ui, 0.16, 0.24, 0.84, 0.76, 0.08);
                self.rr_hole(ui, 0.16, 0.62, 0.84, 0.64, 0.0);
                self.rr_hole(ui, 0.49, 0.63, 0.51, 0.76, 0.0);
            }
            G::Figure => {
                self.dot(ui, 0.5, 0.22, 0.075);
                self.bar(ui, 0.22, 0.36, 0.78, 0.36, 0.08);
                self.rr(ui, 0.44, 0.34, 0.56, 0.58, 0.03);
                self.bar(ui, 0.47, 0.56, 0.38, 0.8, 0.085);
                self.bar(ui, 0.53, 0.56, 0.62, 0.8, 0.085);
            }
            G::Drive => {
                self.rr(ui, 0.14, 0.32, 0.86, 0.68, 0.08);
                self.rr_hole(ui, 0.14, 0.53, 0.86, 0.55, 0.0);
                self.dot_hole(ui, 0.74, 0.61, 0.03);
                self.dot_hole(ui, 0.65, 0.61, 0.03);
            }
            G::Grid => {
                for (x, y) in [(0.2, 0.2), (0.53, 0.2), (0.2, 0.53), (0.53, 0.53)] {
                    self.rr(ui, x, y, x + 0.27, y + 0.27, 0.075);
                }
            }
            G::Clock => {
                let (cx, cy) = self.p(0.5, 0.5);
                let rad = self.s(0.32);
                self.fill(ui, |b| b.circle(cx, cy, rad, true));
                self.bar_hole(ui, 0.5, 0.5, 0.5, 0.29, 0.065);
                self.bar_hole(ui, 0.5, 0.5, 0.65, 0.58, 0.065);
            }
            G::Windows => {
                let g = 0.035;
                for (x, y) in [(0.2, 0.2), (0.5 + g * 0.5, 0.2), (0.2, 0.5 + g * 0.5), (0.5 + g * 0.5, 0.5 + g * 0.5)] {
                    self.rr(ui, x, y, x + 0.3 - g * 0.5, y + 0.3 - g * 0.5, 0.02);
                }
            }
        }
    }
}
